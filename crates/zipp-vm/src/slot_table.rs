//! [`SlotTable`] — a side table keyed by HEAP SLOT INDEX.
//!
//! Every `Vm` side table that hangs extra state off a heap object is keyed by the
//! object's `u32` slot, and each was an `FxHashMap<u32, _>`. That is the wrong
//! shape for this key. Slot indices are small, dense, and handed out in ASCENDING
//! order, so a paged direct index answers the same question with two dependent
//! loads and no hashing — and, more to the point, the GC's per-collection prune
//! becomes a walk over the LIVE entries instead of over the table's whole
//! capacity, which after a burst never shrinks.
//!
//! **Why this exists, measured.** `arr_props` is where a successful `exec` /
//! `matchAll` result parks its `index`/`input`/`groups`. On `regex-log-scan`,
//! ablating those four properties entirely is **−14.9%** of the row
//! ([−15.4, −13.7], 1882→1600ms) — the largest single measured item in
//! `docs/PERF_ROADMAP.md`. Ablating only the *table insert*, while still building the
//! `ObjMap` and dropping it, is **−12.2%** ([−12.5, −12.0]). So **79% of that
//! prize is the table, not the properties**: an `FxHashMap` that grows to
//! hundreds of thousands of entries inside one phase, is probed with a
//! effectively-random key, is walked whole for roots on every collection, and is
//! `retain`ed whole afterwards.
//!
//! **What it measured, and why the whole suite moved.** Swapping `arr_props`
//! alone: `regex-log-scan` **−10.6%** [−10.9, −10.3] and
//! `async-promise-chain` **−12.4%** [−12.9, −11.4], suite geomean **−3.63%**
//! [−3.94, −3.37], nothing regressed. The second row is the interesting one and
//! it is not about regexes: `ordinary_set_ok` probes this table on EVERY
//! ordinary property write, and `proto_chain_blocks_set` probes it again at
//! every prototype hop (up to eight). Both are guarded by `is_empty()` — so one
//! array named property, anywhere in the program, switched a hash probe per
//! write-plus-hop on for the rest of the process. Direct indexing makes that
//! guard almost irrelevant.
//!
//! **Now backs five tables**, the other four picked for being probed per
//! OPERATION rather than per object, with no `is_empty()` guard: `proto_of`
//! (every prototype-chain walk, and again at each of up to eight hops in
//! `proto_chain_blocks_set`), `arguments_objs` (`args_mapped_get`, on every
//! array element read), `array_js_len` (every array `.length`), and `fn_props`.
//! Together **−1.06%** [−1.68, −0.70] on top of the above. A table that is
//! `is_empty()`-guarded and empty in most programs — `module_namespaces`,
//! `deferred_ns_state`, `obj_realm` — is NOT worth converting: it is already
//! free, and it would pay for a paged index it never uses.
//!
//! The API is deliberately the subset of `HashMap`'s that the VM actually uses,
//! with identical signatures, so swapping a field's type is not a call-site
//! change and cannot alter behaviour.
//!
//! **Iteration order is NOT insertion order** and never was — `values()` walks
//! the dense array, whose order `remove`/`retain` perturb by swapping the last
//! entry into the hole. The `FxHashMap` it replaces had no order either. Nothing
//! observable may depend on it; the only iterations are the GC's root walk and
//! prune, which are order-free. Within one heap object the property order lives
//! in that object's `ObjMap`, which is untouched.

/// The default index page is 4 KiB. Sandbox VMs use 2 KiB pages so adding
/// a sparse entry (including the first error during budget exhaustion)
/// doesn't require a full 4 KiB page on top of its payload.
const PAGE_BITS: u32 = if cfg!(feature = "safe-sandbox") { 9 } else { 10 };
const PAGE_LEN: usize = 1 << PAGE_BITS;
const PAGE_MASK: u32 = (PAGE_LEN as u32) - 1;

/// "No entry for this slot". `u32::MAX` entries would need a 4-billion-entry
/// table to be reachable as a real position, which the heap cannot produce.
pub(crate) const EMPTY: u32 = u32::MAX;

/// One page of the slot→position index, plus a live count so the page can be
/// released the moment its last entry goes. Without the count a program that
/// touched one slot in each of ten thousand pages would retain 40 MiB of index
/// forever; with it, the index tracks live entries.
struct Page {
    pos: Box<[u32; PAGE_LEN]>,
    used: u32,
    /// Coarse 1-bit-per-16-slot presence bitmap (bit `(k >> 4) & 63`).
    /// A half-size page uses the lower or upper 32 bits. Rejects sparse
    /// negative probes without chasing `pos`; thin `Box<[u32; PAGE_LEN]>` keeps
    /// `size_of::<Option<Page>>()` at 24 bytes and removes runtime bounds checks.
    bloom: u64,
}

/// `FLAT` swaps the paged index for a flat one, four bytes for each slot up
/// to the highest that ever had an entry, as `ProtoTable`'s link copy is:
/// one dependent load to the dense position instead of two, for a table read
/// on every access of a hot operation (`Vm::private_fields`, every `this.#x`).
pub(crate) struct SlotTable<V, const FLAT: bool = false> {
    /// Paged slot→dense-position index. `pages[slot >> PAGE_BITS]` is `None`
    /// until some slot in that page gets an entry. Unused when `FLAT`.
    pages: Vec<Option<Page>>,
    /// The flat slot→dense-position index when `FLAT` (`EMPTY` for none).
    /// Visible for `offset_of!`: compiled code reads it in place (the
    /// private-field lane, `vm::priv_layout`).
    pub(crate) flat: Vec<u32>,
    /// Dense entry values, no holes. Visible for `offset_of!`, as `flat`.
    pub(crate) vals: Vec<V>,
    /// The owning slot of each dense entry, parallel to `vals`.
    keys: Vec<u32>,
    /// Up to 32 recycled all-`EMPTY` 4 KiB pages kept warm across minor GC cycles
    /// so bursty scattered tables (`regexp_result_props`, `collection_index`) avoid
    /// repeated `mi_malloc(4096)` + `memset(4096)` + `mi_free` thrashing.
    free_pages: Vec<Box<[u32; PAGE_LEN]>>,
    /// Keys newly inserted since the last collection's prune. A minor GC only
    /// frees young slots (allocated since the last collection), so any key not
    /// in this log is old and cannot be in the minor's freed set.
    fresh_keys: Vec<u32>,
    /// True when `fresh_keys` exceeded [`FRESH_KEY_MAX`] this epoch; the next
    /// minor falls back to `min(len, dead)`.
    fresh_overflow: bool,
    /// `1` while the table holds at least one entry, `0` when empty. Sits in
    /// the padding after `fresh_overflow` (zero extra size) so compiled code
    /// (`ThisCheck`) can guard an empty table in one byte load.
    pub(crate) nonempty: u8,
    /// Coarse 1-bit-per-16-slot presence bitmap when `FLAT` (word `k >> 10`,
    /// bit `(k >> 4) & 63`). Keeps sparse negative probes (`trace_edges` over
    /// `private_fields` / `regexp_result_props`) in ~1–2 KiB of L1D instead of
    /// touching the 4B/slot `flat` array. Unused (empty) when `!FLAT`.
    bloom: Vec<u64>,
}

#[cfg(not(feature = "safe-sandbox"))]
const MAX_FREE_PAGES: usize = 128;
#[cfg(feature = "safe-sandbox")]
const MAX_FREE_PAGES: usize = 32;
const FRESH_KEY_MAX: usize = 4096;
const SLOT_SET_FRESH_CAP: usize = 8;
const SLOT_SET_FRESH_OVERFLOW: u8 = u8::MAX;

impl<V, const FLAT: bool> Default for SlotTable<V, FLAT> {
    fn default() -> Self {
        SlotTable {
            pages: Vec::new(),
            flat: Vec::new(),
            vals: Vec::new(),
            keys: Vec::new(),
            free_pages: Vec::new(),
            fresh_keys: Vec::new(),
            fresh_overflow: false,
            nonempty: 0,
            bloom: Vec::new(),
        }
    }
}

