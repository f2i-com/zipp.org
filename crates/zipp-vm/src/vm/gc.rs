//! Mark-sweep garbage collector for the VM heap.
//!
//! The heap is a `Vec<HeapObj>` indexed by `u32`; `Value` references objects by
//! INDEX, so this collector is NON-MOVING — it only frees unreachable slots back
//! to a free list (reused by `Heap::alloc`), never relocating live objects, so
//! every existing index stays valid. That sidesteps having to rewrite indices in
//! the ~dozens of side tables, the register file, and the JIT.
//!
//! Safety rests on three invariants:
//!   1. `gc_floor` pins the interned strings + every built-in allocated during
//!      setup — they are always marked and never swept.
//!   2. The root set below is COMPLETE: every live `Value`/index reachable by the
//!      running program is enumerated here or reachable by tracing from it. A
//!      missed root would free a live object; `ZIPP_GC_STRESS` (collect at every
//!      safe point) turns any such miss into an immediate corpus/test262 failure.
//!   3. Collection only happens at a dispatch-loop safe point with `gc_lock == 0`.
//!      A native built-in that re-enters guest code (a getter, a Proxy trap, a
//!      callback) while it holds a Rust-side `Vec<Value>` working set must keep
//!      that set traced across the re-entry: park each Value on the
//!      `with_host_roots` stack (`push_host_root`), or take `gc_lock_guard`
//!      when the re-entry is bounded.
//!
//! Two collection kinds since the nursery (docs/archive/NURSERY_DESIGN.md §§1-2;
//! `ZIPP_NO_NURSERY=1` restores majors-only exactly):
//!   * MAJOR — the historical collection, unchanged: full mark, sweep
//!     `floor..len`, whole-table side-table retains.
//!   * MINOR (stage 3) — a YOUNG-ONLY trace: `marks` starts as "every
//!     non-young slot is presumed live" (old objects are boundary nodes), the
//!     shared root walk and the unchanged `trace_edges` therefore push only
//!     young objects, and the remembered set supplies the young referents of
//!     old holders. The sweep walks only the alloc log; side-table pruning
//!     touches only the slots the sweep freed. An unreachable OLD object
//!     floats until a major, and majors run on the PRE-nursery schedule
//!     (`Heap::major_at`), so floats are bounded by construction.
//!
//! MINOR COMPLETENESS (why `roots ∪ remset` finds every live young object):
//! a young object Y is live iff some path of edges reaches it from a root.
//! Walk that path backwards from Y to the first OLD node H (if none exists,
//! the whole path is young and the young trace finds Y from the root
//! directly). H's edge on the path points at a young object Y', and every
//! object H can reference was allocated BEFORE the edge to it was written —
//! so that edge was STORED after Y' was born, i.e. within the current epoch
//! (Y' young ⇒ born after the last collection). H is old at minor time, and
//! ages only change AT collections, which only run at safe points: H was
//! already old when the store ran (H old now means H survived the last
//! collection, so it was old for the whole epoch). Therefore the store was
//! an old-holder/young-value store, and every such store runs a write
//! barrier (`Heap::write_barrier[_val]` at the enumerated VM chokepoints) or
//! targets a registered scan root (`Heap::register_scan_root` — receivers
//! baked method-inline setters store into barrier-free), or lands in a
//! root-like VM side table,
//! which the root walk re-scans wholesale each minor. Holder-keyed side tables
//! such as `closure_home` and `closure_new_target` are directed edges instead:
//! their record helpers run this same barrier and tracing visits the value only
//! from a reachable holder. W10 (B123) splits the barrier
//! disjunct in two: the value-tested form RECORDS Y' ITSELF (`Heap::vremset`,
//! `GEN_VLOG`-deduped) and the minor marks it directly — no holder
//! re-trace; the value-BLIND card form (`Heap::write_barrier` — batch
//! mutators, register re-parks, `Heap::replace`) still dirties H for a full
//! re-trace. Either way Y' is found, and the (young) path suffix Y'→…→Y is
//! traced normally. A recorded value OVERWRITTEN before the minor is kept
//! one epoch (a conservative float, reclaimed on the `major_at` schedule).
//! `tests/nursery_minor.rs` pins this per edge idiom, and
//! `ZIPP_NURSERY_VERIFY=1` re-runs the FULL mark beside every minor and
//! panics on the first young object the minor trace missed.

use super::{Microtask, Resume, Vm};
use crate::heap::{GenState, HeapObj};
use crate::value::Value;

env_off_switch! {
    /// `ZIPP_NO_OLD_JOBS_SKIP=1`: a minor walks every queued job again (see
    /// `Vm::mark_roots`). The two sides of a one-binary A/B.
    #[inline]
    fn old_jobs_skip_enabled() = "ZIPP_NO_OLD_JOBS_SKIP"
}

env_off_switch! {
    /// `ZIPP_NO_PROPS_TOUCHED=1`: a minor walks every function and array
    /// property map again, not only those written since the last collection
    /// (`PropsTable::touched`).
    #[inline]
    fn props_touched_enabled() = "ZIPP_NO_PROPS_TOUCHED"
}

/// RAII guard that suspends collection for its scope (decrements on drop, even
/// across `?` early returns). Held by native built-ins that keep an un-rooted
/// `Vec<Value>` of freshly-allocated objects while re-entering the interpreter
/// (a callback), where a safe point could otherwise free that working set.
/// Ephemeron edges waiting for their key: the values of `WeakMap` entries
/// whose key was not marked when the entry was seen, to be marked if the key
/// ever is.
///
/// One table of keys and one vector of edges chained by index. It was a
/// `HashMap<u32, Vec<Value>>` built from nothing in every collection: a
/// vector allocated, grown and freed per waiting key, which in a program
/// that keeps its nodes' data in weak maps is one per node that died young
/// (2.6% of linkedom's time outside compiled code went to growing them).
/// A minor keeps this one between runs ([`Vm::gc_ephemerons`]).
///
/// An edge is queued in `waiting` first and filed in the table only if the
/// collection turns out to need it (`Vm::drain_ephemerons`). Those nodes
/// died with everything their maps held, so nearly every collection finds
/// that no key it waits on is ever marked, and filing the edges to learn
/// that cost more than tracing the survivors did.
#[derive(Default)]
pub(crate) struct PendingEphemerons {
    /// `(key slot, value)` of each queued edge not in the table.
    waiting: Vec<(u32, Value)>,
    /// Key slot -> index + 1 in `edges` of the newest edge waiting on it.
    head: rustc_hash::FxHashMap<u32, u32>,
    /// `(value, index + 1 of the same key's previous edge, or 0)`.
    edges: Vec<(Value, u32)>,
    /// The weak maps whose entries this collection has queued whole.
    scanned_maps: rustc_hash::FxHashSet<u32>,
}

impl PendingEphemerons {
    /// The most edges a kept table may have room for; a larger one is
    /// dropped after the collection that needed it.
    const KEEP: usize = 1 << 14;

    /// How many times the queue is searched for marked keys before what is
    /// left of it is filed by key.
    const SEARCHES: u32 = 2;

    /// Whether the table is empty: no marked key has an edge to activate.
    #[inline]
    fn is_empty(&self) -> bool {
        self.head.is_empty()
    }

    #[inline]
    fn waits_on(&self, key: u32) -> bool {
        self.head.contains_key(&key)
    }

    #[inline]
    fn push(&mut self, key: u32, value: Value) {
        self.waiting.push((key, value));
    }

    /// File an edge in the table, to be activated when `key` is marked.
    fn file(&mut self, key: u32, value: Value) {
        let newest = self.head.entry(key).or_insert(0);
        self.edges.push((value, *newest));
        *newest = self.edges.len() as u32;
    }

    /// Stop waiting on `key`: the index + 1 of its newest edge, or 0.
    #[inline]
    fn take(&mut self, key: u32) -> u32 {
        self.head.remove(&key).unwrap_or(0)
    }

    /// The edge at `at` (an index + 1) and the one before it for its key.
    #[inline]
    fn edge(&self, at: u32) -> (Value, u32) {
        self.edges[at as usize - 1]
    }

    /// Empty for the next collection, keeping the room unless it is large.
    fn reset(&mut self) {
        if self.waiting.capacity() > Self::KEEP
            || self.edges.capacity() > Self::KEEP
            || self.head.capacity() > Self::KEEP
            || self.scanned_maps.capacity() > Self::KEEP
        {
            *self = Self::default();
        } else {
            self.waiting.clear();
            self.head.clear();
            self.edges.clear();
            self.scanned_maps.clear();
        }
    }

    /// What the kept table holds, for the heap audit (hash tables counted
    /// at twice their entries, as `Vm::hash_map_resident_bytes` counts them).
    pub(crate) fn resident_bytes(&self) -> usize {
        self.head
            .capacity()
            .saturating_mul(2 * std::mem::size_of::<(u32, u32)>())
            .saturating_add(self.edges.capacity().saturating_mul(std::mem::size_of::<(Value, u32)>()))
            .saturating_add(self.waiting.capacity().saturating_mul(std::mem::size_of::<(u32, Value)>()))
            .saturating_add(self.scanned_maps.capacity().saturating_mul(2 * std::mem::size_of::<u32>()))
    }
}

pub(crate) struct GcGuard {
    #[cfg(not(feature = "safe-sandbox"))]
    lock: *mut u32,
    #[cfg(feature = "safe-sandbox")]
    lock: std::rc::Rc<std::cell::Cell<u32>>,
}

impl Drop for GcGuard {
    fn drop(&mut self) {
        #[cfg(feature = "safe-sandbox")]
        {
            self.lock.set(self.lock.get().saturating_sub(1));
        }
        #[cfg(not(feature = "safe-sandbox"))]
        // SAFETY: the guard never outlives the `&mut Vm` it was created from, and
        // a `Vm` behind `&mut self` is not relocated for the guard's lifetime.
        unsafe {
            *self.lock = (*self.lock).saturating_sub(1);
        }
    }
}

/// Releases collector locks the calling native scope holds, for this guard's
/// scope, and takes them again on drop (an unwinding scope included).
///
/// For a callback driver's call into guest code, once every value the driver
/// holds in a Rust local across that call is on the host-root stack. An Array
/// callback method used to keep its lock for its whole run, which covered
/// everything its callback did: `nodes.forEach(n => process(n))` ran the
/// whole of `process` for every node with no collection, the heap growing by
/// all of it, and with `gc_requested` standing, which every emitted call
/// lane tests before it enters a callee natively (a sixth of an HTML
/// extractor's calls went through the call helper for that alone). A lock
/// an outer native scope holds is not this scope's to release and stays.
pub(crate) struct GcUnlock {
    #[cfg(not(feature = "safe-sandbox"))]
    lock: *mut u32,
    #[cfg(feature = "safe-sandbox")]
    lock: std::rc::Rc<std::cell::Cell<u32>>,
    held: u32,
}

impl Drop for GcUnlock {
    fn drop(&mut self) {
        #[cfg(feature = "safe-sandbox")]
        {
            self.lock.set(self.lock.get().saturating_add(self.held));
        }
        #[cfg(not(feature = "safe-sandbox"))]
        // SAFETY: as `GcGuard`: the guard never outlives the `&mut Vm` it was
        // created from, which is not relocated for the guard's lifetime.
        unsafe {
            *self.lock = (*self.lock).saturating_add(self.held);
        }
    }
}

/// A side table keyed by heap slot, as the collector prunes it.
///
/// Each sweep drops, from some fifty such tables, the entries whose slot it
/// freed. Written at each table that was a closure a site, and so a copy of
/// the table's retain loop a site: 29 KB of the minor's prune and 24 KB of the
/// major's in a full module, and in Lite 82 copies of `retain` where there are
/// 22 table types. The bodies below are out of line, one a type.
pub(crate) trait SlotKeyed {
    /// Keep the entries whose slot a major marked.
    fn retain_marked(&mut self, marks: &[bool]);
    /// Drop the entries of the slots a minor freed. `live` is false for
    /// exactly those (and any `ready`-recycled slots).
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]);
    /// Drop the entries of both `freed` and `ready` dead young slots in one pass.
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]);
}

#[inline(never)]
fn hashmap_remove_slice<V, S: std::hash::BuildHasher>(
    map: &mut std::collections::HashMap<u32, V, S>,
    keys: &[u32],
) {
    for i in keys {
        map.remove(i);
    }
}

impl<V, S: std::hash::BuildHasher> SlotKeyed for std::collections::HashMap<u32, V, S> {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain(|&k, _| marks[k as usize]);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_both(freed, &[], live);
    }

    #[inline(never)]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        if self.is_empty() {
            return;
        }
        if self.capacity() <= freed.len() + ready.len() {
            self.retain_marked(live);
        } else {
            hashmap_remove_slice(self, freed);
            hashmap_remove_slice(self, ready);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn gc_trace_prefetch2_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_GC_TRACE_PREFETCH2").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

#[inline(never)]
fn hashset_remove_slice<S: std::hash::BuildHasher>(
    set: &mut std::collections::HashSet<u32, S>,
    keys: &[u32],
) {
    for i in keys {
        set.remove(i);
    }
}

impl<S: std::hash::BuildHasher> SlotKeyed for std::collections::HashSet<u32, S> {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain(|&k| marks[k as usize]);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_both(freed, &[], live);
    }

    #[inline(never)]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        if self.is_empty() {
            return;
        }
        if self.capacity() <= freed.len() + ready.len() {
            self.retain_marked(live);
        } else {
            hashset_remove_slice(self, freed);
            hashset_remove_slice(self, ready);
        }
    }
}

#[cfg(all(feature = "wasm-single-agent", target_arch = "wasm32"))]
impl SlotKeyed for crate::vm::SharedBuffersSet {
    #[inline(always)]
    fn retain_marked(&mut self, _marks: &[bool]) {}
    #[inline(always)]
    fn prune_freed(&mut self, _freed: &[u32], _live: &[bool]) {}
    #[inline(always)]
    fn prune_freed_both(&mut self, _freed: &[u32], _ready: &[u32], _live: &[bool]) {}
}

impl SlotKeyed for crate::slot_table::SlotSet {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain(|&k| marks[k as usize]);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, &[], live);
    }

    #[inline]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, ready, live);
    }
}

impl<V, const FLAT: bool> SlotKeyed for crate::slot_table::SlotTable<V, FLAT> {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain_live(marks);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, &[], live);
    }

    #[inline]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, ready, live);
    }
}

impl SlotKeyed for crate::slot_table::PropsTable {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain_live(marks);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, &[], live);
    }

    #[inline]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, ready, live);
    }
}

impl SlotKeyed for crate::slot_table::ProtoTable {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain(|&k| marks[k as usize]);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, &[], live);
    }

    #[inline]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, ready, live);
    }
}

impl<V> SlotKeyed for crate::slot_table::YoungTrackMap<u32, V> {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain(|&k, _| marks[k as usize]);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, &[], live);
    }

    #[inline]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, ready, live);
    }
}

impl SlotKeyed for crate::slot_table::YoungTrackSet {
    #[inline(never)]
    fn retain_marked(&mut self, marks: &[bool]) {
        self.retain(|&k| marks[k as usize]);
    }

    #[inline]
    fn prune_freed(&mut self, freed: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, &[], live);
    }

    #[inline]
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices(freed, ready, live);
    }
}

