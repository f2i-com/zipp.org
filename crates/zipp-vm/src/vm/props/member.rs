// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

/// Whether `Vm::callable_name_length` answers for the builtin `id` (its
/// `HeapObj::Native` arm), without building the name.
///
/// Remembered per id: the answer is fixed by the tables, and an id outside
/// the early ones (an iterator's `next`) walked `static_name_length`'s whole
/// range chain on every `bind`, a ninth of a loose-mode for...of's setup.
pub(crate) fn native_has_name_length(id: u16) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    // 0 = not yet asked, 1 = no, 2 = yes.
    static KNOWN: [AtomicU8; 1 << 16] = [const { AtomicU8::new(0) }; 1 << 16];
    let cell = &KNOWN[id as usize];
    match cell.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let has = native_has_name_length_uncached(id);
            cell.store(if has { 2 } else { 1 }, Ordering::Relaxed);
            has
        }
    }
}

fn native_has_name_length_uncached(id: u16) -> bool {
    (native::BUFFER_GETTER_BASE..native::BUFFER_GETTER_BASE + native::BUFFER_GETTERS.len() as u16)
        .contains(&id)
        || (native::SAB_GETTER_BASE..native::SAB_GETTER_BASE + native::SAB_GETTERS.len() as u16)
            .contains(&id)
        || native::proto_method(id).is_some()
        || native::math_method(id).is_some()
        || native::static_name_length(id).is_some()
        || {
            #[cfg(feature = "plugin-host")]
            {
                id >= super::plugin_host::PLUGIN_NATIVE_BASE
            }
            #[cfg(not(feature = "plugin-host"))]
            {
                false
            }
        }
}

pub(crate) const CLASS_MEMBER_CACHE_SLOTS: usize = 1024;

/// The first eight bytes of `b`, zeros past its end.
#[inline(always)]
fn key_word(b: &[u8]) -> u64 {
    match *b {
        [a, b, c, d, e, f, g, h, ..] => u64::from_le_bytes([a, b, c, d, e, f, g, h]),
        // The two loads overlap in bytes that are equal.
        [a, x, c, d, ..] => {
            let n = b.len();
            let hi = u32::from_le_bytes(b[n - 4..].try_into().unwrap());
            u64::from(u32::from_le_bytes([a, x, c, d])) | u64::from(hi) << ((n - 4) * 8)
        }
        [a, b, c] => u64::from(u32::from_le_bytes([a, b, c, 0])),
        [a, b] => u64::from(u16::from_le_bytes([a, b])),
        [a] => u64::from(a),
        [] => 0,
    }
}

/// The text of a key of at most 32 bytes, as words. Neither the key nor the
/// words pass through a buffer: read back wider than they were stored, each
/// was a stalled store-forward, two thirds of a class member's lookup.
#[inline(always)]
fn key_words4(b: &[u8]) -> [u64; 4] {
    let at = |i: usize| b.get(i..).map_or(0, key_word);
    if b.len() <= 8 {
        return [at(0), 0, 0, 0];
    }
    [at(0), at(8), at(16), at(24)]
}

/// Whether two keys' words are the same, compared a word at a time.
#[inline(always)]
fn same_words(a: &[u64; 4], b: &[u64; 4]) -> bool {
    a[0] == b[0] && (a[1] ^ b[1]) | (a[2] ^ b[2]) | (a[3] ^ b[3]) == 0
}

#[derive(Clone, Copy)]
pub(crate) struct ClassMemberSlot {
    pub(crate) class: u32,
    pub(crate) proto_epoch: u32,
    pub(crate) gc_epoch: u32,
    pub(crate) len: u16,
    pub(crate) kind: u8, // 0 = empty, 1 = Miss, 2 = Method, 3 = Accessor, 4 = Live
    pub(crate) w: [u64; 4],
    pub(crate) v0: u64,
    pub(crate) v1: u64,
}

impl ClassMemberSlot {
    pub(crate) const EMPTY: Self = Self {
        class: 0,
        proto_epoch: 0,
        gc_epoch: 0,
        len: 0,
        kind: 0,
        w: [0; 4],
        v0: 0,
        v1: 0,
    };
}

/// The RegExp flag character a per-flag accessor name reports, if the name is
/// one of the eight. Lets a `re.global`-style read be answered from the flag
/// string in place, with no allocation and no prototype walk.
fn regexp_flag_char(key: &str) -> Option<char> {
    Some(match key {
        "hasIndices" => 'd',
        "global" => 'g',
        "ignoreCase" => 'i',
        "multiline" => 'm',
        "dotAll" => 's',
        "unicode" => 'u',
        "unicodeSets" => 'v',
        "sticky" => 'y',
        _ => return None,
    })
}

/// The %RegExp.prototype% getter a RegExp instance's `key` resolves to. These
/// ten names are ACCESSORS on the prototype — an instance owns none of them —
/// so `Get(re, key)` is an ordinary prototype-chain lookup, not an internal-slot
/// read.
fn regexp_intrinsic_accessor(key: &str) -> Option<u16> {
    Some(match key {
        "source" => native::REGEXP_GET_SOURCE,
        "flags" => native::REGEXP_GET_FLAGS,
        "global" => native::REGEXP_GET_GLOBAL,
        "ignoreCase" => native::REGEXP_GET_IGNORECASE,
        "multiline" => native::REGEXP_GET_MULTILINE,
        "dotAll" => native::REGEXP_GET_DOTALL,
        "unicode" => native::REGEXP_GET_UNICODE,
        "unicodeSets" => native::REGEXP_GET_UNICODESETS,
        "sticky" => native::REGEXP_GET_STICKY,
        "hasIndices" => native::REGEXP_GET_HASINDICES,
        _ => return None,
    })
}

/// Where a class INSTANCE's own-miss lookup of `key` lands on its class
/// chain's member tables (`Vm::class_member_lookup`).
#[derive(Clone, Copy)]
pub(crate) enum ClassLookup {
    /// A declared method (a writable data property of that level's prototype).
    Method(Value),
    /// A declared accessor: its getter, or UNDEFINED for a setter-only one.
    Accessor { getter: Value, setter: Value },
    /// The tables stop describing the chain here: resume the ordinary lookup
    /// on this object (an instance's explicit `[[Prototype]]`, or a diverged
    /// level's live prototype object). NULL ends the chain.
    Live(Value),
    /// No table level declares `key`: the ordinary prototype walk from the
    /// instance's class prototype decides.
    Miss,
}

env_off_switch! {
    /// `ZIPP_NO_LIVE_METHOD=1`: a function assigned to a class's prototype
    /// object is looked up on every call.
    fn live_method_enabled() = "ZIPP_NO_LIVE_METHOD"
}

/// Ways of [`Vm::chain_cached`]'s table.
pub(crate) const CHAIN_CACHE_SLOTS: usize = 512;

/// The longest chain an entry of [`Vm::chain_cached`] records. A class that
/// extends a built-in twice over has four levels down to
/// `%Object.prototype%`; a deeper chain is walked on every read, as before.
const CHAIN_CACHE_HOPS: usize = 4;

/// What a chain of ordinary prototype objects answers for a key, where the
/// answer is found without running code ([`Vm::chain_cached`]).
#[derive(Clone, Copy)]
pub(crate) enum ChainHit {
    /// The value of the data property at the first level that has the key.
    Data(Value),
    /// That level holds an accessor: its getter, or UNDEFINED for a
    /// setter-only one (which reads as `undefined`).
    Getter(Value),
    /// No level has the key.
    Absent,
}

/// One answer of [`Vm::chain_cached`]: the levels the walk read, each with
/// the version it had, and the slot of the last one that holds the key. The
/// value is not kept: a store to a data property leaves its object's version
/// alone, so every hit reads the slot again.
#[derive(Clone, Copy)]
pub(crate) struct ChainSlot {
    start: u32,
    slot: u32,
    /// The key's length, the entry's kind (`CHAIN_*`) in bits 8..16 and its
    /// hop count in bits 16..24: one compare for the first two.
    tag: u32,
    w: (u64, u64, u64),
    hops: [(u32, u32); CHAIN_CACHE_HOPS],
}

const CHAIN_DATA: u32 = 1 << 8;
const CHAIN_ACCESSOR: u32 = 2 << 8;
const CHAIN_ABSENT: u32 = 3 << 8;

impl ChainSlot {
    /// No key has a tag of zero (a kind is never 0).
    pub(crate) const EMPTY: Self = Self {
        start: 0,
        slot: 0,
        tag: 0,
        w: (0, 0, 0),
        hops: [(0, 0); CHAIN_CACHE_HOPS],
    };
}

impl<'p> Vm<'p> {
    /// Walk a RegExp instance's PROTOTYPE CHAIN for one of %RegExp.prototype%'s
    /// accessor names, reporting whether the intrinsic getter is still what a
    /// spec `Get` would reach. The common instance sits directly on
    /// %RegExp.prototype% with the slot untouched, so this is one map lookup.
    /// `false` (shadowed, deleted, or past a prototype that is not an ordinary
    /// object) leaves the answer to the full walk.
    fn regexp_accessor_is_intrinsic(&self, obj_idx: u32, key: &str, getter_id: u16) -> bool {
        let mut p = self
            .proto_of
            .get(&obj_idx)
            .copied()
            .unwrap_or(if self.regexp_proto != 0 {
                Value::heap(self.regexp_proto)
            } else {
                Value::NULL
            });
        for _ in 0..32 {
            if !p.is_heap() {
                break;
            }
            let pi = p.heap_index();
            let HeapObj::Object(m) = self.heap.get(pi) else {
                return false;
            };
            if let Some(i) = m.pos(key) {
                let raw = m.val_at(i);
                return raw.is_heap()
                    && matches!(self.heap.get(raw.heap_index()),
                        HeapObj::Native(id) if *id == getter_id);
            }
            p = self.proto_of.get_copied(pi).unwrap_or(Value::NULL);
        }
        false
    }

    /// `key` along the chain of ordinary prototype objects that starts AT
    /// `start`: the walk [`Self::proto_member_get`] makes, remembered.
    ///
    /// An instance of a class that extends a built-in (`class DOMTokenList
    /// extends Set`, `class NodeList extends Array`) is the built-in's own
    /// kind of heap object with its prototype recorded aside, so it has no
    /// shape and no property cache holds it. Every read and every method call
    /// on one walked this chain from the top, hashing the key at each level:
    /// 50 to 200 ns for `list.has(x)`, `list.size`, `nodes.item(i)`.
    ///
    /// An entry is keyed by the first level and the key's bytes, and holds
    /// each level the walk read with its version. A level's version moves
    /// when a key is added to it, removed from it or redefined, when its
    /// [[Prototype]] is replaced, and when its slot is freed or reused: every
    /// change that could alter where the key is found, or whether it is. A
    /// hit compares those versions and reads the slot where it lies.
    ///
    /// `None` leaves the read to the uncached walk: a key over 24 bytes, a
    /// chain deeper than an entry holds, and any level that is not an
    /// ordinary object with ordinary storage (a Proxy, an Array, a class
    /// instance, a constructor, the global object, a module namespace, an
    /// explicit `null` link, an uninitialised slot).
    #[inline]
    pub(crate) fn chain_cached(&self, start: u32, key: &str) -> Option<ChainHit> {
        let b = key.as_bytes();
        if b.len() > 24 || start == 0 {
            return None;
        }
        // The key as words by overlapping loads, and the entry compared
        // where it lies: copying either one out (a `memcpy` of the key into
        // a zeroed buffer, the entry onto the stack) stalled on reading the
        // copy back, and was most of a hit.
        let w = crate::vm::ic::key_words3(b);
        let h = (start.wrapping_mul(0x9E37_79B1) ^ (b.len() as u32))
            .wrapping_add((w.0 as u32).wrapping_mul(0x85EB_CA77))
            .wrapping_add(((w.0 >> 32) as u32).wrapping_mul(0xC2B2_AE35))
            .wrapping_add(((w.1 ^ w.2.rotate_left(29)) as u32).wrapping_mul(0x27D4_EB2D));
        let cell = &self.chain_cache[((h ^ (h >> 15)) as usize) & (CHAIN_CACHE_SLOTS - 1)];
        // SAFETY: the table is the VM's own and this thread's; the entry is
        // only read here and is not written until this borrow has ended.
        #[cfg(not(feature = "safe-sandbox"))]
        let e = unsafe { &*cell.as_ptr() };
        // The hardened profile has no `unsafe`: a copy of the entry.
        #[cfg(feature = "safe-sandbox")]
        let e = &cell.get();
        let len = b.len() as u32;
        if e.start == start && e.tag & 0xff == len && e.tag >> 8 != 0 && e.w == w {
            let n = (e.tag >> 16) as usize;
            if e.hops[..n].iter().all(|&(i, v)| self.heap.version_of(i) == v) {
                let kind = e.tag & 0xff00;
                if kind == CHAIN_ABSENT {
                    return Some(ChainHit::Absent);
                }
                let holder = e.hops[n - 1].0;
                let HeapObj::Object(m) = self.heap.get(holder) else {
                    return None;
                };
                let s = e.slot as usize;
                debug_assert!(
                    m.key_get(s) == Some(key) && m.attr_at(s).accessor == (kind == CHAIN_ACCESSOR)
                );
                let v = m.val_at(s);
                return if kind == CHAIN_ACCESSOR {
                    Some(ChainHit::Getter(v))
                } else {
                    (!v.is_uninitialized()).then_some(ChainHit::Data(v))
                };
            }
        }
        self.chain_cache_fill(cell, start, key, w)
    }

