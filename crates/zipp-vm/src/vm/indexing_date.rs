#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

/// Result of the allocation-free prefix for a fused
/// `obj["prefix" + int] = value` write. `Hit` and `Add` are complete ordinary
/// writes: they cannot invoke JavaScript or allocate a VM heap object. `Slow`
/// has made no observable change, so the caller must run the ordinary computed
/// assignment path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConcatSetFast {
    Hit,
    Add,
    Slow,
}

/// `Vm::keyed_slot_memo`'s size, a power of two (allocated lazily on first put).
pub(crate) const KEYED_SLOT_MEMO_SLOTS: usize = 4096;

/// Per-`(func_id, ip)` constant-key shaped `GetIndex` IC feedback for Tier O.
#[cfg(jit_native)]
#[derive(Clone, Copy)]
pub(crate) struct KeyedGetSite {
    pub(crate) key_bits: u64,
    pub(crate) key_idx: u32,
    pub(crate) key_ver: u32,
    pub(crate) ways: [(u32, u32); 8],
    pub(crate) n: u8,
    pub(crate) multi_key: bool,
}

/// `KeyedSlotMemo::flags` bits.
pub(crate) const KSM_IMMUTABLE_KEY: u8 = 1;
pub(crate) const KSM_WRITABLE_DATA: u8 = 2;
pub(crate) const KSM_PURE_SHAPE: u8 = 4;
/// Proved-absent string key on a plain object with default `%Object.prototype%`
/// (`slot` stores `heap.version_of(obj_proto)` at put time).
pub(crate) const KSM_ABSENT_DEFAULT_PROTO: u8 = 8;
/// Proved-absent string key on a plain object with explicit `null` prototype.
pub(crate) const KSM_ABSENT_NULL_PROTO: u8 = 16;
pub(crate) const KSM_ABSENT_MASK: u8 = KSM_ABSENT_DEFAULT_PROTO | KSM_ABSENT_NULL_PROTO;
/// Proved-present inherited key (`PlainHas::Proto`) on a shaped class instance
/// (`KSM_PURE_SHAPE` left 0 so `GetIndex`/`SetIndex` fast paths skip it for free;
/// guarded by `fid`, `slot = version_of(cidx)`, `over = class_proto_epoch`,
/// `epoch = heap.chain_epoch`, and `!proto_of.has(oidx)`).
#[allow(dead_code)]
pub(crate) const KSM_CLASS_PRESENT: u8 = 32;
/// Proved-absent key (`PlainHas::ClassAbsent`) on a shaped class instance
/// (same guard as `KSM_CLASS_PRESENT`).
#[allow(dead_code)]
pub(crate) const KSM_CLASS_ABSENT: u8 = 64;
#[allow(dead_code)]
pub(crate) const KSM_CLASS_MASK: u8 = KSM_CLASS_PRESENT | KSM_CLASS_ABSENT;
/// Proved own-absent string key on a shaped plain (non-class) object whose
/// `[[Prototype]]` is an ES5 heap object: `fid` holds the canonical VM
/// `key_id`, and `<stub:has_prop>` / `keyed_memo_has` follows `proto_of[oidx]`
/// into `Vm::es5_proto_memo` (`chain_epoch`-guarded) for both present and
/// absent inherited keys without thrashing across sibling prototypes.
#[allow(dead_code)]
pub(crate) const KSM_ES5_PROTO: u8 = 128;

/// One prediction of `Vm::keyed_slot_memo`: an object of shape `owner`
/// (or, with `by_object`, the dictionary-mode object `owner`) had the flat
/// string key `key` at `slot`. When `KSM_IMMUTABLE_KEY` is set, `key` was an
/// immutable non-`"@@"` string (atom or frozen) at `kver`, and `over` is the
/// object's version at put time so matching versions skip key byte comparison.
/// `#[repr(C)]`, 32 bytes (power of two) for direct x86-64 JIT probing.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct KeyedSlotMemo {
    pub(crate) owner: u32,
    pub(crate) key: u32,
    pub(crate) slot: u32,
    pub(crate) kver: u32,
    pub(crate) over: u32,
    pub(crate) by_object: bool,
    pub(crate) flags: u8,
    pub(crate) _pad: u16,
    pub(crate) fid: u32,
    pub(crate) epoch: u32,
}

impl KeyedSlotMemo {
    pub(crate) const EMPTY: KeyedSlotMemo = KeyedSlotMemo {
        owner: u32::MAX,
        key: u32::MAX,
        slot: 0,
        kver: 0,
        over: 0,
        by_object: true,
        flags: 0,
        _pad: 0,
        fid: 0,
        epoch: 0,
    };
}

/// What a prediction is filed under: the receiver's shape when it has one
/// (every object of a shape has a key at the same slot, so one entry serves
/// them all), the receiver itself in dictionary mode.
#[inline(always)]
fn keyed_memo_owner(oidx: u32, map: &ObjMap) -> (u32, bool) {
    if map.shape_guardable() {
        (map.shape(), false)
    } else {
        (oidx, true)
    }
}

#[inline(always)]
fn keyed_memo_index(owner: u32, kidx: u32) -> usize {
    ((owner.wrapping_mul(0x9E37_79B1) ^ kidx.wrapping_mul(0x85EB_CA77)) >> 20) as usize
        & (KEYED_SLOT_MEMO_SLOTS - 1)
}

impl<'p> Vm<'p> {
    /// ToPropertyKey for a computed index: a Symbol or already-flat string keys
    /// as-is and primitives (numbers/bool/null) fall through unchanged, but an
    /// object key must be ToString-coerced (invoking its `toString`/`valueOf`)
    /// Coerce a computed index key once via `ToPropertyKey`: numbers/strings/
    /// symbols/primitives pass straight through, while object keys run
    /// `ToPrimitive(hint String)` so custom `toString`/`valueOf`/`@@toPrimitive`
    /// hooks fire cleanly. Fast path stays inline so `get_index` / `set_index`
    /// pay zero call overhead for strings, symbols, and small ints.
    #[inline(always)]
    pub(crate) fn coerce_index_key(&mut self, key: Value) -> Result<Value, Thrown> {
        if !key.is_heap() {
            return Ok(key);
        }
        if matches!(
            self.heap.get(key.heap_index()),
            HeapObj::Str(_) | HeapObj::Symbol { .. } | HeapObj::Cons { .. }
        ) {
            return Ok(key);
        }
        self.coerce_index_key_slow(key)
    }

    #[cold]
    #[inline(never)]
    fn coerce_index_key_slow(&mut self, key: Value) -> Result<Value, Thrown> {
        // ToPropertyKey: ToPrimitive(key, hint String). A Symbol result (e.g. an
        // object key whose @@toPrimitive/toString returns a Symbol) stays a
        // Symbol Value — `key_of` maps it to its "@@…" form — rather than wrongly
        // throwing on a stringify; any other primitive is ToString'd. (A string
        // is the key as it stands: a copy through Rust's UTF-8 `String` lost
        // the lone surrogates of `o[["\ud800"]]`.)
        let prim = self.to_primitive_string(key)?;
        if prim.is_heap()
            && matches!(
                self.heap.get(prim.heap_index()),
                HeapObj::Symbol { .. } | HeapObj::Str(_) | HeapObj::Cons { .. }
            )
        {
            return Ok(prim);
        }
        let s = self.to_js_string(prim)?;
        Ok(self.alloc_str(s))
    }

    /// Allocation-free interpreter leaf for the common `array[int]` read. A
    /// miss is strictly read-only and returns to `get_index`, which retains the
    /// full coercion, exotic-object and prototype semantics.
    ///
    /// The shared element read also handles the array callback drivers.
    #[inline]
    pub(crate) fn interp_dense_int_get(&self, obj: Value, key: Value) -> Option<Value> {
        if !obj.is_heap() || !key.is_int() {
            return None;
        }
        let i = key.as_int();
        if i < 0 {
            return None;
        }
        self.array_live_element(obj.heap_index(), i as usize)
    }

    /// A guest call can truncate, reallocate or install a getter on the
    /// receiver. Read the current mirror for each visit. A live mirror
    /// excludes indexed overrides, mapped arguments and virtual lengths.
    #[inline]
    pub(crate) fn array_live_element(&self, idx: u32, i: usize) -> Option<Value> {
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        if self.heap.arr_mirror_live(idx) {
            return self.heap.arr_mirror_get_fast(idx, i);
        }
        self.unmirrored_element(idx, i)
    }