#[inline(never)]
fn resident_bytes_index(
    pages: &[Option<Page>],
    free_pages: &[Box<[u32; PAGE_LEN]>],
    keys_cap: usize,
    flat_cap: usize,
    fresh_cap: usize,
    bloom_cap: usize,
) -> usize {
    let page_bytes = pages
        .iter()
        .filter_map(Option::as_ref)
        .fold(0usize, |n, page| {
            n.saturating_add(page.pos.len().saturating_mul(std::mem::size_of::<u32>()))
        })
        .saturating_add(free_pages.iter().fold(0usize, |n, p| {
            n.saturating_add(p.len().saturating_mul(std::mem::size_of::<u32>()))
        }));
    keys_cap
        .saturating_add(flat_cap)
        .saturating_add(fresh_cap)
        .saturating_mul(std::mem::size_of::<u32>())
        .saturating_add(bloom_cap.saturating_mul(std::mem::size_of::<u64>()))
        .saturating_add(page_bytes)
}

#[inline(never)]
fn unlink_key<const FLAT: bool>(
    keys: &mut Vec<u32>,
    pages: &mut [Option<Page>],
    flat: &mut [u32],
    bloom: &mut [u64],
    nonempty: &mut u8,
    p: usize,
) {
    keys.swap_remove(p);
    if p < keys.len() {
        let moved = keys[p];
        if FLAT {
            flat[moved as usize] = p as u32;
        } else if let Some(Some(page)) = pages.get_mut((moved >> PAGE_BITS) as usize) {
            page.pos[(moved & PAGE_MASK) as usize] = p as u32;
        }
    }
    if keys.is_empty() {
        *nonempty = 0;
        if FLAT {
            bloom.fill(0);
        }
    }
}

#[cold]
#[inline(never)]
fn flat_grow_inner(flat: &mut Vec<u32>, bloom: &mut Vec<u64>, at: usize) {
    flat.resize(at + 1, EMPTY);
    let want_bloom = (flat.len() + 1023) >> 10;
    if want_bloom > bloom.len() {
        bloom.resize(want_bloom, 0);
    }
}

#[cold]
#[inline(never)]
fn set_pos_alloc_page_inner(
    pages: &mut Vec<Option<Page>>,
    free_pages: &mut Vec<Box<[u32; PAGE_LEN]>>,
    pi: usize,
    k: u32,
    p: u32,
) {
    if pi >= pages.len() {
        pages.resize_with(pi + 1, || None);
    }
    let page = pages[pi].get_or_insert_with(|| Page {
        pos: free_pages.pop().unwrap_or_else(|| {
            vec![EMPTY; PAGE_LEN]
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("page slice length matches PAGE_LEN")
        }),
        used: 0,
        bloom: 0,
    });
    let cell = &mut page.pos[(k & PAGE_MASK) as usize];
    if *cell == EMPTY {
        page.used += 1;
    }
    *cell = p;
    page.bloom |= 1u64 << ((k >> 4) & 63);
}

#[inline(never)]
fn clear_pos_paged(
    pages: &mut [Option<Page>],
    free_pages: &mut Vec<Box<[u32; PAGE_LEN]>>,
    k: u32,
) {
    let pi = (k >> PAGE_BITS) as usize;
    let Some(slot) = pages.get_mut(pi) else {
        return;
    };
    let Some(page) = slot.as_mut() else { return };
    let cell = &mut page.pos[(k & PAGE_MASK) as usize];
    if *cell != EMPTY {
        *cell = EMPTY;
        page.used -= 1;
        if page.used == 0 {
            if let Some(old) = slot.take() {
                if free_pages.len() < MAX_FREE_PAGES {
                    free_pages.push(old.pos);
                }
            }
        }
    }
}

#[cold]
#[inline(never)]
fn overflow_fresh_keys(fresh_keys: &mut Vec<u32>, fresh_overflow: &mut bool) {
    *fresh_overflow = true;
    fresh_keys.clear();
}

#[inline(never)]
fn rebuild_bloom_flat(bloom: &mut [u64], keys: &[u32]) {
    bloom.fill(0);
    for &k in keys {
        bloom[(k >> 10) as usize] |= 1u64 << ((k >> 4) & 63);
    }
}

#[inline(never)]
fn rebuild_bloom_paged(pages: &mut [Option<Page>], keys: &[u32]) {
    for page in pages.iter_mut().flatten() {
        page.bloom = 0;
    }
    for &k in keys {
        if let Some(Some(page)) = pages.get_mut((k >> PAGE_BITS) as usize) {
            page.bloom |= 1u64 << ((k >> 4) & 63);
        }
    }
}

#[inline]
fn pos_index<const FLAT: bool>(pages: &[Option<Page>], flat: &[u32], k: u32) -> Option<usize> {
    let p = if FLAT {
        *flat.get(k as usize)?
    } else {
        let page = pages.get((k >> PAGE_BITS) as usize)?.as_ref()?;
        page.pos[(k & PAGE_MASK) as usize]
    };
    if p == EMPTY {
        None
    } else {
        Some(p as usize)
    }
}

#[inline]
fn clear_pos_index<const FLAT: bool>(
    pages: &mut [Option<Page>],
    flat: &mut [u32],
    free_pages: &mut Vec<Box<[u32; PAGE_LEN]>>,
    k: u32,
) {
    if FLAT {
        if let Some(cell) = flat.get_mut(k as usize) {
            *cell = EMPTY;
        }
        return;
    }
    clear_pos_paged(pages, free_pages, k);
}