    /// [`Self::chain_cached`]'s walk, on a miss of its table.
    #[inline(never)]
    fn chain_cache_fill(
        &self,
        cell: &std::cell::Cell<ChainSlot>,
        start: u32,
        key: &str,
        w: (u64, u64, u64),
    ) -> Option<ChainHit> {
        let b = key.as_bytes();
        let mut hops = [(0u32, 0u32); CHAIN_CACHE_HOPS];
        let mut n = 0usize;
        let mut cur = start;
        loop {
            if n == CHAIN_CACHE_HOPS
                || (cur == self.global_this && self.global_this != 0)
                || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&cur))
                || (!self.realm_global_objs.is_empty() && self.realm_global_objs.contains_key(&cur))
            {
                return None;
            }
            let HeapObj::Object(m) = self.heap.get(cur) else {
                return None;
            };
            if m.class.is_some() || m.is_ctor {
                return None;
            }
            hops[n] = (cur, self.heap.version_of(cur));
            n += 1;
            let entry = |kind: u32, slot: u32| ChainSlot {
                start,
                slot,
                tag: b.len() as u32 | kind | (n as u32) << 16,
                w,
                hops,
            };
            if let Some(i) = self.own_pos(m, key) {
                let v = m.val_at(i);
                if m.attr_at(i).accessor {
                    cell.set(entry(CHAIN_ACCESSOR, i as u32));
                    return Some(ChainHit::Getter(v));
                }
                if v.is_uninitialized() {
                    return None;
                }
                cell.set(entry(CHAIN_DATA, i as u32));
                return Some(ChainHit::Data(v));
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                // `proto_member_get` still asks %Object.prototype% past an
                // explicit `null`: left to it.
                Some(_) => return None,
                None if self.obj_proto != 0 && cur != self.obj_proto => self.obj_proto,
                None => {
                    cell.set(entry(CHAIN_ABSENT, 0));
                    return Some(ChainHit::Absent);
                }
            };
        }
    }

    /// `recv.key` for an instance of a class that extends Array, Map, Set,
    /// WeakMap, WeakSet, Date or Promise (the built-in's heap object with a
    /// [[Prototype]] of its own in `proto_of`), as the member walk answers it:
    /// its own data property of the name in the side table, else
    /// `chain_cached` from that prototype. `None` when the walk has more to
    /// consult first: an own accessor of the name, an Array's `length`, index
    /// keys and template `raw`, an arguments object, a match result's named
    /// fields, a `null` or default [[Prototype]], a private name, and while a
    /// realm or a deferred namespace exists.
    pub(crate) fn subclass_chain_hit(&self, idx: u32, key: &str) -> Option<ChainHit> {
        let first = match self.proto_of.get_copied(idx) {
            Some(p) if p.is_heap() => p.heap_index(),
            _ => return None,
        };
        if self.active_realm.is_some()
            || !self.realm_global_objs.is_empty()
            || !self.deferred_ns_state.is_empty()
            || is_private_key(key)
        {
            return None;
        }
        match self.heap.get(idx) {
            HeapObj::Array(_) => {
                if matches!(key, "length" | "raw")
                    || canonical_index_str(key).is_some()
                    || self.arguments_objs.contains_key(&idx)
                    || self.regexp_result_prop(idx, key).is_some()
                {
                    return None;
                }
            }
            HeapObj::Map { .. }
            | HeapObj::Set(_)
            | HeapObj::WeakMap { .. }
            | HeapObj::WeakSet(_)
            | HeapObj::Date(_)
            | HeapObj::Promise { .. } => {}
            _ => return None,
        }
        if !self.arr_props.is_empty() {
            if let Some(m) = self.arr_props.get(&idx) {
                if let Some(i) = crate::vm::ic::own_pos_in(&self.own_slot_cache, m, key) {
                    let v = m.val_at(i);
                    return (!m.attr_at(i).accessor && !v.is_uninitialized()).then_some(ChainHit::Data(v));
                }
            }
        }
        self.chain_cached(first, key)
    }

    /// Like `proto_member`, but ACCESSOR-AWARE: when the property found on the
    /// chain is a getter (e.g. a user `Object.defineProperty(TA.prototype,
    /// "constructor", {get})`), it is invoked with `receiver`. Used by the
    /// TypedArray/DataView instance get path so a user-installed accessor on a
    /// type prototype is honoured (SpeciesConstructor reads `this.constructor`).
    /// Mirrors `proto_member`'s walk, including the Object.prototype fallback.
    pub(crate) fn proto_member_get(
        &mut self,
        proto: u32,
        key: &str,
        receiver: Value,
    ) -> Result<Value, Thrown> {
        // A chain of ordinary objects, remembered: the loop below reaches the
        // same level and reads the same slot.
        match self.chain_cached(proto, key) {
            Some(ChainHit::Data(v)) => return Ok(v),
            Some(ChainHit::Getter(g)) => {
                return if g == Value::UNDEFINED {
                    Ok(Value::UNDEFINED)
                } else {
                    self.call_value(g, receiver, &[])
                };
            }
            Some(ChainHit::Absent) => return Ok(Value::UNDEFINED),
            None => {}
        }
        let mut cur = proto;
        let mut guard = 0u32;
        while cur != 0 && guard < 64 {
            guard += 1;
            // `own_member` only sees ordinary storage, so anything else spliced
            // into the chain would be walked straight past: a PROXY's `get` trap
            // never run (`Object.setPrototypeOf(Number.prototype, p); (5).x`), an
            // ARRAY's named properties and its chain to %Array.prototype% missed
            // (`a.push` read as undefined, test262
            // Array/prototype/copyWithin/coerced-values-start-change-start), a
            // CLASS's statics and a function's own properties skipped
            // (`Reflect.setPrototypeOf(fn, C); fn.s`), and a CLASS INSTANCE's or
            // a built-in constructor's prototype, which `proto_of` need not
            // record, too (`Object.setPrototypeOf([], new A()).m`). Hand the
            // rest of the chain to the general member path, which knows each
            // kind's storage and keeps the original receiver.
            if !matches!(self.heap.get(cur), HeapObj::Object(m) if m.class.is_none() && !m.is_ctor) {
                return self.with_native_recursion_guard(|vm| {
                    vm.get_member(Value::heap(cur), key, receiver)
                });
            }
            if let Some((attr, raw)) = self.own_member(cur, key) {
                return if attr.accessor {
                    if raw == Value::UNDEFINED {
                        Ok(Value::UNDEFINED)
                    } else {
                        self.call_value(raw, receiver, &[])
                    }
                } else {
                    Ok(raw)
                };
            }
            match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => cur = p.heap_index(),
                // An explicit null link ends the chain.
                Some(_) => return Ok(Value::UNDEFINED),
                None => break,
            }
        }
        if self.obj_proto != 0 && proto != self.obj_proto {
            if let Some((attr, raw)) = self.own_member(self.obj_proto, key) {
                return if attr.accessor {
                    if raw == Value::UNDEFINED {
                        Ok(Value::UNDEFINED)
                    } else {
                        self.call_value(raw, receiver, &[])
                    }
                } else {
                    Ok(raw)
                };
            }
        }
        Ok(Value::UNDEFINED)
    }

    pub(crate) fn proto_member(&self, proto: u32, key: &str) -> Value {
        // Walk the full prototype chain via `proto_of`. Most type prototypes chain
        // directly to Object.prototype, but a TypedArray instance's prototype chain
        // has an intermediate level (`Int8Array.prototype` -> `%TypedArray%.prototype`
        // -> `Object.prototype`), so a 2-level lookup missed the shared methods.
        let mut cur = proto;
        let mut guard = 0u32;
        while cur != 0 && guard < 64 {
            guard += 1;
            if let HeapObj::Object(m) = self.heap.get(cur) {
                if let Some(v) = m.get(key) {
                    return v;
                }
            }
            match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => cur = p.heap_index(),
                // An Array in the chain with no recorded prototype chains to
                // %Array.prototype%, not nowhere (see proto_member_get).
                None if matches!(self.heap.get(cur), HeapObj::Array(_))
                    && self.arr_proto != 0
                    && self.arr_proto != cur =>
                {
                    cur = self.arr_proto
                }
                Some(_) => return Value::UNDEFINED,
                None => break,
            }
        }
        // Type prototypes that don't explicitly record `proto_of` -> Object.prototype
        // still inherit from it (`[].hasOwnProperty`, `(5).isPrototypeOf`, etc.).
        if self.obj_proto != 0 && proto != self.obj_proto {
            if let HeapObj::Object(m) = self.heap.get(self.obj_proto) {
                if let Some(v) = m.get(key) {
                    return v;
                }
            }
        }
        Value::UNDEFINED
    }

    /// AddRestrictedFunctionProperties poison: whether `caller`/`arguments` access
    /// on this function hits the inherited %ThrowTypeError% accessors. Everything
    /// except a LEGACY sloppy ordinary function (the only kind engines give own
    /// caller/arguments) is restricted: strict, generator, async, arrow,
    /// concise-method, and bound functions.
    pub(crate) fn fn_restricted_caller(&self, idx: u32) -> bool {
        let fid = match self.heap.get(idx) {
            HeapObj::Bound { .. } => return true,
            HeapObj::Func(fid) => *fid,
            HeapObj::Closure { func, .. } => *func,
            // Built-ins (`Function.prototype.bind.caller`), realm-WrappedFunctions
            // and the internal resolver closures are not legacy functions either:
            // 16.2 Forbidden Extensions gives own caller/arguments ONLY to a
            // sloppy ordinary function declaration/expression.
            _ => return true,
        };
        let f = self.func(fid as usize);
        f.is_strict || f.is_generator || f.is_async || f.lexical_this || f.non_constructable
    }

    /// Whether `key` is a LEGACY own `caller`/`arguments` of this callable — the
    /// pair a sloppy ORDINARY function keeps as non-writable, non-enumerable,
    /// non-configurable own data properties. Everything `fn_restricted_caller`
    /// rejects (strict/generator/async/arrow/method/bound), and everything that
    /// is not an ordinary function object at all (native, class, wrapped), has
    /// none — for those the pair is the inherited %ThrowTypeError% accessor.
    pub(crate) fn fn_has_legacy_caller_prop(&self, idx: u32, key: &str) -> bool {
        (key == "caller" || key == "arguments")
            && matches!(
                self.heap.get(idx),
                HeapObj::Func(_) | HeapObj::Closure { .. }
            )
            && !self.fn_restricted_caller(idx)
    }

    /// The func-proto id a callable heap object runs, if it is an ordinary
    /// function (not a native/bound/class).
    fn callable_func_id(&self, idx: u32) -> Option<u32> {
        match self.heap.get(idx) {
            HeapObj::Func(f) => Some(*f),
            HeapObj::Closure { func, .. } => Some(*func),
            _ => None,
        }
    }

    /// The function VALUE a frame is executing, or UNDEFINED when the frame
    /// cannot name one (the top-level script; a JIT bail-out window, which
    /// records only the func id).
    fn frame_callee(&self, i: usize) -> Value {
        let fr = &self.frames[i];
        if fr.callee.is_heap() {
            fr.callee
        } else if fr.closure != NO_CLOSURE {
            Value::heap(fr.closure)
        } else {
            Value::UNDEFINED
        }
    }

    /// Index of the TOPMOST live activation of the callable at `fidx`, if any.
    /// Identity first (`Frame::callee` is the very object the caller invoked, so
    /// two clones of the same source function stay distinguishable — the whole
    /// point of regress-577648-1.js); the func-proto id is only a fallback for
    /// frames that carry no callee value.
    fn topmost_activation(&self, fidx: u32) -> Option<usize> {
        let target = Value::heap(fidx);
        let fid = self.callable_func_id(fidx);
        (0..self.frames.len()).rev().find(|&i| {
            let fr = &self.frames[i];
            if fr.callee.is_heap() || fr.closure != NO_CLOSURE {
                self.frame_callee(i) == target
            } else {
                fid.is_some_and(|f| f == fr.func)
            }
        })
    }

    /// Legacy `f.caller` (Annex B "forbidden extensions" carves this out for a
    /// sloppy ordinary function): the function that invoked `f`'s topmost live
    /// activation, or `null`. NEVER undefined — no live activation, a strict
    /// caller, and a caller the engine cannot name (top-level script code) all
    /// report null, so the value is never mistaken for an ordinary miss.
    pub(crate) fn legacy_fn_caller(&mut self, fidx: u32) -> Value {
        let Some(i) = self.topmost_activation(fidx) else {
            return Value::NULL;
        };
        let mut j = i;
        while j > 0 {
            j -= 1;
            if self.frames[j].is_eval {
                continue; // an eval is transparent to the caller chain
            }
            let callee = self.frame_callee(j);
            if !callee.is_heap() {
                return Value::NULL; // top-level script: no caller function
            }
            // A RESTRICTED caller is censored — the legacy accessor must never
            // leak a strict, generator, async, arrow, concise-method, bound, or
            // native activation (censor-strict-caller.js,
            // function-caller-restrictions.js).
            let censored = match self.callable_func_id(callee.heap_index()) {
                Some(f) => {
                    let fd = self.func(f as usize);
                    fd.is_strict
                        || fd.is_generator
                        || fd.is_async
                        || fd.lexical_this
                        || fd.non_constructable
                }
                None => true, // bound/native/class: not a legacy caller
            };
            return if censored { Value::NULL } else { callee };
        }
        Value::NULL
    }

    /// The script value of a live activation's register: a variable a closure
    /// captured is in a cell, and one not yet initialised reads as undefined.
    fn legacy_frame_value(&self, reg: usize) -> Value {
        let mut v = self.regs[reg];
        if v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Cell) {
            v = self.heap.cell_get(v.heap_index());
        }
        if v == Value::UNINITIALIZED {
            Value::UNDEFINED
        } else {
            v
        }
    }

    /// Legacy `f.arguments`: the arguments of `f`'s topmost live activation, or
    /// `null` when it has none. Materialized ON DEMAND — a function that never
    /// mentions `arguments` gets no object at call time, so the frame's recorded
    /// argument window is replayed into a fresh unmapped one.
    pub(crate) fn legacy_fn_arguments(&mut self, fidx: u32) -> Value {
        let Some(i) = self.topmost_activation(fidx) else {
            return Value::NULL;
        };
        let (arg_win, argc, base, func) = {
            let fr = &self.frames[i];
            (fr.arg_win as usize, fr.argc as usize, fr.base, fr.func)
        };
        // The body already built one (it references `arguments`): hand back that
        // object, so the two views of the same activation agree. A body that
        // only reads `arguments.length` keeps the count there instead, and one
        // whose `arguments` a closure captured keeps its cell.
        if let Some(areg) = self.func(func as usize).arguments_reg {
            let built = self.legacy_frame_value(base + areg as usize);
            if built.is_heap() && self.arguments_objs.contains_key(&built.heap_index()) {
                return built;
            }
        }
        let pcount = self.func(func as usize).param_count as usize;
        let args: Vec<Value> = if arg_win != u32::MAX as usize {
            // A formal's CURRENT register wins over the staged copy for the
            // indices a mapped arguments object would alias, so a parameter
            // reassigned since entry is what `f.arguments[i]` reports.
            (0..argc)
                .map(|k| {
                    self.legacy_frame_value(if k < pcount { base + 1 + k } else { arg_win + k })
                })
                .collect()
        } else {
            // Entered from native code (`call_value`), where the arguments were
            // never staged in a register window — the bound formals are all that
            // survives.
            let pc = self.func(func as usize).param_count as usize;
            (0..pc).map(|k| self.legacy_frame_value(base + 1 + k)).collect()
        };
        self.build_arguments_object(args, Value::heap(fidx), false, None)
    }

    pub(crate) fn callable_name_length(&self, obj: Value) -> Option<(String, f64)> {
        let clean = |n: &str| -> String {
            if n.starts_with('<') {
                String::new()
            } else {
                n.to_string()
            }
        };
        match self.heap.get(obj.heap_index()) {
            HeapObj::Func(fid) => {
                let p = self.func(*fid as usize);
                Some((clean(&p.name), p.length as f64))
            }
            HeapObj::Closure { func, .. } => {
                let p = self.func(*func as usize);
                Some((clean(&p.name), p.length as f64))
            }
            // A WrappedFunction reports the CopyNameAndLength snapshot taken
            // when it crossed the realm boundary (never the live target's).
            HeapObj::Wrapped { name, length, .. } => Some((name.clone(), *length)),
            // The resolve/reject functions of `new Promise(executor)`, and the
            // Promise.all/allSettled/any resolve/reject ELEMENT functions: anonymous
            // (name ""), length 1, with %Function.prototype% as [[Prototype]].
            HeapObj::BoundResolver { .. } | HeapObj::CombinatorResolver { .. } => {
                Some((String::new(), 1.0))
            }
            // CreateBuiltinFunction(closure, length, name, …) — a state-carrying
            // builtin carries both inline, since it has no static-table entry.
            HeapObj::NativeClosure { name, length, .. } => {
                Some(((*name).to_string(), *length as f64))
            }
            HeapObj::Class(c) => {
                let len = c
                    .ctor
                    .map(|f| self.func(f as usize).length as f64)
                    .unwrap_or(0.0);
                Some((clean(&c.name), len))
            }
            // A native value's `name`/`length`: a prototype method
            // (`Array.prototype.map.name === "map"`, length 1) or a static/namespace
            // method (`Object.keys.name === "keys"`, `Reflect.get.length === 2`).
            HeapObj::Native(id) => {
                let id = *id;
                // Accessor getters carry name "get <prop>" and length 0.
                if (native::BUFFER_GETTER_BASE
                    ..native::BUFFER_GETTER_BASE + native::BUFFER_GETTERS.len() as u16)
                    .contains(&id)
                {
                    let (name, _) =
                        native::BUFFER_GETTERS[(id - native::BUFFER_GETTER_BASE) as usize];
                    return Some((format!("get {name}"), 0.0));
                }
                if (native::SAB_GETTER_BASE
                    ..native::SAB_GETTER_BASE + native::SAB_GETTERS.len() as u16)
                    .contains(&id)
                {
                    let name = native::SAB_GETTERS[(id - native::SAB_GETTER_BASE) as usize];
                    return Some((format!("get {name}"), 0.0));
                }
                native::proto_method(id)
                    .map(|(n, _, l)| (n.to_string(), l as f64))
                    .or_else(|| native::math_method(id).map(|(n, _, l)| (n.to_string(), l as f64)))
                    .or_else(|| {
                        native::static_name_length(id).map(|(n, l)| (n.to_string(), l as f64))
                    })
                    .or_else(|| {
                        #[cfg(feature = "plugin-host")]
                        {
                            self.plugin_native_meta(id)
                                .map(|(n, l)| (n.to_string(), l as f64))
                        }
                        #[cfg(not(feature = "plugin-host"))]
                        {
                            None
                        }
                    })
            }
            HeapObj::Bound { target, args, .. } if target.is_heap() => {
                // The anonymous functions returned by the Intl format/compare
                // getters have name "" and length 1 (format) / 2 (compare).
                if let HeapObj::Native(tid) = self.heap.get(target.heap_index()) {
                    match *tid {
                        native::INTL_NF_FORMAT | native::INTL_DTF_FORMAT => {
                            return Some((String::new(), 1.0));
                        }
                        native::INTL_COLLATOR_COMPARE => return Some((String::new(), 2.0)),
                        // Anonymous internal closures (spec name ""): the
                        // Proxy.revocable revoker and the finally wrappers
                        // (ThenFinally/CatchFinally have length 1).
                        native::PROXY_REVOKE => return Some((String::new(), 0.0)),
                        native::FINALLY_THEN | native::FINALLY_CATCH => {
                            return Some((String::new(), 1.0));
                        }
                        native::FINALLY_VALUE_THUNK | native::FINALLY_THROWER => {
                            return Some((String::new(), 0.0));
                        }
                        _ => {}
                    }
                }
                // A bound function F: name is "bound " + target.name, and length is
                // max(0, target.length - boundArgsCount) when the target has a
                // numeric length (BoundFunctionCreate / SetFunctionLength+Name).
                // `bind` leaves these to be derived here only for a target whose
                // name and length were its intrinsics at bind time
                // (`bind_lazy_name_length_ok`), so read those intrinsics: they
                // are what the bind would have read, and a later redefinition
                // must not reach the bound function. Other targets (the
                // engine's own internal bound functions) read the EFFECTIVE
                // name/length.
                let nbound = args.len() as f64;
                let plain = matches!(
                    self.heap.get(target.heap_index()),
                    HeapObj::Func(_) | HeapObj::Closure { .. } | HeapObj::Native(_)
                );
                let (tname, tlen) = if plain {
                    self.callable_name_length(*target)
                } else {
                    self.effective_name_length(*target)
                }
                .unwrap_or((String::new(), 0.0));
                // L = max(0, ToIntegerOrInfinity(target.length) − boundArgs): a +Inf
                // target length stays +Inf; the f64 channel avoids the i32 overflow
                // a 2^31 length would hit.
                Some((format!("bound {tname}"), (tlen - nbound).max(0.0)))
            }
            _ => None,
        }
    }

    /// A callable's EFFECTIVE name/length: its synthesized intrinsic overlaid with
    /// any value redefined via `Object.defineProperty(fn, "name"|"length", …)`
    /// (stored in fn_props for a function, statics for a class). Used by `bind` so a
    /// bound function's name/length derive from the target's CURRENT values, not the
    /// frozen intrinsic. A non-string redefined `name` yields "" (per SetFunctionName,
    /// which only adopts a String target name); a non-finite/non-numeric `length`
    /// yields 0.
    pub(crate) fn effective_name_length(&self, obj: Value) -> Option<(String, f64)> {
        let (mut name, mut len) = self.callable_name_length(obj)?;
        if obj.is_heap() {
            let idx = obj.heap_index();
            let name_ovr = match self.heap.get(idx) {
                HeapObj::Class(c) => c.statics.pos("name").map(|i| c.statics.val_at(i)),
                _ => self
                    .fn_props
                    .get(&idx)
                    .and_then(|m| m.pos("name").map(|i| m.val_at(i))),
            };
            let len_ovr = match self.heap.get(idx) {
                HeapObj::Class(c) => c.statics.pos("length").map(|i| c.statics.val_at(i)),
                _ => self
                    .fn_props
                    .get(&idx)
                    .and_then(|m| m.pos("length").map(|i| m.val_at(i))),
            };
            if let Some(v) = name_ovr {
                name = if v.is_heap() && self.heap.is_str_like(v.heap_index()) {
                    self.display(v)
                } else {
                    String::new()
                };
            }
            if let Some(v) = len_ovr {
                // ToIntegerOrInfinity(value) for the bound-length computation:
                // a NaN/non-number → 0, +Inf stays +Inf, else truncate toward zero.
                len = if v.is_int() {
                    v.as_int() as f64
                } else if v.is_double() {
                    let d = v.as_f64();
                    if d.is_nan() {
                        0.0
                    } else {
                        d.trunc()
                    }
                } else {
                    0.0
                };
            }
        }
        Some((name, len))
    }

    /// SetFunctionName for an object-literal accessor / computed member whose name
    /// is only known at runtime: `name = prefix + (Symbol key → "[description]" or
    /// "", else ToString(key))`, with prefix 0=none / 1="get " / 2="set ". Written
    /// as a non-writable, non-enumerable, configurable own `name` (overriding the
    /// synthesized intrinsic via callable_has_intrinsic); a Class sets its name
    /// field. Only a function/class value is named.
    pub(crate) fn set_fn_name_from_key(&mut self, func: Value, key: Value, prefix: u8) {
        if !func.is_heap() {
            return;
        }
        let fi = func.heap_index();
        let is_class = matches!(self.heap.get(fi), HeapObj::Class(_));
        let is_callable = matches!(
            self.heap.get(fi),
            HeapObj::Func(_)
                | HeapObj::Closure { .. }
                | HeapObj::Bound { .. }
                | HeapObj::Wrapped { .. }
                | HeapObj::Native(_)
                | HeapObj::NativeClosure { .. }
        );
        if !is_class && !is_callable {
            return;
        }
        let base_name = if key.is_heap() {
            match self.heap.get(key.heap_index()) {
                HeapObj::Symbol { desc, .. } => {
                    let d = *desc;
                    if d == Value::UNDEFINED {
                        String::new()
                    } else {
                        format!("[{}]", self.display(d))
                    }
                }
                _ => self.display(key),
            }
        } else {
            self.display(key)
        };
        let name = match prefix {
            1 => format!("get {base_name}"),
            2 => format!("set {base_name}"),
            _ => base_name,
        };
        if is_class {
            if let HeapObj::Class(c) = self.heap.get_mut(fi) {
                c.name = name;
            }
            return;
        }
        let text = match key.is_heap().then(|| self.heap.get(key.heap_index())) {
            Some(HeapObj::Symbol { desc, .. }) => *desc,
            _ => key,
        };
        let exact = if text.is_heap() { self.heap.str_exact_if_not_wellformed(text.heap_index()) } else { None };
        let nv = match exact {
            // `name` has U+FFFD for each lone surrogate of the key.
            Some(b) => {
                let mut t = [&b""[..], b"get ", b"set "][usize::from(prefix.min(2))].to_vec();
                let brackets = text.bits() != key.bits();
                t.extend_from_slice(if brackets { b"[" } else { b"" });
                t.extend_from_slice(&b);
                t.extend_from_slice(if brackets { b"]" } else { b"" });
                self.alloc_wtf8(t)
            }
            None => self.alloc_str(name),
        };
        self.heap.clear_leaf(fi);
        self.heap.mark_has_side_props(fi);
        self.fn_props
            .entry(fi)
            .or_insert_with(ObjMap::new_side_table)
            .define(
                "name",
                nv,
                PropAttr {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    accessor: false,
                    setter: Value::UNDEFINED,
                },
            );
        self.heap.bump_version(fi);
        // The explicit `name` IS the function's name — suppress the synthesized
        // intrinsic so it doesn't reappear if the explicit one is deleted (the
        // property is a single configurable own `name`, per SetFunctionName).
        if !self.fn_name_override.is_empty() {
            self.fn_name_override.remove(&fi);
        }
        self.deleted_callable_intrinsics
            .insert(crate::vm::pack_deleted_intrinsic(fi, 0));
    }

    /// Does this callable expose `key` (`name`/`length`) as an own property right
    /// now? True for any named callable unless that intrinsic was `delete`d.
    pub(crate) fn callable_has_intrinsic(&self, obj: Value, key: &str) -> bool {
        let bit = match key {
            "name" => 0u8,
            "length" => 1u8,
            _ => return false,
        };
        if !obj.is_heap()
            || self
                .deleted_callable_intrinsics
                .contains(&crate::vm::pack_deleted_intrinsic(obj.heap_index(), bit))
        {
            return false;
        }
        // An EXPLICIT own `name`/`length` overrides the synthesized intrinsic: a
        // class with `static name(){}` / `static name = …` / `static get name()`
        // (or a function carrying an assigned `name`) keeps that real property.
        // Per spec SetFunctionName is skipped when the object already has `name`,
        // so NamedEvaluation must not clobber it.
        let idx = obj.heap_index();
        let has_explicit_own = match self.heap.get(idx) {
            HeapObj::Class(c) => {
                c.statics.pos(key).is_some()
                    || c.static_getters.iter().any(|(k, _)| k == key)
                    || c.static_setters.iter().any(|(k, _)| k == key)
            }
            HeapObj::Func(_)
            | HeapObj::Closure { .. }
            | HeapObj::Bound { .. }
            | HeapObj::Wrapped { .. }
            | HeapObj::Native(_)
            | HeapObj::NativeClosure { .. }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. } => self
                .fn_props
                .get(&idx)
                .is_some_and(|m| m.pos(key).is_some()),
            _ => false,
        };
        if has_explicit_own {
            return false;
        }
        self.callable_has_name_length(obj)
    }

    /// Whether `callable_name_length` answers for `obj`, without building the
    /// name it would return: a function's `length` read, and every
    /// `name`/`length` existence check, allocated and freed one.
    fn callable_has_name_length(&self, obj: Value) -> bool {
        match self.heap.get(obj.heap_index()) {
            HeapObj::Func(_)
            | HeapObj::Closure { .. }
            | HeapObj::Wrapped { .. }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. }
            | HeapObj::NativeClosure { .. }
            | HeapObj::Class(_) => true,
            HeapObj::Bound { target, .. } => target.is_heap(),
            HeapObj::Native(id) => native_has_name_length(*id),
            _ => false,
        }
    }

    /// Whether `bind` may leave its bound function's `name` and `length` to be
    /// derived when they are read (`callable_name_length`'s Bound arm) rather
    /// than defining them as own properties now. True when the target is a
    /// user function or a builtin whose `name` and `length` are still its
    /// intrinsics: then the spec's HasOwnProperty and the two Gets have no
    /// effect, and the intrinsics they read are immutable function data — a
    /// later redefinition of the target's own `name` lands in `fn_props` and
    /// does not reach them — so deriving later gives what reading now would.
    /// The eager form cost a side-table map, two owned keys, two strings and
    /// four hash inserts per bind; a loose-mode `for…of` binds once per loop.
    pub(crate) fn bind_lazy_name_length_ok(&self, target: Value) -> bool {
        if !target.is_heap() {
            return false;
        }
        let idx = target.heap_index();
        let plain = match self.heap.get(idx) {
            HeapObj::Func(_) | HeapObj::Closure { .. } => true,
            HeapObj::Native(id) => native_has_name_length(*id),
            _ => false,
        };
        plain
            && (self.deleted_callable_intrinsics.is_empty()
                || (!self
                    .deleted_callable_intrinsics
                    .contains(&crate::vm::pack_deleted_intrinsic(idx, 0))
                    && !self
                        .deleted_callable_intrinsics
                        .contains(&crate::vm::pack_deleted_intrinsic(idx, 1))))
            && (self.fn_name_override.is_empty() || !self.fn_name_override.has(idx))
            && !self
                .fn_props
                .get(&idx)
                .is_some_and(|m| m.pos("name").is_some() || m.pos("length").is_some())
    }

    /// A user function's or class's `length` intrinsic, which needs no name.
    fn plain_callable_length(&self, obj: Value) -> Option<f64> {
        match self.heap.get(obj.heap_index()) {
            HeapObj::Func(fid) => Some(self.func(*fid as usize).length as f64),
            HeapObj::Closure { func, .. } => Some(self.func(*func as usize).length as f64),
            HeapObj::Class(c) => Some(c.ctor.map_or(0.0, |f| self.func(f as usize).length as f64)),
            _ => None,
        }
    }

    /// Whether a callable owns a `prototype` data property. Per spec only some
    /// callables do: a `class`, an ordinary `function` declaration/expression,
    /// and any generator (sync OR async) function. Arrow functions, concise
    /// methods/accessors, and plain `async function`s have NO `prototype`. Bound
    /// and built-in/native functions also have none here. Mirrors the cases for
    /// which `prototype_of` would synthesize one, so the `prototype` own-property
    /// reporting (descriptor / hasOwnProperty / `in` / ownKeys) stays consistent.
    pub(crate) fn callable_has_prototype(&self, obj: Value) -> bool {
        if !obj.is_heap() {
            return false;
        }
        match self.heap.get(obj.heap_index()) {
            HeapObj::Class(_) => true,
            HeapObj::Func(id) => self.func_has_prototype(*id),
            HeapObj::Closure { func, .. } => self.func_has_prototype(*func),
            _ => false,
        }
    }

    /// `o.key` on a string, an Array, a RegExp or a collection, date or
    /// promise, where the property caches
    /// cannot help (they have no shape) and `shapeless_read`'s intrinsic
    /// proof declined: answered as `get_member_slow` answers it, without its
    /// twenty receiver-kind tests first. A string's own properties are its
    /// indices and `length`; an Array's named ones are side-table data; a
    /// RegExp's slot-backed ones are `lastIndex`, `source`, `flags` and the
    /// flag accessors. Past those, every receiver is a prototype walk
    /// (`plain_chain_data`). `None` (an accessor, an exotic level, a realm, a
    /// deferred namespace, an index key) leaves the read to that walk. The
    /// reads it serves are a bundle's absent keys (`node.type` on a string,
    /// `arr.peek`), NodeArray's `pos`/`end`, `arguments.length` and a
    /// captured `re.test`.
    pub(crate) fn shapeless_chain_read(&mut self, o: Value, key: &str) -> Option<Value> {
        if self.active_realm.is_some()
            || !self.realm_global_objs.is_empty()
            || !self.deferred_ns_state.is_empty()
            || is_private_key(key)
            || canonical_index_str(key).is_some()
        {
            return None;
        }
        let idx = o.heap_index();
        let start = match self.heap.get(idx) {
            HeapObj::Str(_) | HeapObj::Cons { .. } => {
                if key == "length" || self.str_proto == 0 {
                    return None;
                }
                self.str_proto
            }
            HeapObj::Array(_) => {
                if let Some(m) = self.arr_props.get(&idx) {
                    if let Some(i) = m.pos(key) {
                        let v = m.val_at(i);
                        return (!m.attr_at(i).accessor && !v.is_uninitialized()).then_some(v);
                    }
                }
                if matches!(key, "length" | "raw" | "name") {
                    return None;
                }
                if let Some(v) = self.regexp_result_prop(idx, key) {
                    return Some(v);
                }
                match self.array_eff_proto(idx) {
                    0 => return None,
                    p => p,
                }
            }
            // `re.lastIndex` is a non-configurable own data property whose
            // value lives in the struct (defineProperty writes it through and
            // keeps only attributes aside): a sticky lexer reads it per token.
            HeapObj::RegExp(re) if key == "lastIndex" => return Some(re.last_index),
            HeapObj::RegExp(_) => {
                if self.arr_props.contains_key(&idx)
                    || matches!(key, "length" | "name")
                    || regexp_intrinsic_accessor(key).is_some()
                    || regexp_flag_char(key).is_some()
                    || self.regexp_proto == 0
                {
                    return None;
                }
                match self.proto_of.get_copied(idx) {
                    Some(p) if p.is_heap() => p.heap_index(),
                    Some(_) => return None,
                    None => self.regexp_proto,
                }
            }
            // Their own properties are side-table data too; `size` is an
            // accessor of the prototype, which the walk leaves alone.
            HeapObj::Map { .. }
            | HeapObj::Set(_)
            | HeapObj::WeakMap { .. }
            | HeapObj::WeakSet(_)
            | HeapObj::Date(_)
            | HeapObj::Promise { .. } => {
                if let Some(m) = self.arr_props.get(&idx) {
                    if let Some(i) = m.pos(key) {
                        let v = m.val_at(i);
                        return (!m.attr_at(i).accessor && !v.is_uninitialized()).then_some(v);
                    }
                }
                match self.proto_of.get_copied(idx) {
                    Some(p) if p.is_heap() => p.heap_index(),
                    Some(_) => return None,
                    None => match self.heap.get(idx) {
                        HeapObj::Map { .. } => self.map_proto,
                        HeapObj::Set(_) => self.set_proto,
                        HeapObj::WeakMap { .. } => self.weakmap_proto,
                        HeapObj::WeakSet(_) => self.weakset_proto,
                        HeapObj::Date(_) => self.date_proto,
                        _ => self.promise_proto,
                    },
                }
            }
            _ => return None,
        };
        match self.chain_cached(start, key) {
            Some(ChainHit::Data(v)) => Some(v),
            Some(ChainHit::Absent) => Some(Value::UNDEFINED),
            Some(ChainHit::Getter(_)) => None,
            None => self.plain_chain_data(start, key),
        }
    }

    /// A Proxy handler's trap `name` when the handler is an ordinary object
    /// whose chain answers the read without running code (`plain_chain_data`
    /// from the handler itself): every trap of a proxy looked it up with the
    /// generic Get on every operation. `None` for any other handler (a Proxy,
    /// a class instance, an accessor), and while a realm or deferred
    /// namespace exists: the Get answers those.
    #[inline]
    pub(crate) fn plain_handler_trap(&self, handler: Value, name: &str) -> Option<Value> {
        if !handler.is_heap()
            || self.active_realm.is_some()
            || !self.realm_global_objs.is_empty()
            || !self.deferred_ns_state.is_empty()
        {
            return None;
        }
        self.plain_chain_data(handler.heap_index(), name)
    }

    /// `key` read along a prototype chain of ordinary maps from `start`: the
    /// first level's own data value, or `undefined` past the chain's end.
    /// `None` at an accessor, an uninitialised slot, a class's map, the
    /// global object, a module namespace or any level that is not an
    /// ordinary object (the member walk answers those).
    fn plain_chain_data(&self, start: u32, key: &str) -> Option<Value> {
        let mut cur = start;
        for _ in 0..64 {
            if cur == self.global_this && self.global_this != 0 {
                return None;
            }
            if !self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&cur) {
                return None;
            }
            let HeapObj::Object(m) = self.heap.get(cur) else {
                return None;
            };
            if m.class.is_some() {
                return None;
            }
            if let Some(i) = self.own_pos(m, key) {
                let v = m.val_at(i);
                return (!m.attr_at(i).accessor && !v.is_uninitialized()).then_some(v);
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return Some(Value::UNDEFINED),
                // (A built-in constructor inherits from Function's.)
                None if m.is_ctor => return None,
                None if self.obj_proto != 0 && cur != self.obj_proto => self.obj_proto,
                None => return Some(Value::UNDEFINED),
            };
        }
        None
    }

    /// `f.prototype` on a class or a function that owns one, as the member
    /// walk's `prototype` arm answers it: an assigned override first, else
    /// the (lazily made) prototype object. `None` while a realm or a deferred
    /// namespace exists, and for callables without one.
    pub(crate) fn fn_prototype_read(&mut self, o: Value) -> Option<Value> {
        if self.active_realm.is_some() || !self.realm_global_objs.is_empty() || !self.deferred_ns_state.is_empty() {
            return None;
        }
        if !self.fn_proto_override.is_empty() {
            if let Some(&v) = self.fn_proto_override.get(&o.heap_index()) {
                return Some(v);
            }
        }
        if !self.callable_has_prototype(o) {
            return None;
        }
        self.prototype_of(o)
    }

    pub(crate) fn func_has_prototype(&self, id: u32) -> bool {
        let f = self.func(id as usize);
        // Generator and async-generator functions/methods always own `prototype`.
        if f.is_generator {
            return true;
        }
        // Arrows (lexical_this), concise methods/accessors (non_constructable),
        // and plain async functions do not.
        !(f.lexical_this || f.non_constructable || f.is_async)
    }

    /// Zero-allocation fast path for `fn.name` when the name can be borrowed
    /// directly without building a temporary `String` via `callable_name_length`.
    fn callable_intrinsic_name_fast(&mut self, obj: Value) -> Option<Value> {
        let mut stack_buf = [0u8; 64];
        let stack_len: usize;
        match self.heap.get(obj.heap_index()) {
            HeapObj::Func(fid) | HeapObj::Closure { func: fid, .. } => {
                let raw = self.func(*fid as usize).name.as_str();
                let name = if raw.starts_with('<') { "" } else { raw };
                return Some(self.shared_name_str(name));
            }
            HeapObj::BoundResolver { .. } | HeapObj::CombinatorResolver { .. } => {
                return Some(Value::heap(crate::heap::INTERN_EMPTY));
            }
            HeapObj::NativeClosure { name, .. } => {
                let name = *name;
                return Some(self.shared_name_str(name));
            }
            HeapObj::Native(id) => {
                let id = *id;
                if (native::BUFFER_GETTER_BASE
                    ..native::BUFFER_GETTER_BASE + native::BUFFER_GETTERS.len() as u16)
                    .contains(&id)
                    || (native::SAB_GETTER_BASE
                        ..native::SAB_GETTER_BASE + native::SAB_GETTERS.len() as u16)
                        .contains(&id)
                {
                    return None;
                }
                let name = native::proto_method(id)
                    .map(|(n, _, _)| n)
                    .or_else(|| native::math_method(id).map(|(n, _, _)| n))
                    .or_else(|| native::static_name_length(id).map(|(n, _)| n))?;
                return Some(self.shared_name_str(name));
            }
            HeapObj::Class(c) => {
                let name = if c.name.starts_with('<') {
                    ""
                } else {
                    c.name.as_str()
                };
                if name.len() > stack_buf.len() {
                    return None;
                }
                stack_len = name.len();
                stack_buf[..stack_len].copy_from_slice(name.as_bytes());
            }
            HeapObj::Wrapped { name, .. } => {
                if name.len() > stack_buf.len() {
                    return None;
                }
                stack_len = name.len();
                stack_buf[..stack_len].copy_from_slice(name.as_bytes());
            }
            _ => return None,
        }
        let s = core::str::from_utf8(&stack_buf[..stack_len]).ok()?;
        Some(self.shared_name_str(s))
    }

    /// The string `name` of a function or a class: the one the key cache holds
    /// for that text, where it can. Each read of `f.name` made a new one.
    #[inline]
    fn shared_name_str(&mut self, name: &str) -> Value {
        // The cache is keyed by a property's internal text, which spells a
        // string beginning "@@" another way.
        if name.starts_with("@@") {
            return Value::heap(self.heap.alloc_str_copy(name));
        }
        match self.cached_key_str_front(name) {
            Some(v) => v,
            None => self.alloc_key_str(name.to_string()),
        }
    }

    /// `f.name` of a function or class that has the name it was made with.
    /// `None` for any other value, and where the program changed or removed
    /// the property.
    pub(crate) fn callable_name_read(&mut self, f: Value) -> Option<Value> {
        match self.heap.get(f.heap_index()) {
            HeapObj::Func(_) | HeapObj::Closure { .. } | HeapObj::Class(_) | HeapObj::Native(_) => {
                self.callable_intrinsic_value(f, "name")
            }
            _ => None,
        }
    }

    /// The current value of a callable's `name`/`length` own property (allocating
    /// the name string), or None if absent/deleted.
    pub(crate) fn callable_intrinsic_value(&mut self, obj: Value, key: &str) -> Option<Value> {
        if !self.callable_has_intrinsic(obj, key) {
            return None;
        }
        if key == "name" && !self.fn_name_override.is_empty() {
            if let Some(&v) = self.fn_name_override.get(&obj.heap_index()) {
                return Some(v);
            }
        }
        if key == "name" && crate::vm::zero_alloc_intrinsic_has_enabled() {
            if let Some(v) = self.callable_intrinsic_name_fast(obj) {
                return Some(v);
            }
        }
        let (nm, len) = match self.plain_callable_length(obj) {
            Some(len) if key == "length" => (String::new(), len),
            _ => self.callable_name_length(obj)?,
        };
        Some(if key == "name" {
            self.alloc_str(nm)
        } else if len.is_finite() && len >= 0.0 && len <= i32::MAX as f64 && len.fract() == 0.0 {
            // Keep the common case an integer Value (no representation change);
            // only +Infinity / a length past i32 range needs a double.
            Value::int(len as i32)
        } else {
            Value::num(len)
        })
    }

    #[inline]
    pub(crate) fn get_prop(&mut self, obj: Value, key: &str) -> Result<Value, Thrown> {
        self.get_member(obj, key, obj)
    }

    /// Read `key` from an exotic object (Map/Set/Date/Promise/…): a defineProperty
    /// own property in the generic `arr_props` side table (invoking a getter with
    /// `this = obj`), else delegate to the type's prototype. Lets these objects
    /// carry own properties defined via `Object.defineProperty`.
    /// Whether a Map or Set's `size` is its live length without a lookup: no
    /// replaced [[Prototype]] (a subclass's or `setPrototypeOf`'s, which may
    /// define its own `size`), no own `size` property, and its prototype's
    /// `size` still the intrinsic getter. A redefined or deleted one is
    /// observable, and was ignored.
    pub(crate) fn plain_collection_size(&self, idx: u32, is_map: bool) -> bool {
        use crate::vm::native::{MAP_SIZE_GET, SET_SIZE_GET};
        if self.proto_of.contains_key(&idx)
            || (!self.arr_props.is_empty()
                && self.arr_props.get(&idx).is_some_and(|m| m.pos("size").is_some()))
        {
            return false;
        }
        let (holder, id) = if is_map {
            (self.map_proto, MAP_SIZE_GET)
        } else {
            (self.set_proto, SET_SIZE_GET)
        };
        let HeapObj::Object(p) = self.heap.get(holder) else {
            return false;
        };
        self.own_pos(p, "size").is_some_and(|i| {
            let g = p.val_at(i);
            p.attr_at(i).accessor
                && g.is_heap()
                && matches!(self.heap.get(g.heap_index()), HeapObj::Native(n) if *n == id)
        })
    }

    pub(crate) fn exotic_own_or_proto(
        &mut self,
        obj: Value,
        receiver: Value,
        proto: u32,
        key: &str,
    ) -> Result<Value, Thrown> {
        let found = self
            .arr_props
            .get(&obj.heap_index())
            .and_then(|m| m.pos(key).map(|i| (m.attr_at(i).accessor, m.val_at(i))));
        if let Some((is_accessor, v)) = found {
            if is_accessor {
                return if v == Value::UNDEFINED {
                    Ok(Value::UNDEFINED)
                } else {
                    self.call_value(v, receiver, &[])
                };
            }
            return Ok(v);
        }
        // A SUBCLASS instance (`class X extends Map/Set/Promise/Date/…`) is the builtin
        // variant re-branded with its own prototype recorded in `proto_of` (which chains
        // to the builtin's prototype), so resolve through it — subclass methods AND the
        // inherited builtin methods both resolve. A plain builtin instance has no
        // `proto_of` entry → the builtin's default prototype. A NULL entry
        // (`Object.setPrototypeOf(x, null)`) ends the chain: nothing inherited
        // (B289 — it used to fall back to the default prototype).
        let eff = match self.proto_of.get_copied(obj.heap_index()) {
            Some(p) if !p.is_heap() => return Ok(Value::UNDEFINED),
            Some(p) => p.heap_index(),
            None => proto,
        };
        // Accessor-aware so an inherited getter on the type's prototype (e.g. a
        // user-redefined `set`/`add`) is INVOKED with the receiver (`obj` itself
        // unless the read came up a chain or through `Reflect.get`), not
        // returned as the raw getter function.
        self.proto_member_get(eff, key, receiver)
    }

    /// Resolve `key` for class instance `inst` (heap index; its own map has
    /// already missed) on the member tables of `class` and the classes it
    /// extends.
    ///
    /// The tables are a cache of the classes' prototype objects, valid only
    /// while `note_class_proto_mutation` has not flagged a level
    /// (`proto_dirty`) and the instance itself was never re-prototyped. A
    /// level that no longer qualifies hands the lookup to the live object.
    /// Private names never live on a prototype, so they always read the tables.
    #[inline]
    pub(crate) fn invalidate_class_member_cache(&mut self) {
        let next = self.class_member_gc_epoch.wrapping_add(1);
        if next == 0 {
            for slot in self.class_member_cache.iter() {
                slot.set(ClassMemberSlot::EMPTY);
            }
            self.class_member_gc_epoch = 1;
        } else {
            self.class_member_gc_epoch = next;
        }
    }

    #[inline]
    pub(crate) fn class_member_lookup(&self, inst: u32, class: u32, key: &str) -> ClassLookup {
        let b = key.as_bytes();
        let public = !is_private_key(key);
        // Check per-instance explicit `[[Prototype]]` first (O(1) flat SlotTable
        // read): avoids hashing/class-load for re-prototyped instances AND lets
        // non-reprototyped instances of a `reproto_instances` class remain 100%
        // cacheable in `class_member_cache`.
        if public {
            if let Some(p) = self.class_inst_proto_copied(inst) {
                return ClassLookup::Live(p);
            }
        }
        let cache_key = if b.len() <= 32 {
            let w = key_words4(b);
            let mut h = class.wrapping_mul(0x9E37_79B1) ^ (b.len() as u32);
            let m0 = w[0] ^ w[2].rotate_left(13);
            let m1 = w[1] ^ w[3].rotate_left(29);
            h ^= (m0 as u32).wrapping_mul(0x85EB_CA77);
            h ^= ((m0 >> 32) as u32).wrapping_mul(0xC2B2_AE35);
            h ^= (m1 as u32).wrapping_mul(0x27D4_EB2D);
            h ^= ((m1 >> 32) as u32).wrapping_mul(0x1656_67B1);
            let slot_idx = (h as usize) & (CLASS_MEMBER_CACHE_SLOTS - 1);
            let e = self.class_member_cache[slot_idx].get();
            if e.kind != 0
                && e.gc_epoch == self.class_member_gc_epoch
                && e.proto_epoch == self.class_proto_epoch
                && e.class == class
                && e.len == b.len() as u16
                && same_words(&e.w, &w)
            {
                return match e.kind {
                    1 => ClassLookup::Miss,
                    2 => ClassLookup::Method(Value::from_bits(e.v0)),
                    3 => ClassLookup::Accessor {
                        getter: Value::from_bits(e.v0),
                        setter: Value::from_bits(e.v1),
                    },
                    _ => ClassLookup::Live(Value::from_bits(e.v0)),
                };
            }
            Some((slot_idx, w))
        } else {
            None
        };
        let mut cur = Some(class);
        let cacheable = cache_key.is_some();
        while let Some(cidx) = cur {
            let HeapObj::Class(c) = self.heap.get(cidx) else {
                break;
            };
            if public {
                if c.proto_dirty {
                    // Resume at the NEAREST level whose prototype exists, not
                    // at this farther diverged one: a nearer prototype can
                    // still carry keys no table declares (`C.prototype.x = f`
                    // while only `B.prototype` diverged), and its
                    // `[[Prototype]]` links every farther level anyway.
                    let mut lvl = Some(class);
                    while let Some(l) = lvl {
                        if let Some(&p) = self.prototypes.get(&l) {
                            let pv = Value::heap(p);
                            if cacheable {
                                if let Some((slot_idx, w)) = cache_key {
                                    self.class_member_cache[slot_idx].set(ClassMemberSlot {
                                        class,
                                        proto_epoch: self.class_proto_epoch,
                                        gc_epoch: self.class_member_gc_epoch,
                                        len: b.len() as u16,
                                        kind: 4,
                                        w,
                                        v0: pv.bits(),
                                        v1: 0,
                                    });
                                }
                            }
                            return ClassLookup::Live(pv);
                        }
                        // A level whose prototype was never made still owns
                        // its `constructor` (the class), which no table holds
                        // and the farther prototype resumed at would answer
                        // with its own class instead.
                        if key == "constructor" {
                            let lv = Value::heap(l);
                            if cacheable {
                                if let Some((slot_idx, w)) = cache_key {
                                    self.class_member_cache[slot_idx].set(ClassMemberSlot {
                                        class,
                                        proto_epoch: self.class_proto_epoch,
                                        gc_epoch: self.class_member_gc_epoch,
                                        len: b.len() as u16,
                                        kind: 2,
                                        w,
                                        v0: lv.bits(),
                                        v1: 0,
                                    });
                                }
                            }
                            return ClassLookup::Method(lv);
                        }
                        if l == cidx {
                            break;
                        }
                        lvl = match self.heap.get(l) {
                            HeapObj::Class(lc) => lc.parent,
                            _ => None,
                        };
                    }
                }
            }
            if let Some((_, v)) = c.methods.iter().find(|(k, _)| k == key) {
                if cacheable {
                    if let Some((slot_idx, w)) = cache_key {
                        self.class_member_cache[slot_idx].set(ClassMemberSlot {
                            class,
                            proto_epoch: self.class_proto_epoch,
                            gc_epoch: self.class_member_gc_epoch,
                            len: b.len() as u16,
                            kind: 2,
                            w,
                            v0: v.bits(),
                            v1: 0,
                        });
                    }
                }
                return ClassLookup::Method(*v);
            }
            let getter = c.getters.iter().find(|(k, _)| k == key).map(|(_, v)| *v);
            // A setter-only accessor is still an own property of this level's
            // prototype: it shadows a farther getter (Get → undefined).
            let setter = if public {
                c.setters.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
            } else {
                None
            };
            if getter.is_some() || setter.is_some() {
                let g = getter.unwrap_or(Value::UNDEFINED);
                let s = setter.unwrap_or(Value::UNDEFINED);
                if cacheable {
                    if let Some((slot_idx, w)) = cache_key {
                        self.class_member_cache[slot_idx].set(ClassMemberSlot {
                            class,
                            proto_epoch: self.class_proto_epoch,
                            gc_epoch: self.class_member_gc_epoch,
                            len: b.len() as u16,
                            kind: 3,
                            w,
                            v0: g.bits(),
                            v1: s.bits(),
                        });
                    }
                }
                return ClassLookup::Accessor {
                    getter: g,
                    setter: s,
                };
            }
            // This level's prototype has the class as its `constructor`, made
            // or not: a change of that property retires the level's tables
            // (`class_chain_declares`).
            if key == "constructor" {
                let v = Value::heap(cidx);
                if let Some((slot_idx, w)) = cache_key {
                    self.class_member_cache[slot_idx].set(ClassMemberSlot {
                        class,
                        proto_epoch: self.class_proto_epoch,
                        gc_epoch: self.class_member_gc_epoch,
                        len: b.len() as u16,
                        kind: 2,
                        w,
                        v0: v.bits(),
                        v1: 0,
                    });
                }
                return ClassLookup::Method(v);
            }
            cur = c.parent;
        }
        if cacheable {
            if let Some((slot_idx, w)) = cache_key {
                self.class_member_cache[slot_idx].set(ClassMemberSlot {
                    class,
                    proto_epoch: self.class_proto_epoch,
                    gc_epoch: self.class_member_gc_epoch,
                    len: b.len() as u16,
                    kind: 1,
                    w,
                    v0: 0,
                    v1: 0,
                });
            }
        }
        ClassLookup::Miss
    }

    /// Where class instance `inst`'s ordinary prototype walk resumes once no
    /// member table declares the key: its explicit `[[Prototype]]`, else the
    /// nearest class level whose prototype object exists (an unmaterialized
    /// level cannot have been mutated, so its tables are all of it — and a
    /// materialized level's `[[Prototype]]` already links every farther one),
    /// else where the class chain leaves the classes. `&self`: nothing is
    /// materialized here.
    pub(crate) fn class_instance_live_proto(&self, inst: u32, class: u32) -> Value {
        if let Some(p) = self.class_inst_proto_copied(inst) {
            return p;
        }
        let mut cur = class;
        loop {
            if let Some(&p) = self.prototypes.get(&cur) {
                return Value::heap(p);
            }
            let HeapObj::Class(c) = self.heap.get(cur) else {
                break;
            };
            if c.extends_null {
                return Value::NULL;
            }
            match c.parent {
                Some(par) if matches!(self.heap.get(par), HeapObj::Class(_)) => cur = par,
                // A built-in or plain-function parent: the prototype object it
                // had when this class was defined.
                Some(_) => return c.proto_parent,
                None => break,
            }
        }
        if self.obj_proto != 0 {
            Value::heap(self.obj_proto)
        } else {
            Value::NULL
        }
    }

    /// The plain function an instance of `class` inherits as `key` from the
    /// prototype object of `class` or of a class it extends, where no member
    /// table answers: `C.prototype.m = function () {}`, or a declared method
    /// assigned anew. `None` for an accessor, for any other value, and for a
    /// key found past the classes' own prototype objects.
    ///
    /// The caller may cache the answer for the class as it caches a declared
    /// method: every prototype object the walk read remembers the key
    /// (`LiveKeys`), so a change of it there moves the class's version and
    /// `class_proto_epoch` (`note_class_proto_mutation`), and so does a
    /// nearer level's prototype object when it is made.
    ///
    /// The caller has asked `class_member_lookup`, and knows that the
    /// instance has no property `key` and no [[Prototype]] of its own.
    pub(crate) fn class_live_method(&self, class: u32, key: &str) -> Option<Value> {
        // A level without a prototype object still owns its `constructor`.
        if !live_method_enabled() || key == "constructor" {
            return None;
        }
        let mut level = class;
        let start = loop {
            if let Some(&p) = self.prototypes.get(&level) {
                break p;
            }
            let HeapObj::Class(c) = self.heap.get(level) else {
                return None;
            };
            if c.extends_null {
                return None;
            }
            level = c.parent?;
        };
        let level_of = |obj: u32| -> Option<(&crate::heap::ClassData, &ObjMap)> {
            let &owner = self.class_proto_owner.get(&obj)?;
            if self.prototypes.get(&owner) != Some(&obj) {
                return None;
            }
            match (self.heap.get(owner), self.heap.get(obj)) {
                (HeapObj::Class(c), HeapObj::Object(m)) if m.class_proto => Some((c, m)),
                _ => None,
            }
        };
        let mut cur = start;
        let (holder, found) = loop {
            let (_, m) = level_of(cur)?;
            if let Some(i) = m.pos(key) {
                if m.is_accessor_at(i) {
                    return None;
                }
                break (cur, m.val_at(i));
            }
            cur = self.proto_of.get_copied(cur).filter(|p| p.is_heap())?.heap_index();
        };
        // An arrow keeps the `this` it was made with, which a declared
        // method's callers do not look for.
        let func = match self.heap.get(found.is_heap().then(|| found.heap_index())?) {
            HeapObj::Func(f) => *f,
            HeapObj::Closure { func, .. } => *func,
            _ => return None,
        };
        if self.func(func as usize).lexical_this {
            return None;
        }
        let mut cur = start;
        loop {
            if !level_of(cur)?.0.live_keys.note_cached(key) {
                return None;
            }
            if cur == holder {
                return Some(found);
            }
            cur = self.proto_of.get_copied(cur)?.heap_index();
        }
    }

    /// Does `key` name a declared member (method, getter or setter) of `class`
    /// or of any class it extends? `constructor` is one of every class.
    pub(crate) fn class_chain_declares(&self, class: u32, key: &str) -> bool {
        if key == "constructor" {
            return true;
        }
        let mut cur = Some(class);
        while let Some(cidx) = cur {
            match self.heap.get(cidx) {
                HeapObj::Class(c) => {
                    if c.methods.iter().any(|(k, _)| k == key)
                        || c.getters.iter().any(|(k, _)| k == key)
                        || c.setters.iter().any(|(k, _)| k == key)
                    {
                        return true;
                    }
                    cur = c.parent;
                }
                _ => break,
            }
        }
        false
    }

    /// Inherited lookups depend on every class along the chain. A method
    /// read on a parentless class depends only on that class, so advance
    /// its version as well. All class member invalidation goes through here.
    pub(crate) fn note_class_member_change(&mut self, class: u32) {
        self.heap.version_step(class);
        self.class_proto_epoch = self.class_proto_epoch.wrapping_add(1);
    }

    /// A mutation is about to land on object `obj_idx`. When that object is a
    /// class's materialized prototype and the change can alter what the
    /// class's member tables answer — `key` is declared by the class or an
    /// ancestor (an assignment, redefinition or delete of it), or `key` is
    /// `None` (freeze/seal/preventExtensions, a `[[Prototype]]` change) —
    /// retire the tables for that level (`ClassData::proto_dirty`, sticky) and
    /// advance `class_proto_epoch` so every class-keyed cache misses. Keys no
    /// table declares cannot disagree with a table: a table miss already falls
    /// through to the live chain.
    pub(crate) fn note_class_proto_mutation(&mut self, obj_idx: u32, key: Option<&str>) {
        #[cfg(jit_native)]
        if !self.const_watched_objs.is_empty() && self.const_watched_objs.contains(&obj_idx) {
            self.heap.version_step(obj_idx);
            self.const_watched_invalidated.insert(obj_idx);
        }
        if self.class_proto_owner.is_empty() {
            return;
        }
        let Some(&class) = self.class_proto_owner.get(&obj_idx) else {
            return;
        };
        // A live-chain memo may hold the value of an ordinary writable
        // prototype slot. Reassignment can leave both its shape and the
        // class tables unchanged. Invalidate the guarded chain even for
        // an already dirty class or a key absent from the tables.
        #[cfg(jit_native)]
        if self.heap.version_of(obj_idx) & crate::heap::VERSION_GUARD != 0
            && !self.const_watched_objs.contains(&obj_idx)
        {
            self.heap.version_step(obj_idx);
        }
        // A key that caches answer from this object (`class_live_method`),
        // whatever the tables say of it.
        if matches!(self.heap.get(class), HeapObj::Class(c) if c.live_keys.note_change(key)) {
            self.note_class_member_change(class);
        }
        if self.prototypes.get(&class) != Some(&obj_idx) {
            return;
        }
        match self.heap.get(class) {
            HeapObj::Class(c) if !c.proto_dirty => {}
            _ => return,
        }
        if let Some(k) = key {
            if !self.class_chain_declares(class, k) {
                return;
            }
        }
        if let HeapObj::Class(c) = self.heap.get_mut(class) {
            c.proto_dirty = true;
        }
        self.note_class_member_change(class);
    }

    /// `key` of object `obj_idx` is about to be redefined or deleted. For a
    /// built-in constructor's `name`, keep the name it was created with
    /// (`Vm::ctor_initial_name`) — the text `Function.prototype.toString`
    /// renders must stay a well-formed NativeFunction.
    pub(crate) fn note_ctor_name_mutation(&mut self, obj_idx: u32, key: &str) {
        if key != "name" || self.ctor_initial_name.contains_key(&obj_idx) {
            return;
        }
        let name = match self.heap.get(obj_idx) {
            HeapObj::Object(m) if m.is_ctor => m
                .get("name")
                .filter(|v| v.is_heap() && self.heap.is_str_like(v.heap_index()))
                .map(|v| self.display(v)),
            _ => None,
        };
        if let Some(n) = name {
            self.ctor_initial_name.insert(obj_idx, n);
        }
    }

    /// Fast `proto_of.has(idx)` for a proven class instance (`m.class.is_some()`),
    /// short-circuited by the monotonic `JIT_SLOW_CLASS_REPROTO` latch.
    #[inline(always)]
    pub(crate) fn class_inst_has_proto(&self, idx: u32) -> bool {
        if crate::vm::class_reproto_latch_enabled()
            && (self.heap.hot.jit_slow_flags & crate::heap::JIT_SLOW_CLASS_REPROTO) == 0
        {
            debug_assert!(
                !self.proto_of.has(idx),
                "missed note_class_instance_reproto for slot {idx}"
            );
            return false;
        }
        self.proto_of.has(idx)
    }

    /// Fast `proto_of.get_copied(idx)` for a proven class instance
    /// (`m.class.is_some()`), short-circuited by `JIT_SLOW_CLASS_REPROTO`.
    #[inline(always)]
    pub(crate) fn class_inst_proto_copied(&self, idx: u32) -> Option<Value> {
        if crate::vm::class_reproto_latch_enabled()
            && (self.heap.hot.jit_slow_flags & crate::heap::JIT_SLOW_CLASS_REPROTO) == 0
        {
            debug_assert!(
                !self.proto_of.has(idx),
                "missed note_class_instance_reproto for slot {idx}"
            );
            return None;
        }
        self.proto_of.get_copied(idx)
    }

    /// Object `obj_idx` is getting an explicit `[[Prototype]]`. For a class
    /// instance, flag its class (`ClassData::reproto_instances`, sticky) so its
    /// instances' lookups consult `proto_of` before the member tables.
    pub(crate) fn note_class_instance_reproto(&mut self, obj_idx: u32) {
        let class = match self.heap.get(obj_idx) {
            HeapObj::Object(m) => m.class,
            _ => None,
        };
        let Some(class) = class else {
            return;
        };
        self.heap
            .set_jit_slow_flag(crate::heap::JIT_SLOW_CLASS_REPROTO, true);
        let flipped = match self.heap.get_mut(class) {
            HeapObj::Class(c) if !c.reproto_instances => {
                c.reproto_instances = true;
                true
            }
            _ => false,
        };
        if flipped {
            self.note_class_member_change(class);
        }
    }

    /// Record that `HeapObj::Array` slot `idx` is receiving a `proto_of` entry.
    /// `reproto == true` for post-creation `[[Prototype]]` mutations and
    /// cross-realm array creation (affecting `NewArrayLit` / `IterToArray`),
    /// `false` for `Array` subclass constructors (`new NodeList()`, `@@species`).
    #[inline(always)]
    pub(crate) fn note_array_custom_proto(&mut self, idx: u32, reproto: bool) {
        #[cfg(jit_native)]
        if matches!(self.heap.get(idx), HeapObj::Array(_)) {
            self.jit.hot.any_array_custom_proto = 1;
            if reproto {
                self.jit.hot.array_reproto = 1;
            }
        }
        #[cfg(not(jit_native))]
        let _ = (idx, reproto);
    }

    /// Property GET with an explicit `receiver` — the original object a lookup
    /// started from. It equals `obj` at the top level; during prototype-chain
    /// delegation `obj` advances up the chain while `receiver` stays the original,
    /// so an INHERITED accessor's getter is invoked with the correct `this`.
    pub(crate) fn get_member(
        &mut self,
        obj: Value,
        key: &str,
        receiver: Value,
    ) -> Result<Value, Thrown> {
        // FAST PATH: walk plain-Object own maps + the `proto_of` chain directly.
        // A read on a plain (non-constructor, non-global, non-namespace) Object —
        // the overwhelmingly common case — pays NONE of the exotic machinery in
        // the slow path (deferred-namespace trigger, realm globals, boxed-string
        // indices, callable name/length/prototype intrinsics, the RegExp/
        // TypedArray/Temporal/Intl discriminant probe chain: all vacuous for
        // it). Every condition that could make one of those branches fire for
        // an Object receiver BAILS to the slow path, and the walk performs no
        // side effects, so a mid-chain bail delegates the CURRENT chain object
        // to the slow path exactly like the Object arm's own recursion would.
        let mut cur = obj;
        if self.deferred_ns_state.is_empty() {
            while cur.is_heap() {
                let ci = cur.heap_index();
                // The global object and realm/namespace exotics have LIVE slot
                // semantics layered over their ObjMap, and %Array.prototype% is
                // an Array exotic Object with a synthesized virtual `length` —
                // slow path for all of them.
                if (ci == self.global_this && self.global_this != 0)
                    || (ci == self.arr_proto && self.arr_proto != 0)
                    || (!self.module_namespaces.is_empty()
                        && self.module_namespaces.contains_key(&ci))
                    || (!self.realm_global_objs.is_empty()
                        && self.realm_global_objs.contains_key(&ci))
                {
                    break;
                }
                // Ok(hit) | Err(class of the instance on an own miss).
                let step = {
                    let m = match self.heap.get(ci) {
                        // A builtin-constructor Object synthesizes `prototype`
                        // ahead of its own map — slow path.
                        HeapObj::Object(m) if !m.is_ctor => m,
                        _ => break,
                    };
                    match self.own_pos(m, key) {
                        Some(i) => Ok((m.attr_at(i), m.val_at(i))),
                        None => Err(m.class),
                    }
                };
                match step {
                    Ok((a, raw)) => {
                        if a.accessor {
                            // `raw` is the getter (UNDEFINED ⇒ no getter ⇒ undefined).
                            return if raw == Value::UNDEFINED {
                                Ok(Value::UNDEFINED)
                            } else {
                                self.call_value(raw, receiver, &[])
                            };
                        }
                        return Ok(raw);
                    }
                    Err(Some(class)) => {
                        // Class-INSTANCE own miss: resolve an inherited method/
                        // getter on the class chain inline — identical to the
                        // Object arm's resolution in the slow path, which would
                        // otherwise charge the whole exotic preamble to every
                        // hot `obj.method()` / class-getter read. A table level
                        // that no longer describes its prototype continues the
                        // walk on the live object; a chain miss (or a non-Class
                        // link) bails to the slow path.
                        match self.class_member_lookup(ci, class, key) {
                            ClassLookup::Method(mv) => return Ok(mv),
                            ClassLookup::Accessor { getter, .. } => {
                                return if getter == Value::UNDEFINED {
                                    Ok(Value::UNDEFINED)
                                } else {
                                    self.call_value(getter, receiver, &[])
                                };
                            }
                            ClassLookup::Live(p) => {
                                if !p.is_heap() {
                                    return Ok(Value::UNDEFINED);
                                }
                                cur = p;
                                continue;
                            }
                            ClassLookup::Miss => {
                                // An unmaterialized class prototype still owns
                                // its `constructor` back-reference; fall back to
                                // `get_member_slow` so `prototype_of` resolves it.
                                if key == "constructor" {
                                    break;
                                }
                                let p = self.class_instance_live_proto(ci, class);
                                if !p.is_heap() {
                                    return Ok(Value::UNDEFINED);
                                }
                                cur = p;
                                continue;
                            }
                        }
                    }
                    Err(None) => {}
                }
                // [[Prototype]] step — the Object arm's resolution for a plain
                // object: an explicit proto_of entry, else %Object.prototype%.
                match self.proto_of.get_copied(ci) {
                    Some(p) => {
                        if !p.is_heap() {
                            return Ok(Value::UNDEFINED); // null-prototype chain end
                        }
                        cur = p;
                    }
                    None => {
                        if self.obj_proto == 0 || ci == self.obj_proto {
                            return Ok(Value::UNDEFINED);
                        }
                        cur = Value::heap(self.obj_proto);
                    }
                }
            }
        }
        self.get_member_slow(cur, key, receiver)
    }

    /// The full (exotic-aware) property GET — see [`Vm::get_member`], whose
    /// fast path handles the plain-Object chain and delegates everything else
    /// (and every chain object it bails on) here.
    /// A Proxy's [[Get]] (10.5.8) of `key` for `receiver`: the `get` trap
    /// with its post-call invariant, or, with no trap, the target's [[Get]].
    /// The proxy's parts come from `proxy_parts`.
    pub(crate) fn proxy_get(
        &mut self,
        target: Value,
        handler: Value,
        revoked: bool,
        key: &str,
        receiver: Value,
    ) -> Result<Value, Thrown> {
        self.proxy_get_kv(target, handler, revoked, key, None, receiver)
    }

    /// The text of `key` when a Proxy trap can take `key` itself as its
    /// property key: a well-formed string not spelt `@@…` (which `key_of`
    /// escapes), flattened first. The text is copied into `buf`, or into
    /// `spill` past 64 bytes, for the invariant checks after the trap.
    /// `None` for any other key, which keeps the general path.
    pub(crate) fn proxy_string_key<'b>(
        &mut self,
        key: Value,
        buf: &'b mut [u8; 64],
        spill: &'b mut String,
    ) -> Option<&'b str> {
        if !key.is_heap() {
            return None;
        }
        self.heap.flatten(key.heap_index());
        let HeapObj::Str(js) = self.heap.get(key.heap_index()) else {
            return None;
        };
        if !js.is_wellformed() {
            return None;
        }
        let s = js.as_str_wf();
        if s.starts_with("@@") {
            return None;
        }
        if s.len() <= buf.len() {
            let n = s.len();
            buf[..n].copy_from_slice(s.as_bytes());
            // Copied from a `str`, so always valid; checked, as the
            // safe-sandbox profile allows no `unsafe`.
            std::str::from_utf8(&buf[..n]).ok()
        } else {
            *spill = s.to_owned();
            Some(spill.as_str())
        }
    }

    /// `p[k]` for a Proxy `p` and a string key (`get_index`): the `get` trap
    /// takes `key` as it stands. The general route spelt it as a `String`
    /// for `get_prop`, and the trap call spelt it back into a heap string
    /// through `key_to_value`'s table. `Ok(None)` when `obj` is not a proxy
    /// or `key` is not such a string.
    pub(crate) fn proxy_get_value_key(&mut self, obj: Value, key: Value) -> Result<Option<Value>, Thrown> {
        let Some((target, handler, revoked)) = self.proxy_parts(obj.heap_index()) else {
            return Ok(None);
        };
        let (mut buf, mut spill) = ([0u8; 64], String::new());
        let Some(k) = self.proxy_string_key(key, &mut buf, &mut spill) else {
            return Ok(None);
        };
        self.proxy_get_kv(target, handler, revoked, k, Some(key), obj).map(Some)
    }

    /// [`Self::proxy_get`], where `kv`, when given, is `key` as a value,
    /// which the trap takes instead of `key_to_value(key)`'s.
    fn proxy_get_kv(
        &mut self,
        target: Value,
        handler: Value,
        revoked: bool,
        key: &str,
        kv: Option<Value>,
        receiver: Value,
    ) -> Result<Value, Thrown> {
        if revoked {
            return Err(Thrown::from_static(
                "TypeError: Cannot perform 'get' on a revoked proxy",
            ));
        }
        match self.proxy_trap(handler, "get")? {
            Some(trap) => {
                let kv = match kv {
                    Some(v) => v,
                    None => self.key_to_value(key),
                };
                // 10.5.8 [[Get]](P, Receiver): the trap's third argument is
                // the RECEIVER, which is only the proxy itself for a direct
                // read — reading through a child (`Object.create(p).x`) or
                // `Reflect.get(p, k, other)` must hand the trap that object.
                let r = self.call_value(trap, handler, &[target, kv, receiver])?;
                // Invariant: a non-configurable, non-writable target data
                // property must be reported with its actual value; a
                // non-configurable accessor with no getter must report
                // undefined.
                if let Some((is_data, value, writable, has_get, _)) =
                    self.proxy_target_desc(target, key, r)?
                {
                    if is_data && !writable && !self.same_value(r, value) {
                        return Err(Thrown::from_static("TypeError: 'get' on proxy: property is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value"));
                    }
                    if !is_data && !has_get && r != Value::UNDEFINED {
                        return Err(Thrown::from_static("TypeError: 'get' on proxy: property is a non-configurable accessor property on the proxy target and does not have a getter function"));
                    }
                }
                Ok(r)
            }
            None => self.with_native_recursion_guard(|vm| vm.get_member(target, key, receiver)),
        }
    }

    pub(crate) fn get_member_slow(
        &mut self,
        obj: Value,
        key: &str,
        receiver: Value,
    ) -> Result<Value, Thrown> {
        self.defer_check(obj, key)?; // a deferred-namespace Get may evaluate
        // A callable's or built-in iterator's data property (`fn.bind`,
        // `it.next`) where nothing below can apply: no realm or deferred
        // namespace, none of the keys synthesized for callables, no own
        // property beyond the ones those arms read first.
        if obj.is_heap() {
            if let Some(v) = self.callable_iter_data_read(obj, key) {
                return Ok(v);
            }
        }
        // Inside a ShadowRealm's evaluate, `globalThis.x` reads the REALM's
        // own binding for x when one exists (bare `x` and `globalThis.x`
        // alias the same realm slot).
        // (A `$262.createRealm()` child has a global object of its OWN — a
        // reference to the main global from child code is an OrdinaryGet
        // (10.1.8) on that object, never the child's binding table.)
        if let Some(rid) = self.active_realm {
            if obj.is_heap()
                && self.global_this != 0
                && obj.heap_index() == self.global_this
                && !self.realm_global_objs.contains_key(&rid)
            {
                if let Some(&s) = self
                    .realm_globals
                    .iter()
                    .find(|&&(r, _)| r == rid)
                    .and_then(|(_, m)| m.get(key))
                {
                    let v = self
                        .globals
                        .get(s as usize)
                        .copied()
                        .unwrap_or(Value::UNDEFINED);
                    return Ok(if v.is_uninitialized() {
                        Value::UNDEFINED
                    } else {
                        v
                    });
                }
            }
        }
        // A createRealm child's GLOBAL object (read from ANY realm): a name the
        // child's own binding table holds (a `var` from its eval/Function code,
        // or a value previously written through this object) reads the LIVE
        // binding — `other.x` and a bare `x` inside the child alias one slot.
        // An UNINITIALIZED slot (a reference that never wrote) falls through to
        // the ordinary own-property path.
        if !self.realm_global_objs.is_empty()
            && obj.is_heap()
            && self.realm_global_objs.contains_key(&obj.heap_index())
        {
            if let Some(&s) = self
                .realm_globals
                .iter()
                .find(|&&(r, _)| r == obj.heap_index())
                .and_then(|(_, m)| m.get(key))
            {
                let v = self
                    .globals
                    .get(s as usize)
                    .copied()
                    .unwrap_or(Value::UNDEFINED);
                if !v.is_uninitialized() {
                    return Ok(v);
                }
            }
        }
        // Proxy `get` trap (or fall through to the target).
        if obj.is_heap() {
            if let Some((target, handler, revoked)) = self.proxy_parts(obj.heap_index()) {
                return self.proxy_get(target, handler, revoked, key, receiver);
            }
            // Module Namespace exotic [[Get]]: an exported name reads its LIVE
            // per-module slot (so a re-assignment inside the module is observed),
            // not the snapshot in the ObjMap. Non-export keys (e.g. @@toStringTag)
            // fall through to the ordinary lookup below.
            if let Some(slot_map) = self.module_namespaces.get(&obj.heap_index()) {
                if let Some(&slot) = slot_map.get(key) {
                    let v = self
                        .globals
                        .get(slot as usize)
                        .copied()
                        .unwrap_or(Value::UNDEFINED);
                    // A TDZ (uninitialized let/const/class) binding read
                    // through the namespace throws ReferenceError.
                    if v.is_uninitialized() {
                        return Err(Thrown::join3("ReferenceError: Cannot access '", &*key, "' before initialization"));
                    }
                    return Ok(v);
                }
            }
        }
        if !obj.is_heap() {
            // Reading a property of null/undefined throws a TypeError (matches
            // JS); other primitives (number/bool) have no own props here → undef.
            if obj.is_nullish() {
                return Err(Thrown::join(&[
                    "TypeError: Cannot read properties of ",
                    if obj.is_null() { "null" } else { "undefined" },
                    " (reading '",
                    guest_key_text(key),
                    "')",
                ]));
            }
            // A number/boolean PRIMITIVE delegates method-as-value access to
            // Number/Boolean.prototype (`(5).toFixed`, `true.valueOf`) — through
            // the accessor-AWARE walk, so a defineProperty'd getter on the
            // prototype is invoked with the primitive as receiver.
            if obj.is_number() {
                // Inside a createRealm child, primitive member access resolves
                // through the CHILD's prototype image (active_realm_proto is the
                // identity in the main realm).
                let p = self.active_realm_proto(self.num_proto);
                return self.proto_member_get(p, key, obj);
            }
            if obj.is_bool() {
                let p = self.active_realm_proto(self.bool_proto);
                return self.proto_member_get(p, key, obj);
            }
            // An immediate BigInt: as a heap BigInt's arm below.
            if obj.is_small_bigint() {
                let p = self.active_realm_proto(self.bigint_proto);
                return self.proto_member_get(p, key, obj);
            }
            return Ok(Value::UNDEFINED);
        }
        // A String exotic object reports each in-range char index as an own data
        // property, so OrdinaryGet (this path) must read the wrapped char. Bracket
        // access (`s["0"]`) is handled in get_index; this covers the INDIRECT entry
        // points — a Proxy with no `get` trap forwarding to a boxed-String target,
        // or Reflect.get(boxedString, "0", receiver). Gated on a canonical numeric
        // key so non-index gets skip the boxed-String check.
        if let Some(i) = canonical_index_str(key) {
            if let Some((sval, len)) = self.string_exotic_chars(obj) {
                if i < len {
                    return self.get_index(sval, Value::int(i as i32));
                }
            }
        }
        // A function's / class's `.name` and `.length` — synthesized own data
        // properties (configurable, so a prior `delete` suppresses them).
        if key == "name" || key == "length" {
            if let Some(v) = self.callable_intrinsic_value(obj, key) {
                return Ok(v);
            }
        }
        // A function's / class's `.prototype` (a lazily-created, stable object). An
        // explicit `fn.prototype = value` (incl. a non-object) is returned verbatim.
        // Only callables that OWN a `prototype` (class / ordinary function /
        // generator) synthesize one — an arrow / async fn / concise method has no
        // `prototype` property at all and falls through to the proto-chain walk
        // (undefined), matching the own-property reporting.
        if key == "prototype" {
            if let Some(&v) = self.fn_proto_override.get(&obj.heap_index()) {
                return Ok(v);
            }
            if self.callable_has_prototype(obj)
                || matches!(self.heap.get(obj.heap_index()), HeapObj::Object(m) if m.is_ctor)
            {
                if let Some(p) = self.prototype_of(obj) {
                    return Ok(p);
                }
            }
        }
        // A RegExp's accessor-like own properties (source/flags/lastIndex + the
        // flag booleans) and its match-result Array's `.index`/`.input`/`.groups`.
        // Cloned out of the heap borrow before any allocation.
        if matches!(self.heap.get(obj.heap_index()), HeapObj::RegExp(_)) {
            // A custom own property (`re.exec = fn`, `re.x = …`, or an
            // Object.defineProperty'd `flags`/`source`/flag-boolean) in the side
            // table shadows the prototype AND the synthesized intrinsic accessor —
            // an own property is more specific than the `%RegExp.prototype%` getter.
            // `lastIndex` is the exception: it is a struct-backed own data property
            // (the single source of truth shared with `exec`), so it always resolves
            // directly from the RegExp record, never a side-table entry.
            if key != "lastIndex" {
                let entry = self
                    .arr_props
                    .get(&obj.heap_index())
                    .and_then(|m| m.pos(key).map(|i| (m.val_at(i), m.attr_at(i))));
                if let Some((raw, attr)) = entry {
                    if attr.accessor {
                        return if raw == Value::UNDEFINED {
                            Ok(Value::UNDEFINED)
                        } else {
                            self.call_value(raw, receiver, &[])
                        };
                    }
                    return Ok(raw);
                }
            }
            // `source`, `flags` and the eight flag booleans are ACCESSORS on
            // %RegExp.prototype%, so the spec Get resolves them through the
            // prototype chain. Answering them from the internal slots outright
            // made `class R extends RegExp { get global() { return true; } }`
            // report the pattern's own flags, and left `re.flags` as `""` after
            // `delete RegExp.prototype.flags` (it must be `undefined` — that is
            // what turns `"a".split(/a/)` into the spec's SyntaxError).
            if let Some(getter_id) = regexp_intrinsic_accessor(key) {
                // Intrinsic: the slot-backed answers below are what the
                // getter computes FOR THIS RegExp — valid only when it is
                // the receiver. A Proxy over it, an object inheriting from
                // it, or a foreign Reflect.get receiver has no
                // [[OriginalFlags]]/[[OriginalSource]]: run the intrinsic
                // getter against that receiver (it throws, or answers for
                // %RegExp.prototype% itself).
                if receiver != obj
                    || !self.regexp_accessor_is_intrinsic(obj.heap_index(), key, getter_id)
                {
                    let eff = match self.proto_of.get(&obj.heap_index()) {
                        None => self.regexp_proto,
                        Some(p) if p.is_heap() => p.heap_index(),
                        Some(_) => return Ok(Value::UNDEFINED), // explicit null prototype
                    };
                    return self.proto_member_get(eff, key, receiver);
                }
            }
            // `get RegExp.prototype.flags` (intrinsic): build the string by
            // reading each per-flag accessor off the RECEIVER in canonical order — so
            // a throwing `global`/`unicode`/… getter or a per-flag own override is
            // observed (e.g. by `@@match`/`@@replace`, which read Get(rx,"flags")),
            // rather than synthesizing from the internal flag string.
            if key == "flags" {
                // ── pristine shortcut ──
                // The eight reads below are the whole cost of this property, and it
                // is not a small one: `re.flags` measured **200ns against node's
                // 10ns**, because each is a full RegExp-exotic `get_member_slow`
                // traversal. It is also on a hot path nobody looks at —
                // `String.prototype.matchAll` reads `flags` purely to test for `g`,
                // which made those eight reads ~175ns of a 493ns `matchAll()` call
                // (node: 43ns).
                //
                // When every per-flag accessor is still the intrinsic and the
                // receiver has no own shadow, all eight reads are unobservable and
                // their answers are exactly the internal flag string — which is
                // already stored in canonical order. So return it directly.
                //
                // `regexp_flag_accessors_pristine` proves that with eight `pos()`
                // probes against %RegExp.prototype% instead of eight property
                // traversals: same guarantee, and the guard is what keeps a
                // `Object.defineProperty(RegExp.prototype, "global", {get(){...}})`
                // or a per-instance `re.global = false` observable, which
                // `@@match`/`@@replace` depend on.
                if let Some(f) = self.regexp_pristine_flags(obj.heap_index(), receiver) {
                    return Ok(self.alloc_str(f));
                }
                let mut out = String::new();
                for (prop, ch) in [
                    ("hasIndices", 'd'),
                    ("global", 'g'),
                    ("ignoreCase", 'i'),
                    ("multiline", 'm'),
                    ("dotAll", 's'),
                    ("unicode", 'u'),
                    ("unicodeSets", 'v'),
                    ("sticky", 'y'),
                ] {
                    let v = self.get_prop(receiver, prop)?;
                    if self.truthy(v) {
                        out.push(ch);
                    }
                }
                return Ok(self.alloc_str(out));
            }
            // Answer everything that needs no OWNED text while the heap borrow is
            // still open: `lastIndex`, the eight flag booleans, and -- the case
            // that actually matters -- every other key, which is a prototype walk
            // (`re.test`, `re.exec`, `re.constructor`). Cloning `source` and
            // `flags` up front made every property read on a RegExp cost two heap
            // allocations sized by the PATTERN TEXT: measured 31ns for a 1-char
            // pattern against 120ns for a 20,000-char one, on a read that returns
            // an integer. `re.flags` read nine such properties, so it cost 227ns
            // against node's 3ns.
            if let HeapObj::RegExp(re) = self.heap.get(obj.heap_index()) {
                if key == "lastIndex" {
                    return Ok(re.last_index);
                }
                if let Some(c) = regexp_flag_char(key) {
                    return Ok(Value::bool(re.flags.contains(c)));
                }
            }
            // `source` is the one intrinsic left that has to own its text.
            // (`flags` never reaches here -- the spec-mandated per-flag-getter
            // synthesis above always returns.)
            if key == "source" {
                // The clone is an Arc refcount bump; the `&str` deref below is what
                // `regexp_source_value` wants, so nothing is materialised here.
                // An Arc bump, then a `&str` deref — `regexp_source_value` wants the
                // latter, so no text is materialised here.
                let src: Option<std::sync::Arc<str>> = match self.heap.get(obj.heap_index()) {
                    HeapObj::RegExp(re) => Some(re.source.clone()),
                    _ => None,
                };
                return self.regexp_source_value(obj.heap_index(), src.as_deref().unwrap_or(""));
            }
            // Accessor-aware: an `exec`/`test`/… turned into a getter on
            // %RegExp.prototype% (staging/sm/String/matchAll.js) is INVOKED with
            // the RegExp as receiver — `proto_member` would hand back the raw
            // getter function, and a method call would then invoke the GETTER
            // with the call's arguments instead of its result.
            let eff = match self.proto_of.get(&obj.heap_index()) {
                None => self.regexp_proto,
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return Ok(Value::UNDEFINED), // explicit null prototype
            };
            return self.proto_member_get(eff, key, receiver);
        }
        // An Array's named (non-index) own properties (arr.foo, and a match
        // result's index/input/groups) live in arr_props and shadow the prototype.
        let arr_entry = self
            .arr_props
            .get(&obj.heap_index())
            .and_then(|m| m.pos(key).map(|i| (m.val_at(i), m.attr_at(i))));
        if let Some((raw, attr)) = arr_entry {
            if attr.accessor {
                return if raw == Value::UNDEFINED {
                    Ok(Value::UNDEFINED)
                } else {
                    self.call_value(raw, receiver, &[])
                };
            }
            // A LIVE-mapped arguments index whose attrs were tweaked (e.g.
            // configurable:false) still reads the formal's register — the
            // arr_props value is only the escape store.
            if let Some(i) = canonical_index_str(key) {
                if let Some(v) = self.args_mapped_get(obj.heap_index(), i) {
                    return Ok(v);
                }
            }
            return Ok(raw);
        }
        // A pristine RegExp match result keeps its standard named data
        // properties in a compact fixed record. They have the ordinary default
        // attributes, so a direct read needs no descriptor materialisation.
        if let Some(raw) = self.regexp_result_prop(obj.heap_index(), key) {
            return Ok(raw);
        }
        // TypedArray / ArrayBuffer / DataView instance properties.
        if let HeapObj::TypedArray {
            buffer,
            kind,
            byte_offset,
            ..
        } = self.heap.get(obj.heap_index())
        {
            let (buffer, kind, byte_offset) = (*buffer, *kind, *byte_offset);
            let size = native::TA_KINDS[kind as usize].1;
            // A CANONICAL numeric string index reads the element. usize's FromStr
            // accepts a leading '+' ("+1" parses to 1), but "+1" is not a
            // CanonicalNumericIndexString — it must be an ordinary (possibly
            // inherited) property, so gate on the round-trip.
            if let Some(i) = canonical_index_str(key) {
                return Ok(self.ta_element_get(obj.heap_index(), i));
            }
            // Out of bounds (detached, or shrunk past this view) reports
            // length/byteLength/byteOffset as 0; a length-tracking view reflects
            // the buffer's current size.
            let eff = self.ta_effective_len(obj.heap_index());
            // `length` is NOT an own integer-indexed exotic property. Resolve
            // the receiver's real chain first: a data/getter shadow on the kind
            // prototype, the hidden %TypedArray%.prototype, or a user-installed
            // custom prototype must win. The direct internal-slot answer is
            // legal only when the nearest property is the intrinsic accessor.
            //
            // `create_realm` now builds and links a hidden realm-local
            // %TypedArray%.prototype carrying copied accessors, so
            // `ta_named_is_intrinsic` works for foreign-realm instances too.
            // The JIT pin deliberately keeps its stricter same-realm proof;
            // cross-realm correctness stays on this ordinary path.
            if key == "length" {
                if self.ta_named_is_intrinsic(obj.heap_index(), key) {
                    if receiver != obj {
                        // The accessor validates its receiver's TypedArray slot;
                        // it does not require receiver identity.  This matters
                        // for Reflect.get(ta, "length", anotherTa), and when a
                        // TypedArray itself appears in another view's prototype
                        // chain.  A Proxy around a TypedArray intentionally does
                        // not pass this direct internal-slot check.
                        if receiver.is_heap()
                            && matches!(
                                self.heap.get(receiver.heap_index()),
                                HeapObj::TypedArray { .. }
                            )
                        {
                            return Ok(Value::num(
                                self.ta_effective_len(receiver.heap_index()).unwrap_or(0) as f64,
                            ));
                        }
                        let msg = "TypeError: get %TypedArray%.prototype.length called on a value that is not a TypedArray".to_string();
                        return Err(self.realm_thrown_from_proto(obj.heap_index(), msg));
                    }
                    return Ok(Value::num(eff.unwrap_or(0) as f64));
                }
                let proto = self
                    .proto_of
                    .get(&obj.heap_index())
                    .copied()
                    .unwrap_or_else(|| Value::heap(self.ta_protos[kind as usize]));
                // An explicit null prototype ends the lookup.  Otherwise use
                // the full exotic-aware [[Get]] path: a custom prototype may be
                // an Array, another TypedArray, or a Proxy rather than an
                // ordinary ObjMap.
                return if proto.is_heap() {
                    self.with_native_recursion_guard(|vm| vm.get_member(proto, key, receiver))
                } else {
                    Ok(Value::UNDEFINED)
                };
            }
            // …but a FOREIGN receiver never gets them. 10.4.5 integer-indexed
            // exotics own no `length`/`byteLength`/`byteOffset`/`buffer`: those
            // are %TypedArray%.prototype accessors whose first step is
            // ValidateTypedArray/RequireInternalSlot on the `this` value.
            // Arriving here with `receiver != obj` means the lookup walked INTO
            // this TypedArray from an ordinary object — `Object.create(ta).buffer`,
            // `F.prototype = ta; new F().slice()`, `Reflect.get(ta, k, other)` —
            // so the real getter would run on that receiver and throw
            // (staging/sm/regress/regress-571014.js). BYTES_PER_ELEMENT is a
            // genuine inherited DATA property and @@toStringTag returns undefined
            // rather than throwing, so both stay reachable.
            if receiver != obj && matches!(key, "byteLength" | "byteOffset" | "buffer") {
                let msg = format!(
                    "TypeError: get %TypedArray%.prototype.{key} called on a value that is not a TypedArray"
                );
                return Err(self.realm_thrown_from_proto(obj.heap_index(), msg));
            }
            // KNOWN DEVIATION: the remaining five names are answered from the instance
            // without consulting the prototype chain, so
            // `Object.setPrototypeOf(ta, {byteLength: 7}); ta.byteLength`
            // reports the TypedArray's byte length instead of 7.
            //
            // Gating them on a chain lookup (`ta_named_is_intrinsic`, kept in
            // vm/typedarray.rs) is the spec-correct shape, but it cannot be
            // enabled as a group yet; `.length` is fixed above independently.
            return Ok(match key {
                "byteLength" => Value::num((eff.unwrap_or(0) * size) as f64),
                "byteOffset" => Value::num(if eff.is_none() {
                    0.0
                } else {
                    byte_offset as f64
                }),
                "BYTES_PER_ELEMENT" => Value::num(size as f64),
                "buffer" => Value::heap(buffer),
                "@@toStringTag" => self.alloc_str(native::TA_KINDS[kind as usize].0.to_string()),
                // A CanonicalNumericIndexString that is NOT a valid integer index
                // (non-integer "1.1", "-0", or out of range) is an absent own
                // property of an integer-indexed exotic: return undefined WITHOUT
                // consulting the prototype (10.4.5.4 [[Get]]).
                _ if self.is_canonical_numeric_index(key) => Value::UNDEFINED,
                // Accessor-aware so a user getter on the type prototype fires with
                // the TA instance as receiver (SpeciesConstructor's this.constructor).
                // Consult the instance's REAL [[Prototype]] (a custom proto from
                // Reflect.construct's newTarget / Object.setPrototypeOf), falling
                // back to the intrinsic %TypedArray.prototype% when unset; a null
                // one inherits nothing.
                _ => {
                    let proto = match self.proto_of.get_copied(obj.heap_index()) {
                        Some(p) if p.is_heap() => p.heap_index(),
                        Some(_) => return Ok(Value::UNDEFINED),
                        None => self.ta_protos[kind as usize],
                    };
                    return self.proto_member_get(proto, key, receiver);
                }
            });
        }
        if let HeapObj::ArrayBuffer { data, .. } = self.heap.get(obj.heap_index()) {
            let len = data.len();
            let ai = obj.heap_index();
            let max = self.ab_max.get(&ai).map(|&m| m as usize);
            // A SharedArrayBuffer: `growable` (not `resizable`), never `detached`,
            // methods/@@toStringTag from %SharedArrayBuffer.prototype%.
            let shared = self.shared_buffers.contains(&ai);
            let immut = self.immutable_buffers.contains(&ai);
            // Same rule as the TypedArray arm above: an ArrayBuffer owns none of
            // these — they are %ArrayBuffer.prototype% accessors that begin with
            // RequireInternalSlot(this, [[ArrayBufferData]]). A lookup that
            // reached this buffer through some OTHER object's prototype chain
            // (`F.prototype = new ArrayBuffer(1); new F().byteLength`) must throw
            // the getter's TypeError (staging/sm/regress/regress-571014.js).
            if receiver != obj
                && matches!(
                    key,
                    "byteLength"
                        | "maxByteLength"
                        | "resizable"
                        | "growable"
                        | "detached"
                        | "immutable"
                )
            {
                return Err(Thrown::join3("TypeError: get ArrayBuffer.prototype.", &*key, " called on a value that is not an ArrayBuffer"));
            }
            return Ok(match key {
                "byteLength" => Value::num(len as f64),
                // Step 4 of the getter: a DETACHED buffer reports +0, not the
                // maximum it was created with. `len` is already 0 for a
                // detached buffer, so only the resizable arm needed this.
                // (An immutable buffer is fixed-size and never resizable.)
                "maxByteLength" => Value::num(match max {
                    Some(_)
                        if !shared
                            && matches!(
                                self.heap.get(ai),
                                HeapObj::ArrayBuffer { detached: true, .. }
                            ) =>
                    {
                        0.0
                    }
                    Some(m) => m as f64,
                    None => len as f64,
                }),
                "immutable" if !shared => Value::bool(immut),
                "growable" if shared => Value::bool(max.is_some()),
                "resizable" if !shared => Value::bool(max.is_some() && !immut),
                "detached" if !shared => Value::bool(matches!(
                    self.heap.get(ai),
                    HeapObj::ArrayBuffer { detached: true, .. }
                )),
                _ => {
                    let default = if shared {
                        self.sab_proto
                    } else {
                        self.arraybuffer_proto
                    };
                    // A NULL entry (`Object.setPrototypeOf(buf, null)`) means no
                    // prototype: nothing is inherited, `buf.slice` included.
                    let proto = match self.proto_of.get_copied(ai) {
                        Some(p) if p.is_heap() => p.heap_index(),
                        Some(_) => return Ok(Value::UNDEFINED),
                        None => default,
                    };
                    // Accessor-aware (mirrors the TypedArray arm): an inherited
                    // getter like Object.prototype.__proto__ is INVOKED with the
                    // receiver, not returned as a raw function value.
                    return self.proto_member_get(proto, key, receiver);
                }
            });
        }
        if let HeapObj::DataView {
            buffer,
            byte_offset,
            byte_length,
            ..
        } = self.heap.get(obj.heap_index())
        {
            let (buffer, byte_offset, byte_length) = (*buffer, *byte_offset, *byte_length);
            // IsViewOutOfBounds: byteLength / byteOffset answer +0 when the viewed
            // buffer is detached, or when a resizable buffer has shrunk so the view
            // no longer fits (fixed-length: offset+length > current size;
            // length-tracking: offset > current size), as the TypedArray getters
            // do (tc39/ecma262#3972; they threw a TypeError before it).
            let detached = matches!(
                self.heap.get(buffer),
                HeapObj::ArrayBuffer { detached: true, .. }
            );
            let tracking = self.dv_tracking.contains(&obj.heap_index());
            let cur = self.array_buffer_len(buffer);
            let oob = detached
                || if tracking {
                    byte_offset > cur
                } else {
                    byte_offset + byte_length > cur
                };
            // %DataView.prototype%'s three accessors all start with
            // RequireInternalSlot(this, [[DataView]]); a foreign receiver that
            // merely inherits from this view must get that TypeError, not the
            // view's own numbers (same rule as the TypedArray/ArrayBuffer arms).
            if receiver != obj && matches!(key, "byteLength" | "byteOffset" | "buffer") {
                let msg = format!(
                    "TypeError: get DataView.prototype.{key} called on a value that is not a DataView"
                );
                return Err(self.realm_thrown_from_proto(obj.heap_index(), msg));
            }
            return Ok(match key {
                "byteLength" | "byteOffset" if oob => Value::num(0.0),
                // A length-tracking view reports the buffer's current remaining size.
                "byteLength" if tracking => Value::num((cur - byte_offset) as f64),
                "byteLength" => Value::num(byte_length as f64),
                "byteOffset" => Value::num(byte_offset as f64),
                "buffer" => Value::heap(buffer),
                _ => {
                    let proto = match self.proto_of.get_copied(obj.heap_index()) {
                        Some(p) if p.is_heap() => p.heap_index(),
                        Some(_) => return Ok(Value::UNDEFINED),
                        None => self.dataview_proto,
                    };
                    // The pristine interpreter leaf deliberately declines on
                    // accessor mutation. Preserve OrdinaryGet semantics here:
                    // invoke the inherited getter with the original receiver,
                    // then let CallMethod invoke the callable it returned.
                    return self.proto_member_get(proto, key, receiver);
                }
            });
        }
        // Temporal.Duration: field getters + sign/blank; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 0, .. } = self.heap.get(obj.heap_index()) {
            let f = self.duration_fields(obj.heap_index()).unwrap_or([0.0; 10]);
            if let Some(i) = native::DURATION_FIELDS.iter().position(|n| *n == key) {
                return Ok(Value::num(f[i]));
            }
            return Ok(match key {
                "sign" => Value::num(
                    f.iter()
                        .map(|&x| {
                            if x > 0.0 {
                                1.0
                            } else if x < 0.0 {
                                -1.0
                            } else {
                                0.0
                            }
                        })
                        .find(|&s| s != 0.0)
                        .unwrap_or(0.0),
                ),
                "blank" => Value::bool(f.iter().all(|&x| x == 0.0)),
                _ => self.proto_member(self.duration_proto, key),
            });
        }
        // Temporal.PlainDate getters; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 1, .. } = self.heap.get(obj.heap_index()) {
            let (y, m, d) = self
                .plain_date_fields(obj.heap_index())
                .unwrap_or((0, 0, 0));
            let cal = self.cal_of(obj.heap_index());
            if let Some(v) = self.cal_date_getter(cal, (y, m, d), key) {
                return Ok(v);
            }
            return Ok(match key {
                // The weekday is calendar-independent: every calendar implemented
                // here shares the ISO seven-day week.
                "dayOfWeek" => Value::num(iso_day_of_week(y, m, d) as f64),
                "daysInWeek" => Value::num(7.0),
                _ => self.proto_member(self.plaindate_proto, key),
            });
        }
        // Temporal.PlainTime getters; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 2, .. } = self.heap.get(obj.heap_index()) {
            let f = self.plain_time_fields(obj.heap_index()).unwrap_or([0; 6]);
            return Ok(match key {
                "hour" => Value::num(f[0] as f64),
                "minute" => Value::num(f[1] as f64),
                "second" => Value::num(f[2] as f64),
                "millisecond" => Value::num(f[3] as f64),
                "microsecond" => Value::num(f[4] as f64),
                "nanosecond" => Value::num(f[5] as f64),
                "calendarId" => self.alloc_str("iso8601".to_string()),
                _ => self.proto_member(self.plaintime_proto, key),
            });
        }
        // Temporal.PlainDateTime getters (date + time); methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 3, .. } = self.heap.get(obj.heap_index()) {
            let f = self.pdt_fields(obj.heap_index()).unwrap_or([0; 9]);
            let (y, m, d) = (f[0], f[1], f[2]);
            let cal = self.cal_of(obj.heap_index());
            if let Some(v) = self.cal_date_getter(cal, (y, m, d), key) {
                return Ok(v);
            }
            return Ok(match key {
                "hour" => Value::num(f[3] as f64),
                "minute" => Value::num(f[4] as f64),
                "second" => Value::num(f[5] as f64),
                "millisecond" => Value::num(f[6] as f64),
                "microsecond" => Value::num(f[7] as f64),
                "nanosecond" => Value::num(f[8] as f64),
                "dayOfWeek" => Value::num(iso_day_of_week(y, m, d) as f64),
                "daysInWeek" => Value::num(7.0),
                _ => self.proto_member(self.plaindatetime_proto, key),
            });
        }
        // Temporal.Instant getters; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 4, .. } = self.heap.get(obj.heap_index()) {
            let ns = self.instant_ns(obj.heap_index()).unwrap_or(0);
            return Ok(match key {
                // FLOOR division (toward −∞), not truncation toward zero, so a
                // pre-epoch (negative) instant rounds down: ns=-…543211 → -…877 ms.
                "epochMilliseconds" => Value::num(ns.div_euclid(1_000_000) as f64),
                "epochNanoseconds" => self.make_bigint(ns),
                "epochSeconds" => Value::num(ns.div_euclid(1_000_000_000) as f64),
                "epochMicroseconds" => self.make_bigint(ns.div_euclid(1_000)),
                _ => self.proto_member(self.instant_proto, key),
            });
        }
        // Temporal.PlainYearMonth getters; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 5, fields } = self.heap.get(obj.heap_index()) {
            let (y, m, rd) = (fields[0], fields[1], *fields.get(2).unwrap_or(&1));
            let cal = self.cal_of(obj.heap_index());
            // The reference ISO day is day 1 OF THE CALENDAR MONTH, so projecting
            // the stored ISO date lands on the right calendar year/month.
            if let Some(v) = self.cal_date_getter(cal, (y, m, rd), key) {
                return Ok(v);
            }
            return Ok(self.proto_member(self.plainyearmonth_proto, key));
        }
        // Temporal.PlainMonthDay getters; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 6, fields } = self.heap.get(obj.heap_index()) {
            let (y, m, d) = (fields[0], fields[1], fields[2]);
            let cal = self.cal_of(obj.heap_index());
            // PlainMonthDay exposes only monthCode/day/calendarId; the stored
            // reference ISO year is what makes the projection well-defined.
            if matches!(key, "monthCode" | "day" | "calendarId") {
                if let Some(v) = self.cal_date_getter(cal, (y, m, d), key) {
                    return Ok(v);
                }
            }
            return Ok(self.proto_member(self.plainmonthday_proto, key));
        }
        // Temporal.ZonedDateTime getters; methods via the prototype.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Temporal { kind: 7, .. } = self.heap.get(obj.heap_index()) {
            let idx = obj.heap_index();
            let f = self.zdt_local(idx); // [y,mo,d,h,mi,s,ms,us,ns]
            let (y, m, d) = (f[0], f[1], f[2]);
            let epoch = self.zdt_epoch_ns(idx).unwrap_or(0);
            let off = self.zdt_offset_ns(idx);
            let cal = self.cal_of(idx);
            if let Some(v) = self.cal_date_getter(cal, (y, m, d), key) {
                return Ok(v);
            }
            return Ok(match key {
                "hour" => Value::num(f[3] as f64),
                "minute" => Value::num(f[4] as f64),
                "second" => Value::num(f[5] as f64),
                "millisecond" => Value::num(f[6] as f64),
                "microsecond" => Value::num(f[7] as f64),
                "nanosecond" => Value::num(f[8] as f64),
                "dayOfWeek" => Value::num(iso_day_of_week(y, m, d) as f64),
                "daysInWeek" => Value::num(7.0),
                "hoursInDay" => {
                    // (startOfDay(tomorrow) − startOfDay(today)) / 1h. Both ends go
                    // through the zone, so a DST day is 23 or 25 hours (or 23.5, in
                    // Lord Howe); a fixed-offset zone's day is exactly 24.
                    const DAY_NS_I: i128 = 86_400_000_000_000;
                    const NS_MAX: i128 = 8_640_000_000_000_000_000_000;
                    let tz = self.zdt_tz_id(idx).unwrap_or_else(|| "UTC".to_string());
                    let today_local = iso_to_epoch_days(y, m, d) as i128 * DAY_NS_I;
                    let start = crate::vm::temporal::tz_start_of_day;
                    let today_start = start(&tz, today_local)?;
                    let tomorrow_start = start(&tz, today_local + DAY_NS_I)?;
                    // GetStartOfDay throws for BOTH boundaries: a nonzero offset can
                    // push today's local midnight itself past the instant range.
                    if today_start.abs() > NS_MAX || tomorrow_start.abs() > NS_MAX {
                        return Err(Thrown::from_static(
                            "RangeError: ZonedDateTime hoursInDay is outside the representable range",
                        ));
                    }
                    Value::num((tomorrow_start - today_start) as f64 / 3_600_000_000_000.0)
                }
                // FLOOR division (toward −∞), not truncation, for negative epochs.
                "epochSeconds" => Value::num(epoch.div_euclid(1_000_000_000) as f64),
                "epochMilliseconds" => Value::num(epoch.div_euclid(1_000_000) as f64),
                "epochMicroseconds" => self.make_bigint(epoch.div_euclid(1_000)),
                "epochNanoseconds" => self.make_bigint(epoch),
                "offsetNanoseconds" => Value::num(off as f64),
                "offset" => {
                    let sign = if off < 0 { '-' } else { '+' };
                    let tot = off.abs() / 1_000_000_000;
                    let (h, mi, s) = (tot / 3600, (tot % 3600) / 60, tot % 60);
                    let str = if s == 0 {
                        format!("{sign}{h:02}:{mi:02}")
                    } else {
                        format!("{sign}{h:02}:{mi:02}:{s:02}")
                    };
                    self.alloc_str(str)
                }
                "timeZoneId" => self
                    .zdt_tz
                    .get(&idx)
                    .copied()
                    .unwrap_or_else(|| Value::UNDEFINED),
                _ => self.proto_member(self.zoneddatetime_proto, key),
            });
        }
        // Intl.* instance: resolve the key on its prototype chain (service proto →
        // Object.prototype), invoking accessor getters (Locale subtags, format/
        // compare) with this = the instance.
        #[cfg(not(feature = "wasm-lite"))]
        if let HeapObj::Intl { kind, .. } = self.heap.get(obj.heap_index()) {
            let proto = self.intl_protos[*kind as usize];
            // An Intl instance is an ordinary object as far as property access
            // goes: an assigned own property lives in the generic arr_props side
            // table (see `set_prop`) and shadows the prototype.
            let own = self
                .arr_props
                .get(&obj.heap_index())
                .and_then(|m| m.pos(key).map(|i| (m.attr_at(i), m.val_at(i))));
            if let Some((attr, raw)) = own {
                if attr.accessor {
                    return if raw == Value::UNDEFINED {
                        Ok(Value::UNDEFINED)
                    } else {
                        self.call_value(raw, receiver, &[])
                    };
                }
                return Ok(raw);
            }
            // Walk the REAL chain when a subclass / setPrototypeOf replaced it
            // (`class F extends Intl.ListFormat {}` puts F.prototype in front of
            // the service prototype); otherwise start at the service prototype.
            let start = match self.proto_of.get_copied(obj.heap_index()) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return Ok(Value::UNDEFINED),
                None => proto,
            };
            return self.proto_member_get(start, key, receiver);
        }
        // Own data/accessor property on a plain object. Extracted BEFORE the type
        // match so an accessor's getter can be invoked outside the heap borrow.
        let own = match self.heap.get(obj.heap_index()) {
            HeapObj::Object(m) => m.pos(key).map(|i| (m.attr_at(i), m.val_at(i))),
            _ => None,
        };
        if let Some((a, raw)) = own {
            if a.accessor {
                // `raw` is the getter (UNDEFINED ⇒ no getter ⇒ read is undefined).
                return if raw == Value::UNDEFINED {
                    Ok(Value::UNDEFINED)
                } else {
                    self.call_value(raw, receiver, &[])
                };
            }
            return Ok(raw);
        }
        match self.heap.get(obj.heap_index()) {
            HeapObj::Array(items) => {
                if key == "length" && !self.arguments_objs.contains_key(&obj.heap_index()) {
                    // A sparse array's JS length lives in the side table.
                    Ok(len_value(self.js_array_len(obj.heap_index())))
                } else if let Some(i) = key.parse::<u32>().ok().filter(|i| i.to_string() == key) {
                    // Element access via a canonical numeric STRING key (`arr["0"]`,
                    // object-pattern destructuring `{0: x} = arr`): GetProp must read
                    // the element, like GetIndex. A present own element wins; a hole or
                    // out-of-range index is not own, so [[Get]] continues to the
                    // prototype (an inherited `Array.prototype[i]` is visited, and the
                    // internal HOLE sentinel never leaks).
                    let present = matches!(items.get(i as usize), Some(v) if !v.is_hole());
                    let own = items.get(i as usize).copied();
                    if present {
                        // A LIVE-mapped arguments index reads the formal's register.
                        if let Some(v) = self.args_mapped_get(obj.heap_index(), i as usize) {
                            return Ok(v);
                        }
                        Ok(own.unwrap())
                    } else {
                        // A SPARSE-overlay element (or a defineProperty'd index whose
                        // dense placeholder is a hole) lives in arr_props — it is an
                        // own property, consulted before the prototype chain.
                        if let Some((a, v)) =
                            self.array_index_override(obj.heap_index(), i as usize)
                        {
                            if a.accessor {
                                return if v == Value::UNDEFINED {
                                    Ok(Value::UNDEFINED)
                                } else {
                                    self.call_value(v, receiver, &[])
                                };
                            }
                            return Ok(v);
                        }
                        // Not an own element → [[Get]] continues up the prototype chain.
                        // A subclass-of-Array instance records its own prototype in
                        // proto_of (chains to Array.prototype); else the default arr_proto.
                        let eff = self.array_eff_proto(obj.heap_index());
                        if eff != 0 {
                            self.with_native_recursion_guard(|vm| {
                                vm.get_member(Value::heap(eff), key, receiver)
                            })
                        } else {
                            Ok(Value::UNDEFINED)
                        }
                    }
                } else if let Some(raw) = (key == "raw")
                    .then(|| self.template_raws.get(&obj.heap_index()).copied())
                    .flatten()
                {
                    // A tagged-template strings array's `.raw` (side table).
                    Ok(raw)
                } else {
                    // A method as a VALUE (`arr.map`, `arr.slice`, …) → Array.prototype,
                    // or the subclass prototype for a `class extends Array` instance.
                    // Accessor-AWARE: a defineProperty'd getter on Array.prototype
                    // is invoked with the array as receiver (15.2.3.6-4-579).
                    match self.array_eff_proto(obj.heap_index()) {
                        0 => Ok(Value::UNDEFINED),
                        eff => self.proto_member_get(eff, key, receiver),
                    }
                }
            }
            HeapObj::Str(s) => {
                if key == "length" {
                    Ok(len_value(s.units()))
                } else {
                    let p = self.active_realm_proto(self.str_proto);
                    self.proto_member_get(p, key, obj)
                }
            }
            HeapObj::Cons { len, .. } => {
                if key == "length" {
                    Ok(len_value(*len))
                } else {
                    let p = self.active_realm_proto(self.str_proto);
                    self.proto_member_get(p, key, obj)
                }
            }
            HeapObj::Object(map) => {
                if let Some(v) = map.get(key) {
                    return Ok(v);
                }
                // %Array.prototype% is an Array exotic object with an own
                // `length` (tracks its integer-index definitions).
                if obj.heap_index() == self.arr_proto && key == "length" {
                    return Ok(Value::num(self.arr_proto_len as f64));
                }
                // `globalThis.X` → the reserved global slot named X.
                if obj.heap_index() == self.global_this && self.global_this != 0 {
                    if let Some(v) = self.global_by_name(key) {
                        return Ok(v);
                    }
                }
                // Own-property miss: walk the class chain for an inherited method
                // (return its func) or getter (invoke it with this = obj).
                let class = map.class;
                let is_ctor = map.is_ctor;
                if let Some(cidx) = class {
                    match self.class_member_lookup(obj.heap_index(), cidx, key) {
                        ClassLookup::Method(m) => return Ok(m),
                        ClassLookup::Accessor { getter, .. } => {
                            return if getter == Value::UNDEFINED {
                                Ok(Value::UNDEFINED)
                            } else {
                                self.call_value(getter, receiver, &[])
                            };
                        }
                        ClassLookup::Live(p) => {
                            if !p.is_heap() {
                                return Ok(Value::UNDEFINED);
                            }
                            return self
                                .with_native_recursion_guard(|vm| vm.get_member(p, key, receiver));
                        }
                        ClassLookup::Miss => {}
                    }
                }
                // Own + class miss: delegate up the prototype chain — an explicit
                // `Object.create` proto, else a class instance's `C.prototype`
                // (carries `constructor` + inherited methods, and itself chains to
                // Object.prototype), else the base Object.prototype.
                let proto = if let Some(p) = self.proto_of.get_copied(obj.heap_index()) {
                    p.is_heap().then_some(p)
                } else if let Some(cidx) = class {
                    self.prototype_of(Value::heap(cidx))
                } else if is_ctor && self.fn_proto != 0 {
                    // A constructor object (Array/Object/…) inherits Function.prototype
                    // methods (`Array.bind`, `Object.call`), matching its [[Prototype]].
                    Some(Value::heap(self.fn_proto))
                } else if self.obj_proto != 0 && obj.heap_index() != self.obj_proto {
                    Some(Value::heap(self.obj_proto))
                } else {
                    None
                };
                match proto {
                    Some(p) => {
                        self.with_native_recursion_guard(|vm| vm.get_member(p, key, receiver))
                    }
                    None => Ok(Value::UNDEFINED),
                }
            }
            // Static members are own properties of the class value; statics are
            // inherited, so walk the `extends` chain (`C.method`, `Sub.parentStatic`).
            // A `static get name()` is invoked with `this` = the class value.
            HeapObj::Class(c) => {
                if let Some(i) = c.statics.pos(key) {
                    let (a, v) = (c.statics.attr_at(i), c.statics.val_at(i));
                    // An `Object.defineProperty(C, key, {get, set})` accessor
                    // lives here too (getter in the value slot): invoke it with
                    // the receiver rather than returning the raw getter.
                    if a.accessor {
                        return if v == Value::UNDEFINED {
                            Ok(Value::UNDEFINED)
                        } else {
                            self.call_value(v, receiver, &[])
                        };
                    }
                    return Ok(v);
                }
                if let Some((_, g)) = c.static_getters.iter().find(|(k, _)| k == key) {
                    let g = *g;
                    // OrdinaryGet step 6: an accessor's getter runs with the
                    // RECEIVER, not the object it was found on — `Sub.staticGetter`
                    // must see `this === Sub`, and `Reflect.get(C, k, other)` must
                    // see `other`.
                    return self.call_value(g, receiver, &[]);
                }
                // A setter-only own static accessor (`static set name(_)`) is an own
                // property: reading it returns undefined and does NOT fall through to
                // %Function.prototype% (e.g. so it doesn't pick up Fp's "" name / 0
                // length).
                if c.static_setters.iter().any(|(k, _)| k == key) {
                    return Ok(Value::UNDEFINED);
                }
                // The parent class IS this constructor's [[Prototype]], so an own
                // miss is an ORDINARY prototype-chain step: delegate the whole
                // parent lookup to `get_member` instead of re-scanning statics
                // here. A statics-only scan could not see the parent's SYNTHESIZED
                // `name`/`length` (so `delete C.name; C.name` reported "" from
                // %Function.prototype% instead of the parent's name — className.js),
                // and it invoked an inherited `static get` with the parent rather
                // than the original receiver. The same call also covers a non-Class
                // parent (a built-in constructor or plain function, so
                // `class X extends Temporal.Y {}` inherits `Y.from`).
                //
                // An explicit `Object.setPrototypeOf(C, proto)` replaced that
                // link: the recorded prototype (or null, ending the chain) wins
                // over both the parent and %Function.prototype%.
                let parent = c.parent;
                if let Some(p) = self.proto_of.get_copied(obj.heap_index()) {
                    if !p.is_heap() {
                        return Ok(Value::UNDEFINED);
                    }
                    return self.with_native_recursion_guard(|vm| vm.get_member(p, key, receiver));
                }
                if let Some(pidx) = parent {
                    return self.with_native_recursion_guard(|vm| {
                        vm.get_member(Value::heap(pidx), key, receiver)
                    });
                }
                // A class is a function: keys not found as a static fall back to
                // Function.prototype (so `C.toString()` → the class source via
                // FN_TO_STRING, and `C.call`/`apply`/`bind` resolve). Accessor-aware
                // so an inherited getter on the chain is invoked, not returned raw.
                self.proto_member_get(self.fn_proto, key, receiver)
            }
            // `map.size` / `set.size` — an accessor property, not a method.
            // Deleted entries are tombstoned (Value::HOLE) without shifting indices
            // (so live iterators/forEach stay valid), so size counts only live slots.
            // Only for the collection itself read directly, with its default
            // prototype and no own `size`: an object inheriting from a Map, a
            // `Reflect.get` receiver, a subclass's `get size()` or an own
            // property take the general path, where the getter sees the
            // receiver (and throws for one that is not a Map).
            HeapObj::Map { .. } | HeapObj::Set(_)
                if key == "size"
                    && receiver == obj
                    && self.plain_collection_size(
                        obj.heap_index(),
                        matches!(self.heap.get(obj.heap_index()), HeapObj::Map { .. }),
                    ) =>
            {
                Ok(len_value(self.coll_live_len(obj.heap_index())))
            }
            // A Python instance's attribute (or dict) storage answers as a
            // Map (`vm::py_table::layout`).
            #[cfg(feature = "python")]
            HeapObj::PyAttrs { .. } | HeapObj::PyTable(_) => {
                if key == "size" {
                    return Ok(len_value(self.py_store_len(obj.heap_index()).unwrap_or(0)));
                }
                self.exotic_own_or_proto(obj, receiver, self.map_proto, key)
            }
            // A method as a VALUE on a Map/Set/Date/Promise instance
            // (`new Map().set`, `d.getHours`) → the corresponding prototype.
            HeapObj::Map { .. } => self.exotic_own_or_proto(obj, receiver, self.map_proto, key),
            HeapObj::Set(_) => self.exotic_own_or_proto(obj, receiver, self.set_proto, key),
            HeapObj::WeakMap { .. } => self.exotic_own_or_proto(obj, receiver, self.weakmap_proto, key),
            HeapObj::WeakSet(_) => self.exotic_own_or_proto(obj, receiver, self.weakset_proto, key),
            HeapObj::WeakRef(_) => self.exotic_own_or_proto(obj, receiver, self.weakref_proto, key),
            HeapObj::TextCodec(c) => {
                let proto = if c.decoder { self.text_decoder_proto } else { self.text_encoder_proto };
                self.exotic_own_or_proto(obj, receiver, proto, key)
            }
            HeapObj::FinalizationRegistry(_) => {
                self.exotic_own_or_proto(obj, receiver, self.finreg_proto, key)
            }
            // Own properties first, then a replaced [[Prototype]], then the
            // iterator's own prototype, as for the other exotic instances.
            HeapObj::Iterator { proto, .. } => {
                let p = *proto;
                self.exotic_own_or_proto(obj, receiver, p, key)
            }
            HeapObj::IterHelper(_) => {
                let p = self.iterator_helper_proto;
                self.exotic_own_or_proto(obj, receiver, p, key)
            }
            // A generator instance delegates to its [[Prototype]] — the
            // callee's `prototype` object when one was installed at call time
            // (proto_of), else %GeneratorPrototype% (next/return/throw +
            // @@iterator) which chains to %Iterator.prototype% (the helper
            // methods). So `g().next`, `g().map`, `g()[Symbol.iterator]` all
            // resolve, and a REPLACED g.prototype is honored.
            HeapObj::Generator(_) => {
                let p = match self.proto_of.get_copied(obj.heap_index()) {
                    Some(p) if p.is_heap() => p.heap_index(),
                    Some(_) => return Ok(Value::UNDEFINED), // null proto: no chain
                    None => self.gen_proto,
                };
                self.proto_member_get(p, key, receiver)
            }
            HeapObj::AsyncGenerator(_) => {
                let p = match self.proto_of.get_copied(obj.heap_index()) {
                    Some(p) if p.is_heap() => p.heap_index(),
                    Some(_) => return Ok(Value::UNDEFINED),
                    None => self.asyncgen_proto,
                };
                self.proto_member_get(p, key, receiver)
            }
            // A boxed primitive: `length` (String box) reads the wrapped string;
            // everything else resolves through the wrapped type's prototype.
            HeapObj::Boxed { kind, value } => {
                let (k, v) = (*kind, *value);
                if k == 0 && key == "length" {
                    return self.get_prop(v, "length");
                }
                let proto = match k {
                    0 => self.str_proto,
                    1 => self.num_proto,
                    2 => self.bool_proto,
                    3 => self.symbol_proto,
                    _ => self.bigint_proto,
                };
                // An assigned/defined own property (`new Object(42).charAt = …`)
                // wins over the wrapped type's prototype.
                self.exotic_own_or_proto(obj, receiver, proto, key)
            }
            HeapObj::Date(_) => self.exotic_own_or_proto(obj, receiver, self.date_proto, key),
            HeapObj::Promise { .. } => self.exotic_own_or_proto(obj, receiver, self.promise_proto, key),
            // A Symbol: `.description` reads the wrapped description; methods
            // (toString/valueOf/constructor) resolve through Symbol.prototype.
            HeapObj::Symbol { desc, .. } => {
                if key == "description" {
                    return Ok(*desc);
                }
                let p = self.active_realm_proto(self.symbol_proto);
                self.proto_member_get(p, key, obj)
            }
            // A BigInt: methods (toString/valueOf/constructor) via BigInt.prototype.
            HeapObj::BigInt(_) | HeapObj::BigIntBig(_) => {
                let p = self.active_realm_proto(self.bigint_proto);
                self.proto_member_get(p, key, obj)
            }
            // Functions / natives / bound functions: own props set on them
            // (`assert.sameValue`), then Function.prototype (`call`/`apply`/`bind`).
            _ if matches!(
                self.heap.get(obj.heap_index()),
                HeapObj::Func(_)
                    | HeapObj::Closure { .. }
                    | HeapObj::Bound { .. }
                    | HeapObj::Wrapped { .. }
                    | HeapObj::Native(_)
                    | HeapObj::NativeClosure { .. }
                    | HeapObj::BoundResolver { .. }
                    | HeapObj::CombinatorResolver { .. }
            ) =>
            {
                // An own property in the fn_props bag (incl. an explicitly defined
                // `prototype` on a bound/arrow/async fn) shadows the inherited chain;
                // an accessor invokes its getter with the receiver.
                if let Some((accessor, raw)) = self
                    .fn_props
                    .get(&obj.heap_index())
                    .and_then(|m| m.pos(key).map(|i| (m.attr_at(i).accessor, m.val_at(i))))
                {
                    if accessor {
                        return if raw == Value::UNDEFINED {
                            Ok(Value::UNDEFINED)
                        } else {
                            self.call_value(raw, receiver, &[])
                        };
                    }
                    return Ok(raw);
                }
                // Poison-pill: `caller`/`arguments` on a restricted function are
                // the %ThrowTypeError% accessors (AddRestrictedFunctionProperties).
                // A LEGACY sloppy ordinary function instead owns them as live
                // properties — handled here so the inherited throwing accessor on
                // Function.prototype is neither run nor leaked by the walk below.
                if key == "caller" || key == "arguments" {
                    if self.fn_restricted_caller(obj.heap_index()) {
                        return Err(Thrown::join3("TypeError: '", &*key, "' may not be accessed on strict-mode or bound functions"));
                    }
                    let i = obj.heap_index();
                    #[cfg(jit_native)]
                    self.jit.keep_live_frames();
                    return Ok(if key == "caller" {
                        self.legacy_fn_caller(i)
                    } else {
                        self.legacy_fn_arguments(i)
                    });
                }
                // Inherited methods: an explicit [[Prototype]] override (a
                // Reflect.construct(Function, …, foreignNewTarget) function whose
                // proto is another realm's %Function.prototype%) wins; else a
                // generator/async function starts at its dynamic-function
                // intrinsic prototype (so `gen.constructor` is
                // %GeneratorFunction%), else %Function.prototype% (call/apply/bind),
                // then up to Object.prototype (toString/valueOf/hasOwnProperty/…).
                // A NULL override (`Object.setPrototypeOf(f, null)`) ends the
                // chain: nothing is inherited, matching [[HasProperty]].
                let start = match self.proto_of.get_copied(obj.heap_index()) {
                    Some(p) if !p.is_heap() => return Ok(Value::UNDEFINED),
                    Some(p) => p.heap_index(),
                    None => self
                        .callable_dynfn_proto(obj.heap_index())
                        .unwrap_or(self.fn_proto),
                };
                // Accessor-aware so an inherited getter on Function.prototype (or a
                // dynamic-function intrinsic) is invoked with this = receiver.
                self.proto_member_get(start, key, receiver)
            }
            _ => Ok(Value::UNDEFINED),
        }
    }
}