impl Vm<'_> {
    /// Pin everything allocated so far (called once, after setup + hoisting).
    pub(crate) fn set_gc_floor(&mut self) {
        self.gc_floor = self.heap.len() as u32;
        // The boot allocations just pinned are also all over the young log;
        // drop them so the first minor doesn't walk them to find them marked.
        self.heap.young_reset();
        self.heap.rebase_footprint();
    }

    /// Suspend GC for the returned guard's scope (see [`GcGuard`]).
    #[inline]
    pub(crate) fn gc_lock_guard(&mut self) -> GcGuard {
        #[cfg(feature = "safe-sandbox")]
        {
            self.gc_lock.set(self.gc_lock.get().saturating_add(1));
            return GcGuard {
                lock: std::rc::Rc::clone(&self.gc_lock),
            };
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.gc_lock += 1;
            GcGuard {
                lock: &mut self.gc_lock as *mut u32,
            }
        }
    }

    /// Release `held` of the locks this native scope took, for the returned
    /// guard's scope (see [`GcUnlock`]). The caller has rooted what it holds.
    #[inline]
    pub(crate) fn gc_unlock(&mut self, held: u32) -> GcUnlock {
        #[cfg(feature = "safe-sandbox")]
        {
            debug_assert!(self.gc_lock.get() >= held, "releasing a lock not held");
            let held = held.min(self.gc_lock.get());
            self.gc_lock.set(self.gc_lock.get() - held);
            return GcUnlock {
                lock: std::rc::Rc::clone(&self.gc_lock),
                held,
            };
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            debug_assert!(self.gc_lock >= held, "releasing a lock not held");
            let held = held.min(self.gc_lock);
            self.gc_lock -= held;
            GcUnlock {
                lock: &mut self.gc_lock as *mut u32,
                held,
            }
        }
    }

    /// Run a collection if one is due (or always, under stress) and it is safe.
    ///
    /// Every loop back-edge and frame transition polls this. The checked
    /// profile's size-first build would not inline it on a hint, and the call
    /// was 4% of an integer loop there.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn maybe_gc(&mut self) {
        // The overwhelmingly common poll has no pending collection.  Reject it
        // before touching the lock/floor fields so allocation-free call paths
        // pay one heap flag load instead of all three VM-state loads.
        if !self.heap.gc_requested() && !self.gc_stress {
            return;
        }
        if self.gc_lock == 0 && self.gc_floor != 0 {
            self.gc_from_poll();
        }
    }

    /// The checked profile's poll: three flags, and everything else out of
    /// line. Inlined at every back-edge and frame transition of the
    /// interpreter, it was the flags, the footprint compare with a call
    /// behind it, the lock and floor tests and the collector's call; the
    /// footprint compare alone cost 2% of an integer loop in the JavaScript
    /// module and 7% in the Python ones, more than its loads, through what it
    /// did to the code around it.
    #[cfg(feature = "safe-sandbox")]
    #[inline(always)]
    pub(crate) fn maybe_gc(&mut self) {
        if !crate::heap::footprint_tripped() && !self.heap.gc_requested() && !self.gc_stress {
            return;
        }
        self.poll_slow();
    }

    /// [`Vm::maybe_gc`]'s rest in the checked profile: look at the footprint
    /// if a report tripped it, then collect if one is due and it is safe.
    #[cfg(feature = "safe-sandbox")]
    #[cold]
    #[inline(never)]
    fn poll_slow(&mut self) {
        if crate::heap::footprint_tripped() {
            self.heap.footprint_poll();
        }
        if !self.heap.gc_requested() && !self.gc_stress {
            return;
        }
        if self.gc_lock.get() == 0 && self.gc_floor != 0 {
            self.gc_from_poll();
        }
    }

    /// Whether a collection may run once the next safe point is reached: setup
    /// has pinned the built-ins (`gc_floor`) and no native scope holds the
    /// collector off (`gc_lock`). The same test `maybe_gc` applies.
    #[cfg(any(feature = "instrument", test))]
    pub(crate) fn gc_can_run_now(&self) -> bool {
        #[cfg(feature = "safe-sandbox")]
        let unlocked = self.gc_lock.get() == 0;
        #[cfg(not(feature = "safe-sandbox"))]
        let unlocked = self.gc_lock == 0;
        unlocked && self.gc_floor != 0
    }

    /// Run a MAJOR collection now. Only for callers at a safe point with no
    /// frame running, such as an embedder re-arming the heap ceiling between
    /// entries (`ScriptState::set_heap_limit`).
    #[cfg(any(feature = "instrument", test))]
    pub(crate) fn collect_major_now(&mut self) {
        if self.frames.is_empty() && self.gc_can_run_now() {
            self.heap.request_major();
            self.gc();
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn collect_minor_now(&mut self) {
        if self.frames.is_empty() && self.gc_can_run_now() {
            self.gc();
        }
    }

    /// B242: the collector behind the poll, kept OUT OF LINE on purpose.
    ///
    /// `maybe_gc` is `#[inline]` and is polled once per object by every JIT
    /// allocation helper; with `gc()` called directly from it, LLVM inlined
    /// the whole collector into the poll (the linker map of the `b2db432`
    /// profiling build has no `Vm::gc` or `sweep_young` symbol at all — only
    /// `maybe_gc`), so the poll could not itself inline into its callers and
    /// every allocation paid a call to reach four loads. This shim gives the
    /// collector one cold body and lets the poll be the loads alone.
    #[cold]
    #[inline(never)]
    fn gc_from_poll(&mut self) {
        #[cfg(feature = "instrument")]
        let majors = self.heap.majors_done();
        self.gc();
        // Re-check the heap ceiling here, where the schedule is denominated in
        // BYTES, not just on the dispatch loop's instruction stride.
        //
        // `instrument_heap_poll` alone is scheduled every 65,536 dispatches, so
        // its drift is bounded in TICKS — the wrong unit for this failure. One
        // instruction can commit megabytes (`new Array(1e6)` is a single step),
        // so a loop of large allocations overshoots the ceiling by gigabytes
        // before the next scheduled poll. A native host survives that and
        // convicts late; a WebAssembly host does not — it reaches the linked
        // memory maximum first, and that is an unrecoverable trap that also
        // strands the Engine, instead of the catchable RangeError the ceiling
        // exists to produce.
        //
        // This path is already byte-denominated: `alloc_settled` requests a
        // major once `BIG_PAYLOAD_GC_AT` of large payload has accumulated. So
        // hanging the re-check here converts the bound from ticks to bytes
        // without adding anything to the dispatch loop — `maybe_gc` still
        // early-outs on one flag load, and everything below it was already
        // cold.
        //
        // Running it AFTER the collection is what keeps it honest: only memory
        // that survived a major counts, so churn is not mistaken for growth
        // (after a minor the poll asks for that major rather than deciding).
        // The poll latches sticky exhaustion via `Recorder::exhaust`, which the
        // next `instrument_step` reports through the terminal-message check it
        // already performs — hence discarding the result rather than plumbing a
        // `Result` return through every `maybe_gc` caller.
        #[cfg(feature = "instrument")]
        let _ = self.instrument_heap_poll_after_gc(self.heap.majors_done() != majors);
    }

    /// Stage-3 write barrier + B6 oracle, one latched call per store
    /// chokepoint (docs/archive/NURSERY_DESIGN.md §1). With the nursery on, an old-holder/
    /// young-value store enters `holder` into the remembered set (holder-
    /// grain, deduped by the generation byte); with `ZIPP_GCSTATS=1` the
    /// same condition is counted per site. Both latches off — the default —
    /// this is two predicted bool loads.
    #[inline]
    pub(crate) fn store_barrier(&mut self, site: usize, holder: u32, val: Value) {
        self.heap.write_barrier_val(holder, val);
        if self.heap.oracle_on()
            && val.is_heap()
            && !self.heap.oracle_young(holder)
            && self.heap.oracle_young(val.heap_index())
        {
            crate::heap::gcoracle::hit(site);
        }
    }

    /// [`Vm::store_barrier`] for a holder still in `Value` form (primitives
    /// are no one's old generation — skipped).
    #[inline]
    pub(crate) fn store_barrier_v(&mut self, site: usize, holder: Value, val: Value) {
        if holder.is_heap() {
            self.store_barrier(site, holder.heap_index(), val);
        }
    }

    /// AddToKeptObjects for WeakRef construction and successful dereference.
    #[inline]
    pub(crate) fn keep_during_job(&mut self, value: Value) {
        self.kept_alive.insert(value.bits());
    }

    /// Register a newly allocated or re-branded weak container for the weak
    /// phase's proportional scan. The entry carries no liveness.
    #[inline]
    pub(crate) fn register_weak_container(&mut self, idx: u32) {
        self.weak_containers.insert(idx);
        match self.heap.get(idx) {
            HeapObj::WeakMap { keys, .. } if !keys.is_empty() => {
                self.weak_young_entries.push((idx, usize::MAX));
            }
            HeapObj::WeakSet(items) if !items.is_empty() => {
                self.weak_young_entries.push((idx, usize::MAX));
            }
            HeapObj::WeakRef(_) | HeapObj::FinalizationRegistry(_) => {
                self.weak_nonmap_containers.push(idx);
            }
            _ => {}
        }
    }

    /// End an ECMAScript job, release its kept weak targets, and expose the
    /// boundary to stress collection before the next queued job starts.
    #[inline]
    pub(crate) fn finish_weak_job(&mut self) {
        self.kept_alive.clear();
        self.maybe_gc();
    }

    /// Record the internal `[[HomeObject]]` edge owned by an object-literal
    /// function. The side table is storage only: liveness flows from a reachable
    /// function KEY to its home VALUE, exactly as if the value were a field on
    /// the function object. It is not a root in its own right.
    #[inline]
    pub(crate) fn record_closure_home(&mut self, closure: u32, home: Value) {
        // The key may already be old when SetHomeObject runs (GC stress can
        // collect between MakeFunc and the later SetHomeObject bytecode), while
        // the home can still be young. Treat the side-table entry as a real
        // holder edge so a minor cannot sweep the home out from under `super`.
        self.store_barrier(crate::heap::gcoracle::CLOSURE_HOME, closure, home);
        self.heap.clear_leaf(closure);
        self.closure_home.insert(closure, home, self.heap.len());
    }

    /// Record an arrow closure's lexical `new.target`. Like `closure_home`, this
    /// is a strong edge from the keyed closure, not an unconditional GC root.
    #[inline]
    pub(crate) fn record_closure_new_target(&mut self, closure: u32, new_target: Value) {
        self.store_barrier(
            crate::heap::gcoracle::CLOSURE_NEW_TARGET,
            closure,
            new_target,
        );
        self.heap.clear_leaf(closure);
        self.closure_new_target.insert(closure, new_target);
    }

    fn gc(&mut self) {
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Gc);
        #[cfg(not(feature = "safe-sandbox"))]
        self.heap.ready_abandon();
        self.iter_pair = Default::default();
        let n = self.heap.len();
        let floor = self.gc_floor as usize;
        if floor == 0 || n <= floor {
            self.heap.note_gc_done(n);
            return;
        }
        if nursery_verify::enabled() {
            self.verify_leaf_invariants();
        }
        // Minor or major? `Heap::minor_due` holds the whole policy. The minor
        // is its own routine (young-only trace, young-only sweep) so the
        // major body below stays exactly the historical collector.
        if self.heap.minor_due(self.gc_stress) {
            self.gc_minor(n);
            return;
        }
        // `ZIPP_GCSTATS=1`: per-phase timing, printed at exit. B81 measured the
        // per-allocation cost rising 74.5 -> 122.5ns purely from a larger live
        // set, which says the collector dominates — but NOT which phase of it.
        // Tracing, the sweep and the ~30 side-table `retain` passes are three
        // very different fixes, so measure before choosing (B5.3's lesson).
        let stats = gcstats::enabled();
        let t_start = gcstats::now(stats);
        let mut marks = vec![false; n];
        let mut stack = std::mem::take(&mut self.gc_mark_stack);
        stack.clear();
        if stack.capacity() < 1024 {
            stack.reserve(1024);
        }

        // Already-free slots stay free: mark them so the sweep does not push a
        // duplicate onto the free list, but do NOT trace them (they are tombstones).
        for &idx in self.heap.free_indices() {
            marks[idx as usize] = true;
        }
        let free_before = self.heap.free_indices().len();
        self.mark_roots(&mut marks, &mut stack, n, false);
        self.gc_major_tail(n, floor, free_before, marks, stack, stats, t_start);
    }

    /// Enumerate the COMPLETE root set into `marks`/`stack` — shared verbatim
    /// by the major, the minor and the `ZIPP_NURSERY_VERIFY` full-mark check,
    /// so the three can never drift. For a minor every OLD slot arrives
    /// pre-marked (`Heap::gen_nonyoung_marks`), so this identical enumeration
    /// pushes — and the trace then walks — only YOUNG objects; old side-table
    /// holders and pinned built-ins are boundary nodes whose young referents
    /// the remembered set supplies (see the module doc's completeness
    /// argument).
    ///
    /// `minor`: skip the queued jobs from before the last collection
    /// (`microtasks_old`). Everything they hold is old, so a minor would find
    /// every one of them pre-marked; a program that queues a million jobs
    /// paid for walking all of them at every minor.
    fn mark_roots(&mut self, marks: &mut Vec<bool>, stack: &mut Vec<u32>, n: usize, minor: bool) {
        let floor = self.gc_floor as usize;
        if !minor {
            // Pinned built-ins: marked AND traced (a built-in proto may hold a user
            // object, e.g. `Array.prototype.foo = userObj`).
            for i in 0..floor {
                if !marks[i] {
                    marks[i] = true;
                    stack.push(i as u32);
                }
            }
        } else {
            // `set_gc_floor` calls `young_reset()`, so every `< gc_floor` slot
            // is `GEN_OLD` and already pre-marked in `take_nonyoung_marks()`.
            // Any young reference stored into a pinned built-in is reached via
            // the write barrier (`remset` / `scan_roots` / `value_remset`).
            debug_assert!(marks[..floor].iter().all(|&m| m));
        }
        let heap = &self.heap;
        macro_rules! root_val_hot {
            ($v:expr) => {{
                let v: Value = $v;
                if v.is_heap() {
                    let i = v.heap_index() as usize;
                    if i < n && !marks[i] {
                        marks[i] = true;
                        if !heap.is_leaf_slot(i) {
                            stack.push(v.heap_index());
                        }
                    }
                }
            }};
        }

        for &v in &self.regs {
            root_val_hot!(v);
        }
        for &v in &self.globals {
            root_val_hot!(v);
        }
        let mut rm = RootMark {
            heap: &self.heap,
            marks,
            stack,
            n,
        };
        macro_rules! root_val {
            ($v:expr) => {
                rm.val($v)
            };
        }
        macro_rules! root_idx {
            ($i:expr) => {
                rm.idx($i as usize)
            };
        }
        root_val!(self.iter_raw_step.0);
        root_val!(self.iter_raw_step.1);
        for &bits in &self.kept_alive {
            root_val!(Value::from_bits(bits));
        }
        // A host's view over a pinned buffer outlives every guest reference.
        for &i in &self.pinned_buffers {
            root_idx!(i);
        }
        // A call's arguments before its frame exists, and completion
        // values across result rendering or the microtask drain (ZA-05).
        for &v in &self.host_result_roots {
            root_val!(v);
        }
        // Rooted per-VM native plugin state (registered via `vm_plugin_state_set_rooted`).
        #[cfg(feature = "plugin-host")]
        if !self.plugin_states.is_empty() {
            extern "C" fn mark_plugin_val(
                ctx: *mut core::ffi::c_void,
                val: zipp_plugin_api::ZippVal,
            ) {
                // SAFETY: `ctx` points to `rm: RootMark` on the current stack frame.
                let rm = unsafe { &mut *(ctx as *mut RootMark<'_>) };
                rm.val(Value::from_bits(val));
            }
            let ctx_ptr = (&mut rm as *mut RootMark<'_>).cast::<core::ffi::c_void>();
            for entry in self.plugin_states.values() {
                if let Some(trace_fn) = entry.trace_fn {
                    trace_fn(entry.ptr, mark_plugin_val, ctx_ptr);
                }
            }
        }
        // The hidden RegExp a literal's fused `test` runs on.
        if self.regexp_vehicle != 0 {
            root_idx!(self.regexp_vehicle);
        }
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        for e in &self.regexp_lit_cache {
            if e.vehicle != 0 && e.vehicle != u32::MAX {
                root_idx!(e.vehicle);
            }
        }
        #[cfg(feature = "node")]
        {
            root_val!(self.node_exit_hook);
            root_val!(self.node_tick_hook);
            root_val!(self.node_host);
            root_val!(self.node_cjs);
        }
        #[cfg(feature = "php")]
        {
            root_val!(self.php_empty_cow_arr);
            if let Some(pf) = &self.php_fast {
                pf.roots(&mut |v| root_val!(v));
            }
        }
        // WebAssembly: the namespace, its members, the JavaScript functions
        // instances import, and the buffers handed out over memories.
        #[cfg(feature = "webassembly")]
        {
            root_val!(self.wasm_ns);
            root_val!(self.wasm_layer);
            if let Some(rt) = &self.wasm {
                rt.roots(&mut |v| root_val!(v));
            }
        }
        // Short interpreter string constants memoized by immutable
        // (function, constant-slot). The cache is bounded and its Values are
        // roots just like the region-embedded constant strings below.
        // A minor roots only what the cache gained since the last root walk
        // (as `proto_of` below): Babel's holds 24k strings.
        if minor {
            for &i in &self.const_string_fresh {
                root_idx!(i);
            }
        } else {
            for &v in self.const_string_cache.values() {
                root_val!(v);
            }
        }
        self.const_string_fresh.clear();
        // Enumeration's key strings: one per distinct key text, bounded.
        // A minor roots only entries added since the last collection.
        if minor {
            for &i in &self.key_str_fresh {
                root_idx!(i);
            }
        } else {
            for &bits in self.key_str_cache.values() {
                root_val!(Value::from_bits(bits));
            }
        }
        self.key_str_fresh.clear();
        // The for-in lists of layouts: only added to, as above.
        {
            let start = if minor { self.forin_list_roots_old.min(self.forin_list_roots.len()) } else { 0 };
            for &v in &self.forin_list_roots[start..] {
                root_val!(v);
            }
            self.forin_list_roots_old = self.forin_list_roots.len();
        }
        // Strings interned at region-compile time whose bits are embedded in
        // native code (LoadConst immediates) — see `jit_const_strings`.
        // Append-only, so a minor roots only the newly appended suffix.
        #[cfg(jit_native)]
        {
            let start = if minor {
                self.jit_const_strings_old.min(self.jit_const_strings.len())
            } else {
                0
            };
            for &v in &self.jit_const_strings[start..] {
                root_val!(v);
            }
            self.jit_const_strings_old = self.jit_const_strings.len();
            if minor {
                for e in &self.pure_factory_memo {
                    root_val!(e.result);
                    for &bits in &e.elems {
                        root_val!(Value::from_bits(bits));
                    }
                }
                for info in self.pure_factory_info.values().flatten() {
                    for &(_, bits) in &info.deps {
                        root_val!(Value::from_bits(bits));
                    }
                }
            } else {
                self.pure_factory_memo.clear();
                self.pure_factory_info.clear();
            }
        }
        // Frame-free Tier-C activations have no `Frame` entry. Trace exact
        // closure/callee identities for the current activation AND every
        // suspended native caller: a nested body may detach its caller from all
        // JS-visible objects before allocating/collecting.
        #[cfg(jit_native)]
        {
            if self.jit_tierc_activation.active {
                root_idx!(self.jit_tierc_activation.closure);
                root_idx!(self.jit_tierc_activation.callee);
            }
            for &[closure, callee] in self.jit_tierc_activation_stack.as_slice() {
                root_idx!(closure);
                root_idx!(callee);
            }
            for s in self.derived_ctor_stack.as_slice() {
                root_val!(s.new_target);
                root_val!(s.home_class);
                root_val!(s.this_obj);
                root_val!(s.super_this_override);
            }
        }
        for v in self.class_values.iter().filter_map(|slot| slot.latest.as_ref()) {
            root_val!(*v);
        }
        if let Some(v) = self.pending_throw {
            root_val!(v);
        }
        if let Some(v) = self.uncaught_timer_throw {
            root_val!(v);
        }
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        for (v, _) in self.module_body_promise.values() {
            root_val!(*v);
        }
        for &p in &self.module_body_results {
            root_idx!(p);
        }
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        for v in self.typed_module_cache.values() {
            root_val!(*v);
        }
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        for v in self.module_cache.values() {
            root_val!(*v);
        }
        if let Some(v) = self.pending_module_body {
            root_val!(v);
        }
        for &v in &self.link_pending_deps {
            root_val!(v);
        }
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        for (&cap, st) in &self.deferred_mods {
            root_idx!(cap);
            root_idx!(st.ns_idx);
        }
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        for v in self.deferred_ns_cache.values() {
            root_val!(*v);
        }
        #[cfg(not(feature = "wasm-no-fs-loader"))]
        for v in self.module_errors.values() {
            root_val!(*v);
        }
        for &(buf, _, p, _, _) in &self.async_waiters {
            root_idx!(buf);
            root_idx!(p);
        }
        for (_, cb) in &self.timer_queue {
            root_val!(*cb);
        }
        // Worker-side $262.agent.receiveBroadcast callback (invoked per broadcast).
        #[cfg(not(feature = "wasm-single-agent"))]
        root_val!(self.broadcast_cb);
        for v in self.gen_callee.values() {
            root_val!(*v);
        }
        if let Some(v) = self.from_async_fn {
            root_val!(v);
        }
        if let Some(v) = self.async_dispose_fn {
            root_val!(v);
        }
        if let Some(v) = self.sync_dispose_shim_fn {
            root_val!(v);
        }
        if let Some((v, _)) = self.pending_yield {
            root_val!(v);
        }
        if self.pending_yield_eval_scope != u32::MAX {
            root_idx!(self.pending_yield_eval_scope);
        }
        if self.import_meta != 0 {
            root_idx!(self.import_meta);
        }
        // Per-module import.meta objects (persist for the Vm's lifetime, like
        // the module cache itself).
        for &m in self.module_metas.values() {
            root_idx!(m);
        }
        if let Some((v, _, _)) = &self.pending_await {
            root_val!(*v);
        }
        // The queue prefix may be old. Every active job can acquire new
        // roots during execution, even when the queue is empty.
        let fresh = if minor && old_jobs_skip_enabled() {
            self.microtasks_old.min(self.microtasks.len())
        } else {
            0
        };
        for mt in self.microtasks.range(fresh..).chain(&self.active_microtasks) {
            match mt {
                Microtask::Reaction {
                    callback,
                    arg,
                    dependent,
                    ..
                } => {
                    root_val!(*callback);
                    root_val!(*arg);
                    root_idx!(*dependent);
                }
                Microtask::AsyncResume { activation, input } => {
                    root_idx!(*activation);
                    match input {
                        Resume::Value(v) | Resume::Throw(v) | Resume::Return(v) => root_val!(*v),
                    }
                }
                Microtask::CombinatorStep {
                    combinator, arg, ..
                } => {
                    root_idx!(*combinator);
                    root_val!(*arg);
                }
                Microtask::ThenableJob {
                    thenable,
                    then,
                    promise,
                    resolve,
                    reject,
                } => {
                    root_val!(*thenable);
                    root_val!(*then);
                    root_idx!(*promise);
                    root_val!(*resolve);
                    root_val!(*reject);
                }
                Microtask::FinalizationCleanup { registry } => {
                    root_idx!(*registry);
                }
            }
        }
        if let Some((resolve, reject)) = &self.cap_capture {
            root_val!(*resolve);
            root_val!(*reject);
        }
        for &promise in &self.promise_resolution_roots {
            root_idx!(promise);
        }
        for &promise in &self.unhandled_rejections {
            root_idx!(promise);
        }
        // Not `notified_rejections`: weak, pruned after the mark. One that has
        // gained a handler would be dropped at the checkpoint: drop it now, or
        // a long run of jobs keeps every rejection it handled.
        let heap = &self.heap;
        self.pending_rejections
            .retain(|&p| !matches!(heap.get(p), HeapObj::Promise { handled: true, .. }));
        for &promise in &self.pending_rejections {
            root_idx!(promise);
        }
        if let Some(hook) = self.rejection_hook {
            root_val!(hook);
        }
        for f in &self.frames {
            root_idx!(f.closure);
            root_val!(f.new_target);
            root_val!(f.callee);
            if f.eval_scope != u32::MAX {
                root_idx!(f.eval_scope);
            }
        }
        // Eval scopes stamped on closures and enclosing EvalScopes are directed
        // edges traced from their reachable holder in `trace_edges`. On a minor
        // GC, only old/already-marked holders need to root their young target.
        if minor {
            for (&k, &s) in self.closure_eval_scope.iter() {
                if rm.is_marked(k) {
                    root_idx!(s);
                }
            }
            for (&k, &s) in self.eval_scope_parent.iter() {
                if rm.is_marked(k) {
                    root_idx!(s);
                }
            }
        }
        // Realm registry ($262.createRealm): keep every realm constructor /
        // prototype / object reachable so the `obj_realm` and `realms` heap-index
        // mappings never go stale (a freed-then-reused slot would misattribute a
        // realm). See [[vm-gc]].
        for &k in self.obj_realm.keys() {
            root_idx!(k);
        }
        // ShadowRealm-born callables: root the realm INSTANCES so the
        // `shadow_fn_realm` values (and the realm's `realm_globals` table) never
        // go stale; the fn KEYS are retained post-sweep against live marks.
        for &r in self.shadow_fn_realm.values() {
            root_idx!(r);
        }
        for m in &self.realms {
            for (&main_p, &realm_p) in m {
                root_idx!(main_p);
                root_idx!(realm_p);
            }
        }
        // Child-realm global objects and their realm-bound eval/evalScript
        // functions (also obj_realm-tagged, but rooted explicitly so the
        // `realm_globals` binding tables and `realm_fns` keys never go stale).
        for &g in self.realm_global_objs.keys() {
            root_idx!(g);
        }
        for (&f, &(g, _)) in &self.realm_fns {
            root_idx!(f);
            root_idx!(g);
        }
        for &t in self.realm_throw_type_errors.values() {
            root_idx!(t);
        }
        // Not `fn_proto_override`: keyed by its function, which reaches the
        // assigned object through `prototypes`.
        // Error / TypedArray constructor + prototype tables (mostly < floor, but
        // root them unconditionally to be safe).
        for &i in self.error_protos.iter().chain(self.error_ctors.iter()) {
            root_idx!(i);
        }
        for &i in self.ta_protos.iter().chain(self.ta_ctors.iter()) {
            root_idx!(i);
        }
        // Builtin globals (Object/Array/Error/…): permanent roots so a builtin the
        // program never referenced — reachable only via this map for eval — survives.
        for &i in self.builtin_globals.values() {
            root_idx!(i);
        }
        // Setup-time exact identities used by the captured RegExpMethod guard.
        // They must remain permanent roots even after user code replaces every
        // corresponding prototype slot, or a reused heap index could make the
        // bits-only identity check accept an unrelated object (ABA).
        for &i in &self.regexp_method_intrinsics {
            root_idx!(i);
        }
        if self.str_split_intrinsic != 0 {
            root_idx!(self.str_split_intrinsic);
        }
        // The same for the DataView accessors, proved by their bits alone.
        for &bits in self
            .dataview_numeric_getter_bits
            .iter()
            .chain(&self.dataview_numeric_setter_bits)
            .chain(&self.dataview_bigint_bits)
        {
            let v = Value::from_bits(bits);
            if v.is_heap() {
                root_idx!(v.heap_index());
            }
        }
        for &i in &self.regexp_protocol_intrinsics {
            root_idx!(i);
        }
        // Side tables represent directed edges from the keyed holder and are
        // traced conditionally in `trace_edges` when their holder is reachable,
        // so dead cycles (e.g. DOM Element <-> NodeList/DOMTokenList via
        // `arr_props` or `#private` via `private_fields`) are collected instead
        // of leaking forever.
        //
        // On a minor GC, old holders are already pre-marked in `marks` and will
        // not be popped from the trace stack, so we root only old/already-marked
        // holders' newly written edges as a remembered set.
        if minor {
            match self.proto_of.fresh() {
                Some(fresh) => {
                    for &i in fresh {
                        root_idx!(i);
                    }
                }
                None => {
                    for (k, v) in self.proto_of.iter_live() {
                        if rm.is_marked(k) {
                            root_val!(v);
                        }
                    }
                }
            }
        }
        self.proto_of.clear_fresh();
        // In-flight super() return-override instances (held across the rest of
        // the derived ctor body until construct() consumes them).
        for v in self.super_this.values() {
            root_val!(*v);
        }
        // A derived construction's newTarget, until super() reaches its base.
        for v in self.pending_ctor_proto.values() {
            root_val!(*v);
        }
        // Private field values: on a minor GC every old->young private write is
        // in `Heap::value_remset`; on a major GC `trace_edges` traces them from
        // reachable instances.
        if minor {
            for &p in &self.prototypes_fresh {
                root_idx!(p);
            }
        }
        self.prototypes_fresh.clear();
        for (disposers, _) in self.dispose_stacks.values() {
            for &v in disposers {
                root_val!(v);
            }
        }
        // In-flight disposeAsync drivers: the capability promise (key), the
        // not-yet-run disposers, and the accumulating error chain are live
        // across reaction jobs.
        for &(cap, ref st) in &self.dispose_async_state {
            root_idx!(cap);
            for &v in &st.remaining {
                root_val!(v);
            }
            if let Some(e) = st.error_chain {
                root_val!(e);
            }
        }
        // On a minor GC, root only `touched` entries whose holder is already
        // marked (old or rooted); unreachable young holders (e.g. dead DOM
        // NodeLists/DOMTokenLists) must not root and prematurely promote their
        // referents, while live young holders are traced by `trace_edges`.
        // On a major GC, `trace_edges` visits `fn_props` / `arr_props` solely
        // from reachable holders.
        if minor {
            macro_rules! root_props {
                ($m:expr) => {{
                    let m = $m;
                    for &v in m.vals_slice() {
                        root_val!(v);
                    }
                    if m.may_deviate_attrs() {
                        for a in m.attrs_iter() {
                            root_val!(a.setter);
                        }
                    }
                }};
            }
            for table in [&self.fn_props, &self.arr_props] {
                match table.touched() {
                    Some(holders) if props_touched_enabled() => {
                        for &k in holders {
                            if rm.is_marked(k) {
                                if let Some(m) = table.get(&k) {
                                    root_props!(m);
                                }
                            }
                        }
                    }
                    _ => {
                        for (k, m) in table.iter() {
                            if rm.is_marked(k) {
                                root_props!(m);
                            }
                        }
                    }
                }
            }
        }
        self.fn_props.clear_touched();
        self.arr_props.clear_touched();
        // Lightweight `"name"` intrinsic overrides on callables: same holder-directed rule.
        if minor && !self.fn_name_override.is_empty() {
            match self.fn_name_override.fresh_keys() {
                Some(keys) => {
                    for &k in keys {
                        if rm.is_marked(k) {
                            if let Some(&v) = self.fn_name_override.get(&k) {
                                root_val!(v);
                            }
                        }
                    }
                }
                None => {
                    for (k, &v) in self.fn_name_override.iter() {
                        if rm.is_marked(k) {
                            root_val!(v);
                        }
                    }
                }
            }
        }
        // Pristine RegExp match results: same holder-directed rule.
        if minor {
            match self.regexp_result_props.fresh_keys() {
                Some(keys) => {
                    for &k in keys {
                        if rm.is_marked(k) {
                            if let Some(props) = self.regexp_result_props.get(&k) {
                                for &v in &props.values {
                                    root_val!(v);
                                }
                            }
                        }
                    }
                }
                None => {
                    for (k, props) in self.regexp_result_props.iter() {
                        if rm.is_marked(k) {
                            for &v in &props.values {
                                root_val!(v);
                            }
                        }
                    }
                }
            }
        }
        for v in self.template_raws.values() {
            root_val!(*v);
        }
        // Memoized tagged-template objects are permanent roots (one per source
        // site, live for the realm's lifetime); their keys are func/site ids, not
        // heap indices, so the map is never pruned.
        for v in self.template_cache.values() {
            root_val!(*v);
        }
        // A live lazy RegExpStringIterator keeps its matcher + subject string alive.
        for rec in self.regexp_string_iters.values() {
            root_idx!(rec.matcher);
            root_val!(rec.subject);
        }
        // A scalarized direct exec result is still logically held by its
        // skipped global store.  Its capture ranges therefore root the one
        // immutable subject until the region overwrites or materializes it.
        #[cfg(jit_native)]
        if let Some(pending) = &self.regexp_scalar_exec_pending {
            root_val!(pending.subject);
        }
        #[cfg(jit_native)]
        if self.exec_spans.valid != 0 {
            root_val!(self.exec_spans.subject);
            root_idx!(self.exec_spans.re_idx);
            root_val!(self.exec_spans.materialized);
        }
        // The legacy RegExp statics' last-match record (input/match/capture
        // strings) is live until the next match replaces it.
        for v in &self.regexp_last {
            root_val!(*v);
        }
        // The deferred half of those statics: slots 2..=13 are unit RANGES into
        // this subject rather than strings, so the subject itself is what has to
        // survive until something reads them (or the next match replaces it).
        if let Some(lazy) = &self.regexp_last_lazy {
            root_val!(lazy.subj);
        }
        #[cfg(not(feature = "wasm-lite"))]
        for v in self.zdt_tz.values() {
            root_val!(*v);
        }
        for v in self.symbol_registry.values() {
            root_val!(*v);
        }
        #[cfg(not(feature = "wasm-lite"))]
        for v in self.intl_fallback_syms.values() {
            root_val!(*v);
        }
        // A symbol whose key text was ever read stays: objects, shapes and
        // class tables hold that text alone, and reflect it back through this
        // table. The others are pruned with the objects that held them. (A
        // minor need only look at the symbols made since the last collection.)
        if minor {
            for &i in &self.symbols_fresh {
                if matches!(self.heap.get(i), HeapObj::Symbol { prop_key, .. } if prop_key.is_used()) {
                    root_idx!(i);
                }
            }
        } else {
            for v in self.symbol_keys.values() {
                if matches!(self.heap.get(v.heap_index()), HeapObj::Symbol { prop_key, .. } if prop_key.is_used()) {
                    root_val!(*v);
                }
            }
        }
        // A RUNNING async activation is held by nothing but the interpreter's
        // own frame. A suspended one is held by whatever will resume it: the
        // queued job, the awaited promise's reaction, or, for an async
        // generator, the program's reference to it. Left with none of those it
        // can never run again, and is garbage.
        // Walk the REGISTRY, not the heap. This used to be a linear scan of
        // every slot on every collection — ~2.8 ns/slot paid by every program,
        // including those with no async code at all (measured at 1.9% of the
        // benchmark suite; async-promise-chain 4.9%, markdown-render 4.4%).
        // The same pass prunes: an entry whose slot is no longer a suspended
        // activation (completed, or the slot was reclaimed and reused) is
        // dropped, so none of the 11 sites that finish an activation has to
        // deregister. Sorting/deduping keeps a reused slot from being listed
        // twice after its predecessor was collected.
        if !self.async_activations.is_empty() {
            let mut acts = std::mem::take(&mut self.async_activations);
            acts.sort_unstable();
            acts.dedup();
            acts.retain(|&i| {
                let state = match self.heap.get(i) {
                    HeapObj::AsyncState(s) => &s.state,
                    HeapObj::AsyncGenerator(s) => &s.state,
                    _ => return false,
                };
                if matches!(state, GenState::Running) {
                    root_idx!(i as usize);
                }
                !matches!(state, GenState::Completed)
            });
            self.async_activations = acts;
        }
    }

    /// The MAJOR collection's trace + sweep + retain — the historical
    /// collector, unchanged (the root walk was shared out into `mark_roots`).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gc_major_tail(
        &mut self,
        n: usize,
        floor: usize,
        free_before: usize,
        mut marks: Vec<bool>,
        mut stack: Vec<u32>,
        stats: bool,
        t_start: Option<std::time::Instant>,
    ) {
        self.gc_runs += 1;
        self.bump_ab_detach_epoch();
        #[cfg(jit_native)]
        if self.jit.hot.d3_tainted_any != 0 {
            self.jit.d3_tainted.0.fill(0);
            self.jit.hot.d3_tainted_any = 0;
        }
        #[cfg(jit_native)]
        if !self.coll_lookup_memo.is_empty() {
            self.coll_lookup_memo.fill(crate::vm::CollLookupMemo::EMPTY);
        }
        let t_roots = gcstats::now(stats);
        // --- Trace ---------------------------------------------------------
        // B6 oracle (stats only): attribute marking work to the generation of
        // the object it was done FROM. Work units = 1 per object visited plus 1
        // per newly-marked edge pushed; the old share is the exact part a
        // young-only minor trace (old objects treated as pre-marked) would skip.
        let (mut trace_young, mut trace_old) = (0u64, 0u64);
        let oracle = stats && self.heap.oracle_on();
        if oracle {
            while let Some(idx) = stack.pop() {
                let before = stack.len();
                self.trace_edges(idx, &mut marks, &mut stack, n);
                let work = (stack.len() - before) as u64 + 1;
                if self.heap.oracle_young(idx) {
                    trace_young += work;
                } else {
                    trace_old += work;
                }
            }
        } else {
            self.drain_mark_stack(&mut marks, &mut stack, n);
        }
        self.trace_ephemeron_fixpoint(&mut marks, &mut stack, n);
        stack.clear();
        self.gc_mark_stack = stack;
        let t_trace = gcstats::now(stats);
        self.process_weak_references(&marks, n);
        self.symbol_keys.retain(|_, v| marks[v.heap_index() as usize]);
        self.symbols_fresh.clear();

        // --- Sweep + prune -------------------------------------------------
        // B196a: the major's dead walk restocks the recycle pool too (the
        // sorted, demand-trimmed pool made that safe; the pre-sort balloon
        // and scatter costs are the B194/B196 ledger rows' story).
        #[cfg(not(feature = "safe-sandbox"))]
        self.heap.obj_pool_refill_scope(major_refill_enabled());
        let mut swept = 0usize;
        if oracle {
            // B6 oracle: split the swept walk by generation. `alloc_log`-style
            // young slot count comes from the walk itself (free tombstones read
            // old — they were freed at a previous collection, so their stale
            // `born` predates the current epoch); a young-only sweep would walk
            // exactly `walk_young` of the `n - floor` slots walked today.
            let allocs = self.heap.oracle_allocs();
            let (mut marked_young, mut marked_old) = (0u64, 0u64);
            let (mut swept_young, mut swept_old) = (0u64, 0u64);
            let mut walk_young = 0u64;
            for i in floor..n {
                let young = self.heap.oracle_young(i as u32);
                if young {
                    walk_young += 1;
                }
                if !marks[i] {
                    self.heap.free_slot(i as u32);
                    swept += 1;
                    if young {
                        swept_young += 1;
                    } else {
                        swept_old += 1;
                    }
                } else if young {
                    marked_young += 1;
                } else {
                    marked_old += 1;
                }
            }
            // Pre-existing free tombstones were force-marked above and are not
            // live old objects — take them back out of the marked-old count.
            marked_old -= free_before as u64;
            gcstats::record_gen(
                marked_young,
                marked_old,
                swept_young,
                swept_old,
                walk_young,
                (n - floor) as u64,
                allocs,
                trace_young,
                trace_old,
            );
        } else {
            // The slots come in order, but a dead object's map behind its Box
            // is a cold line `free_slot` reads: ask for it a few slots ahead,
            // as the minor's sweep does.
            const MAP_AHEAD: usize = 8;
            for i in floor..n {
                if let Some(false) = marks.get(i + MAP_AHEAD) {
                    self.heap.prefetch_dead_map((i + MAP_AHEAD) as u32);
                }
                if !marks[i] {
                    self.heap.free_slot(i as u32);
                    swept += 1;
                }
            }
        }
        #[cfg(not(feature = "safe-sandbox"))]
        self.heap.obj_pool_refill_scope(false);
        let t_sweep = gcstats::now(stats);
        // Drop side-table entries whose keyed object was reclaimed.
        self.proto_of.retain_marked(&marks);
        // Derived-ctor `this` state: a thrown-off constructor leaves these
        // entries behind deliberately (an escaped arrow may still complete the
        // super() later); once the placeholder itself is dead the entries must
        // go, or a recycled heap slot would inherit a TDZ mark / super() flag.
        self.this_tdz.retain_marked(&marks);
        self.super_called.retain_marked(&marks);
        self.super_this.retain_marked(&marks);
        self.pending_ctor_proto.retain_marked(&marks);
        self.prototypes.retain_marked(&marks);
        self.class_proto_owner.retain_marked(&marks);
        #[cfg(jit_native)]
        if !self.const_watched_objs.is_empty() {
            self.const_watched_objs.retain(|&idx| marks.get(idx as usize).copied().unwrap_or(false));
        }
        #[cfg(jit_native)]
        if !self.const_watched_invalidated.is_empty() {
            self.const_watched_invalidated.retain(|&idx| marks.get(idx as usize).copied().unwrap_or(false));
        }
        self.ctor_initial_name.retain_marked(&marks);
        self.fn_props.retain_marked(&marks);
        self.fn_name_override.retain_marked(&marks);
        self.fn_proto_override.retain_marked(&marks);
        self.fn_proto_readonly.retain_marked(&marks);
        self.arr_props.retain_marked(&marks);
        self.regexp_result_props.retain_marked(&marks);
        #[cfg(not(feature = "wasm-lite"))]
        {
            self.zdt_tz.retain_marked(&marks);
            self.temporal_cal.retain_marked(&marks);
        }
        // Idx-keyed FLAG sets must drop dead keys too, or a recycled slot
        // inherits the previous occupant's state (a fresh function would
        // report its name/length intrinsic deleted; a fresh array a frozen
        // length).
        self.deleted_callable_intrinsics
            .retain(|&k| marks[(k >> 1) as usize]);
        self.array_length_nonwritable.retain(|&k| marks[k as usize]);
        // Virtual lengths of sparse arrays (u32 values — nothing to trace; the
        // sparse ELEMENTS live in arr_props, rooted above).
        self.array_js_len.retain_marked(&marks);
        self.ab_max.retain_marked(&marks);
        self.ta_tracking.retain_marked(&marks);
        self.dv_tracking.retain_marked(&marks);
        self.regexp_string_iters.retain_marked(&marks);
        self.matchall_batches.retain_marked(&marks);
        // Correctness never depends on this (the cache is keyed by the slot
        // version); it only stops a dead subject's units staying resident.
        if self
            .regex_subject_units
            .as_ref()
            .is_some_and(|c| !marks[c.idx as usize])
        {
            self.regex_subject_units = None;
        }
        self.method_brand.retain_marked(&marks);
        // A kept constructor's class (see `Vm::ctor_owner`): gone with either.
        self.ctor_owner.retain(|&k, &mut c| marks[k as usize] && marks[c as usize]);
        let owners = self.brand_owner.len();
        self.brand_owner.retain(|_, &mut c| marks[c as usize]);
        if self.brand_owner.len() != owners {
            self.clear_private_memo();
        }
        self.closure_eval_scope.retain(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, |&k, _| marks[k as usize]);
        self.eval_scope_parent.retain_marked(&marks);
        self.shadow_fn_realm.retain_marked(&marks);
        self.private_fields.retain_marked(&marks);
        // Keep declared-name records only for brands still referenced by a live
        // lexical chain or instance brand (these maps were just pruned by marks).
        if !self.brand_private_names.is_empty() {
            let mut live_brands: rustc_hash::FxHashSet<u64> = rustc_hash::FxHashSet::default();
            for bs in self.method_brand.values() {
                live_brands.extend(bs.iter().copied());
            }
            self.extend_installed_brands(&mut live_brands);
            self.brand_private_names
                .retain(|b, _| live_brands.contains(b));
        }
        self.brand_names_pruned_len = self.brand_private_names.len();
        self.shared_buffers.retain_marked(&marks);
        self.immutable_buffers.retain_marked(&marks);
        self.pinned_buffers.retain_marked(&marks);
        self.error_stacks.retain_marked(&marks);
        self.notified_rejections.retain(|&k| marks[k as usize]);
        self.arguments_objs.retain_marked(&marks);
        self.gen_args_obj
            .retain(|&k, &mut v| marks[k as usize] && marks[v as usize]);
        self.fn_name_cells.retain_marked(&marks);
        self.const_cells.retain_marked(&marks);
        self.gen_callee.retain_marked(&marks);
        self.module_body_results.retain_marked(&marks);
        self.module_namespaces.retain_marked(&marks);
        self.closure_home.retain(|&k, _| marks[k as usize]);
        self.closure_new_target.retain_marked(&marks);
        self.dispose_stacks.retain_marked(&marks);
        // Pure-bytes side table (no Values to trace): hygiene-retain only, so a
        // recycled RegExp slot can't inherit a dead pattern's exact source.
        self.regexp_exact_source.retain_marked(&marks);
        // Collection hash index (u32 hash tags -> u32 slots, no Values): drop
        // a dead Map/Set's index so a recycled slot can't inherit a stale one.
        self.collection_index.retain(|&k, _| marks[k as usize]);
        self.coll_numbers.retain(|&k, _| marks[k as usize]);
        self.async_stacks.retain_marked(&marks);
        self.shadow_realms.retain_marked(&marks);
        self.realm_globals.retain(|&(k, _)| marks[k as usize]);

        let free_after = self.heap.free_indices().len();
        if swept > 0 {
            self.invalidate_class_member_cache();
        }
        gcstats::record(
            stats,
            false,
            n,
            n - free_after,
            swept,
            t_start,
            t_roots,
            t_trace,
            t_sweep,
        );
        // Floated-swept estimate (stats only): what this major freed that was
        // NOT allocated in the current epoch — i.e. garbage the minors before
        // it had already been unable to reclaim. Read before `note_gc_done`
        // clears the young log.
        let swept_floated = if stats && self.heap.nursery_on() {
            let swept_young = self
                .heap
                .young_log()
                .iter()
                .filter(|&&i| !marks[i as usize])
                .count();
            (swept - swept_young) as u64
        } else {
            0
        };
        gcstats::record_major(swept_floated, n);
        self.heap.note_gc_done(n - free_after);
        // Every queued job's Values were roots of this collection and are
        // old now.
        self.microtasks_old = self.microtasks.len();
        if self.heap.oracle_on() {
            // B6 oracle: this collection is now "the last GC" — survivors age out.
            self.heap.oracle_next_epoch();
        }
        if shape_verify::enabled() {
            self.verify_all_shapes();
        }
    }

    /// Stage-3 MINOR collection (docs/archive/NURSERY_DESIGN.md §§1-2): minor liveness =
    /// reachable-from(roots ∪ dirty old holders) ∩ young. Old objects are
    /// BOUNDARY nodes — pre-marked from the generation bytes, presumed live,
    /// never traced; the remembered set (this epoch's write-barrier hits) and
    /// the persistent scan roots (call-free JIT store targets) supply their
    /// young referents. Root-like VM side tables are re-scanned by the shared
    /// `mark_roots`; keyed directed edges such as `closure_home` are traced
    /// from their reachable holder instead. Cost is O(roots + young live +
    /// dirty edge lists + entries of every registered weak container),
    /// except that weak maps and sets normally visit only positions
    /// recorded in this epoch. Shifting those positions forces a full scan.
    #[inline(never)]
    fn gc_minor(&mut self, n: usize) {
        self.gc_runs += 1;
        self.bump_ab_detach_epoch();
        #[cfg(jit_native)]
        if self.jit.hot.d3_tainted_any != 0 {
            self.jit.d3_tainted.0.fill(0);
            self.jit.hot.d3_tainted_any = 0;
        }
        let stats = gcstats::enabled();
        let t_start = gcstats::now(stats);
        // Every non-young slot (old, pinned prefix, free tombstone) is
        // presumed live: the shared root walk and the unchanged `trace_edges`
        // push only unmarked — i.e. YOUNG — objects from here on. W10: the
        // vector is cached between minors. Sparse updates touch only the
        // young log. Dense updates read the generation bytes in order.
        // The verifier checks both paths against a fresh build.
        let mut marks = self.heap.take_nonyoung_marks();
        if nursery_verify::enabled() {
            let fresh = self.heap.gen_nonyoung_marks();
            assert!(
                marks == fresh,
                "nonyoung-cache drift: cached mark vector != fresh gen_nonyoung_marks"
            );
        }
        let mut stack = std::mem::take(&mut self.gc_mark_stack);
        stack.clear();
        if stack.capacity() < 1024 {
            stack.reserve(1024);
        }
        self.mark_roots(&mut marks, &mut stack, n, true);
        let t_roots = gcstats::now(stats);
        // Dirty OLD holders: scan their edge lists — the one thing an old
        // object contributes to young liveness. `trace_edges` on a marked
        // holder pushes its unmarked (young) referents and nothing else, so
        // a holder appearing twice (remset ∩ scan roots) costs a re-scan,
        // never re-tracing.
        let (rem_len, scan_len) = self.heap.prepare_dirty_for_trace();
        let dirty_count = rem_len + scan_len;
        #[cfg(not(target_arch = "wasm32"))]
        let pf2 = gc_trace_prefetch2_enabled();
        for i in 0..rem_len {
            #[cfg(not(target_arch = "wasm32"))]
            if pf2 {
                let rem = self.heap.remset();
                if i + 16 < rem_len {
                    self.heap.prefetch_slot(rem[i + 16]);
                }
                if i + 10 < rem_len {
                    self.heap.prefetch_payload(rem[i + 10]);
                }
                if i + 4 < rem_len {
                    self.heap.prefetch_objmap_vals(rem[i + 4]);
                }
            } else {
                if i + 8 < rem_len {
                    self.heap.prefetch_slot(self.heap.remset()[i + 8]);
                }
                if i + 4 < rem_len {
                    self.heap.prefetch_payload(self.heap.remset()[i + 4]);
                }
            }
            let h = self.heap.remset()[i];
            self.trace_edges(h, &mut marks, &mut stack, n);
        }
        for i in 0..scan_len {
            let h = self.heap.scan_roots()[i];
            self.trace_edges(h, &mut marks, &mut stack, n);
        }
        // W10 value-grain records (B123): each entry is a young value some
        // old-clean holder received this epoch — mark it directly and trace
        // from it. This is what replaced the dirty-holder full edge-list
        // re-trace for value-form stores (59.3ms/run on regex-log-scan).
        let vrem_len = self.heap.value_remset().len();
        for i in 0..vrem_len {
            #[cfg(not(target_arch = "wasm32"))]
            if pf2 && i + 12 < vrem_len {
                let a = self.heap.value_remset()[i + 12] as usize;
                if let Some(mp) = marks.get(a) {
                    crate::heap::prefetch_line(mp);
                }
                self.heap.prefetch_leaf(a);
            }
            let v = self.heap.value_remset()[i];
            if !marks[v as usize] {
                marks[v as usize] = true;
                if !self.heap.is_leaf_slot(v as usize) {
                    stack.push(v);
                }
            }
        }
        self.drain_mark_stack(&mut marks, &mut stack, n);
        // The table of waiting edges is kept between minors, as the mark
        // stack is: see `PendingEphemerons`.
        let mut ephemerons = std::mem::take(&mut self.gc_ephemerons);
        self.trace_ephemeron_fixpoint_minor(&mut marks, &mut stack, n, &mut ephemerons);
        ephemerons.reset();
        self.gc_ephemerons = ephemerons;
        stack.clear();
        self.gc_mark_stack = stack;
        let t_trace = gcstats::now(stats);
        if nursery_verify::enabled() {
            // Before the sweep, while the young log is intact.
            self.verify_minor_marks(&marks, n);
        }
        self.process_weak_references_minor(&marks, n);
        // Before the sweep: the dead symbols still have their key text.
        for i in std::mem::take(&mut self.symbols_fresh) {
            if !marks[i as usize] {
                if let HeapObj::Symbol { prop_key, .. } = self.heap.get(i) {
                    self.symbol_keys.remove(prop_key.peek());
                }
            }
        }
        let log_len = self.heap.young_log().len();
        let allocated = self.heap.young_allocated();
        // `free_slot` appends every reclaimed young slot to `Heap::free`.
        // No heap slot can be allocated or reused during this collector-only
        // window, so the appended suffix is the exact freed set in sweep order.
        // Reuse it rather than allocating and filling a duplicate `Vec<u32>`.
        let free_before = self.heap.free_indices().len();
        let (swept, swept_class) = self.heap.sweep_young_classes(&marks);
        // The young log now lists what the sweep made ready, dead like the
        // freed slots and in the same tables.
        let recycled = self.heap.young_log().len();
        debug_assert_eq!(self.heap.free_indices().len() - free_before + recycled, swept);
        let t_sweep = gcstats::now(stats);
        // W10 survival-adaptive budget (B123) — before note_minor_done reads
        // it for the next threshold. Skipped under stress: epochs of ~1 alloc
        // make the ratio noise, and stress ignores gc_threshold anyway.
        if !self.gc_stress {
            self.heap.adapt_young_budget(log_len - swept, allocated, self.globals.len());
        }
        // A minor prunes only what it FREED (see `prune_freed_minor`); the
        // whole-table retains are the major's. Recycled `ready` slots are
        // plain shaped `HeapObj::Object`s (`ready_reset` verified), so they
        // only need the plain-object side-table subset, pruned in the same pass
        // so epoch-fresh key logs are consumed once cleanly.
        let freed = self.heap.take_free();
        let ready = self.heap.take_young();
        self.prune_freed_minor(&freed[free_before..], &ready, &marks);
        self.heap.restore_free(freed);
        self.heap.restore_young(ready);
        self.heap.finish_minor_marks(marks, free_before);
        // Dirty holders' young referents were just promoted: their edges are
        // old→old now, so they go back to clean (the scan roots persist).
        self.heap.remset_reset();
        self.heap.vremset_reset();
        let free_after = self.heap.free_indices().len();
        if swept_class {
            self.invalidate_class_member_cache();
        }
        gcstats::record(
            stats,
            true,
            n,
            n - free_after,
            swept,
            t_start,
            t_roots,
            t_trace,
            t_sweep,
        );
        gcstats::record_minor(swept as u64, dirty_count as u64, n);
        gcstats::record_budget(self.heap.young_budget() as u64);
        self.heap.note_minor_done(n - free_after - recycled);
        // Every queued job's Values were roots of this collection and are
        // old now (survivors are promoted).
        self.microtasks_old = self.microtasks.len();
        if self.heap.oracle_on() {
            self.heap.oracle_next_epoch();
        }
        if shape_verify::enabled() {
            self.verify_all_shapes();
        }
    }

    /// `ZIPP_NURSERY_VERIFY=1`: run the FULL mark beside a minor's young-only
    /// trace and panic on the first live young object the minor missed — a
    /// write-barrier hole caught AT the collection where it opened, with the
    /// slot named, instead of surfacing as silent corruption arbitrarily
    /// later (the failure mode docs/archive/NURSERY_DESIGN.md names as this design's
    /// biggest risk). Test/stress use only: it doubles the mark.
    fn verify_minor_marks(&mut self, minor_marks: &[bool], n: usize) {
        let mut marks = vec![false; n];
        for &idx in self.heap.free_indices() {
            marks[idx as usize] = true;
        }
        let mut stack: Vec<u32> = Vec::with_capacity(1024);
        self.mark_roots(&mut marks, &mut stack, n, false);
        while let Some(idx) = stack.pop() {
            self.trace_edges(idx, &mut marks, &mut stack, n);
        }
        self.trace_ephemeron_fixpoint(&mut marks, &mut stack, n);
        for &y in self.heap.young_log() {
            if marks[y as usize] && !minor_marks[y as usize] {
                panic!(
                    "nursery write-barrier hole: young slot {y} ({:?}) is live under \
                     the full mark but the minor trace missed it — an old→young \
                     store site is not barriered",
                    std::mem::discriminant(self.heap.get(y))
                );
            }
        }
    }

    /// Verify that no live `GEN_LEAF` slot carries an entry in any side table
    /// traced by `trace_edges` (catches any missing `clear_leaf` immediately
    /// under `ZIPP_NURSERY_VERIFY=1` or debug builds).
    fn verify_leaf_invariants(&self) {
        let n = self.heap.len();
        for i in 0..n {
            if !self.heap.is_leaf_slot(i) {
                continue;
            }
            let k = i as u32;
            let hit = if !self.fn_props.is_empty() && self.fn_props.has(k) {
                Some("fn_props")
            } else if !self.fn_name_override.is_empty() && self.fn_name_override.has(k) {
                Some("fn_name_override")
            } else if !self.prototypes.is_empty() && self.prototypes.has(k) {
                Some("prototypes")
            } else if !self.closure_eval_scope.is_empty()
                && self.closure_eval_scope.get(&k).is_some()
            {
                Some("closure_eval_scope")
            } else if !self.proto_of.is_empty() && self.proto_of.get(&k).is_some() {
                Some("proto_of")
            } else if !self.private_fields.is_empty() && self.private_fields.has(k) {
                Some("private_fields")
            } else if !self.closure_home.is_empty() && self.closure_home.get(&k).is_some() {
                Some("closure_home")
            } else if !self.closure_new_target.is_empty() && self.closure_new_target.has(k) {
                Some("closure_new_target")
            } else {
                None
            };
            if let Some(table) = hit {
                panic!(
                    "GC leaf invariant violated: slot {k} ({:?}) is marked GEN_LEAF \
                     but has an entry in {table}",
                    std::mem::discriminant(self.heap.get(k))
                );
            }
        }
    }

    /// Minor-collection side-table prune: drop entries keyed by a slot FREED
    /// BY THIS MINOR — the only pruning a minor needs. The major's whole-table
    /// `retain` passes exist so a slot returned to the free list never
    /// resurfaces with a dead occupant's state (a recycled slot inheriting a
    /// TDZ mark, a frozen length, a brand). A minor frees only unmarked YOUNG
    /// slots, so: an entry keyed by a live object must stay (identical to the
    /// major — `marks` is exact), and an entry keyed by floated garbage
    /// CANNOT need pruning here, because its slot was not freed, cannot be
    /// reused before some major frees it, and that major prunes it through
    /// the unchanged retain path.
    ///
    /// Cost shape: each table pays `min(table, freed)` instead of the major's
    /// unconditional whole-table walk — scan whichever side is smaller. The
    /// std tables compare `capacity()` because their `retain` walks bucket
    /// capacity (which never shrinks after a burst); `SlotTable::retain`
    /// walks live entries, so those compare `len()`.
    #[inline(never)]
    fn prune_freed_minor(&mut self, freed: &[u32], ready: &[u32], live_bits: &[bool]) {
        if freed.is_empty() && ready.is_empty() {
            self.fn_name_override.clear_fresh_keys();
            self.regexp_result_props.clear_fresh_keys();
            return;
        }
        // Before `gc_minor` restores the cache base, `live_bits` is true for
        // every non-young slot and every traced live young slot, and false
        // exactly for the unreachable young slots in `freed` and `ready`.
        debug_assert!(freed.iter().all(|&i| !live_bits[i as usize]));
        debug_assert!(ready.iter().all(|&i| !live_bits[i as usize]));
        // Inline empty guards skip out-of-line `#[inline(never)]` calls for
        // tables that hold no entries in the current program.
        macro_rules! prune_both {
            ($t:expr) => {
                if !$t.is_empty() {
                    $t.prune_freed_both(freed, ready, live_bits);
                }
            };
        }
        macro_rules! prune_freed_only {
            ($t:expr) => {
                if !$t.is_empty() {
                    $t.prune_freed(freed, live_bits);
                }
            };
        }
        // Tables that can hold plain objects, cells, or closures recycled into
        // `ready` / `ready_cells` / `ready_closures`: pruned against BOTH
        // `freed` and `ready` in one pass (`live_bits` is false for both).
        prune_both!(self.proto_of);
        prune_both!(self.this_tdz);
        prune_both!(self.super_called);
        prune_both!(self.super_this);
        prune_both!(self.pending_ctor_proto);
        prune_both!(self.class_proto_owner);
        #[cfg(jit_native)]
        prune_both!(self.const_watched_objs);
        #[cfg(jit_native)]
        prune_both!(self.const_watched_invalidated);
        #[cfg(not(feature = "wasm-lite"))]
        {
            prune_both!(self.zdt_tz);
            prune_both!(self.temporal_cal);
        }
        if !self.deleted_callable_intrinsics.is_empty() {
            self.deleted_callable_intrinsics
                .retain(|&k| live_bits[(k >> 1) as usize]);
        }
        if !self.brand_owner.is_empty() && self.brand_owner.has_young() {
            let owners = self.brand_owner.len();
            self.brand_owner.retain(|_, &mut c| live_bits[c as usize]);
            if self.brand_owner.len() != owners {
                self.private_memo.fill(super::values::PrivateMemo::EMPTY);
                self.private_epoch = self.private_epoch.wrapping_add(1);
            }
        }
        prune_both!(self.private_fields);
        prune_both!(self.dispose_stacks);
        // A derived Error or AsyncDisposableStack is an ordinary class
        // instance whose empty slab can be recycled by ready_reset.
        prune_both!(self.error_stacks);
        prune_both!(self.async_stacks);
        // Cell and closure side tables (needed for recycled ready cells/closures).
        prune_both!(self.fn_name_cells);
        prune_both!(self.const_cells);
        prune_both!(self.prototypes);
        prune_both!(self.ctor_initial_name);
        prune_both!(self.fn_props);
        prune_both!(self.fn_name_override);
        prune_both!(self.fn_proto_override);
        prune_both!(self.fn_proto_readonly);
        let method_brand_entries = self.method_brand.len();
        prune_both!(self.method_brand);
        if !self.ctor_owner.is_empty()
            && !self.ctor_owner.fresh_keys().is_some_and(|fk| fk.is_empty())
        {
            self.ctor_owner
                .retain(|&k, &mut c| live_bits[k as usize] && live_bits[c as usize]);
        }
        if !self.closure_eval_scope.is_empty() {
            self.closure_eval_scope.prune_freed_both(
                &mut self.heap.hot.jit_slow_flags,
                crate::heap::JIT_SLOW_EVAL_SCOPE,
                freed,
                ready,
                live_bits,
            );
        }
        prune_both!(self.shadow_fn_realm);
        if !self.brand_private_names.is_empty()
            && self.method_brand.len() != method_brand_entries
            && self.brand_private_names.len() >= 2 * self.brand_names_pruned_len + 64
        {
            let mut live_brands: rustc_hash::FxHashSet<u64> = rustc_hash::FxHashSet::default();
            for bs in self.method_brand.values() {
                live_brands.extend(bs.iter().copied());
            }
            self.extend_installed_brands(&mut live_brands);
            self.brand_private_names
                .retain(|b, _| live_brands.contains(b));
            self.brand_names_pruned_len = self.brand_private_names.len();
        }
        prune_both!(self.gen_callee);
        prune_both!(self.closure_home);
        prune_both!(self.closure_new_target);
        // Array side tables (needed for recycled `ready_arrays` slots).
        prune_both!(self.arr_props);
        prune_both!(self.regexp_result_props);
        prune_both!(self.array_length_nonwritable);
        prune_both!(self.array_js_len);
        prune_both!(self.arguments_objs);

        if freed.is_empty() {
            return;
        }
        // Remaining tables cannot hold recycled `ready` objects, cells, closures, or arrays.
        prune_freed_only!(self.ab_max);
        prune_freed_only!(self.ta_tracking);
        prune_freed_only!(self.dv_tracking);
        prune_freed_only!(self.regexp_string_iters);
        prune_freed_only!(self.matchall_batches);
        prune_freed_only!(self.eval_scope_parent);
        prune_freed_only!(self.shared_buffers);
        prune_freed_only!(self.immutable_buffers);
        prune_freed_only!(self.pinned_buffers);
        if !self.notified_rejections.is_empty() {
            self.notified_rejections.retain(|&k| live_bits[k as usize]);
        }
        if !self.gen_args_obj.is_empty() {
            self.gen_args_obj
                .retain(|&k, &mut v| live_bits[k as usize] && live_bits[v as usize]);
        }
        prune_freed_only!(self.module_body_results);
        prune_freed_only!(self.module_namespaces);
        prune_freed_only!(self.regexp_exact_source);
        prune_freed_only!(self.collection_index);
        prune_freed_only!(self.coll_numbers);
        prune_freed_only!(self.shadow_realms);
        if !self.realm_globals.is_empty() {
            self.realm_globals.retain(|&(k, _)| live_bits[k as usize]);
        }
        prune_freed_only!(self.weak_containers);
    }

    /// Check every live object's shape against its actual layout, panicking on
    /// the first disagreement. `ZIPP_SHAPE_VERIFY=1`.
    ///
    /// A shape is a CLAIM — "my keys are these, in this order, with these
    /// descriptor bits" — and nothing native reads that claim today, so a stale
    /// one is invisible: every emitted guard is receiver identity plus a version.
    /// The moment a probe guards on a shape instead, a stale shape is a call-free
    /// read of the wrong slot. This is the check that has to exist BEFORE
    /// anything depends on it, which is why it lands ahead of the shape-keyed IC
    /// rather than with it.
    ///
    /// Runs at every collection so a desync surfaces at the first GC after the
    /// write that caused it, with the offending key named, rather than as a wrong
    /// answer much later. Panics rather than reports: a disagreement means the
    /// engine's own metadata is lying, and continuing past it produces exactly
    /// the class of bug that is hardest to trace back.
    pub(crate) fn verify_all_shapes(&self) {
        let free: rustc_hash::FxHashSet<u32> =
            self.heap.free_indices().iter().copied().collect();
        for idx in 0..self.heap.len() as u32 {
            if free.contains(&idx) {
                continue;
            }
            if let HeapObj::Object(m) = self.heap.get(idx) {
                if let Err(why) = m.verify_shape() {
                    panic!("shape/layout disagreement on heap slot {idx}: {why}");
                }
            }
        }
    }

    /// Mark reachable WeakMap values whose keys are already live. Pending
    /// ephemeron edges are indexed by key, so each edge is activated once when
    /// its key becomes marked. A repeated whole-registry scan is correct but
    /// quadratic for a reverse-ordered chain of weak maps.
    fn trace_ephemeron_fixpoint(
        &self,
        marks: &mut [bool],
        stack: &mut Vec<u32>,
        n: usize,
    ) {
        let mut pending = PendingEphemerons::default();

        // Ordinary tracing has already drained `stack`, so every map marked at
        // entry has had its strong edges visited and can seed the ephemeron
        // worklist immediately.
        for &map in &self.weak_containers {
            let idx = map as usize;
            if idx < n
                && marks[idx]
                && matches!(self.heap.get(map), HeapObj::WeakMap { .. })
            {
                pending.scanned_maps.insert(map);
                self.queue_weak_map_edges_fx(map, marks, stack, n, &mut pending);
            }
        }

        self.drain_ephemerons(marks, stack, n, &mut pending);
    }

    /// Each newly marked key activates its waiting values. A map reached
    /// this way may itself have edges to queue.
    ///
    /// With nothing left to trace, an edge still waiting is live only if its
    /// key has been marked since it was queued, so searching the queue for
    /// such a key and finding none ends the phase. Each search that finds one
    /// may lead to another, and a chain of edges needs one per link: after
    /// `SEARCHES` of them the queue is filed by key, and marking a key then
    /// activates its edges directly, which keeps the whole phase linear.
    #[inline(never)]
    fn drain_ephemerons(
        &self,
        marks: &mut [bool],
        stack: &mut Vec<u32>,
        n: usize,
        pending: &mut PendingEphemerons,
    ) {
        let mut searches = 0;
        loop {
            while let Some(idx) = stack.pop() {
                self.mark_values_waiting_on(idx, marks, stack, n, pending);
                self.trace_edges(idx, marks, stack, n);
                if matches!(self.heap.get(idx), HeapObj::WeakMap { .. })
                    && pending.scanned_maps.insert(idx)
                {
                    self.queue_weak_map_edges_fx(idx, marks, stack, n, pending);
                }
            }
            if pending.waiting.is_empty() {
                return;
            }
            let file = searches >= PendingEphemerons::SEARCHES;
            searches += 1;
            let mut waiting = std::mem::take(&mut pending.waiting);
            let queued = waiting.len();
            waiting.retain(|&(key, value)| {
                if marks[key as usize] {
                    self.mark_weak_value(value, marks, stack, n, pending);
                    return false;
                }
                if file {
                    pending.file(key, value);
                }
                !file
            });
            // A value just marked may be a key an earlier edge waits on, and
            // a leaf that no filed edge waits on is marked without a push:
            // an empty stack is not enough to stop here.
            let found = waiting.len() != queued;
            pending.waiting = waiting;
            if !found {
                return;
            }
        }
    }

    /// `key` has just been marked: mark every value that waited on it.
    #[inline]
    fn mark_values_waiting_on(
        &self,
        key: u32,
        marks: &mut [bool],
        stack: &mut Vec<u32>,
        n: usize,
        pending: &mut PendingEphemerons,
    ) {
        if pending.is_empty() {
            return;
        }
        let mut at = pending.take(key);
        while at != 0 {
            let (value, before) = pending.edge(at);
            self.mark_weak_value(value, marks, stack, n, pending);
            at = before;
        }
    }

    #[inline]
    fn mark_weak_value(
        &self,
        value: Value,
        marks: &mut [bool],
        stack: &mut Vec<u32>,
        n: usize,
        pending: &PendingEphemerons,
    ) {
        if value.is_heap() {
            let raw = value.heap_index();
            let idx = raw as usize;
            if idx < n && !marks[idx] {
                marks[idx] = true;
                if !self.heap.is_leaf_slot(idx) || (!pending.is_empty() && pending.waits_on(raw)) {
                    stack.push(raw);
                }
            }
        }
    }

    /// Clear weak edges before recycling slots. A full scan can compact an
    /// unindexed collection. Indexed ones must keep their positions until
    /// all the dead keys have been removed from their indexes. Return whether
    /// a WeakMap changed so minors can invalidate the lookup memo.
    #[inline(never)]
    fn sweep_weak_container(
        &mut self,
        idx: u32,
        indexed: bool,
        marks: &[bool],
        dead_indexed: &mut Vec<(u32, Value, usize)>,
    ) -> bool {
        let dead = |v: Value| {
            v.is_heap() && !marks.get(v.heap_index() as usize).copied().unwrap_or(false)
        };
        match self.heap.get_mut(idx) {
            HeapObj::WeakMap { keys, vals } if !indexed => {
                let mut write = 0;
                for read in 0..keys.len() {
                    let key = keys[read];
                    if key.is_heap() && !dead(key) {
                        if write != read {
                            keys[write] = key;
                            vals[write] = vals[read];
                        }
                        write += 1;
                    }
                }
                let changed = write != keys.len();
                keys.truncate(write);
                vals.truncate(write);
                changed
            }
            HeapObj::WeakSet(items) if !indexed => {
                items.retain(|&key| key.is_heap() && !dead(key));
                false
            }
            HeapObj::WeakMap { keys, vals } => {
                let before = dead_indexed.len();
                for (pos, key) in keys.iter_mut().enumerate() {
                    if dead(*key) {
                        dead_indexed.push((idx, *key, pos));
                        *key = Value::HOLE;
                        vals[pos] = Value::UNDEFINED;
                    }
                }
                dead_indexed.len() != before
            }
            HeapObj::WeakSet(items) => {
                for (pos, key) in items.iter_mut().enumerate() {
                    if dead(*key) {
                        dead_indexed.push((idx, *key, pos));
                        *key = Value::HOLE;
                    }
                }
                false
            }
            HeapObj::WeakRef(target) => {
                if dead(*target) {
                    *target = Value::UNDEFINED;
                }
                false
            }
            HeapObj::FinalizationRegistry(fr) => {
                let crate::heap::FinRegData { cells, cleared, cleanup_queued, .. } = &mut **fr;
                // A dead unregister token must not alias a reused heap slot.
                for cell in cleared.iter_mut().chain(cells.iter_mut()) {
                    if dead(cell.token) {
                        cell.token = Value::UNDEFINED;
                    }
                }
                for pos in (0..cells.len()).rev() {
                    if dead(cells[pos].target) {
                        let mut cell = cells.swap_remove(pos);
                        cell.target = Value::UNDEFINED;
                        cleared.push(cell);
                    }
                }
                if !cleared.is_empty() && !*cleanup_queued {
                    *cleanup_queued = true;
                    self.microtasks.push_back(Microtask::FinalizationCleanup { registry: idx });
                }
                false
            }
            _ => false,
        }
    }

    fn prune_weak_indexes(&mut self, dead_indexed: Vec<(u32, Value, usize)>) {
        // Removing a key needs its original position. Compact only once all
        // positions have been consumed, while key objects are still intact.
        for &(idx, key, pos) in &dead_indexed {
            self.weak_coll_index_remove(idx, key, pos);
        }
        let mut last = None;
        for (idx, _, _) in dead_indexed {
            if last != Some(idx) {
                self.weak_coll_compact_if_sparse(idx);
                last = Some(idx);
            }
        }
    }

    fn process_weak_references(&mut self, marks: &[bool], n: usize) {
        let marks = &marks[..n];
        let mut weak_containers = std::mem::take(&mut self.weak_containers);
        let mut dead_indexed = Vec::new();
        weak_containers.retain(|&idx| {
            (idx as usize) < n
                && marks[idx as usize]
                && matches!(
                    self.heap.get(idx),
                    HeapObj::WeakMap { .. }
                        | HeapObj::WeakSet(_)
                        | HeapObj::WeakRef(_)
                        | HeapObj::FinalizationRegistry(_)
                )
        });
        for &idx in &weak_containers {
            let indexed = self.collection_index.contains_key(&idx);
            self.sweep_weak_container(idx, indexed, marks, &mut dead_indexed);
        }
        self.prune_weak_indexes(dead_indexed);
        self.weak_containers = weak_containers;
        self.reset_weak_log();
        self.weak_nonmap_containers
            .retain(|&idx| (idx as usize) < n && marks[idx as usize]);
    }

    /// Reuse the log across collections without retaining an unusually
    /// large burst of writes for the rest of the VM's lifetime.
    fn reset_weak_log(&mut self) {
        if self.weak_young_entries.capacity() > PendingEphemerons::KEEP {
            self.weak_young_entries = Vec::new();
        } else {
            self.weak_young_entries.clear();
        }
    }

    /// Minor-GC ephemeron fixpoint: entries present before this epoch in OLD
    /// `WeakMap`s already have OLD keys and OLD values (pre-marked in `marks`),
    /// so a minor only inspects entries recorded in `weak_young_entries` (plus
    /// any newly-marked young `WeakMap` popped during the fixpoint loop).
    fn trace_ephemeron_fixpoint_minor(
        &self,
        marks: &mut [bool],
        stack: &mut Vec<u32>,
        n: usize,
        pending: &mut PendingEphemerons,
    ) {
        if self.weak_young_entries.is_empty() {
            return;
        }

        for &(map, pos) in &self.weak_young_entries {
            let idx = map as usize;
            if idx >= n || !marks[idx] {
                continue;
            }
            if pos == usize::MAX {
                if pending.scanned_maps.insert(map) {
                    self.queue_weak_map_edges_fx(map, marks, stack, n, pending);
                }
            } else if !pending.scanned_maps.contains(&map) {
                if let HeapObj::WeakMap { keys, vals } = self.heap.get(map) {
                    if pos < keys.len() {
                        let key = keys[pos];
                        let value = vals[pos];
                        if key.is_heap() {
                            let key_idx = key.heap_index() as usize;
                            if key_idx < n {
                                if marks[key_idx] {
                                    self.mark_weak_value(value, marks, stack, n, pending);
                                } else if value.is_heap()
                                    && (value.heap_index() as usize) < n
                                    && !marks[value.heap_index() as usize]
                                {
                                    pending.push(key.heap_index(), value);
                                }
                            }
                        }
                    }
                }
            }
        }

        self.drain_ephemerons(marks, stack, n, pending);
    }

    fn queue_weak_map_edges_fx(
        &self,
        map: u32,
        marks: &mut [bool],
        stack: &mut Vec<u32>,
        n: usize,
        pending: &mut PendingEphemerons,
    ) {
        let HeapObj::WeakMap { keys, vals } = self.heap.get(map) else {
            return;
        };
        for (&key, &value) in keys.iter().zip(vals.iter()) {
            if !key.is_heap() {
                continue;
            }
            let key_idx = key.heap_index() as usize;
            if key_idx >= n {
                continue;
            }
            if marks[key_idx] {
                self.mark_weak_value(value, marks, stack, n, pending);
            } else if value.is_heap()
                && (value.heap_index() as usize) < n
                && !marks[value.heap_index() as usize]
            {
                pending.push(key.heap_index(), value);
            }
        }
    }

    /// Minor-GC weak-reference sweep: old entries of `WeakMap`/`WeakSet` have
    /// OLD keys (pre-marked in `marks`) and cannot die in a minor, so only
    /// entries in `weak_young_entries` (plus `weak_nonmap_containers` for
    /// `WeakRef` / `FinalizationRegistry`) are visited.
    fn process_weak_references_minor(&mut self, marks: &[bool], n: usize) {
        let marks = &marks[..n];
        let young_entries = std::mem::take(&mut self.weak_young_entries);
        let mut dead_indexed = Vec::new();
        let mut full_scanned: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        let dead = |v: Value| {
            v.is_heap() && ((v.heap_index() as usize) >= n || !marks[v.heap_index() as usize])
        };

        for &(raw_idx, pos) in &young_entries {
            let idx = raw_idx as usize;
            if idx >= n || !marks[idx] || full_scanned.contains(&raw_idx) {
                continue;
            }
            let indexed = self.collection_index.contains_key(&raw_idx);
            let large_unindexed = !indexed
                && pos != usize::MAX
                && match self.heap.get(raw_idx) {
                    HeapObj::WeakMap { keys, .. } => {
                        keys.len() >= crate::vm::collections::INDEX_THRESHOLD
                    }
                    HeapObj::WeakSet(items) => {
                        items.len() >= crate::vm::collections::INDEX_THRESHOLD
                    }
                    _ => false,
                };
            let wm_dropped = if (!indexed && !large_unindexed) || pos == usize::MAX {
                full_scanned.insert(raw_idx);
                self.sweep_weak_container(raw_idx, indexed, marks, &mut dead_indexed)
            } else {
                match self.heap.get_mut(raw_idx) {
                    HeapObj::WeakMap { keys, vals } => {
                        if pos >= keys.len() || !dead(keys[pos]) {
                            continue;
                        }
                        if indexed {
                            dead_indexed.push((raw_idx, keys[pos], pos));
                        }
                        keys[pos] = Value::HOLE;
                        vals[pos] = Value::UNDEFINED;
                        true
                    }
                    HeapObj::WeakSet(items) => {
                        if pos < items.len() && dead(items[pos]) {
                            if indexed {
                                dead_indexed.push((raw_idx, items[pos], pos));
                            }
                            items[pos] = Value::HOLE;
                        }
                        false
                    }
                    _ => false,
                }
            };
            if wm_dropped {
                // Invalidate `coll_lookup_memo` entries for swept young keys
                // before their heap slots can be recycled into new objects.
                self.heap.version_step(raw_idx);
            }
        }

        // Compaction may log a full scan, so reset before pruning indexes.
        self.weak_young_entries = young_entries;
        self.reset_weak_log();
        if !self.weak_nonmap_containers.is_empty() {
            let mut nonmap = std::mem::take(&mut self.weak_nonmap_containers);
            nonmap.retain(|&idx| {
                (idx as usize) < n
                    && marks[idx as usize]
                    && matches!(
                        self.heap.get(idx),
                        HeapObj::WeakRef(_) | HeapObj::FinalizationRegistry(_)
                    )
            });
            for &idx in &nonmap {
                self.sweep_weak_container(idx, false, marks, &mut dead_indexed);
            }
            self.weak_nonmap_containers = nonmap;
        }
        self.prune_weak_indexes(dead_indexed);
    }

    /// Push every heap reference held by object `idx` onto the mark stack.
    /// Trace from everything on `stack` until it is empty. A popped index
    /// waits in a short ring before it is traced, its heap slot prefetched as
    /// it enters and its map or elements halfway through, so the trace finds
    /// them in cache: on a large heap each object's slot, map and values were
    /// a dependent miss apiece, and the mark ran at 34 ns an object.
    fn drain_mark_stack(&self, marks: &mut [bool], stack: &mut Vec<u32>, n: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        if gc_trace_prefetch2_enabled() {
            const DEPTH: usize = 32;
            const MASK: usize = DEPTH - 1;
            const STAGE2: usize = 10;
            const STAGE3: usize = 20;
            let mut ring = [0u32; DEPTH];
            let mut next = 0usize;
            let mut len = 0usize;
            loop {
                while len < DEPTH {
                    let Some(i) = stack.pop() else { break };
                    self.heap.prefetch_slot(i);
                    ring[next & MASK] = i;
                    next = next.wrapping_add(1);
                    len += 1;
                    if len > STAGE2 {
                        self.heap.prefetch_payload(ring[next.wrapping_sub(STAGE2 + 1) & MASK]);
                    }
                    if len > STAGE3 {
                        self.heap.prefetch_objmap_vals(ring[next.wrapping_sub(STAGE3 + 1) & MASK]);
                    }
                }
                if len == 0 {
                    return;
                }
                let i = ring[next.wrapping_sub(len) & MASK];
                len -= 1;
                self.trace_edges(i, marks, stack, n);
            }
        }
        const DEPTH: usize = 16;
        const MASK: usize = DEPTH - 1;
        const STAGE2: usize = 4;
        const STAGE3: usize = 10;
        let mut ring = [0u32; DEPTH];
        // `ring[(next - len + k) & MASK]` for k < len holds the queued
        // indices, oldest first. Three-stage prefetch pipeline:
        //   entry:   `Heap::objs[idx]`
        //   +4:      `Box<ObjMap>` (both cache lines) or `Array` backing
        //   +10:     `ObjMap::vals_slice()` (ValSlab cell / Vec)
        let mut next = 0usize;
        let mut len = 0usize;
        loop {
            while len < DEPTH {
                let Some(i) = stack.pop() else { break };
                self.heap.prefetch_slot(i);
                ring[next & MASK] = i;
                next = next.wrapping_add(1);
                len += 1;
                if len > STAGE2 {
                    self.heap.prefetch_payload(ring[next.wrapping_sub(STAGE2 + 1) & MASK]);
                }
                if len > STAGE3 {
                    self.heap.prefetch_objmap_vals(ring[next.wrapping_sub(STAGE3 + 1) & MASK]);
                }
            }
            if len == 0 {
                return;
            }
            let i = ring[next.wrapping_sub(len) & MASK];
            len -= 1;
            self.trace_edges(i, marks, stack, n);
        }
    }

    fn trace_edges(&self, idx: u32, marks: &mut [bool], stack: &mut Vec<u32>, n: usize) {
        #[cfg(target_arch = "wasm32")]
        let mut rm = RootMark {
            heap: &self.heap,
            marks,
            stack,
            n,
        };
        #[cfg(all(not(target_arch = "wasm32"), not(feature = "safe-sandbox")))]
        assert!(marks.len() >= n && self.heap.leaf_table_len() >= n);
        macro_rules! m_idx {
            ($i:expr) => {{
                #[cfg(target_arch = "wasm32")]
                rm.idx($i as usize);
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let i = $i as usize;
                    if i < n {
                        #[cfg(not(feature = "safe-sandbox"))]
                        unsafe {
                            let m = marks.get_unchecked_mut(i);
                            if !*m {
                                *m = true;
                                if !self.heap.is_leaf_slot_unchecked(i) {
                                    stack.push(i as u32);
                                }
                            }
                        }
                        #[cfg(feature = "safe-sandbox")]
                        if !marks[i] {
                            marks[i] = true;
                            if !self.heap.is_leaf_slot(i) {
                                stack.push(i as u32);
                            }
                        }
                    }
                }
            }};
        }
        macro_rules! m_val {
            ($v:expr) => {{
                #[cfg(target_arch = "wasm32")]
                rm.val($v);
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let v: Value = $v;
                    if v.is_heap() {
                        m_idx!(v.heap_index());
                    }
                }
            }};
        }
        macro_rules! m_vals {
            ($slice:expr) => {{
                let slice: &[Value] = $slice;
                #[cfg(target_arch = "wasm32")]
                rm.val_slice(slice);
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let slen = slice.len();
                    if slen > 16 && gc_trace_prefetch2_enabled() {
                        for j in 0..slen {
                            if j + 12 < slen {
                                let pv = slice[j + 12];
                                if pv.is_heap() {
                                    let pi = pv.heap_index() as usize;
                                    if pi < n {
                                        crate::heap::prefetch_line(marks.as_ptr().wrapping_add(pi));
                                        self.heap.prefetch_leaf(pi);
                                    }
                                }
                            }
                            m_val!(slice[j]);
                        }
                    } else {
                        for &v in slice {
                            m_val!(v);
                        }
                    }
                }
            }};
        }
        macro_rules! m_idxs {
            ($slice:expr) => {{
                let slice: &[u32] = $slice;
                #[cfg(target_arch = "wasm32")]
                rm.idx_slice(slice);
                #[cfg(not(target_arch = "wasm32"))]
                for &u in slice {
                    m_idx!(u);
                }
            }};
        }
        // Trace an ObjMap's edges (own values, accessor setters, class link).
        macro_rules! m_objmap {
            ($map:expr) => {{
                let map = $map;
                #[cfg(target_arch = "wasm32")]
                rm.objmap(map);
                #[cfg(not(target_arch = "wasm32"))]
                {
                    for &v in map.vals_slice() {
                        m_val!(v);
                    }
                    if map.may_deviate_attrs() {
                        for a in map.attrs_iter() {
                            m_val!(a.setter);
                        }
                    }
                    if let Some(c) = map.class {
                        m_idx!(c);
                    }
                }
            }};
        }

        match self.heap.get(idx) {
            HeapObj::Str(_)
            | HeapObj::Func(_)
            | HeapObj::Native(_)
            | HeapObj::Date(_)
            | HeapObj::ArrayBuffer { .. }
            | HeapObj::Temporal { .. }
            | HeapObj::TextCodec(_)
            // A BigInt (either representation) holds no heap references.
            | HeapObj::BigInt(_)
            | HeapObj::BigIntBig(_) => {}
            HeapObj::Cons { left, right, .. } => {
                m_idx!(*left);
                m_idx!(*right);
            }
            HeapObj::Closure { upvalues, this_val, .. } => {
                match upvalues {
                    crate::heap::Upvals::Inline { len, slots } => {
                        m_idxs!(&slots[..*len as usize]);
                    }
                    crate::heap::Upvals::Vals { len, vals } => {
                        m_vals!(&vals[..*len as usize]);
                    }
                    crate::heap::Upvals::Heap(v) => {
                        m_idxs!(v);
                    }
                }
                m_val!(*this_val);
            }
            // A NativeClosure's whole point is the `Value`s it captured — a
            // decorator context's `addInitializer` holds the class value, its
            // `access.get` holds the class and the key. Missing this arm sweeps
            // the class out from under a context object the user kept.
            HeapObj::NativeClosure { state, .. } => m_vals!(state),
            HeapObj::Cell => m_val!(Value::from_bits(self.heap.cell_mirror_bits(idx))),
            HeapObj::EvalScope(m) => {
                for v in m.values() {
                    m_val!(*v);
                }
            }
            HeapObj::Bound { target, this, args } => {
                m_val!(*target);
                m_val!(*this);
                m_vals!(args);
            }
            HeapObj::Wrapped { target, .. } => m_val!(*target),
            // `lastIndex` keeps the assigned Value as-is until exec applies
            // ToLength, so an object (a `valueOf` carrier) or string lives here.
            HeapObj::RegExp(re) => m_val!(re.last_index),
            HeapObj::Array(items) => m_vals!(items),
            HeapObj::Object(map) => m_objmap!(map),
            HeapObj::Promise { result, reactions, .. } => {
                m_val!(*result);
                for r in reactions.as_slice() {
                    m_val!(r.on_fulfilled);
                    m_val!(r.on_rejected);
                    m_idx!(r.dependent);
                }
            }
            HeapObj::BoundResolver { promise, .. } => m_idx!(*promise),
            HeapObj::Combinator(__c) => {
                let crate::heap::CombinatorData { results, result, cap_resolve, cap_reject, .. } = &**__c;
                m_vals!(results);
                m_idx!(*result);
                m_val!(*cap_resolve);
                m_val!(*cap_reject);
            }
            HeapObj::CombinatorResolver { combinator, .. } => m_idx!(*combinator),
            HeapObj::Generator(g) => {
                m_idx!(g.closure);
                m_val!(g.callee);
                m_vals!(&g.regs);
            }
            HeapObj::AsyncGenerator(s) => {
                m_idx!(s.closure);
                m_vals!(&s.regs);
                for r in &s.queue {
                    m_val!(r.arg);
                    m_idx!(r.promise);
                }
            }
            HeapObj::AsyncState(s) => {
                m_idx!(s.closure);
                m_val!(s.callee);
                m_vals!(&s.regs);
                m_idx!(s.result);
            }
            HeapObj::Map { keys, vals } => {
                m_vals!(keys);
                m_vals!(vals);
            }
            HeapObj::Set(items) => m_vals!(items),
            #[cfg(feature = "python")]
            HeapObj::PyTable(t) => {
                for v in t.edges() {
                    m_val!(v);
                }
            }
            #[cfg(feature = "python")]
            HeapObj::PyAttrs { vals, .. } => {
                for &v in vals {
                    m_val!(v);
                }
            }
            // Weak collection keys and WeakRef targets are processed only after
            // the ordinary trace. WeakMap values are ephemerons, not ordinary
            // outgoing edges.
            HeapObj::WeakMap { .. } | HeapObj::WeakSet(_) | HeapObj::WeakRef(_) => {}
            HeapObj::FinalizationRegistry(fr) => {
                let crate::heap::FinRegData { cleanup, cells, cleared, .. } = &**fr;
                m_val!(*cleanup);
                for cell in cells.iter().chain(cleared.iter()) {
                    // The holding remains strong until cleanup or unregister.
                    // target and token are weak and deliberately omitted.
                    m_val!(cell.held);
                }
            }
            HeapObj::Boxed { value, .. } => m_val!(*value),
            HeapObj::TypedArray { buffer, .. } => m_idx!(*buffer),
            HeapObj::DataView { buffer, .. } => m_idx!(*buffer),
            HeapObj::Proxy { target, handler, .. } => {
                m_val!(*target);
                m_val!(*handler);
            }
            HeapObj::Intl { resolved, .. } => m_idx!(*resolved),
            HeapObj::Symbol { desc, .. } => m_val!(*desc),
            HeapObj::Iterator { items, proto, live, .. } => {
                m_vals!(items);
                m_idx!(*proto);
                // A live Map/Set iterator keeps its backing collection alive.
                if let Some((coll, _)) = live {
                    m_idx!(*coll);
                }
            }
            HeapObj::IterHelper(ih) => {
                let crate::heap::IterHelperData { source, arg, inner, next, .. } = &**ih;
                m_val!(*source);
                m_val!(*arg);
                m_val!(*inner);
                m_val!(*next);
            }
            HeapObj::Class(c) => {
                for (_, v) in c
                    .methods
                    .iter()
                    .chain(c.getters.iter())
                    .chain(c.setters.iter())
                    .chain(c.static_getters.iter())
                    .chain(c.static_setters.iter())
                {
                    m_val!(*v);
                }
                m_objmap!(&c.statics);
                m_vals!(&c.computed_field_keys);
                // The ctor / field-thunk upvalue CELLS are roots exactly like a
                // Closure's `upvalues` (marked at the Closure arm above): nothing
                // else references them once the defining frame has returned, so
                // leaving them out swept the cells a nested class closed over and
                // `new C()` then read a recycled slot (`this.t === undefined`).
                m_idxs!(&c.ctor_upvalues);
                m_idxs!(&c.field_thunk_upvalues);
                // The constructor and field-thunk function values the class
                // keeps (`Vm::class_body_fn`): nothing else holds them.
                m_val!(c.ctor_fn);
                m_val!(c.thunk_fn);
                // Decoration state: every entry is a user-supplied Value the
                // class still owes work to (field-initializer chains that run at
                // the next `new`, addInitializer callbacks, the resolved keys and
                // the metadata object). Unreachable from anywhere else once the
                // defining frame has returned.
                if let Some(d) = &c.dec {
                    for chain in d.field_inits.iter().chain(d.elem_extra.iter()) {
                        m_vals!(chain);
                    }
                    m_vals!(&d.keys);
                    m_vals!(&d.instance_extra);
                    m_vals!(&d.static_extra);
                    m_vals!(&d.class_extra);
                    m_val!(d.metadata);
                    // The decorated class is reachable from the ORIGINAL only
                    // through here once the defining frame has returned — but
                    // `LoadClassValue` still resolves the inner binding to it.
                    m_val!(d.replacement);
                }
                if let Some(p) = c.parent {
                    m_idx!(p);
                }
                m_val!(c.proto_parent);
            }
        }

        // Directed side-table edges traced conditionally from reachable holders.
        let use_bloom = crate::vm::gc_trace_side_bloom_enabled();
        let use_pbl = crate::vm::slot_page_bloom_enabled();
        let obj = self.heap.get(idx);
        let mut trace_home = !use_bloom;
        match obj {
            HeapObj::Object(_) => {}
            HeapObj::Array(_) => {
                if !self.arr_props.is_empty() && (!use_pbl || self.arr_props.has_page_bloom(idx)) {
                    if let Some(m) = self.arr_props.get(&idx) {
                        m_objmap!(m);
                    }
                }
                if !self.regexp_result_props.is_empty()
                    && (!use_bloom || self.regexp_result_props.has_coarse(idx))
                {
                    if let Some(props) = self.regexp_result_props.get(&idx) {
                        m_vals!(&props.values);
                    }
                }
                if !self.arguments_objs.is_empty() && (!use_bloom || self.arguments_objs.has_coarse(idx)) {
                    if let Some(Some(m)) = self.arguments_objs.get(&idx) {
                        m_vals!(&m.cells);
                        if m.state != u32::MAX {
                            m_idx!(m.state);
                        }
                    }
                }
            }
            HeapObj::Func(_)
            | HeapObj::Closure { .. }
            | HeapObj::Native(_)
            | HeapObj::NativeClosure { .. }
            | HeapObj::Bound { .. }
            | HeapObj::Wrapped { .. }
            | HeapObj::Class(_) => {
                trace_home = true;
                if !self.fn_props.is_empty() && (!use_pbl || self.fn_props.has_page_bloom(idx)) {
                    if let Some(m) = self.fn_props.get(&idx) {
                        m_objmap!(m);
                    }
                }
                if !self.fn_name_override.is_empty()
                    && (!use_pbl || self.fn_name_override.has_page_bloom(idx))
                {
                    if let Some(&v) = self.fn_name_override.get(&idx) {
                        m_val!(v);
                    }
                }
                if !self.prototypes.is_empty() && (!use_pbl || self.prototypes.has_page_bloom(idx)) {
                    if let Some(&p) = self.prototypes.get(&idx) {
                        m_idx!(p);
                    }
                }
                if !self.closure_eval_scope.is_empty() && !matches!(obj, HeapObj::Class(_)) {
                    if let Some(&s) = self.closure_eval_scope.get(&idx) {
                        m_idx!(s);
                    }
                }
            }
            HeapObj::EvalScope(_) => {
                if !self.eval_scope_parent.is_empty() {
                    if let Some(&s) = self.eval_scope_parent.get(&idx) {
                        m_idx!(s);
                    }
                }
            }
            HeapObj::Generator(_) | HeapObj::AsyncGenerator(_) | HeapObj::AsyncState(_) => {
                if !self.arr_props.is_empty() {
                    if let Some(m) = self.arr_props.get(&idx) {
                        m_objmap!(m);
                    }
                }
                if !self.closure_eval_scope.is_empty() {
                    if let Some(&s) = self.closure_eval_scope.get(&idx) {
                        m_idx!(s);
                    }
                }
            }
            HeapObj::Str(_)
            | HeapObj::Cons { .. }
            | HeapObj::Cell
            | HeapObj::BigInt(_)
            | HeapObj::BigIntBig(_) => {
                if use_bloom {
                    return;
                }
            }
            _ => {
                if !self.arr_props.is_empty() {
                    if let Some(m) = self.arr_props.get(&idx) {
                        m_objmap!(m);
                    }
                }
            }
        }
        if !self.proto_of.is_empty() && (!use_bloom || self.proto_of.has_coarse(idx)) {
            if let Some(&proto) = self.proto_of.get(&idx) {
                m_val!(proto);
            }
        }
        if !self.private_fields.is_empty() && (!use_bloom || self.private_fields.has_coarse(idx)) {
            if let Some(fields) = self.private_fields.get(&idx) {
                for &(_, _, v) in fields {
                    m_val!(v);
                }
            }
        }
        if trace_home {
            if !self.closure_home.is_empty() {
                if let Some(&home) = self.closure_home.get(&idx) {
                    m_val!(home);
                }
            }
            if !self.closure_new_target.is_empty() {
                if let Some(&new_target) = self.closure_new_target.get(&idx) {
                    m_val!(new_target);
                }
            }
        }
    }
}