#[inline(never)]
fn remove_key_index<const FLAT: bool>(
    pages: &mut [Option<Page>],
    flat: &mut [u32],
    keys: &mut Vec<u32>,
    free_pages: &mut Vec<Box<[u32; PAGE_LEN]>>,
    bloom: &mut [u64],
    nonempty: &mut u8,
    k: u32,
) -> Option<usize> {
    let p = pos_index::<FLAT>(pages, flat, k)?;
    clear_pos_index::<FLAT>(pages, flat, free_pages, k);
    unlink_key::<FLAT>(keys, pages, flat, bloom, nonempty, p);
    Some(p)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn retain_live_index<const FLAT: bool>(
    pages: &mut [Option<Page>],
    flat: &mut [u32],
    keys: &mut Vec<u32>,
    free_pages: &mut Vec<Box<[u32; PAGE_LEN]>>,
    fresh_keys: &mut Vec<u32>,
    fresh_overflow: &mut bool,
    nonempty: &mut u8,
    bloom: &mut [u64],
    live: &[bool],
    on_swap_remove: &mut dyn FnMut(usize),
) {
    let mut i = 0;
    while i < keys.len() {
        let k = keys[i];
        if live[k as usize] {
            i += 1;
        } else {
            clear_pos_index::<FLAT>(pages, flat, free_pages, k);
            unlink_key::<FLAT>(keys, pages, flat, bloom, nonempty, i);
            on_swap_remove(i);
        }
    }
    if FLAT {
        rebuild_bloom_flat(bloom, keys);
    } else {
        rebuild_bloom_paged(pages, keys);
    }
    fresh_keys.clear();
    *fresh_overflow = false;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn prune_freed_slices_index<const FLAT: bool>(
    pages: &mut [Option<Page>],
    flat: &mut [u32],
    keys: &mut Vec<u32>,
    free_pages: &mut Vec<Box<[u32; PAGE_LEN]>>,
    fresh_keys: &mut Vec<u32>,
    fresh_overflow: &mut bool,
    nonempty: &mut u8,
    bloom: &mut [u64],
    freed: &[u32],
    ready: &[u32],
    live: &[bool],
    on_swap_remove: &mut dyn FnMut(usize),
) {
    if keys.is_empty() {
        fresh_keys.clear();
        *fresh_overflow = false;
        return;
    }
    let total_dead = freed.len() + ready.len();
    if !*fresh_overflow {
        if fresh_keys.is_empty() {
            return;
        }
        if fresh_keys.len() <= total_dead.min(keys.len()) {
            let mut fresh = std::mem::take(fresh_keys);
            for &k in &fresh {
                if !live[k as usize] {
                    if let Some(p) =
                        remove_key_index::<FLAT>(pages, flat, keys, free_pages, bloom, nonempty, k)
                    {
                        on_swap_remove(p);
                    }
                }
            }
            fresh.clear();
            *fresh_keys = fresh;
            return;
        }
    }
    if keys.len() <= total_dead {
        retain_live_index::<FLAT>(
            pages,
            flat,
            keys,
            free_pages,
            fresh_keys,
            fresh_overflow,
            nonempty,
            bloom,
            live,
            on_swap_remove,
        );
    } else {
        for slice in [freed, ready] {
            for &i in slice {
                if let Some(p) =
                    remove_key_index::<FLAT>(pages, flat, keys, free_pages, bloom, nonempty, i)
                {
                    on_swap_remove(p);
                }
            }
        }
        fresh_keys.clear();
        *fresh_overflow = false;
    }
}

impl<V, const FLAT: bool> SlotTable<V, FLAT> {
    /// Reserved bytes owned directly by the table (including allocated index
    /// pages, but excluding allocations owned inside each `V`).
    pub(crate) fn resident_bytes(&self) -> usize {
        self.pages
            .capacity()
            .saturating_mul(std::mem::size_of::<Option<Page>>())
            .saturating_add(
                self.vals
                    .capacity()
                    .saturating_mul(std::mem::size_of::<V>()),
            )
            .saturating_add(resident_bytes_index(
                &self.pages,
                &self.free_pages,
                self.keys.capacity(),
                self.flat.capacity(),
                self.fresh_keys.capacity(),
                self.bloom.capacity(),
            ))
    }

    /// [`Self::resident_bytes`] of a flat table without the walk: a flat
    /// table has no index pages, so its reserve is four capacities. For a
    /// caller that wants the growth of one insertion, to the byte, at the
    /// cost of the insertion (`Vm::private_fields_admit_growth`).
    #[cfg(feature = "instrument")]
    #[inline]
    pub(crate) fn flat_reserved_bytes(&self) -> usize {
        debug_assert!(FLAT && self.pages.is_empty() && self.free_pages.is_empty());
        self.vals
            .capacity()
            .saturating_mul(std::mem::size_of::<V>())
            .saturating_add(
                self.keys
                    .capacity()
                    .saturating_add(self.flat.capacity())
                    .saturating_add(self.fresh_keys.capacity())
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.bloom
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u64>()),
            )
    }

    #[inline]
    fn pos(&self, k: u32) -> Option<usize> {
        let p = if FLAT {
            *self.flat.get(k as usize)?
        } else {
            let page = self.pages.get((k >> PAGE_BITS) as usize)?.as_ref()?;
            page.pos[(k & PAGE_MASK) as usize]
        };
        if p == EMPTY {
            None
        } else {
            Some(p as usize)
        }
    }

    /// Point `k` at dense position `p`, allocating the page if needed. `k` must
    /// not already have an entry — callers either just pushed it or are fixing up
    /// the entry that `swap_remove` moved (whose page slot is already counted).
    #[inline(always)]
    fn flat_grow(&mut self, at: usize) {
        flat_grow_inner(&mut self.flat, &mut self.bloom, at);
    }

    #[inline]
    fn set_pos(&mut self, k: u32, p: u32) {
        if FLAT {
            let at = k as usize;
            if at >= self.flat.len() {
                self.flat_grow(at);
            }
            self.flat[at] = p;
            self.bloom[(k >> 10) as usize] |= 1u64 << ((k >> 4) & 63);
            return;
        }
        let pi = (k >> PAGE_BITS) as usize;
        if let Some(Some(page)) = self.pages.get_mut(pi) {
            let cell = &mut page.pos[(k & PAGE_MASK) as usize];
            if *cell == EMPTY {
                page.used += 1;
            }
            *cell = p;
            page.bloom |= 1u64 << ((k >> 4) & 63);
            return;
        }
        self.set_pos_alloc_page(pi, k, p);
    }

    /// [`Self::set_pos`] for a key guaranteed absent (`*cell == EMPTY`),
    /// avoiding a blocking load-compare-branch on cold 4 KiB `page.pos` lines.
    #[inline]
    fn set_pos_fresh(&mut self, k: u32, p: u32) {
        if FLAT {
            let at = k as usize;
            if at >= self.flat.len() {
                self.flat_grow(at);
            }
            debug_assert_eq!(self.flat[at], EMPTY);
            self.flat[at] = p;
            self.bloom[(k >> 10) as usize] |= 1u64 << ((k >> 4) & 63);
            return;
        }
        let pi = (k >> PAGE_BITS) as usize;
        if let Some(Some(page)) = self.pages.get_mut(pi) {
            let cell = &mut page.pos[(k & PAGE_MASK) as usize];
            debug_assert_eq!(*cell, EMPTY);
            page.used += 1;
            *cell = p;
            page.bloom |= 1u64 << ((k >> 4) & 63);
            return;
        }
        self.set_pos_alloc_page(pi, k, p);
    }

    #[inline(always)]
    fn set_pos_alloc_page(&mut self, pi: usize, k: u32, p: u32) {
        set_pos_alloc_page_inner(&mut self.pages, &mut self.free_pages, pi, k, p);
    }

    #[inline]
    fn clear_pos(&mut self, k: u32) {
        if FLAT {
            if let Some(cell) = self.flat.get_mut(k as usize) {
                *cell = EMPTY;
            }
            return;
        }
        clear_pos_paged(&mut self.pages, &mut self.free_pages, k);
    }

    #[inline]
    fn record_fresh(&mut self, k: u32) {
        if !self.fresh_overflow {
            if self.fresh_keys.len() < FRESH_KEY_MAX {
                self.fresh_keys.push(k);
            } else {
                overflow_fresh_keys(&mut self.fresh_keys, &mut self.fresh_overflow);
            }
        }
    }

    #[inline]
    fn push_new(&mut self, k: u32, v: V) -> usize {
        let p = self.vals.len();
        self.vals.push(v);
        self.keys.push(k);
        self.nonempty = 1;
        self.set_pos(k, p as u32);
        self.record_fresh(k);
        p
    }

    /// Drop the dense entry at `p` and repair the index for whatever `swap_remove`
    /// moved into its place. The caller has already cleared `p`'s own key.
    #[inline]
    fn unlink(&mut self, p: usize) -> V {
        let v = self.vals.swap_remove(p);
        unlink_key::<FLAT>(
            &mut self.keys,
            &mut self.pages,
            &mut self.flat,
            &mut self.bloom,
            &mut self.nonempty,
            p,
        );
        v
    }

    #[inline]
    pub(crate) fn get(&self, k: &u32) -> Option<&V> {
        self.pos(*k).map(|p| at!(self.vals, p))
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, k: &u32) -> Option<&mut V> {
        match self.pos(*k) {
            Some(p) => Some(at_mut!(self.vals, p)),
            None => None,
        }
    }

    /// [`Self::contains_key`] for a probe on a hot path that almost always
    /// misses: forced inline, where a size-first build leaves the hinted one
    /// as a call (6% of a loop of `push` in Lite, for a table no array of the
    /// loop is in).
    #[inline(always)]
    pub(crate) fn has(&self, k: u32) -> bool {
        if FLAT {
            return self.flat.get(k as usize).is_some_and(|&p| p != EMPTY);
        }
        match self.pages.get((k >> PAGE_BITS) as usize) {
            Some(Some(page)) => page.pos[(k & PAGE_MASK) as usize] != EMPTY,
            _ => false,
        }
    }

    /// Coarse 16-slot-bucket presence test for paged (`!FLAT`) tables without
    /// touching the `page.pos` heap allocation.
    #[inline(always)]
    pub(crate) fn has_page_bloom(&self, k: u32) -> bool {
        if FLAT {
            return self.has_coarse(k);
        }
        match self.pages.get((k >> PAGE_BITS) as usize) {
            Some(Some(page)) => {
                let hit = (page.bloom >> ((k >> 4) & 63)) & 1 != 0;
                if !hit {
                    debug_assert_eq!(page.pos[(k & PAGE_MASK) as usize], EMPTY);
                }
                hit
            }
            _ => false,
        }
    }

    /// Like [`Self::has`], but rejects sparse negative probes via the inline
    /// 16-slot-bucket `Page::bloom` bitmap before touching the `page.pos`
    /// heap buffer. Kept separate from [`Self::has`] so call-site feature
    /// gating does not inline a switch check across hundreds of callers.
    #[inline(always)]
    pub(crate) fn has_bloom(&self, k: u32) -> bool {
        if FLAT {
            return self.has_coarse(k)
                && self.flat.get(k as usize).is_some_and(|&p| p != EMPTY);
        }
        match self.pages.get((k >> PAGE_BITS) as usize) {
            Some(Some(page)) => {
                if (page.bloom >> ((k >> 4) & 63)) & 1 == 0 {
                    debug_assert_eq!(page.pos[(k & PAGE_MASK) as usize], EMPTY);
                    return false;
                }
                page.pos[(k & PAGE_MASK) as usize] != EMPTY
            }
            _ => false,
        }
    }

    /// Fast coarse 16-slot-bucket presence check for `FLAT` tables (zero false
    /// negatives; returns `true` unconditionally when `!FLAT`).
    #[inline(always)]
    pub(crate) fn has_coarse(&self, k: u32) -> bool {
        if !FLAT {
            return true;
        }
        self.bloom
            .get((k >> 10) as usize)
            .is_some_and(|w| (w >> ((k >> 4) & 63)) & 1 != 0)
    }

    #[inline]
    pub(crate) fn contains_key(&self, k: &u32) -> bool {
        self.pos(*k).is_some()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.vals.is_empty()
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.vals.len()
    }

    pub(crate) fn insert(&mut self, k: u32, v: V) -> Option<V> {
        match self.pos(k) {
            Some(p) => Some(std::mem::replace(&mut self.vals[p], v)),
            None => {
                self.push_new(k, v);
                None
            }
        }
    }

    /// Insert a key guaranteed absent (e.g. a brand-new heap slot), skipping
    /// the presence probe that [`Self::insert`] performs before appending.
    #[inline]
    pub(crate) fn insert_fresh(&mut self, k: u32, v: V) {
        debug_assert!(!self.contains_key(&k));
        if crate::vm::slot_table_fresh_store_enabled() {
            let p = self.vals.len();
            self.vals.push(v);
            self.keys.push(k);
            self.nonempty = 1;
            self.set_pos_fresh(k, p as u32);
            self.record_fresh(k);
        } else {
            self.push_new(k, v);
        }
    }

    #[inline(never)]
    pub(crate) fn remove(&mut self, k: &u32) -> Option<V> {
        let p = remove_key_index::<FLAT>(
            &mut self.pages,
            &mut self.flat,
            &mut self.keys,
            &mut self.free_pages,
            &mut self.bloom,
            &mut self.nonempty,
            *k,
        )?;
        Some(self.vals.swap_remove(p))
    }

    #[inline]
    pub(crate) fn entry(&mut self, k: u32) -> Entry<'_, V, FLAT> {
        let pos = self.pos(k);
        Entry {
            table: self,
            key: k,
            pos,
        }
    }

    /// Dense walk of the live values. Order is unspecified (see the module note).
    #[inline]
    pub(crate) fn values(&self) -> std::slice::Iter<'_, V> {
        self.vals.iter()
    }

    #[allow(dead_code)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &V)> {
        self.keys.iter().copied().zip(self.vals.iter())
    }

    /// `HashMap::retain`'s signature, over the dense array. The GC's prune is the
    /// only caller, and this is the half of the win the ablation measured: a walk
    /// of the live entries rather than of a capacity that a burst inflated and
    /// nothing ever shrinks.
    pub(crate) fn retain<F: FnMut(&u32, &mut V) -> bool>(&mut self, f: F) {
        self.retain_with_drop(f, drop);
    }

    #[inline]
    fn finish_retain(&mut self) {
        if FLAT {
            rebuild_bloom_flat(&mut self.bloom, &self.keys);
        } else {
            rebuild_bloom_paged(&mut self.pages, &self.keys);
        }
        self.fresh_keys.clear();
        self.fresh_overflow = false;
    }

    /// Keep entries whose slot key `k` has `live[k as usize] == true`. Shared
    /// between major-GC `retain_marked` and minor-GC `prune_freed_slices` so
    /// each `(V, FLAT)` instantiates only one live-bitmap retain loop.
    #[inline]
    pub(crate) fn retain_live(&mut self, live: &[bool]) {
        self.retain_live_with_drop(live, drop);
    }

    #[inline]
    pub(crate) fn retain_live_with_drop<D: FnMut(V)>(&mut self, live: &[bool], mut on_drop: D) {
        self.retain_live_dyn(live, &mut on_drop);
    }

    #[inline(never)]
    fn retain_live_dyn(&mut self, live: &[bool], on_drop: &mut dyn FnMut(V)) {
        let vals = &mut self.vals;
        retain_live_index::<FLAT>(
            &mut self.pages,
            &mut self.flat,
            &mut self.keys,
            &mut self.free_pages,
            &mut self.fresh_keys,
            &mut self.fresh_overflow,
            &mut self.nonempty,
            &mut self.bloom,
            live,
            &mut |i| on_drop(vals.swap_remove(i)),
        );
    }

    pub(crate) fn retain_with_drop<F: FnMut(&u32, &mut V) -> bool, D: FnMut(V)>(
        &mut self,
        mut f: F,
        mut on_drop: D,
    ) {
        let mut i = 0;
        while i < self.vals.len() {
            if f(&self.keys[i], &mut self.vals[i]) {
                i += 1;
            } else {
                let k = self.keys[i];
                self.clear_pos(k);
                on_drop(self.unlink(i));
            }
        }
        self.finish_retain();
    }

    /// Keys inserted since the last collection's prune, or `None` on overflow.
    #[inline]
    pub(crate) fn fresh_keys(&self) -> Option<&[u32]> {
        (!self.fresh_overflow).then_some(self.fresh_keys.as_slice())
    }

    /// Reset the epoch-fresh key log after a collection with zero deaths.
    #[inline]
    pub(crate) fn clear_fresh_keys(&mut self) {
        self.fresh_keys.clear();
        self.fresh_overflow = false;
    }

    /// Minor-GC prune for both `freed` and `ready` dead young slices.
    /// `live[k]` is `false` for every slot in `freed` and `ready` and `true`
    /// for every live/old slot.
    pub(crate) fn prune_freed_slices(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.prune_freed_slices_with_drop(freed, ready, live, drop);
    }

    #[inline]
    pub(crate) fn prune_freed_slices_with_drop<D: FnMut(V)>(
        &mut self,
        freed: &[u32],
        ready: &[u32],
        live: &[bool],
        mut on_drop: D,
    ) {
        self.prune_freed_slices_dyn(freed, ready, live, &mut on_drop);
    }

    #[inline(never)]
    fn prune_freed_slices_dyn(
        &mut self,
        freed: &[u32],
        ready: &[u32],
        live: &[bool],
        on_drop: &mut dyn FnMut(V),
    ) {
        let vals = &mut self.vals;
        prune_freed_slices_index::<FLAT>(
            &mut self.pages,
            &mut self.flat,
            &mut self.keys,
            &mut self.free_pages,
            &mut self.fresh_keys,
            &mut self.fresh_overflow,
            &mut self.nonempty,
            &mut self.bloom,
            freed,
            ready,
            live,
            &mut |p| on_drop(vals.swap_remove(p)),
        );
    }
}