    #[cfg_attr(not(jit_native), inline(always))]
    fn unmirrored_element(&self, idx: u32, i: usize) -> Option<Value> {
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return None;
        };
        let value = *items.get(i)?;
        if value.is_hole() {
            return None;
        }
        // Named metadata on an array (`a.meta = 1`) lives in `arr_props` too,
        // and used to decline every read; only an ELEMENT key there — a
        // defineProperty'd index or a sparse element — can override a present
        // dense slot. Integrity flags govern writes, not reads.
        if (!self.arr_props.is_empty()
            && self
                .arr_props
                .get(&idx)
                .is_some_and(|m| m.has_element_key()))
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx))
        {
            return None;
        }
        Some(value)
    }

    /// The own data slot that the flat string key `kidx` names on the plain
    /// object `oidx`, as `Vm::keyed_slot_memo` predicts it (by the object's
    /// shape, or by the object in dictionary mode), when the
    /// prediction holds: the slot exists, its key is the key string's bytes,
    /// it is a data property (writable too, `for_write`, and not on a class
    /// prototype) and it is initialised. The caller has excluded the receivers
    /// with live slots (the global object, namespaces).
    ///
    /// `o[k]` with a string key viewed the key's bytes, validated them as
    /// UTF-8, hashed them and probed the receiver's index on every access:
    /// three quarters of a loop of keyed reads. A word count reads and writes
    /// the same keys of the same object over and over; a prediction checked
    /// by one key compare answers it. For immutable (atom or frozen) keys,
    /// matching slot versions skip both the key fetch and byte compare.
    #[inline]
    pub(crate) fn keyed_memo_slot(&self, oidx: u32, kidx: u32, for_write: bool) -> Option<usize> {
        if self.keyed_slot_memo.is_empty() {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(oidx) else {
            return None;
        };
        let (owner, by_object) = keyed_memo_owner(oidx, m);
        let e = self.keyed_slot_memo[keyed_memo_index(owner, kidx)];
        if e.owner != owner
            || e.key != kidx
            || e.by_object != by_object
            // Prototype and absence entries use `slot` for metadata or a
            // placeholder, never the index of an own data property.
            || e.flags & (KSM_ABSENT_MASK | KSM_CLASS_MASK | KSM_ES5_PROTO) != 0
        {
            return None;
        }
        let s = e.slot as usize;
        // Fast version-guarded path: when the key was an immutable (atom or
        // frozen) non-"@@" string at put time and its version is unchanged,
        // and either the dict object's version is unchanged or the shape is
        // guardable (immutable key layout), the key bytes are guaranteed equal.
        if e.flags & KSM_IMMUTABLE_KEY != 0 && self.heap.version_of(kidx) == e.kver {
            if by_object {
                if self.heap.version_of(oidx) == e.over {
                    if for_write && e.flags & KSM_WRITABLE_DATA == 0 {
                        return None;
                    }
                    if m.val_at(s).is_uninitialized() {
                        return None;
                    }
                    return Some(s);
                }
            } else {
                // `owner == m.shape()` with `shape_guardable()` proves slot `s`
                // has the exact same key name. Only attribute deviations need
                // checking when `may_deviate_attrs()` is set or `class_proto`.
                if !m.may_deviate_attrs() && !(for_write && m.class_proto) {
                    if m.val_at(s).is_uninitialized() {
                        return None;
                    }
                    return Some(s);
                }
                let a = m.attr_at(s);
                if a.accessor || (for_write && (!a.writable || m.class_proto)) || m.val_at(s).is_uninitialized() {
                    return None;
                }
                return Some(s);
            }
        }
        let kb: &[u8] = match self.heap.get(kidx) {
            HeapObj::Str(js) => {
                let b = js.as_bytes();
                // ("@@…" is escaped as a key — `key_of` — so it takes the slow path.)
                if b.starts_with(b"@@") {
                    return None;
                }
                b
            }
            HeapObj::Symbol { prop_key, .. } => prop_key.as_bytes(),
            _ => return None,
        };
        if !m.key_get(s).is_some_and(|k| crate::heap::key_bytes_eq(k.as_bytes(), kb)) {
            return None;
        }
        let a = m.attr_at(s);
        if a.accessor || (for_write && (!a.writable || m.class_proto)) || m.val_at(s).is_uninitialized() {
            return None;
        }
        Some(s)
    }

    /// Fast own-data keyed read using `Vm::keyed_slot_memo`: checks the
    /// receiver's settled hot mirror first (avoiding `Heap::objs[oidx]` and
    /// the boxed `ObjMap` dereference completely for shaped receivers), and
    /// serves dictionary-mode receivers with a single `Heap::objs[oidx]` load.
    #[inline]
    pub(crate) fn keyed_memo_get(&self, oidx: u32, kidx: u32) -> Option<Value> {
        if self.keyed_slot_memo.is_empty() {
            return None;
        }
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            let mir = self.heap.hot_mirror_of(oidx);
            if mir.shape != crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
                let e = self.keyed_slot_memo[keyed_memo_index(mir.shape, kidx)];
                if e.owner != mir.shape || e.key != kidx || e.by_object {
                    // Settled mirror shape matches `keyed_memo_owner(oidx, m)`
                    // exactly, so `keyed_memo_slot` would probe the same slot
                    // and miss too.
                    return None;
                }
                if (e.flags & KSM_PURE_SHAPE != 0) && self.heap.version_of(kidx) == e.kver {
                    if e.flags & KSM_ABSENT_MASK != 0 {
                        if mir.fid == crate::heap::FID_MIRROR_NONE
                            && (mir.shape != crate::shape::EMPTY
                                || crate::vm::empty_shape_absent_enabled())
                            && self.deferred_ns_state.is_empty()
                            && self.realm_global_objs.is_empty()
                        {
                            if e.flags & KSM_ABSENT_NULL_PROTO != 0 {
                                if self.proto_of.get_copied(oidx).is_some_and(|p| !p.is_heap()) {
                                    return Some(Value::UNDEFINED);
                                }
                            } else if !self.proto_of_has_fast(oidx)
                                && self.obj_proto != 0
                                && !self.proto_of_has_fast(self.obj_proto)
                                && self.heap.version_of(self.obj_proto) == e.slot
                            {
                                return Some(Value::UNDEFINED);
                            }
                        }
                        return None;
                    }
                    // SAFETY: settled mirror shape proves `vals` is live and
                    // holds `e.slot`; `KSM_PURE_SHAPE` proves immutable key
                    // and non-accessor data attribute for this guardable shape.
                    let v = unsafe { *(mir.vals as *const Value).add(e.slot as usize) };
                    if !v.is_uninitialized() {
                        return Some(v);
                    }
                    return None;
                }
            } else if mir.shape == crate::shape::DICT {
                if !crate::heap::fid_mirror_plain(mir.fid) {
                    return None;
                }
                #[cfg(jit_native)]
                if self.heap.arr_mirror_live(oidx) {
                    return None;
                }
                let e = self.keyed_slot_memo[keyed_memo_index(oidx, kidx)];
                if e.owner == oidx
                    && e.key == kidx
                    && e.by_object
                    && (e.flags & KSM_IMMUTABLE_KEY != 0)
                    && self.heap.version_of(kidx) == e.kver
                    && self.heap.version_of(oidx) == e.over
                {
                    if e.flags & KSM_ABSENT_MASK != 0 {
                        if self.deferred_ns_state.is_empty() && self.realm_global_objs.is_empty() {
                            if e.flags & KSM_ABSENT_NULL_PROTO != 0 {
                                if self.proto_of.get_copied(oidx).is_some_and(|p| !p.is_heap()) {
                                    return Some(Value::UNDEFINED);
                                }
                            } else if !self.proto_of_has_fast(oidx)
                                && self.obj_proto != 0
                                && !self.proto_of_has_fast(self.obj_proto)
                                && self.heap.version_of(self.obj_proto) == e.slot
                            {
                                return Some(Value::UNDEFINED);
                            }
                        }
                        return None;
                    } else if mir.vals != 0 {
                        // SAFETY: settled DICT mirror `vals` is live and holds
                        // `e.slot` while `version_of(oidx) == e.over`.
                        let v = unsafe { *(mir.vals as *const Value).add(e.slot as usize) };
                        if !v.is_uninitialized() {
                            return Some(v);
                        }
                        return None;
                    } else if let HeapObj::Object(m) = self.heap.get(oidx) {
                        let v = m.val_at(e.slot as usize);
                        if !v.is_uninitialized() {
                            return Some(v);
                        }
                        return None;
                    }
                }
                // Settled DICT HeapObj::Object (vals != 0) never has a
                // guardable shape, so an owner/key mismatch cannot hit in
                // `keyed_memo_slot` either.
                if mir.vals != 0 && (e.owner != oidx || e.key != kidx || !e.by_object) {
                    return None;
                }
            }
        }
        let i = self.keyed_memo_slot(oidx, kidx, false)?;
        if let HeapObj::Object(m) = self.heap.get(oidx) {
            Some(m.val_at(i))
        } else {
            None
        }
    }

    /// Fast `key in obj` lookup backed by `Vm::keyed_slot_memo`: returns
    /// `Some(true)` for a cached non-uninitialized own data slot and
    /// `Some(false)` for a cached proved-absent key on a plain object with
    /// default `%Object.prototype%` or explicit `null` prototype.
    #[inline]
    pub(crate) fn keyed_memo_has(&self, oidx: u32, kidx: u32) -> Option<bool> {
        if self.keyed_slot_memo.is_empty()
            || (oidx == self.global_this && self.global_this != 0)
            || (oidx == self.arr_proto && self.arr_proto != 0)
        {
            return None;
        }
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            let mir = self.heap.hot_mirror_of(oidx);
            if mir.shape != crate::shape::DICT && crate::heap::fid_mirror_plain(mir.fid) {
                let e = self.keyed_slot_memo[keyed_memo_index(mir.shape, kidx)];
                if e.owner != mir.shape || e.key != kidx || e.by_object {
                    return None;
                }
                if (e.flags & KSM_PURE_SHAPE != 0) && self.heap.version_of(kidx) == e.kver {
                    if e.flags & KSM_ABSENT_MASK != 0 {
                        if mir.fid == crate::heap::FID_MIRROR_NONE
                            && (mir.shape != crate::shape::EMPTY
                                || crate::vm::empty_shape_absent_enabled())
                            && self.deferred_ns_state.is_empty()
                            && self.realm_global_objs.is_empty()
                        {
                            if e.flags & KSM_ABSENT_NULL_PROTO != 0 {
                                if self.proto_of.get_copied(oidx).is_some_and(|p| !p.is_heap()) {
                                    return Some(false);
                                }
                            } else if !self.proto_of.has(oidx)
                                && self.obj_proto != 0
                                && !self.proto_of.has(self.obj_proto)
                                && self.heap.version_of(self.obj_proto) == e.slot
                            {
                                return Some(false);
                            }
                        }
                        return None;
                    }
                    // SAFETY: settled mirror shape proves `vals` is live and
                    // holds `e.slot`; `KSM_PURE_SHAPE` proves immutable key
                    // and non-accessor data attribute for this guardable shape.
                    let v = unsafe { *(mir.vals as *const Value).add(e.slot as usize) };
                    if !v.is_uninitialized() {
                        return Some(true);
                    }
                    return None;
                } else if (e.flags & KSM_CLASS_MASK != 0)
                    && mir.fid == e.fid
                    && mir.fid >= crate::heap::FID_MIRROR_CLASS
                    && mir.fid != crate::heap::FID_MIRROR_NONE
                    && self.deferred_ns_state.is_empty()
                    && self.realm_global_objs.is_empty()
                    && self.heap.version_of(kidx) == e.kver
                    && self.heap.version_of(mir.fid & 0x7FFF_FFFF) == e.slot
                    && self.class_proto_epoch == e.over
                    && self.heap.chain_epoch == e.epoch
                    && !self.class_inst_has_proto(oidx)
                {
                    return Some(e.flags & KSM_CLASS_PRESENT != 0);
                }
                #[cfg(jit_native)]
                if (e.flags & KSM_ES5_PROTO != 0)
                    && mir.fid == crate::heap::FID_MIRROR_NONE
                    && self.deferred_ns_state.is_empty()
                    && self.realm_global_objs.is_empty()
                    && self.heap.version_of(kidx) == e.kver
                    && !self.es5_proto_memo.is_empty()
                {
                    if let Some(p) = self.proto_of.get_copied(oidx).filter(|p| p.is_heap()) {
                        let first_proto = p.heap_index();
                        let key_id = e.fid;
                        let h = first_proto.wrapping_mul(0x9E37_79B1)
                            ^ key_id.wrapping_mul(0xC2B2_AE35);
                        let me = self.es5_proto_memo
                            [(h >> 20) as usize & (crate::vm::ES5_PROTO_MEMO_SLOTS - 1)];
                        if me.first_proto == first_proto
                            && me.key_id == key_id
                            && me.chain_epoch == self.heap.chain_epoch
                        {
                            if me.slot == u32::MAX {
                                return Some(false);
                            }
                            if me.getter != 0 {
                                return Some(true);
                            }
                            // SAFETY: `chain_epoch` guards every hop through the holder.
                            let v = unsafe { *(me.vals_ptr as *const Value).add(me.slot as usize) };
                            if !v.is_uninitialized() {
                                return Some(true);
                            }
                        }
                    }
                }
            } else if mir.shape == crate::shape::DICT {
                if !crate::heap::fid_mirror_plain(mir.fid) {
                    return None;
                }
                #[cfg(jit_native)]
                if self.heap.arr_mirror_live(oidx) {
                    return None;
                }
                if mir.vals == 0
                    && crate::vm::keyed_has_skip_non_obj_enabled()
                    && !matches!(self.heap.get(oidx), HeapObj::Object(_))
                {
                    return None;
                }
                let e = self.keyed_slot_memo[keyed_memo_index(oidx, kidx)];
                if e.owner == oidx
                    && e.key == kidx
                    && e.by_object
                    && (e.flags & KSM_IMMUTABLE_KEY != 0)
                    && self.heap.version_of(kidx) == e.kver
                    && self.heap.version_of(oidx) == e.over
                {
                    if e.flags & KSM_ABSENT_MASK != 0 {
                        if self.deferred_ns_state.is_empty() && self.realm_global_objs.is_empty() {
                            if e.flags & KSM_ABSENT_NULL_PROTO != 0 {
                                if self.proto_of.get_copied(oidx).is_some_and(|p| !p.is_heap()) {
                                    return Some(false);
                                }
                            } else if !self.proto_of.has(oidx)
                                && self.obj_proto != 0
                                && !self.proto_of.has(self.obj_proto)
                                && self.heap.version_of(self.obj_proto) == e.slot
                            {
                                return Some(false);
                            }
                        }
                        return None;
                    } else if mir.vals != 0 {
                        // SAFETY: settled DICT mirror `vals` is live and holds
                        // `e.slot` while `version_of(oidx) == e.over`.
                        let v = unsafe { *(mir.vals as *const Value).add(e.slot as usize) };
                        if !v.is_uninitialized() {
                            return Some(true);
                        }
                        return None;
                    } else if let HeapObj::Object(m) = self.heap.get(oidx) {
                        let v = m.val_at(e.slot as usize);
                        if !v.is_uninitialized() {
                            return Some(true);
                        }
                        return None;
                    }
                }
                if mir.vals != 0 && (e.owner != oidx || e.key != kidx || !e.by_object) {
                    return None;
                }
            }
        }
        let HeapObj::Object(m) = self.heap.get(oidx) else {
            return None;
        };
        let (owner, by_object) = keyed_memo_owner(oidx, m);
        let e = self.keyed_slot_memo[keyed_memo_index(owner, kidx)];
        if e.owner != owner
            || e.key != kidx
            || e.by_object != by_object
            || (e.flags & KSM_IMMUTABLE_KEY == 0)
            || self.heap.version_of(kidx) != e.kver
        {
            return None;
        }
        if by_object {
            if self.heap.version_of(oidx) != e.over {
                return None;
            }
        } else if e.flags & KSM_PURE_SHAPE == 0 {
            return None;
        }
        if e.flags & KSM_ABSENT_MASK != 0 {
            if m.class.is_none()
                && !m.is_ctor
                && (by_object
                    || owner != crate::shape::EMPTY
                    || crate::vm::empty_shape_absent_enabled())
                && self.deferred_ns_state.is_empty()
                && self.realm_global_objs.is_empty()
            {
                if e.flags & KSM_ABSENT_NULL_PROTO != 0 {
                    if self.proto_of.get_copied(oidx).is_some_and(|p| !p.is_heap()) {
                        return Some(false);
                    }
                } else if !self.proto_of.has(oidx)
                    && self.obj_proto != 0
                    && !self.proto_of.has(self.obj_proto)
                    && self.heap.version_of(self.obj_proto) == e.slot
                {
                    return Some(false);
                }
            }
            return None;
        }
        (!m.val_at(e.slot as usize).is_uninitialized()).then_some(true)
    }

    /// `arr[sym]` for the ordinary Array `oidx` and the Symbol `kidx`, when
    /// the array holds no own properties beyond its elements, its
    /// [[Prototype]] is this realm's %Array.prototype%, and that object has
    /// a data property under the symbol: that property's value. The general
    /// path copied the symbol's key string (`key_of`) and walked the member
    /// lookup to reach the same slot. Anything else is `None`, and the
    /// general path answers.
    pub(crate) fn array_symbol_proto_get(&self, oidx: u32, kidx: u32) -> Option<Value> {
        let HeapObj::Symbol { prop_key, .. } = self.heap.get(kidx) else {
            return None;
        };
        if !matches!(self.heap.get(oidx), HeapObj::Array(_))
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&oidx))
            || !self.deferred_ns_state.is_empty()
        {
            return None;
        }
        if let Some(m) = self.arr_props.get(&oidx) {
            if let Some(i) = m.pos(prop_key) {
                if m.attr_at(i).accessor {
                    return None;
                }
                let v = m.val_at(i);
                return (!v.is_uninitialized()).then_some(v);
            }
        }
        let mut cur = match self.proto_of.get_copied(oidx) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return Some(Value::UNDEFINED),
            None => {
                if self.arr_proto == 0 {
                    return None;
                }
                self.arr_proto
            }
        };
        for _ in 0..64 {
            if !self.ic_obj_ok(cur) {
                return None;
            }
            match self.heap.get(cur) {
                HeapObj::Object(pm) if !pm.is_ctor && pm.class.is_none() => {
                    if let Some(i) = self.own_pos(pm, prop_key) {
                        if pm.attr_at(i).accessor {
                            return None;
                        }
                        let v = pm.val_at(i);
                        return (!v.is_uninitialized()).then_some(v);
                    }
                }
                _ => return None,
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return Some(Value::UNDEFINED),
                None => {
                    if self.obj_proto == 0 || cur == self.obj_proto {
                        return Some(Value::UNDEFINED);
                    }
                    self.obj_proto
                }
            };
        }
        None
    }

    /// Read-only non-index string property lookup on a `HeapObj::Array` (own
    /// `arr_props` or plain prototype chain through `proto_of` / `%Array.prototype%`
    /// / `%Object.prototype%`). Returns `None` on accessors, exotics, or special
    /// keys so the caller deopts to the interpreter.
    #[cfg(jit_native)]
    pub(crate) fn array_string_prop_get(&self, oidx: u32, key: &str) -> Option<Value> {
        if key.is_empty()
            || key == "__proto__"
            || key.starts_with("@@")
            || !self.deferred_ns_state.is_empty()
            || (!self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&oidx))
            || self.regexp_result_prop(oidx, key).is_some()
        {
            return None;
        }
        if let Some(m) = self.arr_props.get(&oidx) {
            if let Some(i) = m.pos(key) {
                if m.attr_at(i).accessor {
                    return None;
                }
                let v = m.val_at(i);
                return (!v.is_uninitialized()).then_some(v);
            }
        }
        let mut cur = match self.proto_of.get_copied(oidx) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return Some(Value::UNDEFINED),
            None => {
                if self.arr_proto == 0 {
                    return None;
                }
                self.arr_proto
            }
        };
        for _ in 0..64 {
            if !self.ic_obj_ok(cur) {
                return None;
            }
            match self.heap.get(cur) {
                HeapObj::Object(pm) if !pm.is_ctor && pm.class.is_none() => {
                    if let Some(i) = self.own_pos(pm, key) {
                        if pm.attr_at(i).accessor {
                            return None;
                        }
                        let v = pm.val_at(i);
                        return (!v.is_uninitialized()).then_some(v);
                    }
                }
                _ => return None,
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return Some(Value::UNDEFINED),
                None => {
                    if self.obj_proto == 0 || cur == self.obj_proto {
                        return Some(Value::UNDEFINED);
                    }
                    self.obj_proto
                }
            };
        }
        None
    }

    /// Record that `oidx` has the key `kidx` at `slot` (see `keyed_memo_slot`).
    #[inline]
    pub(crate) fn keyed_memo_put(&mut self, oidx: u32, kidx: u32, slot: usize) {
        let (owner, by_object, is_accessor, writable_non_proto, pure_shape) =
            match self.heap.get(oidx) {
                HeapObj::Object(m) => {
                    let (owner, by_object) = keyed_memo_owner(oidx, m);
                    let a = m.attr_at(slot);
                    (
                        owner,
                        by_object,
                        a.accessor,
                        a.writable && !m.class_proto,
                        !by_object && !m.may_deviate_attrs(),
                    )
                }
                _ => return,
            };
        let (should_freeze, can_immutable) = match self.heap.get(kidx) {
            HeapObj::Str(js)
                if !js.as_bytes().starts_with(b"@@")
                    && !is_accessor =>
            {
                let already = self.heap.is_atom(kidx) || js.frozen();
                (!already, true)
            }
            HeapObj::Symbol { .. } if !is_accessor => (false, true),
            _ => (false, false),
        };
        if should_freeze {
            self.heap.freeze_shared_str(kidx);
        }
        #[cfg(feature = "jit")]
        if self.heap.hot_mirror_of(oidx).vals == 0 {
            self.heap.refresh_mirror(oidx);
        }
        let (kver, over, flags) = if can_immutable {
            let f = KSM_IMMUTABLE_KEY
                | if writable_non_proto {
                    KSM_WRITABLE_DATA
                } else {
                    0
                }
                | if pure_shape { KSM_PURE_SHAPE } else { 0 };
            (self.heap.version_of(kidx), self.heap.version_of(oidx), f)
        } else {
            (0, 0, 0)
        };
        if self.keyed_slot_memo.is_empty() {
            self.keyed_slot_memo = vec![KeyedSlotMemo::EMPTY; KEYED_SLOT_MEMO_SLOTS];
            #[cfg(jit_native)]
            {
                self.keyed_slot_memo_raw = self.keyed_slot_memo.as_ptr() as u64;
            }
        }
        self.keyed_slot_memo[keyed_memo_index(owner, kidx)] = KeyedSlotMemo {
            owner,
            key: kidx,
            slot: slot as u32,
            kver,
            over,
            by_object,
            flags,
            _pad: 0,
            fid: 0,
            epoch: 0,
        };
    }

    /// Record a `KSM_PURE_SHAPE` own-data keyed read at `(func_id, ip)` for
    /// Tier O's inline constant-key `Op::GetIndex` lane. Kept `#[inline(never)]`
    /// so `dispatch_body` stays compact for interpreted/NOJIT execution.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    pub(crate) fn record_keyed_get_ic(&mut self, func_id: u32, ip: u32, obj: Value, key: Value) -> bool {
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = (func_id, ip, obj, key);
            false
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            if !self.jit_enabled || self.keyed_slot_memo.is_empty() || !obj.is_heap() || !key.is_heap() {
                return false;
            }
            let oidx = obj.heap_index();
            if (oidx == self.global_this && self.global_this != 0)
                || (oidx == self.arr_proto && self.arr_proto != 0)
            {
                return false;
            }
            let mir = self.heap.hot_mirror_of(oidx);
            if mir.shape == crate::shape::DICT || !crate::heap::fid_mirror_plain(mir.fid) {
                return false;
            }
            let kidx = key.heap_index();
            if kidx >= (i32::MAX as u32 / 4) {
                return false;
            }
            let e = self.keyed_slot_memo[keyed_memo_index(mir.shape, kidx)];
            if e.owner != mir.shape
                || e.key != kidx
                || e.by_object
                || (e.flags & KSM_PURE_SHAPE == 0)
                || (e.flags & KSM_ABSENT_MASK != 0)
                || self.heap.version_of(kidx) != e.kver
            {
                return false;
            }
            let kbits = key.bits();
            match self.keyed_get_ic.get_mut(&(func_id, ip)) {
                Some(site) => {
                    if site.multi_key {
                        return false;
                    }
                    if site.key_bits != kbits || site.key_ver != e.kver {
                        site.multi_key = true;
                        return false;
                    }
                    let n = site.n as usize;
                    if !site.ways[..n].iter().any(|&(s, _)| s == mir.shape) && n < site.ways.len() {
                        site.ways[n] = (mir.shape, e.slot);
                        site.n += 1;
                        return true;
                    }
                    false
                }
                None => {
                    let mut ways = [(0u32, 0u32); 8];
                    ways[0] = (mir.shape, e.slot);
                    self.keyed_get_ic.insert(
                        (func_id, ip),
                        KeyedGetSite {
                            key_bits: kbits,
                            key_idx: kidx,
                            key_ver: e.kver,
                            ways,
                            n: 1,
                            multi_key: false,
                        },
                    );
                    true
                }
            }
        }
    }

    /// Snapshot valid constant-key `GetIndex` plans for `func_id`.
    #[cfg(jit_native)]
    pub(crate) fn build_keyed_get_plan(
        &self,
        func_id: u32,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::KeyedGetPlan> {
        let mut out = rustc_hash::FxHashMap::default();
        if self.keyed_get_ic.is_empty() {
            return out;
        }
        let code = &self.func(func_id as usize).code;
        for (ip, instr) in code.iter().enumerate() {
            if !matches!(instr, Instr::GetIndex { .. }) {
                continue;
            }
            let Some(site) = self.keyed_get_ic.get(&(func_id, ip as u32)) else {
                continue;
            };
            if site.multi_key
                || site.n == 0
                || site.key_idx >= (i32::MAX as u32 / 4)
                || self.heap.version_of(site.key_idx) != site.key_ver
            {
                continue;
            }
            let key_immutable = matches!(
                self.heap.get(site.key_idx),
                HeapObj::Symbol { .. } | HeapObj::Str(_)
            );
            out.insert(
                ip,
                crate::codegen::KeyedGetPlan {
                    key_bits: site.key_bits,
                    key_idx: site.key_idx,
                    key_ver: site.key_ver,
                    key_immutable,
                    ways: site.ways[..site.n as usize].to_vec(),
                },
            );
        }
        out
    }

    /// Record a `KSM_PURE_SHAPE | KSM_WRITABLE_DATA` own-data keyed write at
    /// `(func_id, ip)` for Tier O's inline constant-key `Op::SetIndex` lane.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    pub(crate) fn record_keyed_set_ic(&mut self, func_id: u32, ip: u32, obj: Value, key: Value) {
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = (func_id, ip, obj, key);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            if !self.jit_enabled || self.keyed_slot_memo.is_empty() || !obj.is_heap() || !key.is_heap() {
                return;
            }
            let oidx = obj.heap_index();
            if (oidx == self.global_this && self.global_this != 0)
                || (oidx == self.arr_proto && self.arr_proto != 0)
            {
                return;
            }
            let mir = self.heap.hot_mirror_of(oidx);
            if mir.shape == crate::shape::DICT || !crate::heap::fid_mirror_plain(mir.fid) {
                return;
            }
            let kidx = key.heap_index();
            if kidx >= (i32::MAX as u32 / 4) {
                return;
            }
            let e = self.keyed_slot_memo[keyed_memo_index(mir.shape, kidx)];
            if e.owner != mir.shape
                || e.key != kidx
                || e.by_object
                || (e.flags & KSM_PURE_SHAPE == 0)
                || (e.flags & KSM_WRITABLE_DATA == 0)
                || (e.flags & KSM_ABSENT_MASK != 0)
                || self.heap.version_of(kidx) != e.kver
            {
                return;
            }
            let kbits = key.bits();
            match self.keyed_set_ic.get_mut(&(func_id, ip)) {
                Some(site) => {
                    if site.multi_key {
                        return;
                    }
                    if site.key_bits != kbits || site.key_ver != e.kver {
                        site.multi_key = true;
                        return;
                    }
                    let n = site.n as usize;
                    if !site.ways[..n].iter().any(|&(s, _)| s == mir.shape) && n < site.ways.len() {
                        site.ways[n] = (mir.shape, e.slot);
                        site.n += 1;
                    }
                }
                None => {
                    let mut ways = [(0u32, 0u32); 8];
                    ways[0] = (mir.shape, e.slot);
                    self.keyed_set_ic.insert(
                        (func_id, ip),
                        KeyedGetSite {
                            key_bits: kbits,
                            key_idx: kidx,
                            key_ver: e.kver,
                            ways,
                            n: 1,
                            multi_key: false,
                        },
                    );
                }
            }
        }
    }

    /// Snapshot valid constant-key writable `SetIndex` plans for `func_id`.
    #[cfg(jit_native)]
    pub(crate) fn build_keyed_set_plan(
        &self,
        func_id: u32,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::KeyedGetPlan> {
        let mut out = rustc_hash::FxHashMap::default();
        if self.keyed_set_ic.is_empty() {
            return out;
        }
        let code = &self.func(func_id as usize).code;
        for (ip, instr) in code.iter().enumerate() {
            if !matches!(instr, Instr::SetIndex { .. }) {
                continue;
            }
            let Some(site) = self.keyed_set_ic.get(&(func_id, ip as u32)) else {
                continue;
            };
            if site.multi_key
                || site.n == 0
                || site.key_idx >= (i32::MAX as u32 / 4)
                || self.heap.version_of(site.key_idx) != site.key_ver
            {
                continue;
            }
            let key_immutable = matches!(
                self.heap.get(site.key_idx),
                HeapObj::Symbol { .. } | HeapObj::Str(_)
            );
            out.insert(
                ip,
                crate::codegen::KeyedGetPlan {
                    key_bits: site.key_bits,
                    key_idx: site.key_idx,
                    key_ver: site.key_ver,
                    key_immutable,
                    ways: site.ways[..site.n as usize].to_vec(),
                },
            );
        }
        out
    }

    /// Snapshot inline shape/class IC plans for constant-string `HasProp` sites
    /// (`'tagName' in node`) in `func_id`, harvested from `Vm::keyed_slot_memo`.
    #[cfg(jit_native)]
    pub(crate) fn build_has_prop_plan(
        &self,
        func_id: u32,
        const_strs: &rustc_hash::FxHashMap<u32, u64>,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::HasPropPlan> {
        use crate::codegen::{HasPropPlan, HasPropWay};
        let mut out = rustc_hash::FxHashMap::default();
        if !crate::codegen::opt_has_prop_inline_enabled()
            || self.keyed_slot_memo.is_empty()
            || const_strs.is_empty()
        {
            return out;
        }
        let code = &self.func(func_id as usize).code;
        let mut targets: Vec<(usize, u64, &str)> = Vec::new();
        for (ip, instr) in code.iter().enumerate() {
            let Instr::HasProp {
                key, brand: false, ..
            } = *instr
            else {
                continue;
            };
            let const_idx = code[..ip].iter().rev().take(16).find_map(|prev| match *prev {
                Instr::LoadConst { dst, idx } if dst == key => Some(Some(idx)),
                _ if crate::codegen::writes_reg(prev) == Some(key) => Some(None),
                _ => None,
            });
            let Some(Some(idx)) = const_idx else {
                continue;
            };
            let Some(&kbits) = const_strs.get(&idx) else {
                continue;
            };
            let kval = Value::from_bits(kbits);
            if !kval.is_heap() {
                continue;
            }
            let HeapObj::Str(js) = self.heap.get(kval.heap_index()) else {
                continue;
            };
            let kb = js.as_bytes();
            if !js.is_wellformed() || kb.starts_with(b"@@") {
                continue;
            }
            targets.push((ip, kbits, js.as_str_wf()));
        }
        if targets.is_empty() {
            return out;
        }
        const MAX_WAYS: usize = 8;
        let mut per_target: Vec<Vec<HasPropWay>> = vec![Vec::new(); targets.len()];
        let heap_len = self.heap.len() as u32;
        let obj_proto = self.obj_proto;
        let obj_proto_ok = obj_proto != 0 && !self.proto_of.has(obj_proto);
        let obj_proto_ver = if obj_proto_ok {
            self.heap.version_of(obj_proto)
        } else {
            0
        };
        let empty_ok = crate::vm::empty_shape_absent_enabled();
        for e in &self.keyed_slot_memo {
            if e.owner == u32::MAX
                || e.owner == crate::shape::DICT
                || e.by_object
                || e.key >= heap_len
                || self.heap.version_of(e.key) != e.kver
            {
                continue;
            }
            let HeapObj::Str(ejs) = self.heap.get(e.key) else {
                continue;
            };
            if !ejs.is_wellformed() {
                continue;
            }
            let ekey = ejs.as_str_wf();
            if !targets.iter().any(|&(_, _, s)| s == ekey) {
                continue;
            }
            let way = if (e.flags & KSM_PURE_SHAPE != 0) && (e.flags & KSM_ABSENT_MASK == 0) {
                if e.slot < (i32::MAX as u32 / 8) {
                    Some(HasPropWay::Own {
                        shape: e.owner,
                        slot: e.slot,
                    })
                } else {
                    None
                }
            } else if (e.flags & KSM_PURE_SHAPE != 0) && (e.flags & KSM_ABSENT_DEFAULT_PROTO != 0) {
                if obj_proto_ok
                    && obj_proto_ver == e.slot
                    && (e.owner != crate::shape::EMPTY || empty_ok)
                {
                    Some(HasPropWay::PlainAbsentDefault {
                        shape: e.owner,
                        obj_proto_ver: e.slot,
                    })
                } else {
                    None
                }
            } else if e.flags & KSM_CLASS_MASK != 0 {
                let cidx = e.fid & 0x7FFF_FFFF;
                if e.fid >= crate::heap::FID_MIRROR_CLASS
                    && e.fid != crate::heap::FID_MIRROR_NONE
                    && cidx < (i32::MAX as u32 / 4)
                    && self.class_proto_epoch == e.over
                    && self.heap.chain_epoch == e.epoch
                    && self.heap.version_of(cidx) == e.slot
                {
                    Some(HasPropWay::Class {
                        shape: e.owner,
                        fid: e.fid,
                        cidx_ver: e.slot,
                        proto_epoch: e.over,
                        chain_epoch: e.epoch,
                        present: (e.flags & KSM_CLASS_PRESENT) != 0,
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let Some(way) = way else {
                continue;
            };
            let way_key = |w: HasPropWay| -> (u32, u32) {
                match w {
                    HasPropWay::Own { shape, .. } => (shape, 0),
                    HasPropWay::PlainAbsentDefault { shape, .. } => {
                        (shape, crate::heap::FID_MIRROR_NONE)
                    }
                    HasPropWay::Class { shape, fid, .. } => (shape, fid),
                }
            };
            let nk = way_key(way);
            for (ti, &(_, _, s)) in targets.iter().enumerate() {
                if s == ekey && per_target[ti].len() < MAX_WAYS {
                    let dup = per_target[ti].iter().any(|&w| {
                        let wk = way_key(w);
                        wk == nk || (wk.0 == nk.0 && (wk.1 == 0 || nk.1 == 0))
                    });
                    if !dup {
                        per_target[ti].push(way);
                    }
                }
            }
        }
        for ((ip, kbits, _), mut ways) in targets.into_iter().zip(per_target) {
            if !ways.is_empty() {
                crate::cold_sort::sort_by_key(&mut ways, |w| match *w {
                    HasPropWay::Own { shape, .. } => (0u8, shape, 0u32),
                    HasPropWay::Class { shape, fid, .. } => (1u8, shape, fid),
                    HasPropWay::PlainAbsentDefault { shape, .. } => (2u8, shape, 0u32),
                });
                out.insert(ip, HasPropPlan { key_bits: kbits, ways });
            }
        }
        out
    }

    /// Record that the flat string key `kidx` is provably absent on plain
    /// object `oidx` (and on `%Object.prototype%` when using the default
    /// prototype), so repeated missing lookups (e.g. `visitor[node.type]`)
    /// resolve to `undefined` in O(1) via `keyed_memo_get`.
    /// Call immediately after a full chain miss in `plain_string_key_miss`
    /// or `plain_string_key_has_detail`. Inherited `undefined` is present.
    #[inline]
    pub(crate) fn keyed_memo_put_absent(&mut self, oidx: u32, kidx: u32) {
        if !self.deferred_ns_state.is_empty()
            || !self.realm_global_objs.is_empty()
            || !self.ic_obj_ok(oidx)
        {
            return;
        }
        let (owner, by_object) = match self.heap.get(oidx) {
            HeapObj::Object(m) => {
                if m.class.is_some()
                    || m.is_ctor
                    || (m.shape() == crate::shape::EMPTY
                        && !crate::vm::empty_shape_absent_enabled())
                {
                    return;
                }
                keyed_memo_owner(oidx, m)
            }
            _ => return,
        };
        let need_freeze = match self.heap.get(kidx) {
            HeapObj::Str(js) => {
                let kb = js.as_bytes();
                if !js.is_wellformed()
                    || kb.starts_with(b"@@")
                    || kb == b"__proto__"
                    || !kb
                        .first()
                        .is_some_and(|b| !(b.is_ascii_digit() || *b == b'-'))
                {
                    return;
                }
                !(self.heap.is_atom(kidx) || js.frozen())
            }
            HeapObj::Symbol { prop_key, .. } if prop_key != "@@iterator" => false,
            _ => return,
        };
        let (absent_flag, guard_word) = match self.proto_of.get_copied(oidx) {
            Some(p) if !p.is_heap() => (KSM_ABSENT_NULL_PROTO, 0u32),
            None if self.obj_proto != 0 && !self.proto_of.has(self.obj_proto) => {
                (KSM_ABSENT_DEFAULT_PROTO, self.heap.version_of(self.obj_proto))
            }
            _ => return,
        };
        if need_freeze {
            self.heap.freeze_shared_str(kidx);
        }
        #[cfg(feature = "jit")]
        if self.heap.hot_mirror_of(oidx).vals == 0 {
            self.heap.refresh_mirror(oidx);
        }
        let flags = KSM_IMMUTABLE_KEY
            | absent_flag
            | if !by_object { KSM_PURE_SHAPE } else { 0 };
        if self.keyed_slot_memo.is_empty() {
            self.keyed_slot_memo = vec![KeyedSlotMemo::EMPTY; KEYED_SLOT_MEMO_SLOTS];
            #[cfg(jit_native)]
            {
                self.keyed_slot_memo_raw = self.keyed_slot_memo.as_ptr() as u64;
            }
        }
        self.keyed_slot_memo[keyed_memo_index(owner, kidx)] = KeyedSlotMemo {
            owner,
            key: kidx,
            slot: guard_word,
            kver: self.heap.version_of(kidx),
            over: self.heap.version_of(oidx),
            by_object,
            flags,
            _pad: 0,
            fid: 0,
            epoch: 0,
        };
    }

    /// Record a class-instance `key in obj` outcome (`present = true` for
    /// inherited class/prototype presence, `false` for proved absence) in
    /// `keyed_slot_memo`, guarded by `(shape, fid, cidx_ver, class_proto_epoch,
    /// chain_epoch, !proto_of.has(oidx))`. Leaves `KSM_PURE_SHAPE` clear so
    /// `GetIndex`/`SetIndex` fast paths skip these entries with zero overhead.
    #[inline]
    pub(crate) fn keyed_memo_put_class_has(
        &mut self,
        oidx: u32,
        kidx: u32,
        hops: &[u32],
        present: bool,
    ) {
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        {
            let _ = (oidx, kidx, hops, present);
        }
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            if !self.deferred_ns_state.is_empty()
                || !self.realm_global_objs.is_empty()
                || !self.ic_obj_ok(oidx)
                || self.proto_of.has(oidx)
            {
                return;
            }
            let (shape, cidx) = match self.heap.get(oidx) {
                HeapObj::Object(m) if !m.is_ctor && m.shape() != crate::shape::DICT => {
                    let Some(c) = m.class else {
                        return;
                    };
                    (m.shape(), c)
                }
                _ => return,
            };
            let need_freeze = match self.heap.get(kidx) {
                HeapObj::Str(js) => {
                    let kb = js.as_bytes();
                    if !js.is_wellformed()
                        || kb.starts_with(b"@@")
                    {
                        return;
                    }
                    !(self.heap.is_atom(kidx) || js.frozen())
                }
                _ => return,
            };
            if need_freeze {
                self.heap.freeze_shared_str(kidx);
            }
            let fid = crate::heap::FID_MIRROR_CLASS | cidx;
            let mir = self.heap.hot_mirror_of(oidx);
            if mir.shape != shape || mir.fid != fid {
                return;
            }
            for &h in hops {
                self.heap.guard_version(h);
            }
            let flags = KSM_IMMUTABLE_KEY
                | if present {
                    KSM_CLASS_PRESENT
                } else {
                    KSM_CLASS_ABSENT
                };
            if self.keyed_slot_memo.is_empty() {
                self.keyed_slot_memo = vec![KeyedSlotMemo::EMPTY; KEYED_SLOT_MEMO_SLOTS];
                #[cfg(jit_native)]
                {
                    self.keyed_slot_memo_raw = self.keyed_slot_memo.as_ptr() as u64;
                }
            }
            self.keyed_slot_memo[keyed_memo_index(shape, kidx)] = KeyedSlotMemo {
                owner: shape,
                key: kidx,
                slot: self.heap.version_of(cidx),
                kver: self.heap.version_of(kidx),
                over: self.class_proto_epoch,
                by_object: false,
                flags,
                _pad: 0,
                fid,
                epoch: self.heap.chain_epoch,
            };
        }
    }

    /// Record a `KSM_ES5_PROTO` entry in `keyed_slot_memo` proving that shaped
    /// plain object `oidx`'s shape does not own immutable string key `kidx`,
    /// binding `(shape, kidx) -> key_id` so `<stub:has_prop>` can dispatch via
    /// `proto_of[oidx]` into `es5_proto_memo`.
    #[cfg_attr(not(all(jit_native, not(feature = "safe-sandbox"))), allow(dead_code))]
    #[inline]
    pub(crate) fn keyed_memo_put_es5_has(&mut self, oidx: u32, kidx: u32, key_id: u32) {
        #[cfg(not(all(jit_native, not(feature = "safe-sandbox"))))]
        {
            let _ = (oidx, kidx, key_id);
        }
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        {
            if key_id == 0
                || !self.deferred_ns_state.is_empty()
                || !self.realm_global_objs.is_empty()
                || !self.ic_obj_ok(oidx)
            {
                return;
            }
            let shape = match self.heap.get(oidx) {
                HeapObj::Object(m)
                    if !m.is_ctor && m.class.is_none() && m.shape() != crate::shape::DICT =>
                {
                    m.shape()
                }
                _ => return,
            };
            let need_freeze = match self.heap.get(kidx) {
                HeapObj::Str(js) => {
                    let kb = js.as_bytes();
                    if !js.is_wellformed()
                        || kb.starts_with(b"@@")
                    {
                        return;
                    }
                    !(self.heap.is_atom(kidx) || js.frozen())
                }
                _ => return,
            };
            if need_freeze {
                self.heap.freeze_shared_str(kidx);
            }
            let mir = self.heap.hot_mirror_of(oidx);
            if mir.shape != shape || mir.fid != crate::heap::FID_MIRROR_NONE {
                return;
            }
            if self.keyed_slot_memo.is_empty() {
                self.keyed_slot_memo = vec![KeyedSlotMemo::EMPTY; KEYED_SLOT_MEMO_SLOTS];
                self.keyed_slot_memo_raw = self.keyed_slot_memo.as_ptr() as u64;
            }
            self.keyed_slot_memo[keyed_memo_index(shape, kidx)] = KeyedSlotMemo {
                owner: shape,
                key: kidx,
                slot: 0,
                kver: self.heap.version_of(kidx),
                over: 0,
                by_object: false,
                flags: KSM_IMMUTABLE_KEY | KSM_ES5_PROTO,
                _pad: 0,
                fid: key_id,
                epoch: 0,
            };
        }
    }

    /// `o[k]` where the flat string `key` is not among the plain object
    /// `idx`'s own keys (`map` is its map). Returns `(value, absent)` to
    /// distinguish a full chain miss from inherited `undefined` without a
    /// second prototype lookup when filling the memo. `None` leaves it to the
    /// general path, which builds the key as a `String` and runs `get_prop`.
    ///
    /// The walk is `jit_get_prop_miss`'s for a named key, link for link and
    /// guard for guard (a constructor's map, an exotic or live-slot link and
    /// an accessor all decline; an explicit null prototype and the end of the
    /// default chain are a miss), and a class instance's starts with its
    /// class's members. What only a computed key
    /// can spell is declined before it: `__proto__`, the empty
    /// string, and anything that begins like an index (a digit or `-`).
    /// Compiled code takes the same answer (`jit_get_index`).
    pub(crate) fn plain_string_key_miss(
        &self, idx: u32, map: &ObjMap, key: &str,
    ) -> Option<(Value, bool)> {
        if key == "__proto__"
            || !key
                .as_bytes()
                .first()
                .is_some_and(|b| !(b.is_ascii_digit() || *b == b'-'))
            || !self.deferred_ns_state.is_empty()
            || !self.ic_obj_ok(idx)
            || map.is_ctor
        {
            return None;
        }
        let mut cur = idx;
        let mut start = None;
        if let Some(cls) = map.class {
            if !self.realm_global_objs.is_empty() {
                return None;
            }
            match self.class_member_lookup(idx, cls, key) {
                super::props::ClassLookup::Method(v) => return Some((v, false)),
                super::props::ClassLookup::Accessor { .. } => return None,
                // The prototype object itself holds what no class body
                // declares, and all there is once it has diverged from it.
                super::props::ClassLookup::Live(p) => start = Some(p),
                super::props::ClassLookup::Miss if key == "constructor" => return None,
                super::props::ClassLookup::Miss => start = Some(self.class_instance_live_proto(idx, cls)),
            }
        }
        // The end of the chain. A class instance's is remembered as absent
        // only with the proof the memo's guards rest on.
        let absent = || match map.class {
            Some(cls) => {
                let mut hops = [(0u32, 0u32); 5];
                (Value::UNDEFINED, self.class_chain_proof(idx, cls, key, &mut hops, true).is_some())
            }
            None => (Value::UNDEFINED, true),
        };
        for _ in 0..64 {
            let next = match start.take().or_else(|| self.proto_of.get_copied(cur)) {
                Some(p) if p.is_heap() => p.heap_index(),
                // Explicit null prototype: a true chain miss.
                Some(_) => return Some(absent()),
                None => {
                    if self.obj_proto == 0 || cur == self.obj_proto {
                        return Some(absent());
                    }
                    self.obj_proto
                }
            };
            if !self.ic_obj_ok(next) {
                return None;
            }
            match self.heap.get(next) {
                HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                    if let Some(i) = self.own_pos(m2, key) {
                        if m2.attr_at(i).accessor {
                            return None; // the getter is user code
                        }
                        let v = m2.val_at(i);
                        return (!v.is_uninitialized()).then_some((v, false));
                    }
                }
                _ => return None, // exotic link
            }
            cur = next;
        }
        None
    }

    /// `o[i]` for an array index `i` on the plain object `idx`: its own data
    /// property, else what a chain of plain objects answers (a data property
    /// or nothing), each level found through the map's numeric side index.
    /// `None` leaves it to the general path: another kind of receiver, an
    /// accessor, an uninitialised slot, the global, a namespace, a class
    /// instance's or a constructor's miss, an exotic link. The general path
    /// spelled `i` as a fresh `String` for `get_prop`; `counts[n]` and
    /// `groups[k]` paid that on every read, and compiled code left the
    /// region for it.
    #[inline]
    pub(crate) fn plain_index_key_get(&self, idx: u32, i: usize) -> Option<Value> {
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        if !index_key_fast_enabled()
            || (idx == self.global_this && self.global_this != 0)
            || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            || !self.deferred_ns_state.is_empty()
            || !self.realm_global_objs.is_empty()
        {
            return None;
        }
        if let Some(s) = m.element_pos(i) {
            if m.attr_at(s).accessor {
                return None; // the getter is user code
            }
            let v = m.val_at(s);
            return (!v.is_uninitialized()).then_some(v);
        }
        // A miss: the walk of `plain_string_key_miss`, link for link.
        if !self.ic_obj_ok(idx) || m.class.is_some() || m.is_ctor {
            return None;
        }
        let mut cur = idx;
        for _ in 0..64 {
            let next = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                // Explicit null prototype: a true chain miss.
                Some(_) => return Some(Value::UNDEFINED),
                None => {
                    if self.obj_proto == 0 || cur == self.obj_proto {
                        return Some(Value::UNDEFINED);
                    }
                    self.obj_proto
                }
            };
            if !self.ic_obj_ok(next) {
                return None;
            }
            match self.heap.get(next) {
                HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                    if let Some(s) = m2.element_pos(i) {
                        if m2.attr_at(s).accessor {
                            return None;
                        }
                        let v = m2.val_at(s);
                        return (!v.is_uninitialized()).then_some(v);
                    }
                }
                _ => return None, // exotic link
            }
            cur = next;
        }
        None
    }

    /// `i in o` for an array index `i` and the plain object `idx`, from the
    /// same levels [`Vm::plain_index_key_get`] reads (a data property or an
    /// accessor is present either way). `own` asks `hasOwnProperty` instead:
    /// `idx`'s own properties only. `None` leaves it to the general path,
    /// which spelled `i` as a fresh `String` to look it up.
    #[inline]
    pub(crate) fn plain_index_key_has(&self, idx: u32, i: usize, own: bool) -> Option<bool> {
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        if !index_key_fast_enabled()
            || (idx == self.global_this && self.global_this != 0)
            || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            || !self.deferred_ns_state.is_empty()
            || !self.realm_global_objs.is_empty()
        {
            return None;
        }
        if m.element_pos(i).is_some() {
            return Some(true);
        }
        if own {
            return Some(false);
        }
        if !self.ic_obj_ok(idx) || m.class.is_some() || m.is_ctor {
            return None;
        }
        let mut cur = idx;
        for _ in 0..64 {
            let next = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return Some(false),
                None => {
                    if self.obj_proto == 0 || cur == self.obj_proto {
                        return Some(false);
                    }
                    self.obj_proto
                }
            };
            if !self.ic_obj_ok(next) {
                return None;
            }
            match self.heap.get(next) {
                HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                    if m2.element_pos(i).is_some() {
                        return Some(true);
                    }
                }
                _ => return None, // exotic link
            }
            cur = next;
        }
        None
    }

    /// [[Get]] of the array index `i` from the prototype `proto` up, for a
    /// hole or an index past an Array's end: each level a plain object,
    /// searched by number. `%Array.prototype%` is such a level here, though
    /// the property caches keep away from it (`ic_obj_ok`): what they guard
    /// against is its named methods, not its elements. `None`: an accessor
    /// or an exotic level, which the caller's walk by key text serves.
    fn hole_chain_get(&self, proto: u32, i: usize) -> Option<Value> {
        if !index_key_fast_enabled()
            || !self.deferred_ns_state.is_empty()
            || !self.realm_global_objs.is_empty()
        {
            return None;
        }
        let mut cur = proto;
        for _ in 0..64 {
            if (cur == self.global_this && self.global_this != 0)
                || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&cur))
            {
                return None;
            }
            match self.heap.get(cur) {
                HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => {
                    if let Some(s) = m.element_pos(i) {
                        if m.attr_at(s).accessor {
                            return None; // the getter is user code
                        }
                        let v = m.val_at(s);
                        return (!v.is_uninitialized()).then_some(v);
                    }
                }
                _ => return None, // exotic link
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                // Explicit null prototype: a true chain miss.
                Some(_) => return Some(Value::UNDEFINED),
                None => {
                    if self.obj_proto == 0 || cur == self.obj_proto {
                        return Some(Value::UNDEFINED);
                    }
                    self.obj_proto
                }
            };
        }
        None
    }

    /// `o[i] = v` for an array index `i` on the plain object `idx`: a store
    /// into its own writable data property, or the append of `i` when the
    /// object is extensible and class-less and no level of its chain holds an
    /// accessor or a non-writable data property at `i`
    /// (`plain_add_chain_clear`). `false` means nothing was written and the
    /// general path decides. Object.prototype and Array.prototype always take
    /// that path (an index key on them retires the indexed-prototype
    /// protector), as do a class prototype, the global and the namespaces.
    /// The caller has run the store barrier.
    pub(crate) fn plain_index_key_set(&mut self, idx: u32, i: usize, val: Value) -> bool {
        if !matches!(self.heap.get(idx), HeapObj::Object(_))
            || !index_key_fast_enabled()
            || (idx == self.global_this && self.global_this != 0)
            || self.is_indexed_proto_anchor(idx)
            || !self.realm_global_objs.is_empty()
            || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            || !self.deferred_ns_state.is_empty()
            || (!self.arr_props.is_empty() && self.arr_props.contains_key(&idx))
        {
            return false;
        }
        let (hit, add) = match self.heap.get(idx) {
            HeapObj::Object(m) if !m.class_proto => match m.element_pos(i) {
                Some(s) => {
                    let a = m.attr_at(s);
                    let ok = !a.accessor && a.writable && !m.val_at(s).is_uninitialized();
                    (ok.then_some(s), false)
                }
                None => (None, m.extensible && m.class.is_none() && !m.is_ctor),
            },
            _ => (None, false),
        };
        if let Some(s) = hit {
            if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                m.set_val_at(s, val);
                return true;
            }
            return false;
        }
        if add {
            let mut buf = [0u8; 20];
            let k = crate::heap::index_key(&mut buf, i);
            if self.plain_add_chain_clear(idx, k) {
                let ks = k.to_string();
                if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                    m.push_data(ks, val);
                    self.heap.bump_version(idx); // a key add reallocs `vals` (IC)
                    return true;
                }
            }
        }
        false
    }

    /// `obj[k]` through `get_prop` for a flat string or a symbol `k` in heap
    /// slot `kidx` whose key text is short enough to be handed over from the
    /// stack; `None` for any other key. `obj` is an `HeapObj::Object`.
    pub(crate) fn get_prop_short_key(&mut self, obj: Value, kidx: u32) -> Option<Result<Value, Thrown>> {
        let mut buf = [0u8; 48];
        let b = match self.heap.get(kidx) {
            HeapObj::Str(js) if js.is_wellformed() && !js.as_bytes().starts_with(b"@@") => js.as_bytes(),
            HeapObj::Symbol { prop_key, .. } => prop_key.as_bytes(),
            _ => return None,
        };
        let text = buf.get_mut(..b.len())?;
        text.copy_from_slice(b);
        let k = core::str::from_utf8(text).ok()?;
        Some(self.get_prop(obj, k))
    }

    pub(crate) fn get_index(&mut self, obj: Value, key: Value) -> Result<Value, Thrown> {
        // RequireObjectCoercible(base) precedes ToPropertyKey(key): `null[k]` must
        // throw TypeError BEFORE evaluating k's toString (sec-evaluate-property-
        // access-with-expression-key + GetValue). coerce_index_key runs the key's
        // ToString, so the nullish guard has to come first.
        if obj.is_nullish() {
            return Err(Thrown::join2("TypeError: cannot read property of ", &self.display(obj)));
        }
        // A rope must be materialized before random access; no-op (one tag
        // check) for arrays, objects, and already-flat strings.
        if obj.is_heap() {
            self.heap.flatten(obj.heap_index());
        }
        let key = self.coerce_index_key(key)?;
        if !obj.is_heap() {
            // null/undefined throw; a number/boolean primitive resolves method-as-value
            // through its prototype (`(5)["toFixed"]`, `true["toString"]`).
            if obj.is_nullish() {
                return Err(Thrown::join2("TypeError: cannot read property of ", &self.display(obj)));
            }
            let k = self.key_of(key);
            return self.get_prop(obj, &k);
        }
        // FAST PATH: a Symbol-keyed read of an ordinary Array's inherited
        // member (`arr[Symbol.iterator]`, which every loose-mode for...of and
        // spread helper makes once per loop). Only call out-of-line on Arrays.
        let oidx = obj.heap_index();
        if key.is_heap() {
            let kidx = key.heap_index();
            match self.heap.get(oidx) {
                HeapObj::Array(_) => {
                    if let Some(v) = self.array_symbol_proto_get(oidx, kidx) {
                        return Ok(v);
                    }
                }
                HeapObj::Proxy { .. } => {
                    if let Some(v) = self.proxy_get_value_key(obj, key)? {
                        return Ok(v);
                    }
                }
                HeapObj::Object(_) => {
                    let plain_receiver = !(oidx == self.global_this && self.global_this != 0)
                        && !(!self.module_namespaces.is_empty()
                            && self.module_namespaces.contains_key(&oidx))
                        && !(!self.deferred_ns_state.is_empty()
                            && self.deferred_ns_state.contains_key(&oidx));
                    if plain_receiver {
                        if let Some(v) = self.keyed_memo_get(oidx, kidx) {
                            return Ok(v);
                        }
                    }
                    // A key built by concatenation is a rope until read: flattened in
                    // place, so the view below sees its bytes (it is read as a key
                    // whatever path the read takes).
                    self.heap.flatten(kidx);
                    self.charge_text_scan(kidx);
                    if plain_receiver {
                        let mut own_hit = None;
                        // Both flat strings (excluding escaped `@@…`) and Symbols
                        // (`prop_key`, e.g. `node[NEXT]` / `doc[MIME]`) resolve
                        // directly on `ObjMap` without allocating a `String` via
                        // `key_of`, and populate `keyed_slot_memo` for O(1) hits.
                        let key_str: Option<&str> = match self.heap.get(kidx) {
                            HeapObj::Str(js) => {
                                let b = js.as_bytes();
                                if js.is_wellformed() && !b.starts_with(b"@@") {
                                    Some(js.as_str_wf())
                                } else {
                                    None
                                }
                            }
                            HeapObj::Symbol { prop_key, .. } => Some(prop_key.as_str()),
                            _ => None,
                        };
                        if let (Some(k), HeapObj::Object(m)) = (key_str, self.heap.get(oidx)) {
                            if let Some(i) = self.own_pos(m, k) {
                                if !m.attr_at(i).accessor {
                                    let v = m.val_at(i);
                                    if !v.is_uninitialized() {
                                        own_hit = Some((i, v));
                                    }
                                }
                            } else if let Some((v, absent)) = self.plain_string_key_miss(oidx, m, k) {
                                // `counts[w] || 0` for a word not seen yet: the
                                // general path built `w` as a `String` first.
                                if absent {
                                    self.keyed_memo_put_absent(oidx, kidx);
                                }
                                return Ok(v);
                            }
                        }
                        if let Some((i, v)) = own_hit {
                            self.keyed_memo_put(oidx, kidx, i);
                            return Ok(v);
                        }
                        // The rest is an accessor's, or a chain's.
                        if let Some(r) = self.get_prop_short_key(obj, kidx) {
                            return r;
                        }
                    }
                }
                _ => {}
            }
        }
        // FAST PATH: an array-index number on a plain object (`counts[n]`).
        if let Some(i) = array_index(key) {
            if let Some(v) = self.plain_index_key_get(obj.heap_index(), i) {
                return Ok(v);
            }
        }
        // A boxed String indexes its wrapped string (chars / length); a boxed
        // Number/Boolean has no index, so computed access goes through the prototype.
        if let HeapObj::Boxed { kind, .. } = self.heap.get(obj.heap_index()) {
            let k = *kind;
            if k == 0 {
                // A String wrapper is a String exotic: an in-range char index
                // (numeric Value or canonical numeric-string) reads the wrapped
                // string; any other key (an assigned/defineProperty'd own prop in
                // arr_props, `length`, or a method) resolves on the WRAPPER so own
                // properties aren't lost to the primitive.
                let ks = self.key_of(key);
                if let Some((sval, len)) = self.string_exotic_chars(obj) {
                    if let Some(i) = array_index(key).or_else(|| canonical_index_str(&ks)) {
                        if i < len {
                            return self.get_index(sval, Value::int(i as i32));
                        }
                    }
                }
                return self.get_prop(obj, &ks);
            }
            // A boxed Number/Boolean has no index — go through the prototype.
            let key_s = self.key_of(key);
            return self.get_prop(obj, &key_s);
        }
        // Object / callable / class index access is property access: delegate to
        // `get_prop` so a computed key reaches inherited methods/getters (e.g. a
        // class instance's `obj[Symbol.iterator]`), a callable's `fn["name"]`, and
        // static members (`C["m"]`) — not just own data properties. The built-in
        // instance types (Date/Promise/Weak*) have no integer-index meaning, so all
        // their computed access delegates here too.
        // A TypedArray: a canonical numeric index reads the element; everything
        // else (length/byteLength/methods) delegates to get_prop.
        if matches!(self.heap.get(obj.heap_index()), HeapObj::TypedArray { .. }) {
            if let Some(i) = array_index(key) {
                return Ok(self.ta_element_get(obj.heap_index(), i));
            }
            let k = self.key_of(key);
            return self.get_prop(obj, &k);
        }
        if matches!(
            self.heap.get(obj.heap_index()),
            HeapObj::Object(_)
                | HeapObj::Func(_)
                | HeapObj::Closure { .. }
                | HeapObj::Class(_)
                | HeapObj::Bound { .. }
                | HeapObj::Wrapped { .. }
                | HeapObj::BoundResolver { .. }
                | HeapObj::CombinatorResolver { .. }
                | HeapObj::Native(_) | HeapObj::NativeClosure { .. }
                | HeapObj::Iterator { .. }
                | HeapObj::IterHelper(_)
                | HeapObj::Generator(_)
                | HeapObj::AsyncGenerator(_)
                | HeapObj::Date(_)
                | HeapObj::Temporal { .. }
                // An Intl service instance has no integer-index meaning either.
                // Omitting it dropped `nf["formatRange"]` (and every other
                // COMPUTED read on an Intl object) into the `_ => undefined`
                // arm below, so the prototype method resolved to undefined
                // while `nf.formatRange` worked — what the `invoked-as-func`
                // tests observe as `typeof f === "undefined"`.
                | HeapObj::Intl { .. }
                | HeapObj::Promise { .. }
                | HeapObj::WeakMap { .. }
                | HeapObj::WeakSet(_)
                | HeapObj::WeakRef(_)
                | HeapObj::TextCodec(_)
                | HeapObj::FinalizationRegistry(_)
                | HeapObj::RegExp(_)
                | HeapObj::Symbol { .. }
                | HeapObj::BigInt(_)
                | HeapObj::BigIntBig(_)
                | HeapObj::ArrayBuffer { .. }
                | HeapObj::DataView { .. }
                | HeapObj::Proxy { .. }
        ) {
            let k = self.key_of(key);
            return self.get_prop(obj, &k);
        }
        match self.heap.get(obj.heap_index()) {
            HeapObj::Array(_) => {
                let aidx = obj.heap_index();
                // Numeric key (incl. an integral double like 1.0 — the JIT region
                // produces f64 indices), or a canonical numeric-STRING key ("123"
                // from a for-in snapshot, decided on its bytes in place;
                // ZIPP_NO_ARRKEY_FAST=1 sends it back through key_of + the
                // generic get_prop chain): a defineProperty'd special index
                // (accessor or non-default-attribute data) in arr_props overrides
                // the dense slot; else direct element access, else undefined.
                let int_index = match array_index(key) {
                    Some(i) => Some(i),
                    None if arrkey_fast_enabled() => self.str_key_array_index(key),
                    None => None,
                };
                if let Some(i) = int_index {
                    // A LIVE-mapped arguments index reads the formal's register
                    // (a still-mapped index is always a plain data property, so
                    // this wins over any attribute-only override).
                    if let Some(v) = self.args_mapped_get(aidx, i) {
                        return Ok(v);
                    }
                    if let Some((a, v)) = self.array_index_override(aidx, i) {
                        if a.accessor {
                            return if v == Value::UNDEFINED {
                                Ok(Value::UNDEFINED)
                            } else {
                                self.call_value(v, obj, &[])
                            };
                        }
                        return Ok(v);
                    }
                    if let HeapObj::Array(items) = self.heap.get(aidx) {
                        if i < items.len() && !items[i].is_hole() {
                            return Ok(items[i]);
                        }
                    }
                    // Out of range OR a hole → not an own element; [[Get]] continues up
                    // the ACTUAL prototype chain (a setPrototypeOf custom proto can
                    // carry inherited indices/accessors), else %Array.prototype%.
                    //
                    // W19 (M2): unless nothing on that chain can supply an integer
                    // index, in which case the walk can only end in `undefined` —
                    // after spelling the index and running `get_member` over
                    // %Array.prototype% and %Object.prototype% for every hole. This
                    // is the INTERPRETER TWIN of the `jit_get_index` hole arm
                    // (vm/helpers_misc.rs) and carries the identical predicate: the
                    // sticky `array_proto_has_index` protector plus "no
                    // setPrototypeOf'd receiver". They must always agree — the JIT
                    // is validated against this function — so the two changes are
                    // one change, gated by one switch. A `defineProperty`'d index,
                    // a sparse overlay and a live-mapped arguments index have all
                    // already been answered above, so `i` is genuinely absent here.
                    if crate::codegen::hole_undef_enabled()
                        && !self.array_proto_has_index
                        && !self.proto_of.contains_key(&aidx)
                    {
                        return Ok(Value::UNDEFINED);
                    }
                    let proto = match self.proto_of.get_copied(aidx) {
                        Some(p) => p,
                        None if self.arr_proto != 0 => Value::heap(self.arr_proto),
                        None => Value::NULL,
                    };
                    // Prototypes that are plain objects are searched for `i`
                    // by number (`element_pos`), with nothing spelt: once an
                    // index on %Array.prototype% has taken the shortcut above
                    // away, every hole read spelt its index, hashed it and
                    // searched both prototypes by text. A data property or a
                    // chain miss is answered here; an accessor or an exotic
                    // level takes the walk below.
                    if proto.is_heap() {
                        if let Some(v) = self.hole_chain_get(proto.heap_index(), i) {
                            return Ok(v);
                        }
                    }
                    // The walk's key text is the canonical decimal of `i` for BOTH
                    // key shapes, so spell it from `i` (no key_of allocation).
                    let mut buf = [0u8; 20];
                    let k = crate::heap::index_key(&mut buf, i);
                    if proto.is_heap() {
                        return self.with_native_recursion_guard(|vm| vm.get_member(proto, k, obj));
                    }
                    return Ok(Value::UNDEFINED);
                }
                // Non-int key on an array: "length", else resolve via the prototype
                // (a computed method name / `@@iterator`, mirroring dot access).
                let k = self.key_of(key);
                if k == "length" && !self.arguments_objs.contains_key(&aidx) {
                    if matches!(self.heap.get(aidx), HeapObj::Array(_)) {
                        // A sparse array's JS length lives in the side table.
                        return Ok(len_value(self.js_array_len(aidx)));
                    }
                }
                self.get_prop(obj, &k)
            }
            HeapObj::Object(map) => {
                let k = self.key_of(key);
                Ok(map.get(&k).unwrap_or(Value::UNDEFINED))
            }
            HeapObj::Str(s) => {
                // A numeric Value key (the hot path — incl. an integral double, since
                // a JIT region produces f64 indices and a deopted string index must
                // agree), OR a canonical numeric-STRING key (`"abc"["0"]`). The
                // numeric form is checked FIRST so `s[i]` never pays the string parse.
                let i_opt = match array_index(key) {
                    Some(i) => Some(i),
                    None => canonical_index_str(&self.key_of(key)),
                };
                if let Some(i) = i_opt {
                    // A single ASCII char is interned at heap index == its byte
                    // (see Heap::new), so return that slot DIRECTLY — no temporary
                    // 1-char String + re-intern per access (that alloc dominated
                    // `s[i]` scans). O(1) for ASCII (i-th unit == i-th byte); a
                    // multi-byte string decodes the UTF-16 unit at `i` (O(i)) —
                    // a surrogate half is a REAL 1-unit lone-surrogate string.
                    if s.is_ascii() {
                        if let Some(&b) = s.as_bytes().get(i) {
                            return Ok(Value::heap(b as u32));
                        }
                    } else if let Some(u) = s.unit_at(i) {
                        return Ok(self.str_from_unit(u));
                    }
                    // Past the end: `String.prototype` answers, which can hold an
                    // index only once the protector has seen one defined.
                    if !self.array_proto_has_index {
                        return Ok(Value::UNDEFINED);
                    }
                    let k = self.key_of(key);
                    return self.get_prop(obj, &k);
                }
                // Non-index key: `s["length"]`, else resolve via String.prototype
                // (a computed method name / `@@iterator`), mirroring dot access.
                let units = s.units();
                let k = self.key_of(key);
                if k == "length" {
                    return Ok(len_value(units));
                }
                self.get_prop(obj, &k)
            }
            // Map and Set are ordinary objects: `map[0]` is an ordinary [[Get]]
            // of the key "0" (own, then prototype), never the 0th entry (the
            // for-of opcodes step through `coll_loop_step`).
            HeapObj::Map { .. } | HeapObj::Set(_) => {
                let k = self.key_of(key);
                self.get_prop(obj, &k)
            }
            _ => Ok(Value::UNDEFINED),
        }
    }

    /// Whether creating a NEW own data property `key` on the plain object
    /// `start` is provably unobservable through its prototype chain — per
    /// OrdinarySet, an inherited ACCESSOR must fire its setter (or reject)
    /// and an inherited NON-WRITABLE data property must reject, while an
    /// inherited writable data property just gets shadowed. Walks only
    /// plain class-less object levels (mirroring object_get_prototype_of's
    /// resolution for them); anything exotic — Proxy, class chain, the
    /// global, a namespace, a constructor object — answers `false` and the
    /// caller falls back to the generic set_prop. `&self` only: no traps run.
    pub(super) fn plain_add_chain_clear(&self, start: u32, key: &str) -> bool {
        self.plain_add_chain_clear_tagged(start, key, None)
    }

    /// [`Vm::plain_add_chain_clear`] with the key's property tag when the
    /// caller has it (`prop_tag_of`), so the probe of each level's index
    /// does not hash the key again: every new key a fused `o["p" + i] = v`
    /// appends was hashed for the receiver and again for
    /// `Object.prototype`.
    pub(super) fn plain_add_chain_clear_tagged(&self, start: u32, key: &str, tag: Option<u32>) -> bool {
        let mut lidx = start;
        for _ in 0..1000 {
            let proto = match self.proto_of.get_copied(lidx) {
                Some(p) => p,
                None if lidx == self.obj_proto => Value::NULL,
                None if self.obj_proto != 0 => Value::heap(self.obj_proto),
                None => Value::NULL,
            };
            if !proto.is_heap() {
                return true; // chain bottom: nothing intercepts the add
            }
            let pidx = proto.heap_index();
            // Fast memo for pristine `%Object.prototype%` whose `[[Prototype]]`
            // is `null`: when every property on it other than `"__proto__"` is
            // a writable data property, no non-`__proto__` add on a plain object
            // can ever be blocked by `Object.prototype`.
            if pidx == self.obj_proto
                && self.obj_proto != 0
                && key != "__proto__"
                && self.proto_of.get_copied(pidx).is_none()
            {
                let ver = self.heap.version_of(pidx);
                if ver != u32::MAX && self.obj_proto_add_clear_ver.get() == ver {
                    return true;
                }
                if let HeapObj::Object(pm) = self.heap.get(pidx) {
                    if pm.class.is_none()
                        && !pm.is_ctor
                        && !pm.frozen
                        && pm.slots().all(|s| {
                            pm.key_at(s) == "__proto__" || {
                                let a = pm.attr_at(s);
                                !a.accessor && a.writable
                            }
                        })
                    {
                        if ver != u32::MAX {
                            self.obj_proto_add_clear_ver.set(ver);
                        }
                        return true;
                    }
                }
            }
            if (pidx == self.global_this && self.global_this != 0)
                || (!self.module_namespaces.is_empty()
                    && self.module_namespaces.contains_key(&pidx))
                || (!self.deferred_ns_state.is_empty()
                    && self.deferred_ns_state.contains_key(&pidx))
            {
                return false;
            }
            match self.heap.get(pidx) {
                HeapObj::Object(pm) => {
                    if pm.class.is_some() || pm.is_ctor {
                        return false; // class accessors / constructor exotica
                    }
                    let found = match tag {
                        Some(tag) => pm.pos_tagged(key, tag),
                        None => pm.pos(key),
                    };
                    if let Some(j) = found {
                        // A writable data property on the chain is merely
                        // shadowed; an accessor or non-writable data blocks.
                        return !pm.attr_at(j).accessor && pm.attr_at(j).writable;
                    }
                }
                _ => return false, // exotic level: let set_prop decide
            }
            lidx = pidx;
        }
        false
    }

    /// Whether `obj[k] = v` appends `k` to the plain object `idx` as a new
    /// own data property with nothing else observable: the ADD half of
    /// [`Vm::set_index`]'s fast path, as one predicate, for compiled code
    /// (`jit_set_index`). `k` is the bytes of a flat string key that is not
    /// `@@`-escaped. The two must change together: what this answers `true`
    /// for, the interpreter appends with `push_data` and a version bump, and
    /// so does the helper.
    #[cfg(jit_native)]
    pub(super) fn plain_string_key_add_clear(&self, idx: u32, k: &str) -> bool {
        !(idx == self.global_this && self.global_this != 0)
            && !self.is_indexed_proto_anchor(idx)
            && self.realm_global_objs.is_empty()
            && !(!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            && !(!self.deferred_ns_state.is_empty() && self.deferred_ns_state.contains_key(&idx))
            && k != "__proto__"
            && matches!(
                self.heap.get(idx),
                HeapObj::Object(m)
                    if !m.class_proto
                        && m.pos(k).is_none()
                        && m.extensible
                        && m.class.is_none()
                        && !m.is_ctor
            )
            && self.plain_add_chain_clear(idx, k)
    }

    pub(crate) fn set_index(
        &mut self,
        obj: Value,
        key: Value,
        val: Value,
        strict: bool,
    ) -> Result<(), Thrown> {
        // Nursery barrier + B6 oracle: docs/archive/NURSERY_DESIGN.md §1 case 2 (interp
        // SetIndex — every downstream route stores `val` under this holder).
        self.store_barrier_v(crate::heap::gcoracle::SET_INDEX, obj, val);
        if !obj.is_heap() {
            if obj.is_nullish() {
                return Err(Thrown::from_static(
                    "TypeError: cannot set property of non-object",
                ));
            }
            // PutValue 6: a non-nullish PRIMITIVE base (a number or a boolean —
            // the heap primitives are heap values and fall through) is ToObject'd
            // and the write runs OrdinarySet against the wrapper, so it is a
            // silent no-op in sloppy code and a TypeError in strict.
            // `set_prop` has always done this; only the COMPUTED spelling landed
            // here, so `n.x = 5` was a no-op while `n[k] = 5` threw in SLOPPY
            // code (staging/sm/strict/primitive-assignment.js).
            let k = self.coerce_index_key(key)?;
            let ks = self.key_of(k);
            self.primitive_base_set(obj, &ks, val, strict)?;
            return Ok(());
        }
        let key = self.coerce_index_key(key)?;
        let idx = obj.heap_index();
        // A Proxy's `set` trap takes a string key as it stands
        // (`proxy_set_value_key`), as `get_index`'s does.
        if key.is_heap() && matches!(self.heap.get(idx), HeapObj::Proxy { .. }) {
            if self.proxy_set_value_key(obj, key, val, strict)?.is_some() {
                return Ok(());
            }
        }
        // FAST PATH: a present element of an ordinary array with nothing in a
        // side table (`counts[0]++`). Every check the general path makes
        // before its own `items[i] = val` passes for it: no defineProperty'd
        // index, frozen or sealed state, or extensibility record (all in
        // `arr_props`), no arguments object's mapped formal, and an own
        // element, so no prototype step.
        if let Some(i) = array_index(key) {
            if (self.arr_props.is_empty() || !self.arr_props.contains_key(&idx))
                && (self.arguments_objs.is_empty() || !self.arguments_objs.contains_key(&idx))
                // An overwrite moves no storage and changes nothing present,
                // so it skips `get_mut`'s array-snapshot invalidation.
                && self.heap.array_overwrite_present(idx, i, val)
            {
                return Ok(());
            }
        }
        // A rope key is flattened in place first, as `get_index` does: the
        // fast path below views the key's bytes.
        if key.is_heap() && matches!(self.heap.get(idx), HeapObj::Object(_)) {
            self.heap.flatten(key.heap_index());
        }
        // A computed key that appends is data (`shape::data_keys`).
        let _data = key.is_heap().then(crate::shape::data_keys);
        // FAST PATH: a plain-object computed write whose flat string key hits an
        // own WRITABLE DATA property stores straight into the ObjMap slot — the
        // twin of get_index's fast read (no key String materialization, no shape
        // change, so no IC/version traffic). An own MISS on an extensible
        // class-less object whose prototype chain provably can't intercept the
        // write (no same-named accessor / non-writable data / exotic level —
        // see plain_add_chain_clear) appends the new data property directly,
        // skipping set_prop's special-case gauntlet. Object.prototype and
        // Array.prototype (both plain objects, both in every array's chain) are
        // excluded so their index-key bookkeeping (note_array_proto_index)
        // always runs; everything else stays generic.
        if key.is_heap()
            && !(idx == self.global_this && self.global_this != 0)
            && !self.is_indexed_proto_anchor(idx)
            && self.realm_global_objs.is_empty()
            && !(!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            && !(!self.deferred_ns_state.is_empty() && self.deferred_ns_state.contains_key(&idx))
        {
            if let Some(i) = self.keyed_memo_slot(idx, key.heap_index(), true) {
                if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                    m.set_val_at(i, val);
                    return Ok(());
                }
            }
            if matches!(self.heap.get(key.heap_index()), HeapObj::Symbol { .. })
                && self.set_index_symbol_obj_fast(idx, key.heap_index(), val)
            {
                return Ok(());
            }
            // hit: own writable data slot; add: proven-clean new key, owned,
            // with its tag. B219 as in `try_set_index_concat_prebuilt`: an
            // indexed map's key is hashed once for its probe, the chain's
            // probes and the insert, and an unindexed map's only to append.
            let once = crate::heap::hash_once_enabled();
            let (hit, add) = match self.heap.str_wtf8_cow(key.heap_index()) {
                // ("@@…" is escaped as a key — `key_of` — so it takes the slow path.)
                Some(std::borrow::Cow::Borrowed(b)) if !b.starts_with(b"@@") => {
                    match (std::str::from_utf8(b), self.heap.get(idx)) {
                        // (A class prototype's writes must reach `set_prop`,
                        // which records when they retire its member tables.)
                        (Ok(k), HeapObj::Object(m)) if k != "__proto__" && !m.class_proto => {
                            let tag = (once && m.is_indexed()).then(|| crate::heap::prop_tag_of(k));
                            match tag.map_or_else(|| m.pos(k), |t| m.pos_tagged(k, t)) {
                                Some(i) if !m.attr_at(i).accessor && m.attr_at(i).writable => {
                                    (Some(i), None)
                                }
                                Some(_) => (None, None),
                                None => {
                                    let tag = once.then(|| tag.unwrap_or_else(|| crate::heap::prop_tag_of(k)));
                                    let clear = m.extensible
                                        && m.class.is_none()
                                        && !m.is_ctor
                                        && self.plain_add_chain_clear_tagged(idx, k, tag);
                                    (None, clear.then(|| (k.to_owned(), tag)))
                                }
                            }
                        }
                        _ => (None, None),
                    }
                }
                _ => (None, None),
            };
            if let Some(i) = hit {
                self.keyed_memo_put(idx, key.heap_index(), i);
                if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                    m.set_val_at(i, val);
                    return Ok(());
                }
            }
            if let Some((ks, tag)) = add {
                if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                    match tag {
                        Some(tag) => m.push_data_tagged(ks, val, tag),
                        None => m.push_data(ks, val),
                    }
                    self.heap.bump_version(idx); // key add reallocs vals (IC)
                    return Ok(());
                }
            }
        }
        // FAST PATH: an array-index number on a plain object (`counts[n] = c`).
        if let Some(i) = array_index(key) {
            if self.plain_index_key_set(idx, i, val) {
                return Ok(());
            }
        }
        // A TypedArray: a canonical numeric index writes the element (coerced +
        // out-of-bounds is a silent no-op); other keys go to set_prop.
        if matches!(self.heap.get(idx), HeapObj::TypedArray { .. }) {
            // A view of an immutable buffer: [[Set]] of any numeric key
            // returns false, before coercing the value.
            let immutable = self.ta_view_immutable(idx);
            if let Some(i) = array_index(key) {
                if immutable {
                    return self.reject_write(&i.to_string(), strict).map(|_| ());
                }
                return self.ta_element_set(idx, i, val);
            }
            let k = self.key_of(key);
            if immutable && self.is_canonical_numeric_index(&k) {
                return self.reject_write(&k, strict).map(|_| ());
            }
            // A valid integer index given as a STRING ("0") still writes the element.
            if let Some(i) = self.ta_valid_index(idx, &k) {
                return self.ta_element_set(idx, i, val);
            }
            // A CanonicalNumericIndexString that isn't a valid integer index
            // (non-integer, "-0", out of range, or any key on a detached view)
            // still runs the VALUE COERCION (observable; abrupt propagates),
            // then drops the write without ever reaching the prototype —
            // IntegerIndexedExotic [[Set]] (10.4.5.5) / TypedArraySetElement.
            if self.is_canonical_numeric_index(&k) {
                self.ta_coerce_for_set(idx, val)?;
                return Ok(());
            }
            self.set_prop(obj, &k, val, strict)?;
            return Ok(());
        }
        // Callable / class computed assignment (`fn["x"] = v`, `C["s"] = v`) is
        // property assignment: route through `set_prop` (honours non-writable
        // `name`/`length`, static setters, function own props).
        if matches!(
            self.heap.get(idx),
            HeapObj::Func(_)
                | HeapObj::Closure { .. }
                | HeapObj::Class(_)
                | HeapObj::Bound { .. }
                | HeapObj::Wrapped { .. }
                | HeapObj::Native(_)
                | HeapObj::NativeClosure { .. }
                | HeapObj::BoundResolver { .. }
                | HeapObj::CombinatorResolver { .. }
                | HeapObj::Proxy { .. }
        ) {
            let k = self.key_of(key);
            self.set_prop(obj, &k, val, strict)?;
            return Ok(());
        }
        // An Array with a non-index key (`arr["foo"] = v`, `arr.length` is handled
        // in set_prop) is a NAMED property → route through set_prop (-> arr_props),
        // so bracket and dot assignment agree. Numeric indices stay in the Vec.
        if matches!(self.heap.get(idx), HeapObj::Array(_)) && array_index(key).is_none() {
            let k = self.key_of(key);
            // A canonical numeric index passed as a STRING key ("0") reaches here
            // (array_index only matches numeric Value keys). A frozen array's
            // elements are non-writable, so reject such a write the same as the
            // numeric-key fast path below does (set_prop would otherwise overwrite
            // the dense slot). Sealed arrays keep writable elements, so frozen only.
            if canonical_index_str(&k).is_some()
                && self.arr_props.get(&idx).map_or(false, |m| m.frozen)
            {
                self.reject_write(&k, strict)?;
                return Ok(());
            }
            self.set_prop(obj, &k, val, strict)?;
            return Ok(());
        }
        // A defineProperty'd special index (accessor / non-writable / arr_props
        // value) is handled by set_prop's own-property path (override-aware) — its
        // setter must fire, a non-writable write must no-op, and a writable write
        // updates arr_props rather than the dense placeholder. The dense fast path
        // below handles the common plain element.
        if let Some(i) = array_index(key) {
            if matches!(self.heap.get(idx), HeapObj::Array(_))
                && self.array_index_override(idx, i).is_some()
            {
                let k = self.key_of(key);
                self.set_prop(obj, &k, val, strict)?;
                return Ok(());
            }
        }
        // OrdinarySet prototype step: assigning an array index that is ABSENT as an
        // own property (a new index past length, or a hole) must consult the
        // prototype chain — a prototype setter at that index runs (receiver = the
        // array) and a non-writable prototype data prop rejects, INSTEAD of silently
        // creating an own element. Gated on `array_proto_has_index` so the common
        // case (no integer props on Array/Object.prototype) keeps the fast path.
        // Also taken when THIS array has a custom [[Prototype]] (proto_of entry):
        // a TypedArray in its chain must absorb integer indices even though the
        // global Array.prototype carries none (plain arrays skip the lookup).
        if self.array_proto_has_index || self.proto_of.contains_key(&idx) {
            if let Some(i) = array_index(key) {
                let absent = matches!(
                    self.heap.get(idx),
                    HeapObj::Array(items) if i >= items.len() || items[i].is_hole()
                );
                if absent && self.array_proto_set_step(obj, i, val, strict)? {
                    return Ok(());
                }
            }
        }
        // A FROZEN array's elements are non-writable, and a NEW index (past the
        // current length, or a HOLE below it) on a non-extensible array — or past
        // a non-writable `length` — adds an own property Array
        // [[DefineOwnProperty]] refuses: sloppy no-op / strict TypeError.
        // `array_index_write_rejected` is the shared predicate `OrdinarySet`'s
        // boolean uses too. (Checked before the &mut borrow below; an arr_props
        // override was routed to set_prop above.)
        if let Some(i) = array_index(key) {
            if self.array_index_write_rejected(idx, i) {
                self.reject_write(&self.key_of(key), strict)?;
                return Ok(());
            }
        }
        // An ARGUMENTS object's `length` is a fixed own data property (argc):
        // an index store past the dense window creates an ordinary named own
        // property in the side table instead of growing the Vec (which would
        // grow `length`).
        if let Some(i) = array_index(key) {
            if self.arguments_objs.contains_key(&idx)
                && matches!(self.heap.get(idx), HeapObj::Array(items) if i >= items.len())
            {
                let k = self.key_of(key);
                self.arr_props
                    .entry(idx)
                    .or_insert_with(ObjMap::new_side_table)
                    .set(&k, val);
                self.heap.bump_version(idx);
                return Ok(());
            }
        }
        // A LIVE-mapped arguments index also writes the formal's register
        // ([[ParameterMap]] [[Set]] companion); the dense store below stays in
        // sync as the escape/descriptor store.
        if let Some(i) = array_index(key) {
            if matches!(self.heap.get(idx), HeapObj::Array(_)) {
                self.args_mapped_set(idx, i, val);
            }
        }
        // A write at or past the dense end goes through `array_index_grow`,
        // which keeps one past the eager-materialization cap, or too far past
        // the dense end, out of the Vec. (An overridden / defineProperty'd
        // index was routed to set_prop above, and an arguments object's
        // past-the-end write returned above, so such an index is NEW.)
        match self.heap.get_mut(idx) {
            HeapObj::Array(items) => {
                // Numeric key (incl. an integral double — the JIT region produces
                // f64 indices): an in-range store stays here.
                if let Some(i) = array_index(key) {
                    if i < items.len() {
                        items[i] = val;
                        return Ok(());
                    }
                    return self.array_index_grow(idx, i, val);
                }
                Ok(())
            }
            // Plain objects AND every other heap receiver (Date / boxed primitive /
            // Map / Set / Promise / Weak* / RegExp / …) route through set_prop so a
            // computed write `obj[k] = v` is stored (in the object map or the
            // arr_props side table) and read back symmetrically by get_index — and
            // honours property attributes / accessors / extensibility. (Previously a
            // numeric-index write on these exotic receivers was silently dropped, so
            // `Array.prototype.<m>.call(dateLike, …)` saw zero elements.)
            _ => {
                let k = self.key_of(key);
                self.set_prop(obj, &k, val, strict)?;
                Ok(())
            }
        }
    }

    /// Allocation-free, side-effect-free fast path of [`Self::get_index_concat`].
    #[inline]
    pub(crate) fn try_get_index_concat_fast(
        &mut self,
        obj: Value,
        name: u32,
        key: Value,
        func_id: u32,
    ) -> Option<Value> {
        if key.is_int() && obj.is_heap() {
            let oidx = obj.heap_index();
            if !(oidx == self.global_this && self.global_this != 0)
                && !(!self.module_namespaces.is_empty()
                    && self.module_namespaces.contains_key(&oidx))
                && !(!self.deferred_ns_state.is_empty()
                    && self.deferred_ns_state.contains_key(&oidx))
                && matches!(self.heap.get(oidx), HeapObj::Object(_))
            {
                let prefix = self.func(func_id as usize).string_constants[name as usize].as_str();
                let mut stack_buf = [0u8; 64];
                if let Some(full) = crate::vm::coerce::format_concat_key_stack(&mut stack_buf, prefix, key.as_int()) {
                    return match self.heap.get(oidx) {
                        HeapObj::Object(m) => match m.pos(full) {
                            Some(i) if !m.attr_at(i).accessor && !m.val_at(i).is_uninitialized() => {
                                Some(m.val_at(i))
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                }
                let mut scratch = std::mem::take(&mut self.idx_key_scratch);
                self.build_concat_key(&mut scratch, name, key.as_int(), func_id);
                let hit = match self.heap.get(oidx) {
                    HeapObj::Object(m) => match m.pos(&scratch) {
                        Some(i) if !m.attr_at(i).accessor && !m.val_at(i).is_uninitialized() => {
                            Some(m.val_at(i))
                        }
                        _ => None,
                    },
                    _ => None,
                };
                self.idx_key_scratch = scratch;
                return hit;
            }
        }
        None
    }

    /// `dst = obj[<string-const `name`> + key]` — the `GetIndexConcat` op. When
    /// `key` is an int and `obj` is a plain object with an own non-accessor data
    /// slot for `"<prefix><int>"`, the key is assembled into the reusable scratch
    /// buffer (NO throwaway heap string) and answered from the ObjMap — the twin
    /// of `get_index`'s borrowed fast path. Any miss / accessor / exotic shape
    /// falls back to materialising `prefix + key` and running `get_index`
    /// (byte-identical to the unfused `obj["prefix" + key]`).
    pub(crate) fn get_index_concat(
        &mut self,
        obj: Value,
        name: u32,
        key: Value,
        func_id: u32,
    ) -> Result<Value, Thrown> {
        if let Some(v) = self.try_get_index_concat_fast(obj, name, key, func_id) {
            return Ok(v);
        }
        // SLOW PATH: materialise the key exactly as `+` would and run the ordinary
        // computed read (proto chain, accessors, arrays, typed arrays, …).
        let full = self.concat_key_value(name, key, func_id)?;
        self.get_index(obj, full)
    }

    /// Apply the allocation-free ordinary-object prefix for a fused computed
    /// write whose complete property key has already been assembled in reusable
    /// scratch storage. This is the single semantic proof shared by the
    /// interpreter and the JIT helper.
    ///
    /// `allow_add = false` is the pre-B86 JIT shape: an own writable data hit is
    /// still served, but a new key declines before walking the prototype chain.
    /// With it enabled, a new property is appended only after the same complete
    /// OrdinarySet proof used by the interpreter. Neither successful arm can
    /// run user code, allocate a `HeapObj`, or collect. The owned key and ObjMap
    /// vectors may allocate through Rust's allocator; that cannot move the VM
    /// heap/version/IC vectors. The version bump guards any `vals` reallocation.
    pub(crate) fn try_set_index_concat_prebuilt(
        &mut self,
        obj: Value,
        key: &str,
        val: Value,
        allow_add: bool,
    ) -> ConcatSetFast {
        if !obj.is_heap() {
            return ConcatSetFast::Slow;
        }
        let idx = obj.heap_index();
        // Both indexed-prototype anchors take the slow path so an index key
        // written to them runs note_array_proto_index.
        if (idx == self.global_this && self.global_this != 0)
            || self.is_indexed_proto_anchor(idx)
            || !self.realm_global_objs.is_empty()
            || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&idx))
            || (!self.deferred_ns_state.is_empty() && self.deferred_ns_state.contains_key(&idx))
        {
            return ConcatSetFast::Slow;
        }

        // B219: hash the key ONCE for both the presence probe below and the
        // index insert inside `push_data_tagged`. `ZIPP_NO_HASH_ONCE=1`
        // recomputes it at each site (the pricing comparator).
        let once = crate::heap::hash_once_enabled();
        let tag = crate::heap::prop_tag_of(key);
        let (hit, add) = match self.heap.get(idx) {
            HeapObj::Object(m) if key != "__proto__" && !m.class_proto => match if once {
                m.pos_tagged(key, tag)
            } else {
                m.pos(key)
            } {
                Some(i) if !m.attr_at(i).accessor && m.attr_at(i).writable => (Some(i), false),
                Some(_) => (None, false),
                None => (
                    None,
                    allow_add
                        && m.extensible
                        && m.class.is_none()
                        && !m.is_ctor
                        && self.plain_add_chain_clear_tagged(idx, key, once.then_some(tag)),
                ),
            },
            _ => (None, false),
        };

        if let Some(i) = hit {
            self.heap.write_barrier_val(idx, val);
            if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                m.set_val_at(i, val);
                return ConcatSetFast::Hit;
            }
        }
        if add {
            // B220: a recycled key buffer when the sweep has one.
            #[cfg(not(feature = "safe-sandbox"))]
            let owned = self.heap.take_key_buf(key);
            #[cfg(feature = "safe-sandbox")]
            let owned = key.to_owned();
            self.heap.write_barrier_val(idx, val);
            if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                if once {
                    m.push_data_tagged(owned, val, tag);
                } else {
                    m.push_data(owned, val);
                }
                self.heap.bump_version(idx);
                return ConcatSetFast::Add;
            }
        }
        ConcatSetFast::Slow
    }

    /// Side-effect-free fast path of [`Self::set_index_concat`]: runs no user
    /// code and allocates no `HeapObj`.
    #[inline]
    pub(crate) fn try_set_index_concat_fast(
        &mut self,
        obj: Value,
        name: u32,
        key: Value,
        val: Value,
        func_id: u32,
    ) -> bool {
        let _data = crate::shape::data_keys();
        if key.is_int() && obj.is_heap() {
            let prefix = self.func(func_id as usize).string_constants[name as usize].as_str();
            let mut stack_buf = [0u8; 64];
            if let Some(full) = crate::vm::coerce::format_concat_key_stack(&mut stack_buf, prefix, key.as_int()) {
                return !matches!(
                    self.try_set_index_concat_prebuilt(obj, full, val, true),
                    ConcatSetFast::Slow
                );
            }
            let mut scratch = std::mem::take(&mut self.idx_key_scratch);
            self.build_concat_key(&mut scratch, name, key.as_int(), func_id);
            let fast = !matches!(
                self.try_set_index_concat_prebuilt(obj, &scratch, val, true),
                ConcatSetFast::Slow
            );
            self.idx_key_scratch = scratch;
            return fast;
        }
        false
    }

    /// `obj[<string-const `name`> + key] = val` — the `SetIndexConcat` op; the
    /// `set_index` twin of `get_index_concat`. The fast path handles an own
    /// writable-data overwrite and a proven-clean new-key append without ever
    /// allocating the concat key on the heap (only the unavoidable owned ObjMap
    /// key String is cloned, exactly as `set_index` does). Everything else falls
    /// back to materialise + `set_index`.
    pub(crate) fn set_index_concat(
        &mut self,
        obj: Value,
        name: u32,
        key: Value,
        val: Value,
        strict: bool,
        func_id: u32,
    ) -> Result<(), Thrown> {
        if self.try_set_index_concat_fast(obj, name, key, val, func_id) {
            return Ok(());
        }
        // SLOW PATH: materialise + ordinary computed write.
        let full = self.concat_key_value(name, key, func_id)?;
        self.set_index(obj, full, val, strict)
    }

    /// `dst = delete obj[<string-const `name`> + key]` — the `DeleteIndexConcat`
    /// op. An int key on a plain object deletes by `&str` from the scratch buffer
    /// (no concat alloc); a heap object is always object-coercible and
    /// ToPropertyKey of a string is identity, so both are skipped on the fast
    /// path. Anything else materialises the key and mirrors `DeleteIndex`.
    pub(crate) fn delete_index_concat(
        &mut self,
        obj: Value,
        name: u32,
        key: Value,
        strict: bool,
        func_id: u32,
    ) -> Result<Value, Thrown> {
        if key.is_int() && obj.is_heap() {
            let oidx = obj.heap_index();
            if !(oidx == self.global_this && self.global_this != 0)
                && !(!self.module_namespaces.is_empty()
                    && self.module_namespaces.contains_key(&oidx))
                && !(!self.deferred_ns_state.is_empty()
                    && self.deferred_ns_state.contains_key(&oidx))
                && matches!(self.heap.get(oidx), HeapObj::Object(_))
            {
                let prefix = self.func(func_id as usize).string_constants[name as usize].as_str();
                let mut stack_buf = [0u8; 64];
                if let Some(full) = crate::vm::coerce::format_concat_key_stack(&mut stack_buf, prefix, key.as_int()) {
                    let r = self.delete_property(obj, full);
                    return match r {
                        Ok(v) if strict && v == Value::bool(false) => Err(Thrown::join3(
                            "TypeError: Cannot delete property '",
                            &full,
                            "'",
                        )),
                        other => other,
                    };
                }
                let mut scratch = std::mem::take(&mut self.idx_key_scratch);
                self.build_concat_key(&mut scratch, name, key.as_int(), func_id);
                let r = self.delete_property(obj, &scratch);
                let out = match r {
                    Ok(v) if strict && v == Value::bool(false) => Err(Thrown::join3(
                        "TypeError: Cannot delete property '",
                        &scratch,
                        "'",
                    )),
                    other => other,
                };
                self.idx_key_scratch = scratch;
                return out;
            }
        }
        // SLOW PATH: materialise + mirror the ordinary DeleteIndex op.
        let full = self.concat_key_value(name, key, func_id)?;
        let ks = self.to_property_key(full)?;
        self.require_object_coercible(obj)?;
        let r = self.delete_property(obj, &ks)?;
        if strict && r == Value::bool(false) {
            return Err(Thrown::join3("TypeError: Cannot delete property '", &*ks, "'"));
        }
        Ok(r)
    }

    /// Assemble `"<string_constants[name]><int>"` into `buf` (cleared first) — the
    /// fused-key fast path's no-alloc key builder. The int's decimal form is
    /// pure ASCII, so the result is well-formed UTF-8.
    #[inline]
    pub(crate) fn build_concat_key(&self, buf: &mut String, name: u32, key: i32, func_id: u32) {
        buf.clear();
        buf.push_str(&self.func(func_id as usize).string_constants[name as usize]);
        let (digits, start) = crate::vm::coerce::fmt_i32_buf(key);
        // SAFETY: fmt_i32_buf yields only ASCII '-' and '0'..='9'.
        #[cfg(feature = "safe-sandbox")]
        buf.push_str(std::str::from_utf8(&digits[start..]).expect("decimal digits are ASCII"));
        #[cfg(not(feature = "safe-sandbox"))]
        buf.push_str(unsafe { std::str::from_utf8_unchecked(&digits[start..]) });
    }

    /// Materialise the fused key as a real `prefix + key` Value, byte-identical to
    /// the unfused `"prefix" + key` (`Add`): the prefix constant is interned and
    /// `add_values` runs the standard `+` (so a non-int `key` gets full ToString /
    /// ToPrimitive semantics). Used by both fused ops' slow paths.
    #[inline]
    fn concat_key_value(&mut self, name: u32, key: Value, func_id: u32) -> Result<Value, Thrown> {
        let prefix = self.resolve_const(
            func_id,
            Value::heap(crate::vm::helpers_misc::STRING_CONST_BIT | name),
        );
        self.add_values(prefix, key)
    }

    /// `new Date(...)` → epoch ms. 0 args = now; 1 number = ms (time-clipped);
    /// 1 Date = copy; 1 string = parsed; ≥2 = UTC components (month0-based).
    pub(crate) fn date_new_ms(&mut self, args: &[Value]) -> Result<f64, Thrown> {
        match args.len() {
            0 => Ok(crate::vm::clock::now_epoch_ms()),
            1 => {
                let a = args[0];
                // `new Date(aDate)` copies its time value directly.
                if a.is_heap() {
                    if let HeapObj::Date(ms) = self.heap.get(a.heap_index()) {
                        return Ok(*ms);
                    }
                }
                // Otherwise ToPrimitive(default): a String is parsed; anything else
                // is ToNumber'd (so `new Date({valueOf:()=>1000})` works).
                let prim = self.to_primitive_default(a)?;
                if prim.is_heap()
                    && matches!(
                        self.heap.get(prim.heap_index()),
                        HeapObj::Str(_) | HeapObj::Cons { .. }
                    )
                {
                    let s = self.heap.str_cow(prim.heap_index()).unwrap().into_owned();
                    self.charge_native_work(s.len() as u64 / 8)?;
                    return Ok(parse_date(&s));
                }
                Ok(time_clip(self.to_number_strict(prim)?))
            }
            _ => {
                let comp = self.date_components(args)?;
                Ok(match comp {
                    Some(mut c) => {
                        c[0] = legacy_year_f64(c[0]);
                        time_clip(ms_from_utc_f64(c[0], c[1], c[2], c[3], c[4], c[5], c[6]))
                    }
                    None => f64::NAN,
                })
            }
        }
    }

    /// Coerce up to 7 Date component args (y, mo0, day, h, mi, s, ms) via ToNumber
    /// — invoking each arg's `valueOf` in ORDER (all coerced even if an earlier one
    /// is NaN, so side effects match spec). Returns `None` if any component is NaN.
    /// Components stay in the Number domain (ToInteger-truncated f64) — MakeTime/
    /// MakeDay arithmetic is IEEE f64, and a value like 8e10 hours must not be
    /// squeezed through i64 day/ms math.
    fn date_components(&mut self, args: &[Value]) -> Result<Option<[f64; 7]>, Thrown> {
        let mut comp = [0.0f64, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        let mut any_non_finite = false;
        for (i, &v) in args.iter().enumerate().take(7) {
            let n = self.to_number_strict(v)?;
            // MakeDay/MakeTime/MakeDate require every component to be finite — an
            // Infinity / -Infinity / NaN field (e.g. `new Date(Infinity, 1, 70)`)
            // makes the whole time value NaN (an Invalid Date), not a clamped 0.
            if !n.is_finite() {
                any_non_finite = true;
            }
            comp[i] = if n.is_finite() { n.trunc() } else { 0.0 };
        }
        Ok(if any_non_finite { None } else { Some(comp) })
    }

    /// `Date.UTC(year, month0, …)` → epoch ms (NaN with no args / a NaN field).
    pub(crate) fn date_utc_ms(&mut self, args: &[Value]) -> Result<f64, Thrown> {
        if args.is_empty() {
            return Ok(f64::NAN);
        }
        Ok(match self.date_components(args)? {
            Some(mut c) => {
                c[0] = legacy_year_f64(c[0]);
                time_clip(ms_from_utc_f64(c[0], c[1], c[2], c[3], c[4], c[5], c[6]))
            }
            None => f64::NAN,
        })
    }

    /// Dispatch a method on a `Date` receiver (`idx` is its heap index). All
    /// getters/setters are UTC. Returns `Ok(None)` if `name` isn't a Date method.
    pub(crate) fn date_method(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let ms = match self.heap.get(idx) {
            HeapObj::Date(m) => *m,
            // thisTimeValue brand check: every Date.prototype method requires a
            // Date receiver (reached here only via the method-as-value path with a
            // non-Date `this`; the direct dispatch already matched HeapObj::Date).
            _ => return Err(Thrown::from_static("TypeError: this is not a Date object")),
        };
        let p = date_parts(ms); // (year, month0, day, hour, min, sec, ms, weekday)
        let field = |v: i64| {
            if ms.is_nan() {
                Value::num(f64::NAN)
            } else {
                Value::num(v as f64)
            }
        };
        let r = match name {
            "getTime" | "valueOf" => Value::num(ms),
            // `Date.prototype.toTemporalInstant()` → a Temporal.Instant at the date's
            // epoch nanoseconds (ms × 1e6); an invalid Date is a RangeError.
            #[cfg(not(feature = "wasm-lite"))]
            "toTemporalInstant" => {
                if ms.is_nan() {
                    return Err(Thrown::from_static("RangeError: Invalid time value"));
                }
                return Ok(Some(self.make_instant((ms as i128) * 1_000_000)?));
            }
            "getFullYear" | "getUTCFullYear" => field(p.0),
            "getMonth" | "getUTCMonth" => field(p.1),
            "getDate" | "getUTCDate" => field(p.2),
            "getHours" | "getUTCHours" => field(p.3),
            "getMinutes" | "getUTCMinutes" => field(p.4),
            "getSeconds" | "getUTCSeconds" => field(p.5),
            "getMilliseconds" | "getUTCMilliseconds" => field(p.6),
            "getDay" | "getUTCDay" => field(p.7),
            "getTimezoneOffset" => Value::num(if ms.is_nan() { f64::NAN } else { 0.0 }),
            "toISOString" => {
                if ms.is_nan() {
                    return Err(Thrown::from_static("RangeError: Invalid time value"));
                }
                self.alloc_str(date_to_iso(ms))
            }
            "toJSON" => {
                if ms.is_nan() {
                    Value::NULL
                } else {
                    self.alloc_str(date_to_iso(ms))
                }
            }
            // ECMA-402 sup-date.prototype.tolocalestring replaces all three
            // toLocale* forms with an Intl.DateTimeFormat built from (locales,
            // options) and the method's own required/defaults pair —
            // toLocaleString is (any, all), toLocaleDateString (date, date),
            // toLocaleTimeString (time, time). That is the whole of
            // `intl402/Date/prototype/returns-same-results-as-DateTimeFormat.js`,
            // and it is what makes a Temporal toLocaleString comparable to a
            // legacy Date one (the `lone-options-accepted.js` family).
            #[cfg(feature = "wasm-lite")]
            "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString" => {
                let s = if ms.is_nan() {
                    "Invalid Date".to_owned()
                } else {
                    match name {
                        "toLocaleDateString" => date_to_date_string(ms),
                        "toLocaleTimeString" => date_to_time_string(ms),
                        _ => date_to_string(ms),
                    }
                };
                self.alloc_str(s)
            }
            #[cfg(not(feature = "wasm-lite"))]
            "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString" => {
                // Step 4 precedes the formatter: an invalid Date answers
                // "Invalid Date" without ever validating locales/options.
                if ms.is_nan() {
                    self.alloc_str("Invalid Date".to_string())
                } else {
                    let mode = match name {
                        "toLocaleDateString" => crate::vm::intl::DtfDefaults::Date,
                        "toLocaleTimeString" => crate::vm::intl::DtfDefaults::Time,
                        _ => crate::vm::intl::DtfDefaults::All,
                    };
                    let locales = args.first().copied().unwrap_or(Value::UNDEFINED);
                    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                    let dtf =
                        self.make_intl_dtf(native::INTL_DATETIMEFORMAT, locales, options, mode)?;
                    let resolved =
                        self.intl_this(dtf, native::INTL_DATETIMEFORMAT, "toLocaleString")?;
                    let fields = self.dtf_requested_fields(resolved);
                    let s = self.dtf_format(resolved, ms, fields, true);
                    self.alloc_str(s)
                }
            }
            // The human/RFC date string forms (the engine is UTC-only, so the
            // local `toString`/`toTimeString` zone is always GMT+0000). toGMTString
            // is a legacy (Annex B) alias of toUTCString.
            "toString" | "toUTCString" | "toGMTString" | "toDateString" | "toTimeString" => {
                if ms.is_nan() {
                    self.alloc_str("Invalid Date".to_string())
                } else {
                    let s = match name {
                        "toDateString" => date_to_date_string(ms),
                        "toTimeString" => date_to_time_string(ms),
                        "toUTCString" | "toGMTString" => date_to_utc_string(ms),
                        _ => date_to_string(ms),
                    };
                    self.alloc_str(s)
                }
            }
            // Legacy (Annex B): getYear = full year - 1900; setYear maps 0..99 to 19xx.
            "getYear" => field(p.0 - 1900),
            "setYear" => {
                let y = match args.first() {
                    Some(&v) => self.to_number_strict(v)?,
                    None => f64::NAN,
                };
                if y.is_nan() {
                    if let HeapObj::Date(m) = self.heap.get_mut(idx) {
                        *m = f64::NAN;
                    }
                    Value::num(f64::NAN)
                } else {
                    let yi = y as i64;
                    let full = if (0..=99).contains(&yi) {
                        1900 + yi
                    } else {
                        yi
                    };
                    self.date_set(idx, &p, &[Value::num(full as f64)], 0)?
                }
            }
            "setTime" => {
                let n = match args.first() {
                    Some(&v) => time_clip(self.to_number_strict(v)?),
                    None => f64::NAN,
                };
                if let HeapObj::Date(m) = self.heap.get_mut(idx) {
                    *m = n;
                }
                Value::num(n)
            }
            "setFullYear" | "setUTCFullYear" => self.date_set(idx, &p, args, 0)?,
            "setMonth" | "setUTCMonth" => self.date_set(idx, &p, args, 1)?,
            "setDate" | "setUTCDate" => self.date_set(idx, &p, args, 2)?,
            "setHours" | "setUTCHours" => self.date_set(idx, &p, args, 3)?,
            "setMinutes" | "setUTCMinutes" => self.date_set(idx, &p, args, 4)?,
            "setSeconds" | "setUTCSeconds" => self.date_set(idx, &p, args, 5)?,
            "setMilliseconds" | "setUTCMilliseconds" => self.date_set(idx, &p, args, 6)?,
            _ => return Ok(None),
        };
        Ok(Some(r))
    }

    /// A Date setter starting at component `start` (0=year … 6=ms): overwrite that
    /// field and the following ones from `args`, recompute, store, return the new ms.
    pub(crate) fn date_set(
        &mut self,
        idx: u32,
        p: &(i64, i64, i64, i64, i64, i64, i64, i64),
        args: &[Value],
        start: usize,
    ) -> Result<Value, Thrown> {
        let orig_ms = match self.heap.get(idx) {
            HeapObj::Date(m) => *m,
            _ => f64::NAN,
        };
        // Every component setter (setFullYear, setMonth, … setMilliseconds) has at
        // least one REQUIRED argument — the field at `start`. Calling it with no
        // args reads ToNumber(undefined) = NaN for that field, so the result is
        // NaN (Invalid Date). (Trailing optional args still default to the current
        // component value, handled by `comp` starting from the present parts.)
        let mut comp = [p.0, p.1, p.2, p.3, p.4, p.5, p.6];
        let mut any_nan = args.is_empty();
        // Each setter reads only its own parameters — setFullYear(year, month,
        // date), setMonth(month, date), setDate(date), and setHours(hour, min,
        // sec, ms) down to setMilliseconds(ms). Anything past that is never
        // coerced and never lands in a later component: `[5].forEach(d.setUTCDate,
        // d)` passes an index and the array, which must not become the time.
        let arity = if start < 3 { 3 - start } else { 7 - start };
        let args = &args[..args.len().min(arity)];
        // The time value of an argument too large for the i64 path (below).
        let mut wide: Option<f64> = None;
        // Coerce the setter's args (ToNumber, invoking valueOf in order) before deciding.
        for (i, &v) in args.iter().enumerate() {
            let n = self.to_number_strict(v)?;
            let k = start + i;
            if !n.is_finite() {
                // MakeDay/MakeTime: any non-finite field — ±Infinity as well as
                // NaN — makes the time value NaN.
                any_nan = true;
            } else if n.abs() <= DATE_SET_SMALL[k] {
                // ToIntegerOrInfinity: a truncating cast, exact at this size.
                comp[k] = n as i64;
            } else {
                wide = Some(self.date_set_wide(comp, k, n, &args[i + 1..], any_nan)?);
                break;
            }
        }
        // A component setter (setMonth..setMilliseconds, start>=1) on an Invalid
        // Date returns NaN — but per spec [[DateValue]] is read BEFORE ToNumber
        // and the method returns early WITHOUT writing, so a side effect the
        // argument's valueOf had on this Date (e.g. setTime) persists. setFullYear
        // (start==0) revives an invalid Date (t treated as +0), so no short-circuit.
        if orig_ms.is_nan() && start != 0 {
            return Ok(Value::num(f64::NAN));
        }
        let ms = match wide {
            Some(t) => time_clip(t),
            None if any_nan => f64::NAN,
            None => {
                let [y, mo, d, h, mi, sec, ms] = comp;
                time_clip(ms_from_utc(y, mo, d, h, mi, sec, ms))
            }
        };
        if let HeapObj::Date(m) = self.heap.get_mut(idx) {
            *m = ms;
        }
        Ok(Value::num(ms))
    }

    /// `date_set` from the first argument that does not fit its i64 path: the
    /// remaining arguments are still coerced in order, and MakeDay / MakeTime /
    /// MakeDate run over Numbers (an i64 round trip would saturate such an
    /// argument and then wrap in the civil-day math: `setUTCFullYear(
    /// 50505469855533208)` came back as a valid year-98 date). Returns the
    /// unclipped time value, NaN for a non-finite field.
    #[cold]
    #[inline(never)]
    fn date_set_wide(
        &mut self,
        comp: [i64; 7],
        k: usize,
        n: f64,
        rest: &[Value],
        mut any_nan: bool,
    ) -> Result<f64, Thrown> {
        let mut w = comp.map(|c| c as f64);
        w[k] = n.trunc();
        for (j, &v) in rest.iter().enumerate() {
            let n = self.to_number_strict(v)?;
            if n.is_finite() {
                w[k + 1 + j] = n.trunc();
            } else {
                any_nan = true;
            }
        }
        Ok(if any_nan {
            f64::NAN
        } else {
            ms_from_utc_f64(w[0], w[1], w[2], w[3], w[4], w[5], w[6])
        })
    }
}

/// Per-component bounds (year, month, date, hours, minutes, seconds, ms) under
/// which a Date setter's MakeDay / MakeTime / MakeDate partial sums are exact
/// integers below 2^53 — every valid date year (±275760, with a month carry)
/// and any ordinary argument — so the i64 civil-day computation yields the very
/// same Number as the spec's f64 arithmetic.
const DATE_SET_SMALL: [f64; 7] = [276_000.0, 12_000.0, 1.0e6, 1.0e6, 1.0e7, 1.0e9, 1.0e12];