/// Out-of-line mark helpers shared by `mark_roots` (all targets) and
/// `trace_edges` (wasm32), bundling the mark context behind one pointer so
/// cold root/trace arms do not each inline `Vec::push`'s growth slow path.
struct RootMark<'a> {
    heap: &'a crate::heap::Heap,
    marks: &'a mut [bool],
    stack: &'a mut Vec<u32>,
    n: usize,
}

impl RootMark<'_> {
    #[inline(never)]
    fn idx(&mut self, i: usize) {
        if i < self.n && !self.marks[i] {
            self.marks[i] = true;
            if !self.heap.is_leaf_slot(i) {
                self.stack.push(i as u32);
            }
        }
    }

    #[inline(never)]
    fn val(&mut self, v: Value) {
        if v.is_heap() {
            self.idx(v.heap_index() as usize);
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    fn val_slice(&mut self, vals: &[Value]) {
        for &v in vals {
            if v.is_heap() {
                self.idx(v.heap_index() as usize);
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    fn idx_slice(&mut self, idxs: &[u32]) {
        for &i in idxs {
            self.idx(i as usize);
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    fn objmap(&mut self, map: &crate::heap::ObjMap) {
        self.val_slice(map.vals_slice());
        if map.may_deviate_attrs() {
            for a in map.attrs_iter() {
                self.val(a.setter);
            }
        }
        if let Some(c) = map.class {
            self.idx(c as usize);
        }
    }

    #[inline(always)]
    fn is_marked(&self, k: u32) -> bool {
        let i = k as usize;
        i < self.n && self.marks[i]
    }
}

#[cfg(test)]
mod closure_side_table_gc_tests {
    use super::*;
    use crate::heap::{HeapObj, ObjMap};
    use crate::vm::ClosureHomeTable;

    fn program_with_keep_global() -> crate::bytecode::Program {
        let src = "var keep;";
        let ast = crate::front::parse_script(src).expect("source parses");
        crate::compile::compile_program(&ast, src).expect("source compiles")
    }

    fn keep_slot(program: &crate::bytecode::Program) -> usize {
        program
            .global_names
            .iter()
            .position(|name| name == "keep")
            .expect("keep global")
    }

    fn object_owning(method: u32) -> HeapObj {
        let mut map = ObjMap::with_capacity(1);
        map.push_data("method".into(), Value::heap(method));
        HeapObj::Object(Box::new(map))
    }

    fn home_tables() -> [(&'static str, ClosureHomeTable); 2] {
        [
            ("dense", ClosureHomeTable::dense_for_test()),
            ("map", ClosureHomeTable::map_for_test()),
        ]
    }

    #[test]
    fn nested_microtask_drain_roots_suspended_reactions() {
        let program = program_with_keep_global();
        let mut vm = Vm::new(&program);
        vm.run().unwrap();
        vm.heap.set_nursery(true);
        let outer = vm.alloc_promise();
        let inner = vm.alloc_promise();
        for dependent in [outer, inner] {
            vm.active_microtasks.push(Microtask::Reaction {
                callback: Value::UNDEFINED,
                arg: Value::UNDEFINED,
                dependent,
                kind: crate::vm::ReactionKind::Fulfill,
                finally: false,
            });
        }
        vm.collect_minor_now();
        vm.collect_major_now();
        for id in [outer, inner] {
            assert!(matches!(vm.heap.get(id), HeapObj::Promise { .. }));
        }
        vm.active_microtasks.pop();
        vm.collect_major_now();
        assert!(matches!(vm.heap.get(outer), HeapObj::Promise { .. }));
        assert!(!matches!(vm.heap.get(inner), HeapObj::Promise { .. }));
    }

    #[test]
    fn weakref_kept_objects_are_idempotent_and_clear_at_job_end() {
        let program = program_with_keep_global();
        let mut vm = Vm::new(&program);
        vm.run().expect("program runs");
        let target = Value::heap(vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new()))));
        for _ in 0..100_000 {
            vm.keep_during_job(target);
        }
        assert_eq!(vm.kept_alive.len(), 1);
        vm.finish_weak_job();
        assert!(vm.kept_alive.is_empty());
    }

    #[test]
    fn weak_sweep_preserves_compaction_records_and_live_values() {
        let program = program_with_keep_global();
        let mut vm = Vm::new(&program);
        vm.run().unwrap();
        vm.heap.set_nursery(true);
        vm.collect_major_now();
        let slot = keep_slot(&program);
        let mut keys = Vec::new();
        let mut vals = Vec::new();
        for _ in 0..32 {
            let key = vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
            vm.heap.set_weak_key(key);
            keys.push(Value::heap(key));
            vals.push(Value::heap(vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())))));
        }
        let (key, value) = (keys[31], vals[31]);
        let map = vm.heap.alloc(HeapObj::WeakMap { keys, vals });
        vm.register_weak_container(map);
        assert_eq!(vm.coll_find_weak(map, key), Some(31));
        let roots = vm.heap.alloc(HeapObj::Array(vec![Value::heap(map), key]));
        vm.globals[slot] = Value::heap(roots);

        // The last key moves to position zero. Reusing the previous log
        // must not overwrite the full-scan request made by compaction.
        vm.collect_minor_now();
        assert_eq!(vm.weak_young_entries, [(map, usize::MAX)]);
        assert_eq!(vm.coll_find_weak(map, key), Some(0));
        vm.collect_minor_now();
        assert!(matches!(vm.heap.get(map), HeapObj::WeakMap { vals, .. } if vals == &[value]));
        assert!(matches!(vm.heap.get(value.heap_index()), HeapObj::Object(_)));

        vm.globals[slot] = Value::heap(map);
        vm.weak_young_entries.reserve(super::PendingEphemerons::KEEP + 1);
        vm.collect_major_now();
        assert_eq!(vm.weak_young_entries.capacity(), 0);
        assert!(vm.heap.free_indices().contains(&value.heap_index()));
        assert!(matches!(
            vm.heap.get(map),
            HeapObj::WeakMap { keys, .. } if keys.iter().all(|k| k.is_hole())
        ));
    }

    #[test]
    fn ephemeron_chain_uses_keyed_worklist_and_reaches_the_tail() {
        const LINKS: usize = 4_096;

        let program = program_with_keep_global();
        let mut vm = Vm::new(&program);
        vm.run().expect("program runs");

        let keys: Vec<u32> = (0..=LINKS)
            .map(|_| vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new()))))
            .collect();
        let mut maps = Vec::with_capacity(LINKS);
        for link in 0..LINKS {
            maps.push(vm.heap.alloc(HeapObj::WeakMap {
                keys: vec![Value::heap(keys[link])],
                vals: vec![Value::heap(keys[link + 1])],
            }));
        }
        // Reverse registration was the quadratic order for the former
        // repeated whole-registry fixpoint scan.
        for &map in maps.iter().rev() {
            vm.register_weak_container(map);
        }
        let tail_ref = vm.heap.alloc(HeapObj::WeakRef(Value::heap(keys[LINKS])));
        vm.register_weak_container(tail_ref);

        let mut roots = Vec::with_capacity(LINKS + 2);
        roots.push(Value::heap(keys[0]));
        roots.extend(maps.into_iter().map(Value::heap));
        roots.push(Value::heap(tail_ref));
        let root_array = vm.heap.alloc(HeapObj::Array(roots));
        vm.globals[keep_slot(&program)] = Value::heap(root_array);

        vm.gc();
        assert!(matches!(
            vm.heap.get(tail_ref),
            HeapObj::WeakRef(target) if *target == Value::heap(keys[LINKS])
        ));
    }

    #[test]
    fn dense_home_presence_is_not_a_value_sentinel() {
        let mut table = ClosureHomeTable::dense_for_test();

        // `undefined` is a real stored edge. Presence, replacement and length
        // must therefore not depend on any distinguished Value bit pattern.
        assert_eq!(table.insert(1, Value::UNDEFINED, 130), None);
        assert_eq!(table.get(&1), Some(&Value::UNDEFINED));
        assert_eq!(table.len(), 1);

        assert_eq!(table.insert(65, Value::int(7), 130), None);
        assert_eq!(table.insert(65, Value::int(8), 130), Some(Value::int(7)));
        assert_eq!(table.len(), 2);
        assert_eq!(table.remove(&1), Some(Value::UNDEFINED));
        assert!(!table.contains_key(&1));
        assert_eq!(table.len(), 1);

        // Exercise a third bitmap word and both retain outcomes. Removed slots
        // clear the bit and their stale bits; retained values remain mutable,
        // matching HashMap::retain's contract used by major GC.
        assert_eq!(table.insert(129, Value::int(9), 130), None);
        table.retain(|&key, value| {
            if key == 129 {
                *value = Value::int(10);
                true
            } else {
                false
            }
        });
        assert!(!table.contains_key(&65));
        assert_eq!(table.get(&129), Some(&Value::int(10)));
        assert_eq!(table.len(), 1);

        let ClosureHomeTable::Dense(dense) = table else {
            unreachable!()
        };
        assert_eq!(dense.values[1], Value::UNDEFINED);
        assert_eq!(dense.values[65], Value::UNDEFINED);
        assert_ne!(dense.present[0] & (1 << 1), 1 << 1);
        assert_ne!(dense.present[1] & (1 << 1), 1 << 1);
        assert_eq!(dense.present[2] & (1 << 1), 1 << 1);
    }

    #[test]
    fn register_gc_roots_stop_at_logical_len_not_initialized_high_water() {
        let program = program_with_keep_global();
        let mut vm = Vm::new(&program);
        vm.run().expect("program runs");
        vm.heap.set_nursery(false);

        let live = vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
        let stale = vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
        vm.regs.resize(2, Value::UNDEFINED);
        vm.regs[0] = Value::heap(live);
        vm.regs[1] = Value::heap(stale);
        vm.regs.truncate(1);
        // The emitted-code file keeps slot 1 initialized past the live
        // length; the checked profile's file ends at it. Either way the slot
        // is no longer a root.
        #[cfg(not(feature = "safe-sandbox"))]
        assert!(vm.regs.initialized_len() >= 2);
        #[cfg(feature = "safe-sandbox")]
        assert_eq!(vm.regs.initialized_len(), 1);

        vm.gc();
        assert!(!vm.heap.free_indices().contains(&live));
        assert!(vm.heap.free_indices().contains(&stale));

        vm.regs.clear();
        vm.gc();
        assert!(vm.heap.free_indices().contains(&live));
    }

    #[test]
    fn dead_method_home_cycle_is_collected() {
        for (label, table) in home_tables() {
            let program = program_with_keep_global();
            let mut vm = Vm::new(&program);
            vm.run().expect("program runs");
            vm.closure_home = table;
            // Force a major so the assertion tests the complete graph,
            // independent of the process-wide nursery environment.
            vm.heap.set_nursery(false);

            let method = vm.heap.alloc(HeapObj::Func(0));
            let home = vm.heap.alloc(object_owning(method));
            vm.record_closure_home(method, Value::heap(home));

            vm.gc();

            assert!(vm.heap.free_indices().contains(&method), "{label}");
            assert!(vm.heap.free_indices().contains(&home), "{label}");
            assert!(!vm.closure_home.contains_key(&method), "{label}");
        }
    }

    #[test]
    fn reachable_old_method_keeps_young_home_across_minor() {
        for (label, table) in home_tables() {
            let program = program_with_keep_global();
            let slot = keep_slot(&program);
            let mut vm = Vm::new(&program);
            vm.run().expect("program runs");
            vm.closure_home = table;
            vm.heap.set_nursery(true);

            let method = vm.heap.alloc(HeapObj::Func(0));
            vm.globals[slot] = Value::heap(method);
            vm.gc(); // rooted survivor is now old

            let home = vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
            vm.record_closure_home(method, Value::heap(home));
            vm.gc(); // must see the side-table write barrier

            assert!(!vm.heap.free_indices().contains(&method), "{label}");
            assert!(!vm.heap.free_indices().contains(&home), "{label}");
            assert_eq!(
                vm.closure_home.get(&method),
                Some(&Value::heap(home)),
                "{label}"
            );

            // Once the only true root disappears, the directed edge must not
            // turn back into a root: a following major reclaims both endpoints.
            vm.globals[slot] = Value::UNDEFINED;
            vm.heap.set_nursery(false);
            vm.gc();
            assert!(vm.heap.free_indices().contains(&method), "{label}");
            assert!(vm.heap.free_indices().contains(&home), "{label}");
        }
    }

    #[test]
    fn extracted_no_super_method_keeps_home_for_weak_observation_across_major() {
        let src = r#"
            var keep, observer, registry;
            function build() { return { plain() { return 1; } }; }
        "#;
        let ast = crate::front::parse_script(src).expect("source parses");
        let program = crate::compile::compile_program(&ast, src).expect("source compiles");
        let slot = |name: &str| {
            program
                .global_names
                .iter()
                .position(|candidate| candidate == name)
                .unwrap_or_else(|| panic!("global {name}"))
        };
        let method_func = program
            .functions
            .iter()
            .position(|proto| proto.name == "plain")
            .expect("plain method proto") as u32;

        for (label, table) in home_tables() {
            let mut vm = Vm::new(&program);
            vm.run().expect("program runs");
            vm.closure_home = table;
            vm.heap.set_nursery(false);

            let method = vm.heap.alloc(HeapObj::Func(method_func));
            let home = vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::new())));
            vm.record_closure_home(method, Value::heap(home));
            vm.globals[slot("keep")] = Value::heap(method);

            // Registering is a weak-observer-style operation: the registry is
            // rooted, but its target is deliberately not. The method's internal
            // [[HomeObject]] edge must therefore keep `home` alive even though
            // this method's bytecode contains no `super`.
            let cleanup = vm.heap.alloc(HeapObj::Func(0));
            let registry = vm.heap.alloc(HeapObj::FinalizationRegistry(Box::new(crate::heap::FinRegData {
                cleanup: Value::heap(cleanup),
                cells: Vec::new(),
                cleared: Vec::new(),
                cleanup_queued: false,
            })));
            vm.register_weak_container(registry);
            vm.globals[slot("registry")] = Value::heap(registry);
            vm.finreg_method(
                Value::heap(registry),
                "register",
                &[Value::heap(home), Value::int(7)],
            )
            .expect("register accepts the home");

            vm.gc();
            assert!(!vm.heap.free_indices().contains(&home), "{label}");
            assert_eq!(
                vm.closure_home.get(&method),
                Some(&Value::heap(home)),
                "{label}"
            );

            let observer = vm.heap.alloc(HeapObj::WeakRef(Value::heap(home)));
            vm.register_weak_container(observer);
            vm.globals[slot("observer")] = Value::heap(observer);
            vm.gc();
            assert!(
                matches!(
                    vm.heap.get(observer),
                    HeapObj::WeakRef(target) if *target == Value::heap(home)
                ),
                "{label}"
            );
            assert!(!vm.heap.free_indices().contains(&home), "{label}");
        }
    }

    #[test]
    fn reclaimed_method_slot_never_inherits_a_stale_home() {
        for nursery in [false, true] {
            for (label, table) in home_tables() {
                let program = program_with_keep_global();
                let mut vm = Vm::new(&program);
                vm.run().expect("program runs");
                vm.closure_home = table;
                vm.heap.set_nursery(nursery);

                let method = vm.heap.alloc(HeapObj::Func(0));
                let home = vm.heap.alloc(object_owning(method));
                vm.record_closure_home(method, Value::heap(home));
                vm.gc();
                assert!(
                    vm.heap.free_indices().contains(&method),
                    "{label}/{nursery}"
                );
                assert!(!vm.closure_home.contains_key(&method), "{label}/{nursery}");

                let mut reused = false;
                for _ in 0..4 {
                    let fresh = vm.heap.alloc(HeapObj::Func(0));
                    if fresh == method {
                        reused = true;
                        assert!(
                            !vm.closure_home.contains_key(&fresh),
                            "{label}/{nursery}: recycled slot inherited its old home"
                        );
                        break;
                    }
                }
                assert!(
                    reused,
                    "{label}/{nursery}: fixture did not reuse method slot"
                );
            }
        }
    }

    #[test]
    fn closure_new_target_is_a_keyed_edge_not_a_root() {
        let program = program_with_keep_global();
        let mut vm = Vm::new(&program);
        vm.run().expect("program runs");
        vm.heap.set_nursery(false);

        let arrow = vm.heap.alloc(HeapObj::Func(0));
        let new_target = vm.heap.alloc(object_owning(arrow));
        vm.record_closure_new_target(arrow, Value::heap(new_target));

        vm.gc();

        assert!(vm.heap.free_indices().contains(&arrow));
        assert!(vm.heap.free_indices().contains(&new_target));
        assert!(!vm.closure_new_target.contains_key(&arrow));
    }
}