/// `Vm::fn_props` and `Vm::arr_props`: a [`SlotTable`] of property maps that
/// also logs which holders' maps have been handed out for writing since the
/// last collection's root walk ([`Self::touched`]).
///
/// The values of these maps are roots, and a minor collection walked every
/// map of both tables to root them. Only a map written since the last
/// collection can hold a young value: every value stored before that was
/// rooted by that collection's walk, survived it and was promoted. And the
/// tables keep an entry for every old holder, live or not, until a major
/// collection prunes them: a program that gives each of its arrays one named
/// property (a DOM's node lists) had tens of thousands of maps here, all of
/// them old, walked at every minor.
///
/// A value reaches a map only through a `&mut` to it, and the three ways to
/// one (`get_mut`, `insert`, `entry`) log the holder. Reads go to the table
/// itself (`Deref`); there is no `DerefMut`, so a new way to write has to be
/// added here.
#[derive(Default)]
pub(crate) struct PropsTable {
    table: SlotTable<crate::heap::ObjMap>,
    /// The holders logged since [`Self::clear_touched`], a run of one holder
    /// kept once.
    touched: Vec<u32>,
    /// The log stopped at [`TOUCHED_MAX`]: the next minor walks every map.
    touched_overflow: bool,
}

/// Longest [`PropsTable::touched`] log kept before a minor walks the whole
/// table instead.
const TOUCHED_MAX: usize = 1 << 16;

impl std::ops::Deref for PropsTable {
    type Target = SlotTable<crate::heap::ObjMap>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.table
    }
}

impl PropsTable {
    #[inline]
    fn note(&mut self, k: u32) {
        if self.touched_overflow || self.touched.last() == Some(&k) {
            return;
        }
        if self.touched.len() < TOUCHED_MAX {
            self.touched.push(k);
        } else {
            self.touched_overflow = true;
            self.touched = Vec::new();
        }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, k: &u32) -> Option<&mut crate::heap::ObjMap> {
        let found = self.table.get_mut(k)?;
        let key = *k;
        if !self.touched_overflow && self.touched.last() != Some(&key) {
            if self.touched.len() < TOUCHED_MAX {
                self.touched.push(key);
            } else {
                self.touched_overflow = true;
                self.touched = Vec::new();
            }
        }
        Some(found)
    }

    #[inline]
    fn drop_side_map(#[allow(unused_mut)] mut m: crate::heap::ObjMap) {
        #[cfg(not(feature = "safe-sandbox"))]
        m.strip_slab();
        drop(m);
    }

    pub(crate) fn insert(&mut self, k: u32, v: crate::heap::ObjMap) {
        self.note(k);
        if let Some(old) = self.table.insert(k, v) {
            Self::drop_side_map(old);
        }
    }

    #[inline]
    pub(crate) fn insert_fresh(&mut self, k: u32, v: crate::heap::ObjMap) {
        self.note(k);
        self.table.insert_fresh(k, v);
    }

    #[inline]
    pub(crate) fn entry(&mut self, k: u32) -> Entry<'_, crate::heap::ObjMap> {
        self.note(k);
        self.table.entry(k)
    }

    pub(crate) fn remove(&mut self, k: &u32) -> Option<crate::heap::ObjMap> {
        self.table.remove(k)
    }

    /// Keep the entries whose holder `keep` accepts: the collector's prunes,
    /// which only take entries away (and so see the holder, not its map).
    #[allow(dead_code)]
    pub(crate) fn retain<F: FnMut(&u32) -> bool>(&mut self, mut keep: F) {
        self.table
            .retain_with_drop(|k, _| keep(k), Self::drop_side_map);
    }

    /// Keep entries whose holder slot is marked live.
    pub(crate) fn retain_live(&mut self, live: &[bool]) {
        self.table.retain_live_with_drop(live, Self::drop_side_map);
    }

    pub(crate) fn prune_freed_slices(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        self.table
            .prune_freed_slices_with_drop(freed, ready, live, Self::drop_side_map);
    }

    /// The holders whose maps may have been written since
    /// [`Self::clear_touched`], or `None` when that log overflowed and every
    /// map must be walked.
    #[inline]
    pub(crate) fn touched(&self) -> Option<&[u32]> {
        (!self.touched_overflow).then_some(self.touched.as_slice())
    }

    /// Start a new log: a collection's root walk has just rooted every value
    /// of every map it had to.
    #[inline]
    pub(crate) fn clear_touched(&mut self) {
        self.touched.clear();
        self.touched_overflow = false;
    }
}

/// `HashMap::entry`'s shape, restricted to the two forms the VM uses:
/// `.entry(idx).or_insert_with(ObjMap::new_side_table)` and one `.or_default()`.
pub(crate) struct Entry<'a, V, const FLAT: bool = false> {
    table: &'a mut SlotTable<V, FLAT>,
    key: u32,
    pos: Option<usize>,
}

impl<'a, V, const FLAT: bool> Entry<'a, V, FLAT> {
    #[inline]
    pub(crate) fn or_insert_with<F: FnOnce() -> V>(self, f: F) -> &'a mut V {
        let p = match self.pos {
            Some(p) => p,
            None => {
                let v = f();
                self.table.push_new(self.key, v)
            }
        };
        &mut self.table.vals[p]
    }
}

impl<'a, V: Default, const FLAT: bool> Entry<'a, V, FLAT> {
    #[inline]
    pub(crate) fn or_default(self) -> &'a mut V {
        self.or_insert_with(V::default)
    }
}

/// A set of heap slots: one bit a slot.
///
/// For a side table that only records membership. Slots are small and dense,
/// so the set costs an eighth of a byte for each slot up to the highest it
/// has held, a test is one load, and nothing is hashed. Unlike a
/// [`SlotTable`] it has no index pages, so its first entry costs a few
/// hundred bytes rather than a page. The surface is the subset of
/// `HashSet<u32>`'s that the VM uses.
#[derive(Default)]
pub(crate) struct SlotSet {
    words: Vec<u64>,
    pub(crate) len: usize,
    fresh: [u32; SLOT_SET_FRESH_CAP],
    fresh_len: u8,
}

impl SlotSet {
    /// Reserved bytes owned by the set.
    pub(crate) fn resident_bytes(&self) -> usize {
        self.words
            .capacity()
            .saturating_mul(std::mem::size_of::<u64>())
    }

    #[inline]
    pub(crate) fn contains(&self, k: &u32) -> bool {
        self.words
            .get((*k >> 6) as usize)
            .is_some_and(|word| word >> (*k & 63) & 1 != 0)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[allow(dead_code)] // `HashSet`-compatible surface; read by the tests.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Add `k`; whether it was absent.
    pub(crate) fn insert(&mut self, k: u32) -> bool {
        let at = (k >> 6) as usize;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        let bit = 1u64 << (k & 63);
        let added = self.words[at] & bit == 0;
        self.words[at] |= bit;
        if added {
            self.len += 1;
            if self.fresh_len != SLOT_SET_FRESH_OVERFLOW {
                let n = self.fresh_len as usize;
                if n < SLOT_SET_FRESH_CAP {
                    self.fresh[n] = k;
                    self.fresh_len = (n + 1) as u8;
                } else {
                    self.fresh_len = SLOT_SET_FRESH_OVERFLOW;
                }
            }
        }
        added
    }

    /// Remove `k`; whether it was present.
    pub(crate) fn remove(&mut self, k: &u32) -> bool {
        let bit = 1u64 << (*k & 63);
        match self.words.get_mut((*k >> 6) as usize) {
            Some(word) if *word & bit != 0 => {
                *word &= !bit;
                self.len -= 1;
                true
            }
            _ => false,
        }
    }

    /// Keep the slots `keep` answers true for.
    pub(crate) fn retain<F: FnMut(&u32) -> bool>(&mut self, mut keep: F) {
        self.fresh_len = 0;
        if self.len == 0 {
            return;
        }
        for (at, word) in self.words.iter_mut().enumerate() {
            let mut left = *word;
            while left != 0 {
                let low = left.trailing_zeros();
                left &= left - 1;
                if !keep(&((at as u32) << 6 | low)) {
                    *word &= !(1u64 << low);
                    self.len -= 1;
                }
            }
        }
    }

    /// Minor-GC prune for both `freed` and `ready` dead young slices.
    pub(crate) fn prune_freed_slices(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        if self.len == 0 {
            self.fresh_len = 0;
            return;
        }
        let total_dead = freed.len() + ready.len();
        if self.fresh_len != SLOT_SET_FRESH_OVERFLOW {
            let n = self.fresh_len as usize;
            if n == 0 {
                return;
            }
            if n <= total_dead {
                let fresh = self.fresh;
                for &k in &fresh[..n] {
                    if !live[k as usize] {
                        self.remove(&k);
                    }
                }
                self.fresh_len = 0;
                return;
            }
        }
        if self.words.len() / 4 + self.len <= total_dead {
            self.retain(|&k| live[k as usize]);
        } else {
            for slice in [freed, ready] {
                for i in slice {
                    self.remove(i);
                }
            }
            self.fresh_len = 0;
        }
    }
}

/// `Vm::proto_of`: each object's [[Prototype]] when it is not the default, by
/// heap slot. One flat array: it is read at every prototype-chain hop, where
/// a paged index and a dense table cost five loads for an entry, and written
/// once per `new F()` object. Sized to the highest slot that ever had an
/// entry, eight bytes each.
///
/// Every way an entry comes or goes runs through `insert` or the collector's
/// two prunes (`SlotKeyed`); nothing hands out a `&mut` to a value.
#[derive(Default)]
pub(crate) struct ProtoTable {
    /// Per slot, `vals[k]` is its entry's value, or [`ProtoTable::NO_ENTRY_BITS`]
    /// (the double `+0.0`, which no [[Prototype]] is) for none. One
    /// store to add an entry and one to drop it: the table has one for every
    /// `new F()` object, and adding and removing them was a tenth of what
    /// such an object cost.
    vals: Vec<crate::value::Value>,
    /// `vals`'s base and length, for compiled code to store an instance's
    /// entry (`emit_new_lane`).
    #[cfg(jit_native)]
    pub(crate) raw: u64,
    #[cfg(jit_native)]
    pub(crate) raw_len: u64,
    /// Entries in `vals`.
    pub(crate) count: usize,
    /// Entries accounted for through `ProtoTable::insert`. If JIT `emit_new_lane`
    /// wrote directly into `vals` and incremented `count` this epoch, `count !=
    /// rust_count`, telling `prune_freed_slices` to walk `freed`/`ready`.
    rust_count: usize,
    /// Keys newly inserted via `ProtoTable::insert` since the last prune.
    fresh_keys: Vec<u32>,
    fresh_keys_overflow: bool,
    /// The heap prototypes stored since the last collection's root walk
    /// ([`Self::clear_fresh`]), in store order, a run of one value kept once:
    /// the only values a minor collection has to root. Every value stored
    /// before that walk was rooted by it, survived and was promoted, and
    /// `insert` is the one way a value changes.
    fresh: Vec<u32>,
    /// The log stopped at [`FRESH_MAX`] (a loop re-prototyping old objects
    /// without allocating): the next minor walks the whole table instead.
    fresh_overflow: bool,
    /// Coarse 1-bit-per-16-slot presence bitmap parallel to `vals` (word
    /// `k >> 10`, bit `(k >> 4) & 63`). Sized whenever `vals` grows so JIT
    /// `emit_new_instance` can set bits directly via `bloom_raw`.
    bloom: Vec<u64>,
    #[cfg(jit_native)]
    pub(crate) bloom_raw: u64,
}

/// Longest [`ProtoTable::fresh`] log kept (4 MB) before a minor walks the
/// whole table instead.
const FRESH_MAX: usize = 1 << 20;

impl ProtoTable {
    pub(crate) const NONE: u32 = 0;
    pub(crate) const NON_HEAP: u32 = 1;
    pub(crate) const HEAP_BASE: u32 = 2;
    const NO_ENTRY_BITS: u64 = 0;