/// `ZIPP_GCSTATS=1` — per-collection phase timing, summed and printed at exit.
///
/// Exists for the same reason `ZIPP_BUILTINSTATS` does: B81 established that the
/// COLLECTOR is the dominant systemic cost (the same allocation loop goes 74.5 ->
/// 122.5ns purely from a larger live set) without establishing WHICH PHASE of it.
/// Root scan, tracing, the sweep and the ~30 side-table `retain` passes have four
/// completely different fixes, and this file's standing lesson is that reasoning
/// about which one *ought* to be expensive has been wrong every time it was tried.
///
/// Off, this costs one relaxed atomic load per collection.
mod gcstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    use std::time::Instant;

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    static COLLECTIONS: AtomicU64 = AtomicU64::new(0);
    static NS_ROOTS: AtomicU64 = AtomicU64::new(0);
    static NS_TRACE: AtomicU64 = AtomicU64::new(0);
    static NS_SWEEP: AtomicU64 = AtomicU64::new(0);
    static NS_RETAIN: AtomicU64 = AtomicU64::new(0);
    static SLOTS: AtomicU64 = AtomicU64::new(0);
    static LIVE: AtomicU64 = AtomicU64::new(0);
    static SWEPT: AtomicU64 = AtomicU64::new(0);
    // B6 generational-oracle splits (docs/archive/NURSERY_DESIGN.md §6): young = allocated
    // since the previous collection. Summed over all collections.
    static MARKED_YOUNG: AtomicU64 = AtomicU64::new(0);
    static MARKED_OLD: AtomicU64 = AtomicU64::new(0);
    static SWEPT_YOUNG: AtomicU64 = AtomicU64::new(0);
    static SWEPT_OLD: AtomicU64 = AtomicU64::new(0);
    static WALK_YOUNG: AtomicU64 = AtomicU64::new(0);
    static WALK_TOTAL: AtomicU64 = AtomicU64::new(0);
    static ALLOCED: AtomicU64 = AtomicU64::new(0);
    static TRACE_YOUNG: AtomicU64 = AtomicU64::new(0);
    static TRACE_OLD: AtomicU64 = AtomicU64::new(0);
    // Nursery split. The counters/peaks update UNCONDITIONALLY — a handful
    // of relaxed atomics per COLLECTION (collections are rare; this is
    // nothing next to the mark), which lets the bounded-heap tests read them
    // without env plumbing. The ns/floated-swept pieces ride the
    // `ZIPP_GCSTATS` gate like every other timing.
    static MINORS: AtomicU64 = AtomicU64::new(0);
    static MAJORS: AtomicU64 = AtomicU64::new(0);
    static PEAK_SLOTS: AtomicU64 = AtomicU64::new(0);
    static MINOR_SWEPT: AtomicU64 = AtomicU64::new(0);
    // Stage 3: peak dirty-holder count a single minor re-traced (remset +
    // persistent scan roots) — the remembered set's size, i.e. the barrier's
    // cost denominator. (Stage 1 recorded the float census here; a
    // young-only trace cannot measure floats, and `Heap::major_at` bounds
    // them instead.)
    static DIRTY_PEAK: AtomicU64 = AtomicU64::new(0);
    static FLOATED_SWEPT: AtomicU64 = AtomicU64::new(0);
    static NS_MINOR: AtomicU64 = AtomicU64::new(0);
    static NS_MAJOR: AtomicU64 = AtomicU64::new(0);
    // W10: the survival-adaptive young budget's last value and peak.
    static BUDGET_LAST: AtomicU64 = AtomicU64::new(0);
    static BUDGET_PEAK: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub(super) fn enabled() -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::env_var_os("ZIPP_GCSTATS").is_some() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    #[inline]
    pub(super) fn now(on: bool) -> Option<Instant> {
        on.then(Instant::now)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record(
        on: bool,
        minor: bool,
        slots: usize,
        live: usize,
        swept: usize,
        t_start: Option<Instant>,
        t_roots: Option<Instant>,
        t_trace: Option<Instant>,
        t_sweep: Option<Instant>,
    ) {
        if !on {
            return;
        }
        let (Some(a), Some(b), Some(c), Some(d)) = (t_start, t_roots, t_trace, t_sweep) else {
            return;
        };
        let end = Instant::now();
        COLLECTIONS.fetch_add(1, Ordering::Relaxed);
        NS_ROOTS.fetch_add((b - a).as_nanos() as u64, Ordering::Relaxed);
        NS_TRACE.fetch_add((c - b).as_nanos() as u64, Ordering::Relaxed);
        NS_SWEEP.fetch_add((d - c).as_nanos() as u64, Ordering::Relaxed);
        NS_RETAIN.fetch_add((end - d).as_nanos() as u64, Ordering::Relaxed);
        let kind = if minor { &NS_MINOR } else { &NS_MAJOR };
        kind.fetch_add((end - a).as_nanos() as u64, Ordering::Relaxed);
        SLOTS.fetch_add(slots as u64, Ordering::Relaxed);
        LIVE.fetch_add(live as u64, Ordering::Relaxed);
        SWEPT.fetch_add(swept as u64, Ordering::Relaxed);
    }

    /// Unconditional per-MINOR accounting (see the statics' comment).
    /// `dirty` = old holders whose edge lists this minor re-traced.
    pub(super) fn record_minor(swept_young: u64, dirty: u64, slots: usize) {
        MINORS.fetch_add(1, Ordering::Relaxed);
        MINOR_SWEPT.fetch_add(swept_young, Ordering::Relaxed);
        DIRTY_PEAK.fetch_max(dirty, Ordering::Relaxed);
        PEAK_SLOTS.fetch_max(slots as u64, Ordering::Relaxed);
    }

    /// W10: the live young budget after each minor (last + peak), for the
    /// `[gc-nursery]` report — the adaptive controller's observable.
    pub(super) fn record_budget(budget: u64) {
        BUDGET_LAST.store(budget, Ordering::Relaxed);
        BUDGET_PEAK.fetch_max(budget, Ordering::Relaxed);
    }

    /// Unconditional per-MAJOR accounting (`floated_swept` is stats-gated by
    /// the caller — computing it costs a young-log walk).
    pub(super) fn record_major(floated_swept: u64, slots: usize) {
        MAJORS.fetch_add(1, Ordering::Relaxed);
        FLOATED_SWEPT.fetch_add(floated_swept, Ordering::Relaxed);
        PEAK_SLOTS.fetch_max(slots as u64, Ordering::Relaxed);
    }

    /// Nursery totals: `(minors, majors, minor_ms, major_ms, swept_young,
    /// floated_swept, dirty_peak, peak_slots)`. The ms and floated-swept
    /// fields are 0 unless `ZIPP_GCSTATS=1`.
    pub fn dump_nursery() -> (u64, u64, f64, f64, u64, u64, u64, u64) {
        let g = |x: &AtomicU64| x.load(Ordering::Relaxed);
        let ms = |x: u64| x as f64 / 1.0e6;
        (
            g(&MINORS),
            g(&MAJORS),
            ms(g(&NS_MINOR)),
            ms(g(&NS_MAJOR)),
            g(&MINOR_SWEPT),
            g(&FLOATED_SWEPT),
            g(&DIRTY_PEAK),
            g(&PEAK_SLOTS),
        )
    }

    /// W10: `(last, peak)` of the survival-adaptive young budget — a
    /// separate accessor so `dump_nursery`'s 8-tuple (destructured by the
    /// CLI and the nursery tests) keeps its shape.
    pub fn dump_budget() -> (u64, u64) {
        (
            BUDGET_LAST.load(Ordering::Relaxed),
            BUDGET_PEAK.load(Ordering::Relaxed),
        )
    }

    /// B6 oracle: record one collection's generational split. Only called with
    /// the flag latched on, so no `on` gate here.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_gen(
        marked_young: u64,
        marked_old: u64,
        swept_young: u64,
        swept_old: u64,
        walk_young: u64,
        walk_total: u64,
        alloced: u64,
        trace_young: u64,
        trace_old: u64,
    ) {
        MARKED_YOUNG.fetch_add(marked_young, Ordering::Relaxed);
        MARKED_OLD.fetch_add(marked_old, Ordering::Relaxed);
        SWEPT_YOUNG.fetch_add(swept_young, Ordering::Relaxed);
        SWEPT_OLD.fetch_add(swept_old, Ordering::Relaxed);
        WALK_YOUNG.fetch_add(walk_young, Ordering::Relaxed);
        WALK_TOTAL.fetch_add(walk_total, Ordering::Relaxed);
        ALLOCED.fetch_add(alloced, Ordering::Relaxed);
        TRACE_YOUNG.fetch_add(trace_young, Ordering::Relaxed);
        TRACE_OLD.fetch_add(trace_old, Ordering::Relaxed);
    }

    /// B6 oracle totals: `(marked_young, marked_old, swept_young, swept_old,
    /// walk_young, walk_total, alloced, trace_young, trace_old)`.
    pub fn dump_gen() -> (u64, u64, u64, u64, u64, u64, u64, u64, u64) {
        let g = |x: &AtomicU64| x.load(Ordering::Relaxed);
        (
            g(&MARKED_YOUNG),
            g(&MARKED_OLD),
            g(&SWEPT_YOUNG),
            g(&SWEPT_OLD),
            g(&WALK_YOUNG),
            g(&WALK_TOTAL),
            g(&ALLOCED),
            g(&TRACE_YOUNG),
            g(&TRACE_OLD),
        )
    }

    /// `(collections, roots_ms, trace_ms, sweep_ms, retain_ms, avg_slots, avg_live, total_swept)`
    pub fn dump() -> (u64, f64, f64, f64, f64, u64, u64, u64) {
        let c = COLLECTIONS.load(Ordering::Relaxed);
        let ms = |x: u64| x as f64 / 1.0e6;
        let per = |x: u64| if c == 0 { 0 } else { x / c };
        (
            c,
            ms(NS_ROOTS.load(Ordering::Relaxed)),
            ms(NS_TRACE.load(Ordering::Relaxed)),
            ms(NS_SWEEP.load(Ordering::Relaxed)),
            ms(NS_RETAIN.load(Ordering::Relaxed)),
            per(SLOTS.load(Ordering::Relaxed)),
            per(LIVE.load(Ordering::Relaxed)),
            SWEPT.load(Ordering::Relaxed),
        )
    }
}