    /// Slot `k`'s link: `NONE`, `NON_HEAP`, or `HEAP_BASE` plus the index.
    #[inline(always)]
    pub(crate) fn link(&self, k: u32) -> u32 {
        match self.vals.get(k as usize) {
            Some(v) if v.is_heap() => v.heap_index() + Self::HEAP_BASE,
            Some(v) if v.bits() != Self::NO_ENTRY_BITS => Self::NON_HEAP,
            _ => Self::NONE,
        }
    }

    /// Slot `k`'s entry as stored: its [[Prototype]] value's bits, or 0 for
    /// none. One load and no branch on the kind, for a caller that compares
    /// it with the value it expects (`Vm::ic_proto_stamped`).
    #[inline(always)]
    #[cfg_attr(not(all(feature = "jit", not(feature = "safe-sandbox"))), allow(dead_code))]
    pub(crate) fn raw_bits(&self, k: u32) -> u64 {
        match self.vals.get(k as usize) {
            Some(v) => v.bits(),
            None => Self::NO_ENTRY_BITS,
        }
    }

    /// Fast coarse 16-slot-bucket presence check (zero false negatives when
    /// `emit_new_instance` maintains `bloom_raw`, i.e. while
    /// `gc_trace_side_bloom_enabled()` is on).
    #[inline(always)]
    pub(crate) fn has_coarse(&self, k: u32) -> bool {
        self.bloom
            .get((k >> 10) as usize)
            .is_some_and(|w| (w >> ((k >> 4) & 63)) & 1 != 0)
    }

    /// Exact presence check pre-filtered by the L1D-resident 16-slot coarse
    /// bloom bitmap (requires `gc_trace_side_bloom_enabled()`).
    #[inline(always)]
    pub(crate) fn has_bloom(&self, k: u32) -> bool {
        let hit = self.has_coarse(k) && self.has(k);
        debug_assert_eq!(hit, self.has(k), "ProtoTable bloom false negative at slot {k}");
        hit
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        (self.vals.capacity().saturating_mul(std::mem::size_of::<crate::value::Value>()))
            .saturating_add(self.fresh.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.fresh_keys.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.bloom.capacity().saturating_mul(std::mem::size_of::<u64>()))
    }

    #[inline]
    pub(crate) fn get(&self, k: &u32) -> Option<&crate::value::Value> {
        self.vals.get(*k as usize).filter(|v| v.bits() != Self::NO_ENTRY_BITS)
    }

    /// [`Self::get`] by value.
    #[inline]
    pub(crate) fn get_copied(&self, k: u32) -> Option<crate::value::Value> {
        self.get(&k).copied()
    }

    #[inline(always)]
    pub(crate) fn has(&self, k: u32) -> bool {
        self.get(&k).is_some()
    }

    #[inline]
    pub(crate) fn contains_key(&self, k: &u32) -> bool {
        self.has(*k)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub(crate) fn insert(&mut self, k: u32, v: crate::value::Value) -> Option<crate::value::Value> {
        let at = k as usize;
        if at >= self.vals.len() {
            // Amortized: a table with an entry per object would otherwise
            // move at every doubling of nothing but `resize`'s own growth.
            self.vals.resize(at + 1, crate::value::Value::from_bits(Self::NO_ENTRY_BITS));
            let want_bloom = (self.vals.len() + 1023) >> 10;
            if want_bloom > self.bloom.len() {
                self.bloom.resize(want_bloom, 0);
            }
            #[cfg(jit_native)]
            {
                self.raw = self.vals.as_ptr() as u64;
                self.raw_len = self.vals.len() as u64;
                self.bloom_raw = self.bloom.as_ptr() as u64;
            }
        }
        if v.is_heap() && !self.fresh_overflow && self.fresh.last() != Some(&v.heap_index()) {
            if self.fresh.len() < FRESH_MAX {
                self.fresh.push(v.heap_index());
            } else {
                self.fresh_overflow = true;
                self.fresh = Vec::new();
            }
        }
        self.bloom[(k >> 10) as usize] |= 1u64 << ((k >> 4) & 63);
        let old = std::mem::replace(&mut self.vals[at], v);
        if old.bits() == Self::NO_ENTRY_BITS {
            self.count += 1;
            self.rust_count += 1;
            if !self.fresh_keys_overflow {
                if self.fresh_keys.len() < FRESH_KEY_MAX {
                    self.fresh_keys.push(k);
                } else {
                    self.fresh_keys_overflow = true;
                    self.fresh_keys = Vec::new();
                }
            }
            return None;
        }
        Some(old)
    }

    /// Root `proto` in the next minor collection, as an [`Self::insert`] of it
    /// does. Compiled code that makes instances of it stores their entries
    /// itself: from here on `proto` is one the collector knows, or old.
    #[cfg(jit_native)]
    pub(crate) fn note_fresh(&mut self, proto: u32) {
        if !self.fresh_overflow && !self.fresh.contains(&proto) {
            if self.fresh.len() < FRESH_MAX {
                self.fresh.push(proto);
            } else {
                self.fresh_overflow = true;
                self.fresh = Vec::new();
            }
        }
    }

    /// The heap prototypes stored since [`Self::clear_fresh`], or `None` when
    /// that log overflowed and the whole table must be walked.
    #[inline]
    pub(crate) fn fresh(&self) -> Option<&[u32]> {
        (!self.fresh_overflow).then_some(self.fresh.as_slice())
    }

    /// Start a new log: a collection's root walk has just rooted every value.
    #[inline]
    pub(crate) fn clear_fresh(&mut self) {
        self.fresh.clear();
        self.fresh_overflow = false;
    }

    /// Walk of live `(slot, proto)` pairs.
    #[inline]
    pub(crate) fn iter_live(&self) -> impl Iterator<Item = (u32, crate::value::Value)> + '_ {
        self.vals
            .iter()
            .enumerate()
            .filter_map(|(k, &v)| (v.bits() != Self::NO_ENTRY_BITS).then_some((k as u32, v)))
    }

    /// Keep the entries of the slots `keep` answers true for.
    pub(crate) fn retain<F: FnMut(&u32) -> bool>(&mut self, mut keep: F) {
        self.bloom.fill(0);
        for (k, v) in self.vals.iter_mut().enumerate() {
            if v.bits() != Self::NO_ENTRY_BITS {
                if keep(&(k as u32)) {
                    self.bloom[k >> 10] |= 1u64 << ((k >> 4) & 63);
                } else {
                    *v = crate::value::Value::from_bits(Self::NO_ENTRY_BITS);
                    self.count -= 1;
                }
            }
        }
        self.rust_count = self.count;
        self.fresh_keys.clear();
        self.fresh_keys_overflow = false;
    }