/// `ZIPP_SHAPE_VERIFY=1` — check every live object's shape against its layout at
/// every collection. See `Vm::verify_all_shapes`.
///
/// Off, this costs one relaxed atomic load per collection.
mod shape_verify {
    use std::sync::atomic::{AtomicU8, Ordering};

    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);

    #[inline]
    pub(super) fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::env_var_os("ZIPP_SHAPE_VERIFY").is_some() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }
}

/// `ZIPP_NURSERY_VERIFY=1` — run the FULL mark beside every minor and panic
/// on the first live young object the young-only trace missed (a write-
/// barrier hole). See `Vm::verify_minor_marks`.
///
/// Off, this costs one relaxed atomic load per minor.
mod nursery_verify {
    use std::sync::atomic::{AtomicU8, Ordering};

    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);

    #[inline]
    pub(super) fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::env_var_os("ZIPP_NURSERY_VERIFY").is_some() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }
}

pub use gcstats::dump as gc_stats;
pub use gcstats::dump_budget as gc_young_budget_stats;
pub use gcstats::dump_gen as gc_gen_stats;
pub use gcstats::dump_nursery as gc_nursery_stats;

env_off_switch! {
    /// `ZIPP_NO_OBJ_POOL_MAJOR=1` keeps MAJOR sweeps off the recycle pool
    /// (minor-only refill, the B194-landed behavior) — the single-binary A/B
    /// for the B196a major-refill widening. Latched on first use.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn major_refill_enabled() = "ZIPP_NO_OBJ_POOL_MAJOR"
}