    /// Drop `k`'s entry, if any (the collector's prune of a freed slot).
    #[inline]
    pub(crate) fn forget(&mut self, k: u32) {
        if let Some(v) = self.vals.get_mut(k as usize) {
            if v.bits() != Self::NO_ENTRY_BITS {
                *v = crate::value::Value::from_bits(Self::NO_ENTRY_BITS);
                self.count -= 1;
            }
        }
    }

    /// Minor-GC prune for both `freed` and `ready` dead young slices.
    pub(crate) fn prune_freed_slices(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        if self.count == 0 {
            self.rust_count = 0;
            self.fresh_keys.clear();
            self.fresh_keys_overflow = false;
            self.bloom.fill(0);
            return;
        }
        let total_dead = freed.len() + ready.len();
        if self.count == self.rust_count && !self.fresh_keys_overflow {
            if self.fresh_keys.is_empty() {
                return;
            }
            if self.fresh_keys.len() <= total_dead {
                let mut fresh = std::mem::take(&mut self.fresh_keys);
                for &k in &fresh {
                    if !live[k as usize] {
                        self.forget(k);
                    }
                }
                fresh.clear();
                self.fresh_keys = fresh;
                self.rust_count = self.count;
                if self.count == 0 {
                    self.bloom.fill(0);
                }
                return;
            }
        }
        const PREFETCH_AHEAD: usize = 16;
        let vlen = self.vals.len();
        let vptr = self.vals.as_ptr();
        for slice in [freed, ready] {
            for (j, &i) in slice.iter().enumerate() {
                if j + PREFETCH_AHEAD < slice.len() {
                    let a = slice[j + PREFETCH_AHEAD] as usize;
                    if a < vlen {
                        crate::heap::prefetch_line(vptr.wrapping_add(a));
                    }
                }
                self.forget(i);
            }
        }
        self.fresh_keys.clear();
        self.fresh_keys_overflow = false;
        self.rust_count = self.count;
        if self.count == 0 {
            self.bloom.fill(0);
        }
    }
}

/// Thin wrapper around `FxHashMap<K, V>` that tracks whether any insertion
/// happened since the last GC prune (`has_young`). When `!has_young`, every
/// key/value in the map survived at least one collection and is old, so a
/// minor GC skips scanning the table in O(1).
pub(crate) struct YoungTrackMap<K, V> {
    map: rustc_hash::FxHashMap<K, V>,
    has_young: bool,
}

impl<K, V> Default for YoungTrackMap<K, V> {
    fn default() -> Self {
        Self {
            map: rustc_hash::FxHashMap::default(),
            has_young: false,
        }
    }
}

impl<K, V> std::ops::Deref for YoungTrackMap<K, V> {
    type Target = rustc_hash::FxHashMap<K, V>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl<K: Eq + std::hash::Hash, V> YoungTrackMap<K, V> {
    #[inline]
    pub(crate) fn insert(&mut self, k: K, v: V) -> Option<V> {
        self.has_young = true;
        self.map.insert(k, v)
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn entry(&mut self, k: K) -> std::collections::hash_map::Entry<'_, K, V> {
        self.has_young = true;
        self.map.entry(k)
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn get_mut(&mut self, k: &K) -> Option<&mut V> {
        self.map.get_mut(k)
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn remove(&mut self, k: &K) -> Option<V> {
        if self.map.is_empty() {
            return None;
        }
        self.map.remove(k)
    }

    #[inline]
    pub(crate) fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, f: F) {
        self.map.retain(f);
        self.has_young = false;
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn has_young(&self) -> bool {
        self.has_young
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn clear_young(&mut self) {
        self.has_young = false;
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.has_young = false;
    }
}

impl<'a, K, V> IntoIterator for &'a YoungTrackMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::collections::hash_map::Iter<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl<V> YoungTrackMap<u32, V> {
    #[inline]
    pub(crate) fn prune_freed_slices(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        if !self.has_young {
            return;
        }
        self.has_young = false;
        crate::vm::gc::SlotKeyed::prune_freed_both(&mut self.map, freed, ready, live);
    }
}

/// Thin wrapper around `FxHashSet<u32>` with `has_young` epoch tracking so
/// minor GC skips untouched startup sets in O(1).
#[derive(Default)]
pub(crate) struct YoungTrackSet {
    set: rustc_hash::FxHashSet<u32>,
    has_young: bool,
}

impl std::ops::Deref for YoungTrackSet {
    type Target = rustc_hash::FxHashSet<u32>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.set
    }
}

impl<'a> IntoIterator for &'a YoungTrackSet {
    type Item = &'a u32;
    type IntoIter = std::collections::hash_set::Iter<'a, u32>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.set.iter()
    }
}

impl YoungTrackSet {
    #[inline]
    pub(crate) fn insert(&mut self, k: u32) -> bool {
        self.has_young = true;
        self.set.insert(k)
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn remove(&mut self, k: &u32) -> bool {
        self.set.remove(k)
    }

    #[inline]
    pub(crate) fn retain<F: FnMut(&u32) -> bool>(&mut self, f: F) {
        self.set.retain(f);
        self.has_young = false;
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn has_young(&self) -> bool {
        self.has_young
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn clear(&mut self) {
        self.set.clear();
        self.has_young = false;
    }

    #[inline]
    pub(crate) fn prune_freed_slices(&mut self, freed: &[u32], ready: &[u32], live: &[bool]) {
        if !self.has_young {
            return;
        }
        self.has_young = false;
        crate::vm::gc::SlotKeyed::prune_freed_both(&mut self.set, freed, ready, live);
    }
}

#[cfg(test)]
mod proto_table_tests {
    use super::ProtoTable;
    use crate::value::Value;

    #[test]
    fn the_fresh_log_holds_the_heap_values_stored_since_it_was_cleared() {
        let mut t = ProtoTable::default();
        assert_eq!(t.fresh(), Some(&[][..]));
        t.insert(5, Value::heap(9));
        t.insert(6, Value::NULL);
        t.insert(5, Value::heap(11));
        assert_eq!(t.fresh(), Some(&[9, 11][..]), "heap values only, in store order");
        t.insert(8, Value::heap(11));
        assert_eq!(t.fresh(), Some(&[9, 11][..]), "a run of one value is logged once");
        t.clear_fresh();
        assert_eq!(t.fresh(), Some(&[][..]));
        t.insert(7, Value::heap(3));
        assert_eq!(t.fresh(), Some(&[3][..]));
        t.fresh_overflow = true;
        assert_eq!(t.fresh(), None, "an overflowed log asks for the whole table");
        t.clear_fresh();
        assert_eq!(t.fresh(), Some(&[][..]));
    }

    #[test]
    fn the_link_copy_follows_every_change() {
        let mut t = ProtoTable::default();
        assert!(t.is_empty() && !t.has(5) && t.get(&5).is_none());
        assert_eq!(t.link(4_000_000_000), ProtoTable::NONE);
        assert!(t.insert(5, Value::heap(9)).is_none());
        assert!(t.insert(70_000, Value::NULL).is_none());
        assert_eq!(t.link(5), 9 + ProtoTable::HEAP_BASE);
        assert_eq!(t.link(70_000), ProtoTable::NON_HEAP);
        assert_eq!(t.get(&5), Some(&Value::heap(9)));
        assert_eq!(t.get_copied(5), Some(Value::heap(9)));
        assert_eq!(t.get_copied(70_000), Some(Value::NULL));
        assert_eq!(t.get_copied(6), None);
        assert_eq!(t.insert(5, Value::heap(0)), Some(Value::heap(9)));
        assert_eq!(t.get_copied(5), Some(Value::heap(0)));
        assert_eq!(t.link(5), ProtoTable::HEAP_BASE);
        assert!(t.has(5) && t.contains_key(&70_000) && !t.has(6));
        t.retain(|&k| k != 5);
        assert!(!t.has(5) && t.get(&5).is_none() && t.has(70_000));
        t.forget(70_000);
        t.forget(70_000);
        assert!(t.is_empty() && !t.has(70_000));
    }
}

#[cfg(test)]
mod slot_set_tests {
    use super::SlotSet;
    use std::collections::HashSet;

    #[test]
    fn a_slot_set_is_a_set() {
        let mut set = SlotSet::default();
        assert!(set.is_empty());
        assert!(!set.contains(&0));
        assert!(!set.contains(&4_000_000_000));
        assert!(!set.remove(&7));
        assert!(set.insert(7));
        assert!(!set.insert(7));
        assert!(set.insert(0));
        assert!(set.insert(63));
        assert!(set.insert(64));
        assert!(set.insert(100_000));
        assert_eq!(set.len(), 5);
        for k in [0, 7, 63, 64, 100_000] {
            assert!(set.contains(&k), "{k}");
        }
        for k in [1, 6, 8, 62, 65, 99_999, 100_001] {
            assert!(!set.contains(&k), "{k}");
        }
        assert!(set.remove(&63));
        assert!(!set.remove(&63));
        assert!(!set.contains(&63));
        set.retain(|&k| k != 0 && k != 100_000);
        assert_eq!(set.len(), 2);
        assert!(set.contains(&7) && set.contains(&64));
        set.retain(|_| false);
        assert!(set.is_empty());
        assert!(!set.contains(&7));
    }

    #[test]
    fn a_slot_set_agrees_with_a_hash_set_and_stays_small() {
        let mut set = SlotSet::default();
        let mut model = HashSet::new();
        let mut state = 0x9E37_79B9u32;
        for round in 0..20_000u32 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let k = (state >> 8) % 5_000;
            match round % 3 {
                0 | 1 => assert_eq!(set.insert(k), model.insert(k)),
                _ => assert_eq!(set.remove(&k), model.remove(&k)),
            }
            if round % 997 == 0 {
                set.retain(|k| k % 7 != 3);
                model.retain(|k| k % 7 != 3);
            }
            assert_eq!(set.len(), model.len());
        }
        for k in 0..5_100 {
            assert_eq!(set.contains(&k), model.contains(&k), "{k}");
        }
        // A bit a slot: five thousand slots are well under a kilobyte, where
        // one page of a paged index is four.
        assert!(set.resident_bytes() <= 1024, "{}", set.resident_bytes());
        let mut one = SlotSet::default();
        one.insert(3_000);
        assert!(one.resident_bytes() <= 1024, "{}", one.resident_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn basic_get_insert_remove() {
        let mut t: SlotTable<u32> = SlotTable::default();
        assert!(t.is_empty());
        assert_eq!(t.get(&0), None);
        assert_eq!(t.get(&999_999), None);
        assert_eq!(t.insert(5, 50), None);
        assert_eq!(t.insert(5, 51), Some(50));
        assert_eq!(t.get(&5), Some(&51));
        assert!(t.contains_key(&5));
        assert!(!t.contains_key(&6));
        assert_eq!(t.len(), 1);
        assert_eq!(t.remove(&5), Some(51));
        assert_eq!(t.remove(&5), None);
        assert!(t.is_empty());
    }

    /// An index entry past the dense values is a broken table: both kinds of
    /// build stop there rather than answer "absent", and the native message
    /// keeps the index and the length.
    #[test]
    fn a_dense_position_past_the_end_traps() {
        for mutable in [false, true] {
            let mut t: SlotTable<u32> = SlotTable::default();
            t.insert(5, 50);
            t.vals.clear();
            let trap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if mutable {
                    t.get_mut(&5).is_some()
                } else {
                    t.get(&5).is_some()
                }
            }))
            .unwrap_err();
            let message = trap
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| trap.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap();
            #[cfg(feature = "safe-sandbox")]
            assert_eq!(message, "engine index out of range");
            #[cfg(not(feature = "safe-sandbox"))]
            assert!(message.contains("len is 0 but the index is 0"), "{message}");
        }
    }

    #[test]
    fn paged_bloom_survives_boundary_removal_and_reuse() {
        let mut t: SlotTable<u32> = SlotTable::default();
        let keys = [511, 512, 1023, 1024];
        for k in keys {
            t.insert(k, k);
        }
        t.retain(|&k, _| k != 512 && k != 1023);
        for k in keys {
            assert_eq!(t.has_bloom(k), k == 511 || k == 1024);
        }
        for k in [512, 1023] {
            t.insert(k, k);
        }
        for k in keys {
            assert!(t.has_page_bloom(k) && t.has_bloom(k));
            assert_eq!(t.get(&k), Some(&k));
        }
    }

    #[test]
    fn entry_or_insert_with() {
        let mut t: SlotTable<Vec<u32>> = SlotTable::default();
        t.entry(3).or_insert_with(Vec::new).push(1);
        t.entry(3).or_insert_with(Vec::new).push(2);
        assert_eq!(t.get(&3), Some(&vec![1, 2]));
        assert_eq!(t.len(), 1);
    }

    /// A page must be released when its last entry goes, or a program that
    /// touches one slot per page retains the whole index forever.
    #[test]
    fn pages_are_released_when_empty() {
        let mut t: SlotTable<u32> = SlotTable::default();
        for i in 0..64u32 {
            t.insert(i * PAGE_LEN as u32, i);
        }
        assert_eq!(t.pages.iter().filter(|p| p.is_some()).count(), 64);
        for i in 0..64u32 {
            t.remove(&(i * PAGE_LEN as u32));
        }
        assert_eq!(t.pages.iter().filter(|p| p.is_some()).count(), 0);
        assert!(t.is_empty());
        // and it still works afterwards
        t.insert(7, 7);
        assert_eq!(t.get(&7), Some(&7));
    }

    #[test]
    fn retain_matches_hashmap() {
        let mut t: SlotTable<u32> = SlotTable::default();
        let mut h: HashMap<u32, u32> = HashMap::new();
        for i in 0..5000u32 {
            let k = (i * 7919) % 20000;
            t.insert(k, i);
            h.insert(k, i);
        }
        t.retain(|&k, _| k % 3 == 0);
        h.retain(|&k, _| k % 3 == 0);
        assert_eq!(t.len(), h.len());
        for (k, v) in &h {
            assert_eq!(t.get(k), Some(v), "key {k}");
        }
        for k in 0..20000u32 {
            assert_eq!(t.contains_key(&k), h.contains_key(&k), "key {k}");
        }
    }

    /// The real gate: a deterministic pseudo-random op stream applied to both a
    /// `SlotTable` and a `HashMap`, compared after every operation. Anything the
    /// swap-remove index repair gets wrong shows up here.
    #[test]
    fn differential_against_hashmap() {
        differential::<false>();
    }

    /// The same op stream over the flat index.
    #[test]
    fn differential_against_hashmap_flat() {
        differential::<true>();
    }

    fn differential<const FLAT: bool>() {
        let mut t: SlotTable<u64, FLAT> = SlotTable::default();
        let mut h: HashMap<u32, u64> = HashMap::new();
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for step in 0..40_000u64 {
            let r = next();
            // Keys clustered like heap slots: mostly a low dense run, sometimes far away.
            let k = if r % 8 == 0 {
                (r >> 8) as u32 % 100_000
            } else {
                (r >> 8) as u32 % 300
            };
            match r % 5 {
                0 | 1 => {
                    assert_eq!(t.insert(k, step), h.insert(k, step), "insert {k} @{step}");
                }
                2 => {
                    assert_eq!(t.remove(&k), h.remove(&k), "remove {k} @{step}");
                }
                3 => {
                    let a = *t.entry(k).or_insert_with(|| step);
                    let b = *h.entry(k).or_insert(step);
                    assert_eq!(a, b, "entry {k} @{step}");
                }
                _ => {
                    assert_eq!(t.get(&k), h.get(&k), "get {k} @{step}");
                    if let (Some(a), Some(b)) = (t.get_mut(&k), h.get_mut(&k)) {
                        *a += 1;
                        *b += 1;
                    }
                }
            }
            assert_eq!(t.len(), h.len(), "len @{step}");
            if step % 1000 == 0 {
                let keep = (next() % 4) as u64;
                t.retain(|_, v| *v % 4 != keep);
                h.retain(|_, v| *v % 4 != keep);
                assert_eq!(t.len(), h.len(), "retain len @{step}");
            }
        }
        // Final full comparison, both directions.
        for (k, v) in &h {
            assert_eq!(t.get(k), Some(v), "final key {k}");
        }
        let mut seen: Vec<(u32, u64)> = t.iter().map(|(k, v)| (k, *v)).collect();
        seen.sort_unstable();
        let mut want: Vec<(u32, u64)> = h.iter().map(|(k, v)| (*k, *v)).collect();
        want.sort_unstable();
        assert_eq!(seen, want);
        assert_eq!(t.values().count(), h.len());
        for k in 0..100_000u32 {
            assert_eq!(t.has(k), h.contains_key(&k), "has {k}");
        }
    }
}
