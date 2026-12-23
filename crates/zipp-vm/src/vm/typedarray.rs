#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
#[inline]
fn dv_clean_ver_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_DV_CLEAN_VER").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

/// Practical upper bound on an ArrayBuffer/TypedArray byte length. A larger
/// request is a RangeError rather than an attempted (process-aborting) alloc.
///
/// The hardened ceiling was 1 MB, which is below one buffer of almost any real
/// media work and made two shipped applications impossible rather than slow. A
/// Game Boy cartridge runs to 8 MB and has to be decoded into one Uint8Array;
/// 8.5 seconds of 48 kHz mono f32 audio is 1.64 MB, so an audio encoder could
/// not assemble a single frame. Both failed with a RangeError that named the
/// typed array rather than the ceiling, which is a hard thing to diagnose from
/// inside a bundle.
///
/// 32 MB keeps every reason the cap exists. It is an eighth of the 256 MB wasm
/// linear-memory maximum this profile links with, so no single request can
/// abort the process; and it is a quarter of the 128 MiB heap budget, so the
/// heap accounting still bounds TOTAL use — four of these and the budget stops
/// you, which is the guard that was always doing the real work here. What this
/// cap alone prevents is one absurd request, and 32 MB is still absurd-request
/// territory for anything that is not deliberately handling media.
#[cfg(feature = "safe-sandbox")]
pub const MAX_ARRAY_BUFFER_LEN: i64 = 1 << 27;
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_ARRAY_BUFFER_LEN: i64 = 0x7FFF_FFFF;

env_off_switch! {
    /// `ZIPP_NO_TA_DIRECT_STORE=1`: the interpreter's numeric typed-array
    /// store builds its element bytes through `ta_encode` again (the
    /// same-binary A/B for `ta_interp_numeric_set_fixed`).
    #[inline]
    fn ta_direct_store_enabled() = "ZIPP_NO_TA_DIRECT_STORE"
}

/// Shift count (`log2(element_byte_size)`) per `TA_KINDS` index (0..12).
/// Sizes are always powers of two (1, 2, 4, 8), so `(avail >> shift)` and
/// `(i << shift)` replace `checked_mul`, `checked_add`, and division.
const TA_SIZE_SHIFT: [u8; 12] = [0, 0, 0, 1, 1, 2, 2, 2, 3, 3, 3, 1];

/// The `N` bytes of `data` at `off`, or `None` past its end: one bounds check
/// and a fixed-width load, for the typed-array element reads.
#[inline(always)]
fn ta_bytes<const N: usize>(data: &[u8], off: usize) -> Option<[u8; N]> {
    data.get(off..off.checked_add(N)?)?.try_into().ok()
}

/// Fixed-width `N`-byte load from `tail` at `off` after the caller proved
/// `off + N <= tail.len()`. Safe slice fallback under `safe-sandbox`.
#[inline(always)]
fn ta_bytes_proved<const N: usize>(tail: &[u8], off: usize) -> Option<[u8; N]> {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        debug_assert!(off + N <= tail.len());
        // SAFETY: caller proved `i < len <= (tail.len() >> shift)` and
        // `N == (1 << shift)`, so `off + N = (i + 1) * N <= tail.len()`.
        Some(unsafe { core::ptr::read_unaligned(tail.as_ptr().add(off) as *const [u8; N]) })
    }
    #[cfg(feature = "safe-sandbox")]
    {
        ta_bytes::<N>(tail, off)
    }
}

/// Immutable TypedArray internal slots copied by the interpreter's exact
/// receiver match. Private fields make the match the only authority that can
/// feed the direct numeric-index leaves without re-reading the receiver.
#[derive(Clone, Copy)]
pub(crate) struct TaInterpNumericView {
    ta_idx: u32,
    buffer: u32,
    kind: u8,
    byte_offset: usize,
    stored_len: usize,
}

impl TaInterpNumericView {
    /// The caller has just matched `ta_idx` as this exact non-BigInt
    /// `HeapObj::TypedArray`; no operation between that match and this copy may
    /// execute JavaScript or move heap slots.
    #[inline(always)]
    pub(crate) fn from_matched_non_bigint(
        ta_idx: u32,
        buffer: u32,
        kind: u8,
        byte_offset: usize,
        stored_len: usize,
    ) -> Self {
        debug_assert!(!native::TA_KINDS[kind as usize].2);
        Self {
            ta_idx,
            buffer,
            kind,
            byte_offset,
            stored_len,
        }
    }
}

/// The `TA_KINDS` index of each numeric DataView getter, by its position in
/// `DV_PROTO_METHODS`: the kinds `dataview_get_kind` pairs with them.
const DV_GET_KINDS: [u8; 8] = [0, 1, 3, 4, 5, 6, 7, 8];

/// What a DataView site lane (`Vm::dataview_site_call`) answers when it did
/// nothing: no numeric accessor's result, which is a Number or `undefined`.
#[cfg(not(feature = "meter-only"))]
pub(crate) const DV_SITE_DECLINE: u64 = Value::HOLE.bits();

/// Whether the builtin-call histogram is on, which counts each accessor
/// call by its name: the site lanes leave those calls to the lanes that do.
#[cfg(all(not(feature = "meter-only"), not(target_arch = "wasm32")))]
#[inline(always)]
fn site_stats_on(vm: &Vm<'_>) -> bool {
    vm.builtin_stats_enabled
}

#[cfg(all(not(feature = "meter-only"), target_arch = "wasm32"))]
#[inline(always)]
fn site_stats_on(_vm: &Vm<'_>) -> bool {
    false
}

/// The position of the `%TypedArray%.prototype` method `name` in
/// `TA_PROTO_METHODS`, picked by the name's length and a byte or two and then
/// confirmed by one compare (as `dataview_proto_slot` does). A scan of the
/// table compared the name with up to 32 literals.
#[inline]
pub(crate) fn ta_proto_method_slot(name: &str) -> Option<usize> {
    let b = name.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let slot = match (b.len(), at(0)) {
        (2, b'a') => 0,
        (3, b'm') => 7,
        (3, b's') => 23,
        (4, b'j') => 1,
        (4, b'f') if at(2) == b'n' => 9,
        (4, b'f') => 17,
        (4, b's') if at(2) == b'm' => 14,
        (4, b's') => 21,
        (4, b'k') => 24,
        (4, b'w') => 30,
        (5, b'e') => 13,
        (5, b's') => 19,
        (6, b'f') => 8,
        (6, b'r') => 15,
        (6, b'v') => 25,
        (7, b'i') => 3,
        (7, b'f') => 6,
        (7, b'r') => 18,
        (7, b'e') => 26,
        (8, b't') if at(3) == b't' => 2,
        (8, b't') => 29,
        (8, b'i') => 5,
        (8, b'f') => 11,
        (8, b's') => 20,
        (9, b'f') => 10,
        (10, b'c') => 22,
        (10, b'@') => 27,
        (10, b't') => 28,
        (11, b'l') => 4,
        (11, b'r') => 16,
        (13, b'f') => 12,
        (14, b't') => 31,
        _ => return None,
    };
    crate::heap::key_eq(name, native::TA_PROTO_METHODS.get(slot)?).then_some(slot)
}

/// The %DataView.prototype% entry of the accessor `name` (the slot
/// `dataview_get_kind`, `dataview_set_kind` and `dataview_big_kind` give),
/// picked by the name's length and two of its bytes and then confirmed by
/// one inline compare. The three `match`es compared the name with up to
/// twenty literals by `memcmp`, on every `dv.getUint32` read: 11 ns of it.
#[inline]
pub(crate) fn dataview_proto_slot(name: &str) -> Option<usize> {
    let b = name.as_bytes();
    let (cand, slot) = match (b.len(), *b.first()?, *b.get(3)?) {
        (7, b'g', b'I') => ("getInt8", 0),
        (8, b'g', b'U') => ("getUint8", 1),
        (8, b'g', b'I') if b[6] == b'1' => ("getInt16", 2),
        (8, b'g', b'I') => ("getInt32", 4),
        (9, b'g', b'U') if b[7] == b'1' => ("getUint16", 3),
        (9, b'g', b'U') => ("getUint32", 5),
        (10, b'g', b'F') if b[8] == b'3' => ("getFloat32", 6),
        (10, b'g', b'F') => ("getFloat64", 7),
        (11, b'g', b'B') => ("getBigInt64", 8),
        (12, b'g', b'B') => ("getBigUint64", 9),
        (7, b's', b'I') => ("setInt8", 10),
        (8, b's', b'U') => ("setUint8", 11),
        (8, b's', b'I') if b[6] == b'1' => ("setInt16", 12),
        (8, b's', b'I') => ("setInt32", 14),
        (9, b's', b'U') if b[7] == b'1' => ("setUint16", 13),
        (9, b's', b'U') => ("setUint32", 15),
        (10, b's', b'F') if b[8] == b'3' => ("setFloat32", 16),
        (10, b's', b'F') => ("setFloat64", 17),
        (11, b's', b'B') => ("setBigInt64", 18),
        (12, b's', b'B') => ("setBigUint64", 19),
        _ => return None,
    };
    crate::heap::key_eq(name, cand).then_some(slot)
}

/// Runtime kind id for the allocation-free, non-BigInt DataView getters.
/// Keeping this as a direct match avoids a linear scan of all 22 get/set names
/// on every interpreted call.
#[inline]
fn dataview_get_kind(name: &str) -> Option<(usize, u8)> {
    match name {
        "getInt8" => Some((0, 0)),
        "getUint8" => Some((1, 1)),
        "getInt16" => Some((2, 3)),
        "getUint16" => Some((3, 4)),
        "getInt32" => Some((4, 5)),
        "getUint32" => Some((5, 6)),
        "getFloat32" => Some((6, 7)),
        "getFloat64" => Some((7, 8)),
        _ => None,
    }
}

/// The prototype entry and `TA_KINDS` index of each non-BigInt numeric
/// DataView setter (entries 10..18 of `DV_PROTO_METHODS`).
#[inline]
fn dataview_set_kind(name: &str) -> Option<(usize, u8)> {
    match name {
        "setInt8" => Some((10, 0)),
        "setUint8" => Some((11, 1)),
        "setInt16" => Some((12, 3)),
        "setUint16" => Some((13, 4)),
        "setInt32" => Some((14, 5)),
        "setUint32" => Some((15, 6)),
        "setFloat32" => Some((16, 7)),
        "setFloat64" => Some((17, 8)),
        _ => None,
    }
}

/// The prototype entry of each BigInt DataView accessor (entries 8, 9, 18 and
/// 19 of `DV_PROTO_METHODS`), and whether it is a setter.
#[inline]
fn dataview_big_kind(name: &str) -> Option<(usize, bool)> {
    match name {
        "getBigInt64" => Some((8, false)),
        "getBigUint64" => Some((9, false)),
        "setBigInt64" => Some((18, true)),
        "setBigUint64" => Some((19, true)),
        _ => None,
    }
}

/// `Vm::dataview_bigint_bits`' index for a BigInt accessor's entry.
#[inline]
fn dataview_big_bits_index(slot: usize) -> usize {
    match slot {
        8 => 0,
        9 => 1,
        18 => 2,
        _ => 3,
    }
}

impl<'p> Vm<'p> {
    /// The boot accessor's bits for the `DV_PROTO_METHODS` entry `slot` (as
    /// `dataview_proto_slot` numbers them), once the boot recorded them.
    #[cfg(jit_native)]
    pub(crate) fn dataview_intrinsic_bits(&self, slot: usize) -> Option<u64> {
        let bits = match slot {
            0..=7 => self.dataview_numeric_getter_bits[slot],
            10..=17 => self.dataview_numeric_setter_bits[slot - 10],
            8 | 9 | 18 | 19 => self.dataview_bigint_bits[dataview_big_bits_index(slot)],
            _ => return None,
        };
        (bits != Value::UNDEFINED.bits()).then_some(bits)
    }

    /// What compiled code proves the intrinsic DataView accessors with
    /// (`codegen::DvFacts`); the default (nothing) when they cannot be.
    #[cfg(jit_native)]
    pub(crate) fn dataview_jit_facts(&self) -> crate::codegen::DvFacts {
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if self.dataview_proto != 0
            && self.dataview_proto_clean_ver != u32::MAX
            && self.heap.version_of(self.dataview_proto) == self.dataview_proto_clean_ver
            && !site_stats_on(self)
        {
            return crate::codegen::DvFacts {
                proto: self.dataview_proto,
                ver: self.dataview_proto_clean_ver,
                vals: self.dataview_proto_vals_ptr as u64,
                bits: std::array::from_fn(|slot| self.dataview_intrinsic_bits(slot).unwrap_or(0)),
            };
        }
        crate::codegen::DvFacts::default()
    }

    /// Fill `view`'s slot of [`Vm::dv_windows`] and answer it; null when it is
    /// no DataView a window can describe (see [`super::DvWindow`]).
    #[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
    pub(crate) fn dv_window_fill(&mut self, view: Value) -> *const super::DvWindow {
        let none = std::ptr::null();
        if !view.is_heap() || !self.realm_global_objs.is_empty() {
            return none;
        }
        let idx = view.heap_index();
        let HeapObj::DataView { buffer, pristine_version, byte_offset, byte_length } = *self.heap.get(idx) else {
            return none;
        };
        if self.heap.version_of(idx) != pristine_version
            || self.dv_tracking.contains(&idx)
            || self.ab_max.contains_key(&buffer)
            || self.shared_buffers.contains(&buffer)
            || self.immutable_buffers.contains(&buffer)
        {
            return none;
        }
        let epoch = self.ab_detach_epoch;
        let HeapObj::ArrayBuffer { data, detached: false } = self.heap.get_mut(buffer) else {
            return none;
        };
        if byte_offset.checked_add(byte_length).is_none_or(|end| end > data.len()) {
            return none;
        }
        // SAFETY: `byte_offset` is at most `data.len()`.
        let ptr = unsafe { data.as_mut_ptr().add(byte_offset) };
        let slot = &mut self.dv_windows[idx as usize & (super::DV_WINDOWS - 1)];
        *slot = super::DvWindow { bits: view.bits(), ptr, len: byte_length, ver: pristine_version, epoch };
        slot
    }

    pub(crate) fn as_array_buffer(&self, v: Value) -> Option<u32> {
        (v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::ArrayBuffer { .. }))
            .then(|| v.heap_index())
    }
    pub(crate) fn as_typed_array(&self, v: Value) -> Option<u32> {
        (v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::TypedArray { .. }))
            .then(|| v.heap_index())
    }
    pub(crate) fn array_buffer_len(&self, idx: u32) -> usize {
        match self.heap.get(idx) {
            HeapObj::ArrayBuffer { data, .. } => data.len(),
            _ => 0,
        }
    }

    /// A DataView's effective byte length against one live buffer-length
    /// witness. `None` is IsViewOutOfBounds: a fixed view no longer fits, or a
    /// length-tracking view's byteOffset is past the current buffer end.
    ///
    /// The tracking set is empty in ordinary programs. Keep that common case
    /// to one cheap length test before paying for a HashSet probe in the direct
    /// interpreter/JIT getter lanes.
    #[inline]
    pub(crate) fn dv_effective_len_at(
        &self,
        view_idx: u32,
        byte_offset: usize,
        stored_len: usize,
        buffer_len: usize,
    ) -> Option<usize> {
        if !self.dv_tracking.is_empty() && self.dv_tracking.contains(&view_idx) {
            buffer_len.checked_sub(byte_offset)
        } else {
            let end = byte_offset.checked_add(stored_len)?;
            (end <= buffer_len).then_some(stored_len)
        }
    }

    /// Effective element length of a TypedArray view, accounting for a resizable
    /// backing buffer. `None` means the view is out of bounds — detached, its
    /// offset is past the (shrunk) buffer, or a fixed-length view no longer fits;
    /// methods then treat it like a detached buffer. A length-tracking view's
    /// length follows the buffer. For a non-resizable buffer this returns the
    /// fixed length unchanged (the ta_tracking set is empty in the common case).
    /// Whether `key` on this TypedArray instance still resolves, along its REAL
    /// prototype chain, to the built-in %TypedArray%.prototype accessor,
    /// so the instance path may answer it directly instead of walking.
    ///
    /// Deliberately NOT an identity check against this realm's `ta_protos`: a
    /// TypedArray created in another realm carries that realm's prototype, which
    /// is just as intrinsic. What must be rejected is a chain a user re-pointed
    /// or shadowed (`Object.setPrototypeOf(ta, {length: 7})`), where the spec
    /// requires the ordinary lookup to win.
    pub(crate) fn ta_named_is_intrinsic(&self, ta_idx: u32, key: &str) -> bool {
        let want = match key {
            "length" => crate::vm::native::TA_GET_LENGTH,
            "byteLength" => crate::vm::native::TA_GET_BYTELENGTH,
            "byteOffset" => crate::vm::native::TA_GET_BYTEOFFSET,
            "buffer" => crate::vm::native::TA_GET_BUFFER,
            "@@toStringTag" => crate::vm::native::TA_GET_TOSTRINGTAG,
            _ => return false,
        };
        let Some(owner) = self.ta_chain_has_own(ta_idx, key) else {
            return false; // nothing in the chain defines it -> `undefined`
        };
        match self.heap.get(owner) {
            HeapObj::Object(m) => match m.pos(key) {
                Some(s) if m.attr_at(s).accessor && m.val_at(s).is_heap() => matches!(
                    self.heap.get(m.val_at(s).heap_index()),
                    HeapObj::Native(id) if *id == want
                ),
                _ => false,
            },
            _ => false,
        }
    }

    /// The nearest object on `ta_idx`'s prototype chain with an own `key`
    /// (the instance's own side-table props are checked by the caller first).
    fn ta_chain_has_own(&self, ta_idx: u32, key: &str) -> Option<u32> {
        let mut cur = match self.proto_of.get_copied(ta_idx) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return None, // explicit null prototype
            None => match self.heap.get(ta_idx) {
                HeapObj::TypedArray { kind, .. } => *self.ta_protos.get(*kind as usize)?,
                _ => return None,
            },
        };
        // A prototype chain may be arbitrarily deep, and `Object.setPrototypeOf`
        // can also manufacture a cycle in malformed/host-created state.  There
        // can be at most `heap.len()` distinct heap objects in a valid chain, so
        // that cardinality is both a complete finite walk and a cycle-safe,
        // fail-closed bound.  A small fixed cap would incorrectly jump over a
        // perfectly legal deep shadow (notably a `length` getter).
        for _ in 0..self.heap.len() {
            // JS-created prototype edges are range-valid by construction, but
            // embedders can inject malformed state.  Never let a proof helper
            // turn such an edge into a host panic; an invalid edge simply
            // means the intrinsic chain cannot be proven.
            if cur as usize >= self.heap.len() {
                return None;
            }
            match self.heap.get(cur) {
                HeapObj::Object(m) if m.pos(key).is_some() => return Some(cur),
                HeapObj::Object(_) => {}
                // This helper is a proof that the nearest property is the
                // intrinsic accessor, not a replacement for [[Get]].  Exotic
                // chain nodes can have virtual/side-table own properties (an
                // Array's `length`, a TypedArray's named properties, or a
                // Proxy trap), none of which an ObjMap-only walk can exclude.
                // Fail closed and let the ordinary property path resolve them.
                _ => return None,
            }
            cur = match self.proto_of.get_copied(cur) {
                Some(p) if p.is_heap() => p.heap_index(),
                _ => return None,
            };
        }
        None
    }

    /// Whether `ta.length` on this TypedArray still resolves to the pristine
    /// built-in %TypedArray%.prototype getter, so a caller may answer it
    /// directly instead of invoking the accessor.
    ///
    /// Unlike `Array`, whose `length` is an OWN exotic property that no
    /// prototype can shadow, a TypedArray's `length` is inherited, so all four
    /// of these must hold: no own `length` on the instance, the instance's
    /// prototype is still its kind's intrinsic, that intrinsic does not shadow
    /// `length`, and %TypedArray%.prototype's `length` is still the built-in
    /// accessor (`Native(TA_GET_LENGTH)`).
    pub(crate) fn ta_length_is_intrinsic(&self, ta_idx: u32) -> bool {
        let kind = match self.heap.get(ta_idx) {
            HeapObj::TypedArray { kind, .. } => *kind as usize,
            _ => return false,
        };
        // An extra NAMED own property (`ta.length = …` / defineProperty) lives
        // in the side table and wins over the inherited accessor.
        if self
            .arr_props
            .get(&ta_idx)
            .is_some_and(|m| m.pos("length").is_some())
        {
            return false;
        }
        let want_proto = match self.ta_protos.get(kind) {
            Some(&p) if p != 0 => p,
            _ => return false,
        };
        // `Object.setPrototypeOf(ta, …)` re-points the chain.
        match self.proto_of.get_copied(ta_idx) {
            Some(v) if v.is_heap() && v.heap_index() == want_proto => {}
            _ => return false,
        }
        // %Float64Array.prototype% etc. must not shadow `length` …
        if let HeapObj::Object(m) = self.heap.get(want_proto) {
            if m.pos("length").is_some() {
                return false;
            }
        } else {
            return false;
        }
        // …its [[Prototype]] must still be the intrinsic base. A user can
        // re-point `Uint8Array.prototype` itself without putting an own
        // `length` on it; skipping this link proof would jump over a getter on
        // the replacement chain and return the internal slot directly.
        if self.ta_base_proto == 0 {
            return false;
        }
        match self.proto_of.get_copied(want_proto) {
            Some(v) if v.is_heap() && v.heap_index() == self.ta_base_proto => {}
            _ => return false,
        }
        // … and the base prototype's slot must still be the built-in getter.
        match self.heap.get(self.ta_base_proto) {
            HeapObj::Object(m) => match m.pos("length") {
                Some(s) if m.attr_at(s).accessor && m.val_at(s).is_heap() => matches!(
                    self.heap.get(m.val_at(s).heap_index()),
                    HeapObj::Native(id) if *id == crate::vm::native::TA_GET_LENGTH
                ),
                _ => false,
            },
            _ => false,
        }
    }

    /// `ta.length` answered from the internal slot: `Some(effective length)`
    /// exactly when [`Vm::ta_length_is_intrinsic`] holds, i.e. when a real
    /// Get would reach the pristine built-in getter, which returns that
    /// length (0 for a detached or out-of-bounds view).
    ///
    /// The proof costs two side-table probes and two key lookups on the
    /// prototype chain, which made `i < ta.length` -- the most common loop
    /// bound in numeric code -- several times dearer than the element read it
    /// guards. The prototype half is the same for every instance of a kind,
    /// so it is memoized under the two prototype versions (`ta_len_base`,
    /// `ta_len_kind_ver`); the receiver half is re-proved on every call.
    pub(crate) fn ta_length_fast(&mut self, ta_idx: u32) -> Option<usize> {
        let kind = match self.heap.get(ta_idx) {
            HeapObj::TypedArray { kind, .. } => *kind as usize,
            _ => return None,
        };
        let want_proto = match self.ta_protos.get(kind) {
            Some(&p) if p != 0 => p,
            _ => return None,
        };
        let base = self.ta_base_proto;
        // The receiver half, exactly as `ta_length_is_intrinsic` states it.
        if base == 0
            || (!self.arr_props.is_empty()
                && self
                    .arr_props
                    .get(&ta_idx)
                    .is_some_and(|m| m.pos("length").is_some()))
            || !matches!(
                self.proto_of.get(&ta_idx),
                Some(v) if v.is_heap() && v.heap_index() == want_proto
            )
        {
            return None;
        }
        let (base_ver, slot, bits) = self.ta_len_base;
        let memo_hit = kind < self.ta_len_kind_ver.len()
            && self.ta_len_kinds & (1 << kind) != 0
            && self.ta_len_kind_ver[kind] == self.heap.version_of(want_proto)
            && bits != 0
            && base_ver == self.heap.version_of(base)
            && matches!(
                self.heap.get(base),
                HeapObj::Object(m)
                    if m.is_accessor_at(slot as usize)
                        && m.val_get_ref(slot as usize).map(|v| v.bits()) == Some(bits)
            );
        if !memo_hit {
            if !self.ta_length_is_intrinsic(ta_idx) {
                return None;
            }
            let getter = match self.heap.get(base) {
                HeapObj::Object(m) => m.pos("length").map(|s| (s as u32, m.val_at(s).bits())),
                _ => None,
            };
            if let (Some((slot, bits)), true) = (getter, kind < self.ta_len_kind_ver.len()) {
                self.ta_len_base = (self.heap.version_of(base), slot, bits);
                self.ta_len_kind_ver[kind] = self.heap.version_of(want_proto);
                self.ta_len_kinds |= 1 << kind;
            }
        }
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            let slot = self.ta_read_cache[super::ta_read_cache_slot(ta_idx)];
            if slot.ta_idx == ta_idx && slot.epoch == self.ab_detach_epoch {
                return Some(slot.len);
            }
        }
        Some(self.ta_effective_len(ta_idx).unwrap_or(0))
    }

    /// `ta.<name>` for a `%TypedArray%.prototype` method `name`: what a Get
    /// finds when the view has no own `name` and its [[Prototype]] is its
    /// kind's intrinsic prototype, which shadows no such method and inherits
    /// from %TypedArray%.prototype%: that prototype's slot, read in place.
    /// `None` (an accessor there, an own shadow, a subclass instance, another
    /// realm's view, a name that is not such a method) sends the caller to
    /// the ordinary lookup. The view has no shape for the property cache, so
    /// `ta.subarray` walked the chain and searched both prototypes by name on
    /// every read, after trying the name as a numeric index.
    ///
    /// The prototype half is memoized under versions as `ta_length_fast`'s
    /// is (`ta_meth_kind_ver` per kind, `ta_meth_slots` per method); the
    /// slot's value is re-read on every use, since an in-place overwrite
    /// advances no version.
    pub(crate) fn ta_proto_method_read(&mut self, ta_idx: u32, name: &str) -> Option<u64> {
        let method = ta_proto_method_slot(name)?;
        let kind = match self.heap.get(ta_idx) {
            HeapObj::TypedArray { kind, .. } => *kind as usize,
            _ => return None,
        };
        let want_proto = match self.ta_protos.get(kind) {
            Some(&p) if p != 0 => p,
            _ => return None,
        };
        let base = self.ta_base_proto;
        if base == 0
            || kind >= self.ta_meth_kind_ver.len()
            || (!self.arr_props.is_empty()
                && self.arr_props.get(&ta_idx).is_some_and(|m| m.pos(name).is_some()))
            || !matches!(
                self.proto_of.get(&ta_idx),
                Some(v) if v.is_heap() && v.heap_index() == want_proto
            )
        {
            return None;
        }
        // The kind's prototype: proved once per version to carry none of the
        // method names and to inherit from %TypedArray%.prototype%.
        if self.ta_meth_kinds & (1 << kind) == 0 || self.ta_meth_kind_ver[kind] != self.heap.version_of(want_proto) {
            let clean = match self.heap.get(want_proto) {
                HeapObj::Object(m) => native::TA_PROTO_METHODS.iter().all(|n| m.pos(n).is_none()),
                _ => false,
            } && matches!(
                self.proto_of.get_copied(want_proto),
                Some(v) if v.is_heap() && v.heap_index() == base
            );
            if !clean {
                return None;
            }
            self.ta_meth_kind_ver[kind] = self.heap.version_of(want_proto);
            self.ta_meth_kinds |= 1 << kind;
        }
        let base_ver = self.heap.version_of(base);
        let (ver, slot) = self.ta_meth_slots.get(method).copied()?;
        let HeapObj::Object(m) = self.heap.get(base) else {
            return None;
        };
        let slot = if ver == base_ver && (slot as usize) < m.slot_len() {
            slot as usize
        } else {
            let s = m.pos(name)?;
            self.ta_meth_slots[method] = (base_ver, s as u32);
            s
        };
        let HeapObj::Object(m) = self.heap.get(base) else {
            return None;
        };
        if m.is_accessor_at(slot) {
            return None;
        }
        m.val_get_ref(slot).map(|v| v.bits())
    }

    /// `o.length` for the receivers whose length is an internal slot rather
    /// than an ordinary property: a primitive string (its UTF-16 units), a
    /// dense or sparse Array (never an arguments object, whose `length` is an
    /// ordinary writable property) and a TypedArray with its pristine getter.
    /// `None` is a pure decline; the caller takes the generic property Get.
    ///
    /// Deliberately out of line: its one interpreter caller is the `GetProp`
    /// arm of the dispatch loop, and folding this body in there grew that
    /// function by about 3 KB in the WebAssembly builds for no measured gain.
    #[inline(never)]
    pub(crate) fn length_fast(&mut self, o: Value) -> Option<Value> {
        use crate::vm::helpers_numeric::len_value;
        let idx = o.heap_index();
        match self.heap.get(idx) {
            HeapObj::Str(s) => Some(len_value(s.units())),
            HeapObj::Cons { len, .. } => Some(len_value(*len)),
            HeapObj::Array(items) => {
                let dense = items.len();
                if !self.arguments_objs.is_empty() && self.arguments_objs.contains_key(&idx) {
                    return None;
                }
                Some(len_value(if self.array_js_len.is_empty() {
                    dense
                } else {
                    self.array_js_len.get(&idx).map_or(dense, |&n| n as usize)
                }))
            }
            HeapObj::TypedArray { .. } => self.ta_length_fast(idx).map(len_value),
            _ => None,
        }
    }

    /// Resolve one DataView prototype method only when the receiver still has
    /// the exact main-realm intrinsic chain. Both the interpreter's
    /// receiver-kind dispatcher and native register lanes bypass ordinary
    /// `[[Get]]`, so an own shadow, custom prototype, accessor, deleted slot,
    /// replacement callable, or child-realm prototype must fail closed.
    /// Whether `ta.<name>()` on the TypedArray `ta_idx` resolves to the
    /// intrinsic `%TypedArray%.prototype.<name>`, so the receiver-kind
    /// dispatch may run it: no own `name`, the instance's [[Prototype]] its
    /// kind's intrinsic prototype, which neither shadows `name` nor has been
    /// re-pointed off `%TypedArray%.prototype`, whose own data slot still
    /// holds the method's native. A subclass instance (`class Buffer extends
    /// Uint8Array` overriding `indexOf`), a patched prototype or an own
    /// shadow answers false, and the call takes the ordinary Get. A name
    /// that is not a `%TypedArray%.prototype` method answers true: its
    /// dispatch declines on its own.
    pub(crate) fn ta_method_is_intrinsic(&self, ta_idx: u32, name: &str) -> bool {
        let Some(method) = crate::vm::native::TA_PROTO_METHODS
            .iter()
            .position(|&candidate| candidate == name)
        else {
            return true;
        };
        let kind = match self.heap.get(ta_idx) {
            HeapObj::TypedArray { kind, .. } => *kind as usize,
            _ => return false,
        };
        if self
            .arr_props
            .get(&ta_idx)
            .is_some_and(|m| m.pos(name).is_some())
        {
            return false;
        }
        let want_proto = match self.ta_protos.get(kind) {
            Some(&p) if p != 0 => p,
            _ => return false,
        };
        match self.proto_of.get_copied(ta_idx) {
            Some(v) if v.is_heap() && v.heap_index() == want_proto => {}
            _ => return false,
        }
        match self.heap.get(want_proto) {
            HeapObj::Object(m) if m.pos(name).is_none() => {}
            _ => return false,
        }
        if self.ta_base_proto == 0 {
            return false;
        }
        match self.proto_of.get_copied(want_proto) {
            Some(v) if v.is_heap() && v.heap_index() == self.ta_base_proto => {}
            _ => return false,
        }
        let value = match self.heap.get(self.ta_base_proto) {
            HeapObj::Object(map) => match map.pos(name) {
                Some(slot) if !map.attr_at(slot).accessor => map.val_at(slot),
                _ => return false,
            },
            _ => return false,
        };
        value.is_heap()
            && matches!(
                self.heap.get(value.heap_index()),
                HeapObj::Native(id) if *id == crate::vm::native::TA_METHOD_BASE + method as u16
            )
            && (self.obj_realm.is_empty() || self.get_function_realm(value) == 0)
    }

    pub(crate) fn dataview_method_is_intrinsic(&self, view_idx: u32, name: &str) -> Option<Value> {
        let method = crate::vm::native::DV_PROTO_METHODS
            .iter()
            .position(|&candidate| candidate == name)?;
        if !matches!(self.heap.get(view_idx), HeapObj::DataView { .. })
            || self
                .arr_props
                .get(&view_idx)
                .is_some_and(|map| map.pos(name).is_some())
            || self.dataview_proto == 0
            || self.active_realm_proto(self.dataview_proto) != self.dataview_proto
            || !matches!(
                self.proto_of.get(&view_idx),
                Some(proto) if proto.is_heap() && proto.heap_index() == self.dataview_proto
            )
        {
            return None;
        }
        let value = match self.heap.get(self.dataview_proto) {
            HeapObj::Object(map) => {
                let slot = map.pos(name)?;
                if map.attr_at(slot).accessor {
                    return None;
                }
                map.val_at(slot)
            }
            _ => return None,
        };
        (value.is_heap()
            && matches!(
                self.heap.get(value.heap_index()),
                HeapObj::Native(id)
                    if *id == crate::vm::native::DV_METHOD_BASE + method as u16
            )
            // A child realm owns fresh Native objects with the same numeric
            // ids. Calling one must install that callee realm (not execute it
            // as the main intrinsic), so same-id is insufficient once realms
            // exist. The empty-table branch keeps the common main-only proof
            // to one load.
            && (self.obj_realm.is_empty() || self.get_function_realm(value) == 0))
            .then_some(value)
    }

    /// Interpreter-only leaf for the common pristine DataView numeric getter.
    /// `None` means no observable action was taken and the caller must use the
    /// full method-dispatch path. A hit preserves the ordinary live guards:
    /// receiver own shadows/custom prototypes and a replaced/deleted intrinsic
    /// method all fail closed before any buffer access.
    pub(crate) fn dataview_interp_get_fast(
        &self,
        view_idx: u32,
        name: &str,
        position: Value,
        little_endian: Value,
    ) -> Result<Option<Value>, Thrown> {
        let Some((method, _)) = dataview_get_kind(name) else {
            return Ok(None);
        };
        self.dataview_interp_get_slot(view_idx, method, position, little_endian)
    }

    /// [`Self::dataview_interp_get_fast`] for the getter at `DV_PROTO_METHODS`
    /// entry `method` (0 to 7), named by its entry rather than its name.
    #[inline(always)]
    pub(crate) fn dataview_interp_get_slot(
        &self,
        view_idx: u32,
        method: usize,
        position: Value,
        little_endian: Value,
    ) -> Result<Option<Value>, Thrown> {
        // Restrict this leaf to the main realm. Generic builtin dispatch installs
        // the callee realm around child-realm natives; falling back retains that
        // error-identity behaviour without burdening the main-only hot path.
        if !self.realm_global_objs.is_empty() || self.dataview_proto == 0 {
            return Ok(None);
        }
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if dv_clean_ver_enabled()
            && method < 8
            && self.dataview_proto_clean_ver != u32::MAX
            && self.heap.version_of(self.dataview_proto) == self.dataview_proto_clean_ver
        {
            let dv = self.dv_cache;
            let view_pristine = if dv.view_idx == view_idx
                && dv.pristine_ver != u32::MAX
                && self.heap.version_of(view_idx) == dv.pristine_ver
            {
                true
            } else {
                matches!(
                    self.heap.get(view_idx),
                    HeapObj::DataView { pristine_version, .. }
                        if self.heap.version_of(view_idx) == *pristine_version
                )
            };
            if view_pristine {
                // SAFETY: `dataview_proto_clean_ver` proves `dataview_proto_vals_ptr[0..20]`
                // names the 20 boot non-accessor data slots (`DV_PROTO_METHODS[0..20]`);
                // the live bits check detects any in-place overwrite.
                let live_bits = unsafe { (*self.dataview_proto_vals_ptr.add(method)).bits() };
                if live_bits == self.dataview_numeric_getter_bits[method] {
                    return self.dataview_get_leaf(view_idx, method, position, little_endian);
                }
            }
            return Ok(None);
        }
        let pristine_version = match self.heap.get(view_idx) {
            HeapObj::DataView {
                pristine_version, ..
            } => *pristine_version,
            _ => return Ok(None),
        };
        // A fresh default-prototype DataView captures its heap version. Every
        // own named-property creation/deletion/definition and every later
        // [[Prototype]] change bumps it. Non-default construction is explicitly
        // stamped then bumped, so equality replaces both hot receiver HashMap
        // probes without losing any observable shadow.
        let intrinsic_live = if self.heap.version_of(view_idx) != pristine_version
            || self.dataview_proto_shape == crate::shape::DICT
        {
            false
        } else {
            match self.heap.get(self.dataview_proto) {
                // The boot shape proves exact keys/order/descriptors. Value
                // writes are shape-neutral, so compare the selected slot's
                // exact pinned function bits as the independent live proof.
                HeapObj::Object(map) => {
                    map.shape() == self.dataview_proto_shape
                        && method < map.slot_len()
                        && map.val_at(method).bits() == self.dataview_numeric_getter_bits[method]
                }
                _ => false,
            }
        };
        if !intrinsic_live {
            return Ok(None);
        }
        self.dataview_get_leaf(view_idx, method, position, little_endian)
    }

    /// A `view.name(args…)` call with the `argc` arguments at `arg_base` of
    /// the window at `base`, through the pristine DataView lanes in the order
    /// the interpreter's `CallMethod` arm tries them: the numeric getters,
    /// the numeric setters, the BigInt accessors. For compiled code's method
    /// fallback, which otherwise reached them through the generic builtin
    /// dispatch. `Ok(None)`: nothing observable happened.
    #[cfg(jit_native)]
    pub(crate) fn dataview_call_lanes(
        &mut self,
        recv: Value,
        key: &str,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Result<Option<Value>, Thrown> {
        if !recv.is_heap() || !matches!(self.heap.get(recv.heap_index()), HeapObj::DataView { .. }) {
            return Ok(None);
        }
        let view = recv.heap_index();
        let arg = |vm: &Self, i: u16| {
            if argc > i {
                vm.get(base, arg_base + i)
            } else {
                Value::UNDEFINED
            }
        };
        let position = arg(self, 0);
        if let Some(v) = self.dataview_interp_get_fast(view, key, position, arg(self, 1))? {
            return Ok(Some(v));
        }
        if argc >= 2 && key.as_bytes().first() == Some(&b's') {
            let (value, little_endian) = (arg(self, 1), arg(self, 2));
            if self
                .dataview_interp_set_fast(view, key, position, value, little_endian)?
                .is_some()
            {
                return Ok(Some(Value::UNDEFINED));
            }
        }
        if key.len() > 6 && key.as_bytes()[3..6] == *b"Big" {
            let (a1, a2) = (arg(self, 1), arg(self, 2));
            return self.dataview_interp_big_fast(view, key, position, a1, a2);
        }
        Ok(None)
    }

    /// `dataview_interp_get_fast`'s twin for the pristine numeric setters:
    /// `view.setUint32(pos, v, le)` with a non-negative integral `pos` and a
    /// Number `v`, so that neither ToIndex nor ToNumber can run code, on a
    /// buffer that is not immutable. The callee is proved the same way (the
    /// view's own properties and prototype untouched since construction, the
    /// prototype's boot shape, the setter's exact bits). `Ok(None)`: nothing
    /// observable happened; the caller makes the generic call. From the
    /// proof on it is SetViewValue: the detached or out-of-bounds TypeError,
    /// the bounds RangeError, the write.
    pub(crate) fn dataview_interp_set_fast(
        &mut self,
        view_idx: u32,
        name: &str,
        position: Value,
        value: Value,
        little_endian: Value,
    ) -> Result<Option<()>, Thrown> {
        match dataview_proto_slot(name) {
            Some(slot @ 10..=17) => self.dataview_interp_set_slot(view_idx, slot, position, value, little_endian),
            _ => Ok(None),
        }
    }

    /// [`Self::dataview_interp_set_fast`] for the setter at `DV_PROTO_METHODS`
    /// entry `slot` (10 to 17), named by its entry rather than its name.
    #[inline(always)]
    pub(crate) fn dataview_interp_set_slot(
        &mut self,
        view_idx: u32,
        slot: usize,
        position: Value,
        value: Value,
        little_endian: Value,
    ) -> Result<Option<()>, Thrown> {
        // The setters' kinds are the getters' (`setInt8` is entry 10 to
        // `getInt8`'s 0).
        let kind = DV_GET_KINDS[slot - 10];
        let name = native::DV_PROTO_METHODS[slot];
        if !self.realm_global_objs.is_empty() || self.dataview_proto == 0 {
            return Ok(None);
        }
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if dv_clean_ver_enabled()
            && (10..=17).contains(&slot)
            && self.dataview_proto_clean_ver != u32::MAX
            && self.heap.version_of(self.dataview_proto) == self.dataview_proto_clean_ver
        {
            let dv = self.dv_cache;
            let view_pristine = if dv.view_idx == view_idx
                && dv.pristine_ver != u32::MAX
                && self.heap.version_of(view_idx) == dv.pristine_ver
            {
                true
            } else {
                matches!(
                    self.heap.get(view_idx),
                    HeapObj::DataView { pristine_version, .. }
                        if self.heap.version_of(view_idx) == *pristine_version
                )
            };
            if view_pristine {
                // SAFETY: `dataview_proto_clean_ver` proves `dataview_proto_vals_ptr[0..20]`
                // names the 20 boot non-accessor data slots (`DV_PROTO_METHODS[0..20]`);
                // the live bits check detects any in-place overwrite.
                let live_bits = unsafe { (*self.dataview_proto_vals_ptr.add(slot)).bits() };
                if live_bits == self.dataview_numeric_setter_bits[slot - 10] {
                    return self.dataview_set_leaf(view_idx, kind, name, position, value, little_endian);
                }
            }
            return Ok(None);
        }
        let pristine_version = match self.heap.get(view_idx) {
            HeapObj::DataView {
                pristine_version, ..
            } => *pristine_version,
            _ => return Ok(None),
        };
        if self.heap.version_of(view_idx) != pristine_version
            || self.dataview_proto_shape == crate::shape::DICT
        {
            return Ok(None);
        }
        let intrinsic_live = match self.heap.get(self.dataview_proto) {
            HeapObj::Object(map) => {
                map.shape() == self.dataview_proto_shape
                    && slot < map.slot_len()
                    && map.val_at(slot).bits() == self.dataview_numeric_setter_bits[slot - 10]
            }
            _ => false,
        };
        if !intrinsic_live {
            return Ok(None);
        }
        self.dataview_set_leaf(view_idx, kind, name, position, value, little_endian)
    }

    /// The BigInt accessors' twin of [`Self::dataview_interp_get_fast`] and
    /// [`Self::dataview_interp_set_fast`]: `view.getBigInt64(pos, le)`,
    /// `view.setBigUint64(pos, v, le)` and the other two, on the same proof
    /// (the view's own properties and prototype untouched since
    /// construction, the prototype's boot shape, the accessor's exact bits).
    /// `a1`/`a2` are the second and third arguments. `Ok(None)`: nothing
    /// observable happened; the caller makes the generic call.
    pub(crate) fn dataview_interp_big_fast(
        &mut self,
        view_idx: u32,
        name: &str,
        position: Value,
        a1: Value,
        a2: Value,
    ) -> Result<Option<Value>, Thrown> {
        let Some((slot, setter)) = dataview_big_kind(name) else {
            return Ok(None);
        };
        let pristine_version = match self.heap.get(view_idx) {
            HeapObj::DataView {
                pristine_version, ..
            } => *pristine_version,
            _ => return Ok(None),
        };
        if !self.realm_global_objs.is_empty()
            || self.dataview_proto == 0
            || self.heap.version_of(view_idx) != pristine_version
            || self.dataview_proto_shape == crate::shape::DICT
        {
            return Ok(None);
        }
        let intrinsic_live = match self.heap.get(self.dataview_proto) {
            HeapObj::Object(map) => {
                map.shape() == self.dataview_proto_shape
                    && slot < map.slot_len()
                    && map.val_at(slot).bits() == self.dataview_bigint_bits[dataview_big_bits_index(slot)]
            }
            _ => false,
        };
        if !intrinsic_live {
            return Ok(None);
        }
        self.dataview_big_leaf(view_idx, slot, setter, position, a1, a2)
    }

    /// The split member-call form's BigInt accessor lane (see
    /// `dataview_captured_get`): `native_id` is the main realm's intrinsic
    /// BigInt getter or setter, so the call is that accessor's.
    pub(crate) fn dataview_captured_big(
        &mut self,
        view_idx: u32,
        native_id: u16,
        position: Value,
        a1: Value,
        a2: Value,
    ) -> Result<Option<Value>, Thrown> {
        if !self.realm_global_objs.is_empty() {
            return Ok(None);
        }
        let slot = native_id.wrapping_sub(native::DV_METHOD_BASE) as usize;
        let Some((slot, setter)) = native::DV_PROTO_METHODS.get(slot).and_then(|n| dataview_big_kind(n)) else {
            return Ok(None);
        };
        self.dataview_big_leaf(view_idx, slot, setter, position, a1, a2)
    }

    /// The BigInt accessor at prototype entry `slot` on `view_idx`, for a
    /// caller that has proved it is the function being called. GetViewValue
    /// or SetViewValue for a non-negative integral `position` and, to set, a
    /// BigInt in the i128 range (so neither ToIndex nor ToBigInt runs code) on
    /// a buffer that is not immutable; else `Ok(None)` with nothing done.
    /// Past that it is the general path's order and messages: the detached
    /// or out-of-bounds TypeError, the bounds RangeError, the access. Both
    /// sizes are the value's low 64 bits, so one encoding serves the signed
    /// and the unsigned setter.
    fn dataview_big_leaf(
        &mut self,
        view_idx: u32,
        slot: usize,
        setter: bool,
        position: Value,
        a1: Value,
        a2: Value,
    ) -> Result<Option<Value>, Thrown> {
        let name = native::DV_PROTO_METHODS[slot];
        let (written, little_endian) = if setter {
            let Some(v) = self.bigint_i128(a1) else {
                return Ok(None);
            };
            (Some(v as u64), a2)
        } else {
            (None, a1)
        };
        let (buffer, byte_offset, byte_length) = match self.heap.get(view_idx) {
            HeapObj::DataView {
                buffer,
                byte_offset,
                byte_length,
                ..
            } => (*buffer, *byte_offset, *byte_length),
            _ => return Ok(None),
        };
        if setter && !self.immutable_buffers.is_empty() && self.immutable_buffers.contains(&buffer) {
            return Ok(None);
        }
        let Some(pos) = array_index(position) else {
            return Ok(None);
        };
        let view_len = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => {
                self.dv_effective_len_at(view_idx, byte_offset, byte_length, data.len())
            }
            HeapObj::ArrayBuffer { .. } => None,
            _ => return Ok(None),
        };
        super::builtins::builtin_stats_count(self, Value::heap(view_idx), name);
        let Some(view_len) = view_len else {
            return Err(Thrown::from_static(if setter {
                "TypeError: Cannot perform DataView write on a detached or out-of-bounds ArrayBuffer"
            } else {
                "TypeError: Cannot perform DataView read on a detached or out-of-bounds ArrayBuffer"
            }));
        };
        if view_len < 8 || pos > view_len - 8 {
            return Err(Thrown::from_static(
                "RangeError: Offset is outside the bounds of the DataView",
            ));
        }
        let little = self.truthy(little_endian);
        let abs = byte_offset + pos;
        if let Some(bits) = written {
            let bytes = if little { bits.to_le_bytes() } else { bits.to_be_bytes() };
            if let HeapObj::ArrayBuffer { data, .. } = self.heap.get_mut(buffer) {
                if abs + 8 <= data.len() {
                    data[abs..abs + 8].copy_from_slice(&bytes);
                }
            }
            return Ok(Some(Value::UNDEFINED));
        }
        let raw = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, .. } if abs + 8 <= data.len() => {
                let b: [u8; 8] = data[abs..abs + 8].try_into().expect("eight-byte DataView read");
                if little {
                    u64::from_le_bytes(b)
                } else {
                    u64::from_be_bytes(b)
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(if slot == 8 {
            self.make_bigint(raw as i64 as i128)
        } else {
            self.make_bigint(raw as i128)
        }))
    }

    /// The split member-call form's setter lane (see `dataview_captured_get`):
    /// `native_id` is the main realm's intrinsic numeric setter, so the call
    /// is that setter's. `Ok(None)`: nothing observable happened.
    pub(crate) fn dataview_captured_set(
        &mut self,
        view_idx: u32,
        native_id: u16,
        position: Value,
        value: Value,
        little_endian: Value,
    ) -> Result<Option<()>, Thrown> {
        if !self.realm_global_objs.is_empty() {
            return Ok(None);
        }
        let slot = native_id.wrapping_sub(native::DV_METHOD_BASE) as usize;
        if !(10..18).contains(&slot) {
            return Ok(None);
        }
        let name = native::DV_PROTO_METHODS[slot];
        // The setters' kinds are the getters' (`setInt8` is entry 10 to
        // `getInt8`'s 0): a table read, where the name was matched by memcmp.
        let kind = DV_GET_KINDS[slot - 10];
        debug_assert_eq!(dataview_set_kind(name), Some((slot, kind)));
        self.dataview_set_leaf(view_idx, kind, name, position, value, little_endian)
    }

    /// The numeric setter `name` (`TA_KINDS` index `kind`) on `view_idx`, for
    /// a caller that has proved it is the function being called: SetViewValue
    /// for a non-negative integral `position` and a Number `value` on a buffer
    /// that is not immutable, else `Ok(None)` with nothing done.
    fn dataview_set_leaf(
        &mut self,
        view_idx: u32,
        kind: u8,
        name: &str,
        position: Value,
        value: Value,
        little_endian: Value,
    ) -> Result<Option<()>, Thrown> {
        if !value.is_number() {
            return Ok(None);
        }
        let (buffer, byte_offset, byte_length) = match self.heap.get(view_idx) {
            HeapObj::DataView {
                buffer,
                byte_offset,
                byte_length,
                ..
            } => (*buffer, *byte_offset, *byte_length),
            _ => return Ok(None),
        };
        if !self.immutable_buffers.is_empty() && self.immutable_buffers.contains(&buffer) {
            return Ok(None);
        }
        let Some(pos) = array_index(position) else {
            return Ok(None);
        };
        let size = native::TA_KINDS[kind as usize].1;
        let view_len = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => {
                self.dv_effective_len_at(view_idx, byte_offset, byte_length, data.len())
            }
            HeapObj::ArrayBuffer { .. } => None,
            _ => return Ok(None),
        };
        super::builtins::builtin_stats_count(self, Value::heap(view_idx), name);
        let Some(view_len) = view_len else {
            return Err(Thrown::from_static(
                "TypeError: Cannot perform DataView write on a detached or out-of-bounds ArrayBuffer",
            ));
        };
        if size > view_len || pos > view_len - size {
            return Err(Thrown::from_static(
                "RangeError: Offset is outside the bounds of the DataView",
            ));
        }
        // An Int's low bits are its ToUintN; a double takes the modular path.
        // The browser (meter-only) builds keep the smaller original write.
        #[cfg(feature = "meter-only")]
        {
            let mut bytes = crate::vm::helpers_numeric::ta_encode(kind, value.as_f64());
            if !self.truthy(little_endian) {
                bytes[..size].reverse();
            }
            let abs = byte_offset + pos;
            if let HeapObj::ArrayBuffer { data, .. } = self.heap.get_mut(buffer) {
                if abs + size <= data.len() {
                    data[abs..abs + size].copy_from_slice(&bytes[..size]);
                }
            }
            Ok(Some(()))
        }
        #[cfg(not(feature = "meter-only"))]
        {
        let bytes = if value.is_int() {
            crate::vm::helpers_numeric::ta_encode_int(kind, value.as_int())
        } else {
            crate::vm::helpers_numeric::ta_encode(kind, value.as_f64())
        };
        // `le === 1` and an absent flag are primitives: no out-of-line call.
        let little = match little_endian.truthy_primitive() {
            Some(t) => t,
            None => self.truthy(little_endian),
        };
        // The element's bytes as one little-endian word, swapped within its
        // width for a big-endian write, then stored at that fixed width: the
        // variable-length copy was a `memcpy` call per write.
        let mut word = u64::from_le_bytes(bytes);
        if !little {
            word = word.swap_bytes() >> (64 - 8 * size as u32);
        }
        let abs = byte_offset + pos;
        if let HeapObj::ArrayBuffer { data, .. } = self.heap.get_mut(buffer) {
            if let Some(dst) = data.get_mut(abs..abs + size) {
                match size {
                    1 => dst[0] = word as u8,
                    2 => dst.copy_from_slice(&(word as u16).to_le_bytes()),
                    4 => dst.copy_from_slice(&(word as u32).to_le_bytes()),
                    _ => dst.copy_from_slice(&word.to_le_bytes()),
                }
            }
        }
        Ok(Some(()))
        }
    }

    /// What `Get(view, name)` finds when `name` is one of the numeric getters
    /// and `view` is still default-constructed (no own property, the default
    /// prototype): that prototype's slot, read in place. `None` sends the
    /// caller to the ordinary lookup. The receiver has no shape for the
    /// property cache to key on, so `dv.getUint32` otherwise walked to the
    /// prototype and searched it by name on every read.
    pub(crate) fn dataview_proto_read(&self, view_idx: u32, name: &str) -> Option<u64> {
        // The setters and the BigInt accessors sit at their own boot entries;
        // the proof is the same.
        self.dataview_proto_read_slot(view_idx, dataview_proto_slot(name)?)
    }

    /// [`Self::dataview_proto_read`] for the accessor at `DV_PROTO_METHODS`
    /// entry `method`, named by its entry rather than its name.
    #[inline(always)]
    pub(crate) fn dataview_proto_read_slot(&self, view_idx: u32, method: usize) -> Option<u64> {
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            let dv = self.dv_cache;
            if dv.view_idx == view_idx
                && dv.pristine_ver != u32::MAX
                && self.heap.version_of(view_idx) == dv.pristine_ver
                && self.dataview_proto != 0
                && self.heap.version_of(self.dataview_proto) == self.dataview_proto_clean_ver
                && method < 20
            {
                // SAFETY: `dataview_proto_clean_ver` was recorded at boot after
                // verifying `dataview_proto` has >= 20 own non-accessor data slots
                // matching `DV_PROTO_METHODS[0..20]`. Any key add/delete, descriptor
                // redefinition, or `vals` reallocation bumps `dataview_proto`'s
                // version, so matching `dataview_proto_clean_ver` proves
                // `dataview_proto_vals_ptr[0..20]` still names those live slots
                // (including in-place data value overwrites).
                return Some(unsafe { (*self.dataview_proto_vals_ptr.add(method)).bits() });
            }
        }
        self.dataview_proto_read_slot_slow(view_idx, method)
    }

    #[inline(never)]
    fn dataview_proto_read_slot_slow(&self, view_idx: u32, method: usize) -> Option<u64> {
        let HeapObj::DataView {
            pristine_version, ..
        } = self.heap.get(view_idx)
        else {
            return None;
        };
        // The same proof as `dataview_interp_get_fast`, less the callee's
        // identity: a Get returns whatever the slot holds.
        if self.heap.version_of(view_idx) != *pristine_version
            || self.dataview_proto == 0
            || self.dataview_proto_shape == crate::shape::DICT
        {
            return None;
        }
        match self.heap.get(self.dataview_proto) {
            HeapObj::Object(map) if map.shape() == self.dataview_proto_shape && method < map.slot_len() => {
                Some(map.val_at(method).bits())
            }
            _ => None,
        }
    }

    /// The split member-call form's DataView lane. `native_id` is the id of
    /// the Native the call's `[[Get]]` already returned, so when it is the
    /// main realm's intrinsic numeric getter the call is that getter's,
    /// whatever the receiver or its prototype holds by now. `None`: nothing
    /// observable happened and the caller makes the generic call.
    pub(crate) fn dataview_captured_get(
        &self,
        view_idx: u32,
        native_id: u16,
        position: Value,
        little_endian: Value,
    ) -> Result<Option<Value>, Thrown> {
        // Main realm only, as for the fused form's leaf: with no child realm
        // the one Native of a getter's id is the main realm's.
        if !self.realm_global_objs.is_empty() {
            return Ok(None);
        }
        let method = native_id.wrapping_sub(native::DV_METHOD_BASE) as usize;
        if method >= DV_GET_KINDS.len() {
            return Ok(None);
        }
        self.dataview_get_leaf(view_idx, method, position, little_endian)
    }

    /// `recv.<accessor>(args…)` at a site named for the numeric DataView
    /// accessor at `DV_PROTO_METHODS` entry `slot` (`Instr::CallMethodDv`),
    /// its `argc` arguments at `arg_base` of the window at `base`: the call's
    /// result, or [`DV_SITE_DECLINE`] with nothing done. The proof is
    /// `dataview_interp_get_slot`'s (the receiver's own properties and
    /// prototype untouched since construction, the prototype's boot shape,
    /// the entry's exact bits); the name, which that lane's callers matched
    /// on every call, was matched when the site was marked.
    #[cfg(not(feature = "meter-only"))]
    #[inline(never)]
    pub(crate) fn dataview_site_call(&mut self, recv: Value, slot: usize, base: usize, arg_base: u16, argc: u16) -> u64 {
        if !recv.is_heap() {
            return DV_SITE_DECLINE;
        }
        let view_idx = recv.heap_index();
        let HeapObj::DataView {
            buffer,
            pristine_version,
            byte_offset,
            byte_length,
        } = *self.heap.get(view_idx)
        else {
            return DV_SITE_DECLINE;
        };
        if self.heap.version_of(view_idx) != pristine_version || !self.dataview_entry_is_boot(slot) {
            return DV_SITE_DECLINE;
        }
        self.dataview_site_run(
            view_idx,
            pristine_version,
            buffer,
            byte_offset,
            byte_length,
            slot,
            base,
            arg_base,
            argc,
        )
    }

    /// Ultra-lean inline fast path for `CallWithThisDv` hitting `dv_cache`
    /// (zero `HeapObj::DataView` / `HeapObj::ArrayBuffer` lookups). Returns
    /// `DV_SITE_DECLINE` on any cache miss, OOB, or edge case. The loop
    /// runner can predict a numeric getter by name. `usize::MAX` resolves
    /// the actual accessor dynamically, including setters and aliases.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn dataview_site_captured_cached<const GETTER: usize>(
        &self,
        recv: Value,
        callee: Value,
        argc: u16,
        arg: impl Fn(usize) -> Value,
    ) -> u64 {
        if !recv.is_heap() || !callee.is_heap() || !self.realm_global_objs.is_empty() {
            return DV_SITE_DECLINE;
        }
        let view_idx = recv.heap_index();
        let dv = self.dv_cache;
        if dv.view_idx != view_idx
            || dv.epoch != self.ab_detach_epoch
            || !self.dv_tracking.is_empty()
            || site_stats_on(self)
        {
            return DV_SITE_DECLINE;
        }
        let slot = if GETTER < 8 {
            // Match the function captured before evaluating the arguments,
            // not the current property. Boot natives are pinned for VM life.
            if callee.bits() != self.dataview_numeric_getter_bits[GETTER] {
                return DV_SITE_DECLINE;
            }
            GETTER
        } else if self.dataview_native_base != 0 {
            let s = callee.heap_index().wrapping_sub(self.dataview_native_base) as usize;
            if s < 20 {
                s
            } else {
                let HeapObj::Native(id) = *self.heap.get(callee.heap_index()) else {
                    return DV_SITE_DECLINE;
                };
                id.wrapping_sub(native::DV_METHOD_BASE) as usize
            }
        } else {
            let HeapObj::Native(id) = *self.heap.get(callee.heap_index()) else {
                return DV_SITE_DECLINE;
            };
            id.wrapping_sub(native::DV_METHOD_BASE) as usize
        };
        let argc = argc as usize;
        let position = if argc > 0 { arg(0) } else { Value::UNDEFINED };
        if !position.is_int() || position.as_int() < 0 {
            return DV_SITE_DECLINE;
        }
        let pos = position.as_int() as usize;
        if slot < 8 {
            let flag = if GETTER > 1 && argc > 1 { arg(1) } else { Value::UNDEFINED };
            let Some(little) = flag.truthy_primitive() else {
                return DV_SITE_DECLINE;
            };
            // SAFETY: `dv.epoch == self.ab_detach_epoch` and `dv_tracking.is_empty()`.
            match unsafe { dv.read_fast(slot, pos, little) } {
                Some(v) => v.bits(),
                None => DV_SITE_DECLINE,
            }
        } else if (10..=17).contains(&slot) {
            let value = if argc > 1 { arg(1) } else { Value::UNDEFINED };
            let flag = if argc > 2 { arg(2) } else { Value::UNDEFINED };
            let Some(little) = flag.truthy_primitive() else {
                return DV_SITE_DECLINE;
            };
            // SAFETY: `dv.epoch == self.ab_detach_epoch`, `dv_tracking.is_empty()`,
            // and `write_fast` checks `dv.writable` and bounds.
            if unsafe { dv.write_fast(slot, pos, little, value) } {
                Value::UNDEFINED.bits()
            } else {
                DV_SITE_DECLINE
            }
        } else {
            DV_SITE_DECLINE
        }
    }

    /// [`Self::dataview_site_call`] for the split member call
    /// (`Instr::CallWithThisDv`): `callee` is what the call's `[[Get]]`
    /// returned before its arguments ran, so when it is a numeric DataView
    /// accessor and `recv` a DataView the call is that accessor's, whatever
    /// the receiver or its prototype holds by now (`dataview_captured_get`'s
    /// proof, and its one realm).
    #[cfg(not(feature = "meter-only"))]
    #[inline(never)]
    pub(crate) fn dataview_site_captured(
        &mut self,
        recv: Value,
        callee: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> u64 {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let at = base + arg_base as usize;
            let fast = self.dataview_site_captured_cached::<{ usize::MAX }>(recv, callee, argc, |i| self.regs[at + i]);
            if fast != DV_SITE_DECLINE {
                return fast;
            }
        }
        if !recv.is_heap() || !callee.is_heap() || !self.realm_global_objs.is_empty() {
            return DV_SITE_DECLINE;
        }
        let HeapObj::Native(id) = *self.heap.get(callee.heap_index()) else {
            return DV_SITE_DECLINE;
        };
        let slot = id.wrapping_sub(native::DV_METHOD_BASE) as usize;
        if !matches!(slot, 0..=7 | 10..=17) {
            return DV_SITE_DECLINE;
        }
        let view_idx = recv.heap_index();
        let HeapObj::DataView {
            buffer,
            pristine_version,
            byte_offset,
            byte_length,
        } = *self.heap.get(view_idx)
        else {
            return DV_SITE_DECLINE;
        };
        self.dataview_site_run(
            view_idx,
            pristine_version,
            buffer,
            byte_offset,
            byte_length,
            slot,
            base,
            arg_base,
            argc,
        )
    }

    /// Whether %DataView.prototype%'s entry `slot` (a numeric getter's or
    /// setter's) still holds the boot accessor, in the one realm there is.
    #[cfg(not(feature = "meter-only"))]
    #[inline(always)]
    fn dataview_entry_is_boot(&self, slot: usize) -> bool {
        if !self.realm_global_objs.is_empty()
            || self.dataview_proto == 0
            || self.dataview_proto_shape == crate::shape::DICT
        {
            return false;
        }
        let boot = if slot < 8 {
            self.dataview_numeric_getter_bits[slot]
        } else {
            self.dataview_numeric_setter_bits[slot - 10]
        };
        matches!(
            self.heap.get(self.dataview_proto),
            HeapObj::Object(map)
                if map.shape() == self.dataview_proto_shape
                    && slot < map.slot_len()
                    && map.val_at(slot).bits() == boot
        )
    }

    /// The numeric accessor at entry `slot` on a DataView's window, for a
    /// caller that has proved it is the function being called: the read's
    /// value or `undefined` after the write, for an Int position inside the
    /// window, a primitive endianness flag, a Number to store, and a live,
    /// fixed-length, writable buffer the window fits. Anything else (a
    /// position or value to convert, an error to raise, a detached,
    /// immutable or length-tracking buffer, the builtin-call histogram) is
    /// [`DV_SITE_DECLINE`] with nothing done: the general lanes redo it.
    #[cfg(not(feature = "meter-only"))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn dataview_site_run(
        &mut self,
        view_idx: u32,
        pristine_version: u32,
        buffer: u32,
        byte_offset: usize,
        byte_length: usize,
        slot: usize,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> u64 {
        #[cfg(feature = "safe-sandbox")]
        let _ = (view_idx, pristine_version);
        const DECLINE: u64 = DV_SITE_DECLINE;
        let at = base + arg_base as usize;
        let argc = argc as usize;
        let position = if argc > 0 { self.regs[at] } else { Value::UNDEFINED };
        if !position.is_int() || position.as_int() < 0 || site_stats_on(self) || !self.dv_tracking.is_empty() {
            return DECLINE;
        }
        let pos = position.as_int() as usize;
        let setter = slot >= 10;
        let kind = DV_GET_KINDS[if setter { slot - 10 } else { slot }];
        let size = native::TA_KINDS[kind as usize].1;
        let flag_at = if setter { 2 } else { 1 };
        let flag = if argc > flag_at { self.regs[at + flag_at] } else { Value::UNDEFINED };
        let Some(little) = flag.truthy_primitive() else {
            return DECLINE;
        };
        // The window inside the buffer and the access inside the window.
        let inside = |buffer_len: usize| {
            byte_offset.checked_add(byte_length).is_some_and(|end| end <= buffer_len)
                && size <= byte_length
                && pos <= byte_length - size
        };
        // Populate `dv_cache` once per epoch for fixed-length non-resizable
        // non-shared buffers so subsequent accesses hit raw pointer fast paths.
        #[cfg(not(feature = "safe-sandbox"))]
        if (self.dv_cache.view_idx != view_idx || self.dv_cache.epoch != self.ab_detach_epoch)
            && (self.ab_max.is_empty() || !self.ab_max.contains_key(&buffer))
            && (self.shared_buffers.is_empty() || !self.shared_buffers.contains(&buffer))
        {
            let writable = self.immutable_buffers.is_empty() || !self.immutable_buffers.contains(&buffer);
            if let HeapObj::ArrayBuffer {
                data,
                detached: false,
            } = self.heap.get_mut(buffer)
            {
                if byte_offset.checked_add(byte_length).is_some_and(|end| end <= data.len()) {
                    // SAFETY: `byte_offset + byte_length <= data.len()`.
                    let ptr = unsafe { data.as_mut_ptr().add(byte_offset) };
                    self.dv_cache = super::DvCacheSlot {
                        ptr,
                        byte_len: byte_length,
                        view_idx,
                        epoch: self.ab_detach_epoch,
                        pristine_ver: pristine_version,
                        writable,
                    };
                }
            }
        }
        let abs = byte_offset.wrapping_add(pos);
        if setter {
            let value = if argc > 1 { self.regs[at + 1] } else { Value::UNDEFINED };
            if !value.is_number() || (!self.immutable_buffers.is_empty() && self.immutable_buffers.contains(&buffer)) {
                return DECLINE;
            }
            let HeapObj::ArrayBuffer { data, detached } = self.heap.get_mut(buffer) else {
                return DECLINE;
            };
            if *detached || !inside(data.len()) {
                return DECLINE;
            }
            // As `dataview_set_leaf` stores it: the element's bytes as one
            // little-endian word, swapped within its width for a big-endian
            // write.
            let bytes = if value.is_int() {
                crate::vm::helpers_numeric::ta_encode_int(kind, value.as_int())
            } else {
                crate::vm::helpers_numeric::ta_encode(kind, value.as_f64())
            };
            let mut word = u64::from_le_bytes(bytes);
            if !little {
                word = word.swap_bytes() >> (64 - 8 * size as u32);
            }
            let Some(dst) = data.get_mut(abs..abs + size) else {
                return DECLINE;
            };
            match size {
                1 => dst[0] = word as u8,
                2 => dst.copy_from_slice(&(word as u16).to_le_bytes()),
                4 => dst.copy_from_slice(&(word as u32).to_le_bytes()),
                _ => dst.copy_from_slice(&word.to_le_bytes()),
            }
            return Value::UNDEFINED.bits();
        }
        let data = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data,
            _ => return DECLINE,
        };
        if !inside(data.len()) {
            return DECLINE;
        }
        macro_rules! rd {
            ($n:expr) => {
                match ta_bytes::<$n>(data, abs) {
                    Some(b) => b,
                    None => return DECLINE,
                }
            };
        }
        // As `dataview_get_leaf` makes them: integer kinds as Int values.
        let result = match kind {
            0 => Value::int(rd!(1)[0] as i8 as i32),
            1 => Value::int(rd!(1)[0] as i32),
            3 => Value::int(if little {
                i16::from_le_bytes(rd!(2))
            } else {
                i16::from_be_bytes(rd!(2))
            } as i32),
            4 => Value::int(if little {
                u16::from_le_bytes(rd!(2))
            } else {
                u16::from_be_bytes(rd!(2))
            } as i32),
            5 => Value::int(if little {
                i32::from_le_bytes(rd!(4))
            } else {
                i32::from_be_bytes(rd!(4))
            }),
            6 => {
                let u = if little {
                    u32::from_le_bytes(rd!(4))
                } else {
                    u32::from_be_bytes(rd!(4))
                };
                if u <= i32::MAX as u32 {
                    Value::int(u as i32)
                } else {
                    Value::num(u as f64)
                }
            }
            7 => Value::num(if little {
                f32::from_le_bytes(rd!(4))
            } else {
                f32::from_be_bytes(rd!(4))
            } as f64),
            _ => Value::num(if little {
                f64::from_le_bytes(rd!(8))
            } else {
                f64::from_be_bytes(rd!(8))
            }),
        };
        result.bits()
    }

    /// The numeric DataView getter `method` (its index in `DV_PROTO_METHODS`)
    /// called on `view_idx`, for a caller that has proved that getter is the
    /// function being called. `None` means no observable action was taken.
    fn dataview_get_leaf(
        &self,
        view_idx: u32,
        method: usize,
        position: Value,
        little_endian: Value,
    ) -> Result<Option<Value>, Thrown> {
        let name = native::DV_PROTO_METHODS[method];
        let kind = DV_GET_KINDS[method];
        debug_assert_eq!(dataview_get_kind(name), Some((method, kind)));
        let (buffer, byte_offset, byte_length) = match self.heap.get(view_idx) {
            HeapObj::DataView {
                buffer,
                byte_offset,
                byte_length,
                ..
            } => (*buffer, *byte_offset, *byte_length),
            _ => return Ok(None),
        };
        // The benchmark-hot offsets are already non-negative integral numbers.
        // Every other ToIndex shape (fraction, string/object coercion, NaN,
        // negative/huge value) falls back before doing observable work.
        let Some(pos) = array_index(position) else {
            return Ok(None);
        };
        let size = native::TA_KINDS[kind as usize].1;
        let data = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data,
            HeapObj::ArrayBuffer { .. } => {
                // The intrinsic has committed after its side-effect-free guards
                // and ToIndex leaf. Match generic builtin dispatch even when
                // the operation completes abruptly.
                super::builtins::builtin_stats_count(self, Value::heap(view_idx), name);
                return Err(Thrown::from_static(
                    "TypeError: Cannot perform DataView read on a detached or out-of-bounds ArrayBuffer",
                ));
            }
            _ => return Ok(None),
        };
        // This is the final `Ok(None)` boundary. From here the direct intrinsic
        // either returns a value or throws, so count it once here; every earlier
        // decline remains counted only by its eventual generic dispatch.
        super::builtins::builtin_stats_count(self, Value::heap(view_idx), name);
        let Some(view_len) =
            self.dv_effective_len_at(view_idx, byte_offset, byte_length, data.len())
        else {
            return Err(Thrown::from_static(
                "TypeError: Cannot perform DataView read on a detached or out-of-bounds ArrayBuffer",
            ));
        };
        if size > view_len || pos > view_len - size {
            return Err(Thrown::from_static(
                "RangeError: Offset is outside the bounds of the DataView",
            ));
        }
        let abs = byte_offset + pos;
        // `truthy` stayed an out-of-line call here; the flag is a primitive
        // (`le === 1`, an absent one) in every read that runs hot.
        let little = match little_endian.truthy_primitive() {
            Some(t) => t,
            None => self.truthy(little_endian),
        };
        // Fixed-width reads (the bounds were proved above, so `ta_bytes`
        // cannot decline), and integer kinds as integer Values, as the typed
        // array reads make them.
        macro_rules! rd {
            ($n:expr) => {
                ta_bytes::<$n>(data, abs).expect("DataView read inside the bounds just checked")
            };
        }
        let result = match kind {
            0 => Value::int(rd!(1)[0] as i8 as i32),
            1 => Value::int(rd!(1)[0] as i32),
            3 => Value::int(if little {
                i16::from_le_bytes(rd!(2))
            } else {
                i16::from_be_bytes(rd!(2))
            } as i32),
            4 => Value::int(if little {
                u16::from_le_bytes(rd!(2))
            } else {
                u16::from_be_bytes(rd!(2))
            } as i32),
            5 => Value::int(if little {
                i32::from_le_bytes(rd!(4))
            } else {
                i32::from_be_bytes(rd!(4))
            }),
            // `Value::num`'s answer without its trip through a double: an
            // Int under 2^31, the double above. On every `getUint32`.
            6 => {
                let u = if little {
                    u32::from_le_bytes(rd!(4))
                } else {
                    u32::from_be_bytes(rd!(4))
                };
                if u <= i32::MAX as u32 {
                    Value::int(u as i32)
                } else {
                    Value::num(u as f64)
                }
            }
            7 => Value::num(if little {
                f32::from_le_bytes(rd!(4))
            } else {
                f32::from_be_bytes(rd!(4))
            } as f64),
            8 => Value::num(if little {
                f64::from_le_bytes(rd!(8))
            } else {
                f64::from_be_bytes(rd!(8))
            }),
            _ => unreachable!("dataview_get_kind returned a non-numeric getter"),
        };
        Ok(Some(result))
    }

    /// `IsTypedArrayFixedLength(O)`: is this view's length settled for good?
    ///
    /// False for a length-tracking view, and false for ANY view onto a
    /// resizable ArrayBuffer — that buffer can SHRINK, taking a fixed window
    /// out of bounds. A growable *Shared*ArrayBuffer can only get longer, so a
    /// fixed-length view onto one stays fixed. This is what decides whether
    /// `[[PreventExtensions]]` may succeed.
    pub(crate) fn ta_is_fixed_length(&self, ta_idx: u32, buffer: u32) -> bool {
        if self.ta_tracking.contains(&ta_idx) {
            return false;
        }
        !self.ab_max.contains_key(&buffer) || self.shared_buffers.contains(&buffer)
    }

    pub(crate) fn ta_effective_len(&self, ta_idx: u32) -> Option<usize> {
        let (buffer, kind, byte_offset, length) = match self.heap.get(ta_idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                length,
            } => (*buffer, *kind, *byte_offset, *length),
            _ => return None,
        };
        let buf_len = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data.len(),
            _ => return None,
        };
        let size = native::TA_KINDS[kind as usize].1;
        if !self.ta_tracking.is_empty() && self.ta_tracking.contains(&ta_idx) {
            if byte_offset > buf_len {
                return None;
            }
            Some((buf_len - byte_offset) / size)
        } else {
            if byte_offset.checked_add(length.checked_mul(size)?)? > buf_len {
                return None;
            }
            Some(length)
        }
    }

    /// Check and reserve the complete destination before copying any bytes.
    fn reserve_array_buffer(&mut self, byte_len: usize) -> Result<Vec<u8>, Thrown> {
        #[cfg(feature = "instrument")]
        self.instrument_preflight_heap_growth(byte_len)
            .map_err(|message| Thrown(message.into()))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(byte_len)
            .map_err(|_| Thrown::from_static("RangeError: ArrayBuffer allocation failed"))?;
        Ok(bytes)
    }

    pub(crate) fn alloc_array_buffer(&mut self, byte_len: usize) -> Result<u32, Thrown> {
        let mut bytes = self.reserve_array_buffer(byte_len)?;
        bytes.resize(byte_len, 0);
        Ok(self.publish_array_buffer(bytes))
    }

    /// Copy a validated local buffer range into a fresh ArrayBuffer.
    /// Transfers may request a longer destination, in which case only
    /// the newly exposed tail needs to be zeroed.
    pub(crate) fn copy_local_array_buffer(
        &mut self,
        src: u32,
        start: usize,
        len: usize,
    ) -> Result<u32, Thrown> {
        let mut bytes = self.reserve_array_buffer(len)?;
        if let HeapObj::ArrayBuffer { data, .. } = self.heap.get(src) {
            let tail = &data[start..];
            bytes.extend_from_slice(&tail[..len.min(tail.len())]);
        }
        bytes.resize(len, 0);
        Ok(self.publish_array_buffer(bytes))
    }

    /// Install bytes initialized in a buffer from reserve_array_buffer.
    fn publish_array_buffer(&mut self, bytes: Vec<u8>) -> u32 {
        let idx = self.heap.alloc(HeapObj::ArrayBuffer {
            data: bytes.into(),
            detached: false,
        });
        if self.arraybuffer_proto != 0 {
            // AllocateArrayBuffer does OrdinaryCreateFromConstructor(%ArrayBuffer%,
            // "%ArrayBuffer.prototype%") against the CURRENT realm — so the buffer a
            // child realm's TypedArray constructor allocates for itself belongs to
            // that realm. `g.eval("new Uint8Array(16)").buffer.constructor` was the
            // MAIN `ArrayBuffer`, which then made SpeciesConstructor on it pick the
            // wrong realm (staging/sm/ArrayBuffer/slice-species.js line 162).
            // `native_home` is identity outside a realm-copied built-in.
            let p = self.native_home(self.arraybuffer_proto);
            self.proto_of.insert(idx, Value::heap(p));
            if p != self.arraybuffer_proto {
                if let Some(r) = self.native_callee_realm {
                    self.obj_realm.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_OBJ_REALM, idx, r);
                }
            }
        }
        idx
    }

    /// Allocate a SharedArrayBuffer: TRULY-SHARED bytes (`AbData::Shared`, so a
    /// worker agent handed this buffer aliases the same memory), marked in
    /// `shared_buffers` and linked to %SharedArrayBuffer.prototype%. A growable
    /// SAB preallocates `maxByteLength` zeroed bytes; `grow` is a length store.
    ///
    /// The `safe-sandbox` profile has no worker agents and no `unsafe`, so its
    /// SharedArrayBuffer is backed by agent-local bytes (`AbData::Local`),
    /// reserved to the same capacity. With one agent nothing can observe
    /// whether bytes are shared: the brand, growth and Atomics behave as they
    /// do on shared memory, except that a synchronous `Atomics.wait` on an
    /// equal value returns "timed-out" at once (no other agent could wake it).
    pub(crate) fn alloc_shared_array_buffer(
        &mut self,
        byte_len: usize,
        max: Option<usize>,
    ) -> Result<u32, Thrown> {
        let capacity = max.unwrap_or(byte_len);
        #[cfg(feature = "instrument")]
        self.instrument_preflight_heap_growth(capacity)
            .map_err(|message| Thrown(message.into()))?;
        #[cfg(not(feature = "safe-sandbox"))]
        let data = {
            let mem = crate::heap::SharedMem::try_new(byte_len, capacity).map_err(|_| {
                Thrown::from_static("RangeError: SharedArrayBuffer allocation failed")
            })?;
            crate::heap::AbData::Shared(std::sync::Arc::new(mem))
        };
        #[cfg(feature = "safe-sandbox")]
        let data = {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(capacity)
                .map_err(|_| Thrown::from_static("RangeError: SharedArrayBuffer allocation failed"))?;
            bytes.resize(byte_len, 0u8);
            crate::heap::AbData::Local(bytes)
        };
        let idx = self.heap.alloc(HeapObj::ArrayBuffer {
            data,
            detached: false,
        });
        self.shared_buffers.insert(idx);
        if self.sab_proto != 0 {
            self.proto_of.insert(idx, Value::heap(self.sab_proto));
        }
        Ok(idx)
    }
    /// Allocate a TypedArray view over `buffer`, linked to that kind's prototype.
    pub(crate) fn alloc_typed_array(
        &mut self,
        buffer: u32,
        kind: u8,
        byte_offset: usize,
        length: usize,
    ) -> Value {
        let idx = self.heap.alloc(HeapObj::TypedArray {
            buffer,
            kind,
            byte_offset,
            length,
        });
        let p = self.ta_protos[kind as usize];
        if p != 0 {
            self.proto_of.insert(idx, Value::heap(p));
        }
        Value::heap(idx)
    }

    /// Publish an exactly sized, budget-checked ArrayBuffer. The temporary
    /// decode or UTF-8 buffer may have spare capacity that must not be retained.
    pub(crate) fn alloc_u8_array_copy(&mut self, bytes: &[u8]) -> Result<Value, Thrown> {
        let mut data = self.reserve_array_buffer(bytes.len())?;
        data.extend_from_slice(bytes);
        let buf = self.publish_array_buffer(data);
        Ok(self.alloc_typed_array(buf, 1, 0, bytes.len()))
    }

    /// True if `v` is a (primitive) String value.
    pub(crate) fn is_string_value(&self, v: Value) -> bool {
        v.is_heap()
            && matches!(
                self.heap.get(v.heap_index()),
                HeapObj::Str(_) | HeapObj::Cons { .. }
            )
    }

    /// Read the alphabet before either lastChunkHandling or omitPadding.
    /// Callers handle omitted options. An explicit value must be an object.
    pub(crate) fn read_b64_alphabet(&mut self, opts: Value, encode: bool) -> Result<bool, Thrown> {
        if !self.is_object_value(opts) {
            return Err(Thrown::from_static(if encode {
                "TypeError: toBase64 options must be an object"
            } else {
                "TypeError: base64 options must be an object"
            }));
        }
        let a = self.get_prop(opts, "alphabet")?;
        if a == Value::UNDEFINED {
            return Ok(false);
        }
        if !self.is_string_value(a) {
            return Err(Thrown::from_static(if encode {
                "TypeError: toBase64 alphabet must be a string"
            } else {
                "TypeError: base64 alphabet must be a string"
            }));
        }
        match self.to_js_string(a)?.as_str() {
            "base64" => Ok(false),
            "base64url" => Ok(true),
            _ => Err(Thrown::from_static(if encode {
                "TypeError: toBase64 alphabet must be \"base64\" or \"base64url\""
            } else {
                "TypeError: base64 alphabet must be \"base64\" or \"base64url\""
            })),
        }
    }

    /// Last chunk mode is 0 for loose, 1 for strict and 2 for stop-before-partial.
    pub(crate) fn read_b64_decode_opts(&mut self, opts: Value) -> Result<(bool, u8), Thrown> {
        if opts == Value::UNDEFINED {
            return Ok((false, 0));
        }
        let url = self.read_b64_alphabet(opts, false)?;
        let l = self.get_prop(opts, "lastChunkHandling")?;
        let lch = if l == Value::UNDEFINED {
            0u8
        } else if self.is_string_value(l) {
            match self.to_js_string(l)?.as_str() {
                "loose" => 0,
                "strict" => 1,
                "stop-before-partial" => 2,
                _ => {
                    return Err(Thrown::from_static(
                        "TypeError: lastChunkHandling must be \"loose\", \"strict\", or \"stop-before-partial\"",
                    ))
                }
            }
        } else {
            return Err(Thrown::from_static(
                "TypeError: lastChunkHandling must be a string",
            ));
        };
        Ok((url, lch))
    }

    /// Validate a `Uint8Array` receiver (the base64/hex methods are Uint8Array-only,
    /// even via `.call`), returning its heap index.
    pub(crate) fn u8_brand(&self, this: Value) -> Result<u32, Thrown> {
        if this.is_heap() {
            if let HeapObj::TypedArray { kind: 1, .. } = self.heap.get(this.heap_index()) {
                return Ok(this.heap_index());
            }
        }
        Err(Thrown::from_static(
            "TypeError: method requires a Uint8Array receiver",
        ))
    }

    /// Borrow the validated length after option getters and output preflight.
    /// A shared buffer may grow concurrently, so retain the original length.
    pub(crate) fn u8_bytes(&self, idx: u32, len: usize) -> Option<&[u8]> {
        let HeapObj::TypedArray { buffer, byte_offset, .. } = self.heap.get(idx) else {
            return None;
        };
        match self.heap.get(*buffer) {
            HeapObj::ArrayBuffer { data, detached: false } => data.get(*byte_offset..)?.get(..len),
            _ => None,
        }
    }

    /// Callers cap writes at the view's live length. Keep a final check on
    /// the backing store for a detached or out-of-bounds destination.
    pub(crate) fn u8_write(&mut self, idx: u32, bytes: &[u8]) {
        let (buffer, off) = match self.heap.get(idx) {
            HeapObj::TypedArray { buffer, byte_offset, .. } => (*buffer, *byte_offset),
            _ => return,
        };
        if let HeapObj::ArrayBuffer { data, detached: false } = self.heap.get_mut(buffer) {
            if let Some(dst) = data.get_mut(off..) {
                let n = dst.len().min(bytes.len());
                dst[..n].copy_from_slice(&bytes[..n]);
            }
        }
    }

    /// Read element `i` of a TypedArray as a Value (number, or BigInt for the
    /// 64-bit BigInt kinds). Out-of-bounds → undefined.
    /// Copy `count` elements from `src[src_start..]` into `dst[0..]` as RAW
    /// BYTES. Returns false when that is not possible — different element
    /// kinds, a detached buffer, an out-of-range range — and the
    /// caller falls back to the per-element path.
    ///
    /// %TypedArray%.prototype.slice with a same-type destination is specified as
    /// a byte copy, and the difference is OBSERVABLE for the float kinds:
    /// routing an element through an f64 `Value` canonicalises a NaN payload, so
    /// a Float32Array holding 0x7F800001 came back as 0x7FC00000.
    pub(crate) fn ta_raw_copy(
        &mut self,
        src: u32,
        src_start: usize,
        dst: u32,
        count: usize,
    ) -> bool {
        if count == 0 {
            return true;
        }
        let (sbuf, skind, soff) = match self.heap.get(src) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return false,
        };
        let (dbuf, dkind, doff) = match self.heap.get(dst) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return false,
        };
        if skind != dkind {
            return false;
        }
        let size = native::TA_KINDS[skind as usize].1;
        let n = count * size;
        let a = soff + src_start * size;
        if sbuf == dbuf {
            // Slice's same-type branch reads and writes one byte at a time in
            // ascending order, including when @@species aliases the source.
            // A snapshot / memmove would hide earlier writes from later reads;
            // the per-element fallback would canonicalise floating NaN bits.
            if let HeapObj::ArrayBuffer { data, detached } = self.heap.get_mut(sbuf) {
                if *detached || a + n > data.len() || doff + n > data.len() {
                    return false;
                }
                for i in 0..n {
                    data[doff + i] = data[a + i];
                }
                return true;
            }
            return false;
        }
        let bytes: Vec<u8> = match self.heap.get(sbuf) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => {
                if a + n > data.len() {
                    return false;
                }
                data[a..a + n].to_vec()
            }
            _ => return false,
        };
        match self.heap.get_mut(dbuf) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => {
                if doff + n > data.len() {
                    return false;
                }
                data[doff..doff + n].copy_from_slice(&bytes);
                true
            }
            _ => false,
        }
    }

    /// Copy same-kind TypedArray elements as an overlap-safe raw-byte snapshot.
    /// `TypedArray.prototype.set` and `copyWithin` use this path so floating NaN
    /// payloads and signed-zero bits never pass through the engine's f64 Value
    /// representation. Taking the source snapshot first also gives `set` its
    /// required memmove behavior when the source and target views overlap.
    pub(crate) fn ta_raw_memmove(
        &mut self,
        src: u32,
        src_start: usize,
        dst: u32,
        dst_start: usize,
        count: usize,
    ) -> bool {
        if count == 0 {
            return true;
        }
        let (sbuf, skind, soff) = match self.heap.get(src) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return false,
        };
        let (dbuf, dkind, doff) = match self.heap.get(dst) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return false,
        };
        if skind != dkind {
            return false;
        }
        let size = native::TA_KINDS[skind as usize].1;
        let Some(n) = count.checked_mul(size) else {
            return false;
        };
        let Some(a) = src_start
            .checked_mul(size)
            .and_then(|n| soff.checked_add(n))
        else {
            return false;
        };
        let Some(b) = dst_start
            .checked_mul(size)
            .and_then(|n| doff.checked_add(n))
        else {
            return false;
        };
        // One buffer: a memmove in place (overlap-safe), with no snapshot.
        if sbuf == dbuf {
            return match self.heap.get_mut(dbuf) {
                HeapObj::ArrayBuffer { data, detached } if !*detached => {
                    let (Some(ae), Some(be)) = (a.checked_add(n), b.checked_add(n)) else {
                        return false;
                    };
                    if ae > data.len() || be > data.len() {
                        return false;
                    }
                    data.copy_within(a..ae, b);
                    true
                }
                _ => false,
            };
        }
        // Two buffers: snapshot the source bytes (on the stack when short —
        // `out.set(frame, at)` paid an allocation per call), then copy.
        let mut small = [0u8; 256];
        let big: Vec<u8>;
        let bytes: &[u8] = match self.heap.get(sbuf) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => {
                let Some(end) = a.checked_add(n) else {
                    return false;
                };
                if end > data.len() {
                    return false;
                }
                if n <= small.len() {
                    small[..n].copy_from_slice(&data[a..end]);
                    &small[..n]
                } else {
                    big = data[a..end].to_vec();
                    &big
                }
            }
            _ => return false,
        };
        match self.heap.get_mut(dbuf) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => {
                let Some(end) = b.checked_add(n) else {
                    return false;
                };
                if end > data.len() {
                    return false;
                }
                data[b..end].copy_from_slice(bytes);
                true
            }
            _ => false,
        }
    }

    pub(crate) fn ta_element_get(&mut self, ta_idx: u32, i: usize) -> Value {
        let (kind, bytes) = {
            let (buffer, kind, byte_offset) = match self.heap.get(ta_idx) {
                HeapObj::TypedArray {
                    buffer,
                    kind,
                    byte_offset,
                    ..
                } => (*buffer, *kind, *byte_offset),
                _ => return Value::UNDEFINED,
            };
            if i >= self.ta_effective_len(ta_idx).unwrap_or(0) {
                return Value::UNDEFINED;
            }
            let size = native::TA_KINDS[kind as usize].1;
            let data = match self.heap.get(buffer) {
                HeapObj::ArrayBuffer { data, detached } if !*detached => data,
                _ => return Value::UNDEFINED,
            };
            let off = byte_offset + i * size;
            if off + size > data.len() {
                return Value::UNDEFINED;
            }
            let mut b = [0u8; 8];
            b[..size].copy_from_slice(&data[off..off + size]);
            (kind, b)
        };
        match kind {
            0 => Value::num(bytes[0] as i8 as f64),
            1 | 2 => Value::num(bytes[0] as f64),
            3 => Value::num(i16::from_le_bytes([bytes[0], bytes[1]]) as f64),
            4 => Value::num(u16::from_le_bytes([bytes[0], bytes[1]]) as f64),
            5 => Value::num(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
            6 => Value::num(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
            7 => Value::num(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
            8 => Value::num(f64::from_le_bytes(bytes)),
            9 => self.make_bigint(i64::from_le_bytes(bytes) as i128),
            11 => Value::num(crate::vm::helpers_num2::f16_bits_to_f64(
                u16::from_le_bytes([bytes[0], bytes[1]]),
            )),
            _ => self.make_bigint(u64::from_le_bytes(bytes) as i128),
        }
    }

    /// Allocation-free numeric-index load using internal slots already copied
    /// by the dispatch receiver match. Backing-buffer identity, detachment and
    /// resizable-view bounds remain live and fail closed here. Inlined into
    /// the main loop's `GetIndex` arm: out of line, the call (its 32-byte view
    /// passed through memory, the prologue and epilogue) was half its cost,
    /// an eighth of a typed-array read loop. The lite loop calls it out of
    /// line ([`Vm::ta_interp_numeric_get_view_call`]).
    #[inline(always)]
    pub(crate) fn ta_interp_numeric_get_view(
        &self,
        view: TaInterpNumericView,
        i: usize,
    ) -> Option<Value> {
        let TaInterpNumericView {
            ta_idx,
            buffer,
            kind,
            byte_offset,
            stored_len,
        } = view;
        let data = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data,
            HeapObj::ArrayBuffer { .. } => return Some(Value::UNDEFINED),
            _ => return None,
        };
        // Fast path for the 99.9% fixed-length, zero-offset hot TypedArray
        // views (Float32, Uint16, Uint8, Int32, Float64) on both native and safe-sandbox WASM.
        // Check `stored_len > (data.len() >> shift)` so a view whose resizable
        // buffer shrank below `stored_len` is treated as wholly out-of-bounds.
        let shift = TA_SIZE_SHIFT[kind as usize];
        let (tail, len) = if byte_offset == 0 && self.ta_tracking.is_empty() {
            if stored_len > (data.len() >> shift) {
                return Some(Value::UNDEFINED);
            }
            (&data[..], stored_len)
        } else {
            let Some(tail) = data.get(byte_offset..) else {
                return Some(Value::UNDEFINED);
            };
            let avail_elems = tail.len() >> shift;
            let len = if self.ta_tracking.is_empty() || !self.ta_tracking.contains(&ta_idx) {
                if stored_len > avail_elems {
                    return Some(Value::UNDEFINED);
                }
                stored_len
            } else {
                avail_elems
            };
            (tail, len)
        };
        if i >= len {
            return Some(Value::UNDEFINED);
        }
        let off = i << shift;
        // Each kind reads its fixed width (a proved load on native, single
        // slice check on safe-sandbox) and integer kinds box directly as Int.
        Some(match kind {
            4 => Value::int(u16::from_le_bytes(ta_bytes_proved(tail, off)?) as i32),
            1 | 2 => Value::int(ta_bytes_proved::<1>(tail, off)?[0] as i32),
            5 => Value::int(i32::from_le_bytes(ta_bytes_proved(tail, off)?)),
            0 => Value::int(ta_bytes_proved::<1>(tail, off)?[0] as i8 as i32),
            3 => Value::int(i16::from_le_bytes(ta_bytes_proved(tail, off)?) as i32),
            6 => {
                let u = u32::from_le_bytes(ta_bytes_proved(tail, off)?);
                match i32::try_from(u) {
                    Ok(n) => Value::int(n),
                    Err(_) => Value::num(u as f64),
                }
            }
            7 => Value::num(f32::from_le_bytes(ta_bytes_proved(tail, off)?) as f64),
            8 => Value::num(f64::from_le_bytes(ta_bytes_proved(tail, off)?)),
            11 => Value::num(crate::vm::helpers_num2::f16_bits_to_f64(u16::from_le_bytes(
                ta_bytes_proved(tail, off)?,
            ))),
            _ => return None,
        })
    }

    /// Bump [`Vm::ab_detach_epoch`] (never landing on 0) so any cached raw
    /// `TypedArray` data pointer in the interpreter is invalidated on detach
    /// or GC. No-op in `meter-only` / `safe-sandbox` builds.
    #[inline(always)]
    pub(crate) fn bump_ab_detach_epoch(&mut self) {
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            let next = self.ab_detach_epoch.wrapping_add(1);
            self.ab_detach_epoch = if next == 0 { 1 } else { next };
        }
    }

    /// Out-of-line typed-array numeric read for the lite loop: passes `(ta_idx, i)`
    /// in two registers, and populates [`Vm::ta_read_cache`] for fixed-length,
    /// non-resizable, non-shared views (`Float32`, `Float64`, `Uint16`, `Uint8`,
    /// `Uint8Clamped`, `Int32`, `Int16`, `Int8`, any `byte_offset`) so subsequent
    /// reads hit inline in `run_lite_in` without leaving the loop.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(never)]
    pub(crate) fn ta_interp_numeric_get_idx(&mut self, ta_idx: u32, i: usize) -> Option<Value> {
        let HeapObj::TypedArray {
            buffer,
            kind,
            byte_offset,
            length,
        } = self.heap.get(ta_idx)
        else {
            return None;
        };
        let (buf, knd, boff, len) = (*buffer, *kind, *byte_offset, *length);
        if native::TA_KINDS[knd as usize].2 {
            return None;
        }
        if matches!(knd, 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8)
            && (self.ta_tracking.is_empty() || !self.ta_tracking.contains(&ta_idx))
            && (self.ab_max.is_empty() || !self.ab_max.contains_key(&buf))
            && (self.shared_buffers.is_empty() || !self.shared_buffers.contains(&buf))
        {
            let writable = self.immutable_buffers.is_empty() || !self.immutable_buffers.contains(&buf);
            if let HeapObj::ArrayBuffer {
                data,
                detached: false,
            } = self.heap.get_mut(buf)
            {
                let shift = TA_SIZE_SHIFT[knd as usize];
                if boff <= data.len() && len <= ((data.len() - boff) >> shift) {
                    // SAFETY: `boff <= data.len()` and `len << shift <= data.len() - boff`.
                    let ptr = unsafe { data.as_mut_ptr().add(boff) };
                    let slot = super::TaReadSlot {
                        ptr,
                        len,
                        ta_idx,
                        epoch: self.ab_detach_epoch,
                        kind: knd,
                        writable,
                    };
                    self.ta_read_cache[super::ta_read_cache_slot(ta_idx)] = slot;
                    if i >= len {
                        return Some(Value::UNDEFINED);
                    }
                    // SAFETY: `slot` was just populated for this epoch and `i < len`.
                    return Some(unsafe { slot.read_in_bounds(i) });
                }
            }
        }
        let view = TaInterpNumericView::from_matched_non_bigint(ta_idx, buf, knd, boff, len);
        self.ta_interp_numeric_get_view(view, i)
    }

    /// Primitive-number twin of [`Vm::ta_element_set`] using dispatch-validated
    /// internal slots. The caller has also excluded immutable buffers. Numeric
    /// conversion cannot execute JS, so encoding before the live bounds check
    /// preserves TypedArraySetElement's coerce-before-valid-index order.
    ///
    /// Takes the Number as its `Value` so an integer stores without the round
    /// trip through `f64` and `to_uint_modular` (`ta_encode_int`), and writes
    /// the element at its fixed width, where the slice copy of a runtime width
    /// was a `memcpy` call per element. Out of line: the dispatch loop's
    /// `SetIndex` arm calls it, and inlined there it slowed every interpreted
    /// call by a few percent.
    #[inline(never)]
    pub(crate) fn ta_interp_numeric_set_view(
        &mut self,
        view: TaInterpNumericView,
        i: usize,
        number: Value,
    ) -> bool {
        // A fixed-length view (any not in `ta_tracking`) in this small
        // frame; the general form, out of line, cost every store its
        // register saves.
        if (self.ta_tracking.is_empty() || !self.ta_tracking.contains(&view.ta_idx)) && ta_direct_store_enabled() {
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            if matches!(view.kind, 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8)
                && (self.ab_max.is_empty() || !self.ab_max.contains_key(&view.buffer))
                && (self.shared_buffers.is_empty() || !self.shared_buffers.contains(&view.buffer))
            {
                let cache_slot = super::ta_read_cache_slot(view.ta_idx);
                let cur = self.ta_read_cache[cache_slot];
                if cur.ta_idx != view.ta_idx || cur.epoch != self.ab_detach_epoch {
                    if let HeapObj::ArrayBuffer {
                        data,
                        detached: false,
                    } = self.heap.get_mut(view.buffer)
                    {
                        let shift = TA_SIZE_SHIFT[view.kind as usize];
                        if view.byte_offset <= data.len()
                            && view.stored_len <= ((data.len() - view.byte_offset) >> shift)
                        {
                            // SAFETY: caller excluded immutable buffers, and bounds fit `data`.
                            let ptr = unsafe { data.as_mut_ptr().add(view.byte_offset) };
                            self.ta_read_cache[cache_slot] = super::TaReadSlot {
                                ptr,
                                len: view.stored_len,
                                ta_idx: view.ta_idx,
                                epoch: self.ab_detach_epoch,
                                kind: view.kind,
                                writable: true,
                            };
                        }
                    }
                }
            }
            return self.ta_interp_numeric_set_fixed(
                view.buffer,
                view.kind,
                view.byte_offset,
                view.stored_len,
                i,
                number,
            );
        }
        self.ta_interp_numeric_set_general(view, i, number)
    }

    /// [`Vm::ta_interp_numeric_set_view`] for any view: a length-tracking
    /// one's length follows its buffer.
    #[cold]
    #[inline(never)]
    fn ta_interp_numeric_set_general(&mut self, view: TaInterpNumericView, i: usize, number: Value) -> bool {
        let TaInterpNumericView {
            ta_idx,
            buffer,
            kind,
            byte_offset,
            stored_len,
        } = view;
        let tracking = !self.ta_tracking.is_empty() && self.ta_tracking.contains(&ta_idx);
        let size = native::TA_KINDS[kind as usize].1;
        let bytes = if number.is_int() {
            ta_encode_int(kind, number.as_int())
        } else {
            ta_encode(kind, number.as_f64())
        };
        let data = match self.heap.get_mut(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data,
            // A detached view's numeric element write is the specified no-op
            // after value coercion (already completed above).
            HeapObj::ArrayBuffer { .. } => return true,
            _ => return false,
        };
        let len = if tracking {
            if byte_offset > data.len() {
                return true;
            }
            (data.len() - byte_offset) / size
        } else {
            if byte_offset
                .checked_add(match stored_len.checked_mul(size) {
                    Some(bytes) => bytes,
                    None => return true,
                })
                .is_none_or(|end| end > data.len())
            {
                return true;
            }
            stored_len
        };
        if i >= len {
            return true;
        }
        let off = byte_offset + i * size;
        match size {
            1 => data[off] = bytes[0],
            2 => data[off..off + 2].copy_from_slice(&bytes[..2]),
            4 => data[off..off + 4].copy_from_slice(&bytes[..4]),
            _ => data[off..off + 8].copy_from_slice(&bytes),
        }
        true
    }

    /// [`Vm::ta_interp_numeric_set_view`] for a fixed-length view (not in
    /// `ta_tracking`): the element converted and written at its kind's width
    /// in one step. Through the general form, every store built the element
    /// as an 8-byte array behind a jump on the kind (a call for a fraction),
    /// multiplied the view's length with an overflow check and chose the
    /// width again, a third of a typed-array store loop's instructions.
    /// Same answers: a detached buffer, an index past the view or a view no
    /// longer inside its buffer is the specified no-op (`true`); anything
    /// but an ArrayBuffer declines (`false`).
    #[inline(always)]
    fn ta_interp_numeric_set_fixed(
        &mut self,
        buffer: u32,
        kind: u8,
        byte_offset: usize,
        stored_len: usize,
        i: usize,
        number: Value,
    ) -> bool {
        let data = match self.heap.get_mut(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data,
            HeapObj::ArrayBuffer { .. } => return true,
            _ => return false,
        };
        // A product past `usize` saturates and fails the bound, as the
        // general form's overflow did.
        let size = native::TA_KINDS[kind as usize].1;
        if i >= stored_len || byte_offset.saturating_add(stored_len.saturating_mul(size)) > data.len() {
            return true;
        }
        let off = byte_offset + i * size;
        // ToUint32/16/8 of a fraction: the low bits of its truncation below
        // 2^63, `to_uint_modular` above (and for NaN, which fails the test).
        #[inline(always)]
        fn low_bits(number: Value) -> u64 {
            if number.is_int() {
                number.as_int() as i64 as u64
            } else {
                let f = number.as_f64();
                if f.abs() < 9_223_372_036_854_775_808.0 {
                    (f as i64) as u64
                } else {
                    super::helpers_numeric::to_uint_modular(f, 64)
                }
            }
        }
        #[inline(always)]
        fn put<const N: usize>(data: &mut [u8], off: usize, b: [u8; N]) {
            if let Some(d) = data.get_mut(off..off + N) {
                d.copy_from_slice(&b);
            }
        }
        let num = |v: Value| if v.is_int() { v.as_int() as f64 } else { v.as_f64() };
        match kind {
            8 => put(data, off, num(number).to_le_bytes()),
            5 | 6 => put(data, off, (low_bits(number) as u32).to_le_bytes()),
            0 | 1 => put(data, off, [low_bits(number) as u8]),
            3 | 4 => put(data, off, (low_bits(number) as u16).to_le_bytes()),
            7 => {
                // An i32 rounds to f32 as its exact f64 would.
                let f = if number.is_int() { number.as_int() as f32 } else { number.as_f64() as f32 };
                put(data, off, f.to_le_bytes())
            }
            2 => {
                let b = if number.is_int() {
                    number.as_int().clamp(0, 255) as u8
                } else {
                    super::helpers_numeric::clamp_u8(number.as_f64())
                };
                put(data, off, [b])
            }
            11 => put(data, off, crate::vm::helpers_num2::f64_to_f16_bits(num(number)).to_le_bytes()),
            _ => return false,
        }
        true
    }

    /// A TypedArray element as its display string (read-only, no allocation) —
    /// for `display`/`inspect` (ToString of a TypedArray is the comma-join).
    pub(crate) fn ta_elem_string(&self, ta_idx: u32, i: usize) -> String {
        let (buffer, kind, byte_offset) = match self.heap.get(ta_idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return String::new(),
        };
        // Bound by the EFFECTIVE length: the raw stored `length` is stale for a
        // length-tracking view after its resizable buffer grows or shrinks.
        if i >= self.ta_effective_len(ta_idx).unwrap_or(0) {
            return "undefined".to_string();
        }
        let size = native::TA_KINDS[kind as usize].1;
        let data = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, .. } => data,
            _ => return String::new(),
        };
        let off = byte_offset + i * size;
        if off + size > data.len() {
            return "undefined".to_string();
        }
        let b = &data[off..off + size];
        match kind {
            0 => (b[0] as i8).to_string(),
            1 | 2 => b[0].to_string(),
            3 => i16::from_le_bytes([b[0], b[1]]).to_string(),
            4 => u16::from_le_bytes([b[0], b[1]]).to_string(),
            5 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]).to_string(),
            6 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).to_string(),
            7 => fmt_f64(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
            8 => fmt_f64(f64::from_le_bytes(b.try_into().unwrap())),
            9 => i64::from_le_bytes(b.try_into().unwrap()).to_string(),
            11 => fmt_f64(crate::vm::helpers_num2::f16_bits_to_f64(
                u16::from_le_bytes([b[0], b[1]]),
            )),
            _ => u64::from_le_bytes(b.try_into().unwrap()).to_string(),
        }
    }

    /// Write `v` to element `i` of a TypedArray (ToNumber/ToBigInt then encode per
    /// the element kind). Out-of-bounds → silent no-op (after coercion).
    /// TypedArraySetElement's COERCION only (ToBigInt / ToNumber of the value,
    /// observable, abrupt propagates) for writes whose canonical-numeric key is
    /// NOT a valid index: the spec coerces BEFORE the IsValidIntegerIndex check,
    /// so a detached/out-of-bounds/non-integer-key write still runs valueOf.
    pub(crate) fn ta_coerce_for_set(&mut self, ta_idx: u32, v: Value) -> Result<(), Thrown> {
        let kind = match self.heap.get(ta_idx) {
            HeapObj::TypedArray { kind, .. } => *kind,
            _ => return Ok(()),
        };
        if native::TA_KINDS[kind as usize].2 {
            if v.is_number() {
                return Err(Thrown::from_static(
                    "TypeError: cannot convert a Number to a BigInt typed-array element",
                ));
            }
            self.to_bigint(v)?;
        } else {
            if self.is_bigint_prim(v)
            {
                return Err(Thrown::from_static(
                    "TypeError: cannot convert a BigInt to a number",
                ));
            }
            self.to_number_strict(v)?;
        }
        Ok(())
    }

    /// Whether the TypedArray `ta_idx` views an immutable ArrayBuffer. Its
    /// numeric-key [[Set]] then returns false before any coercion, and its
    /// elements are non-writable, non-configurable data properties (the
    /// Immutable ArrayBuffer proposal's 10.4.5.1, .3 and .5); TypedArraySetElement
    /// asserts it is not.
    pub(crate) fn ta_view_immutable(&self, ta_idx: u32) -> bool {
        if self.immutable_buffers.is_empty() {
            return false;
        }
        match self.heap.get(ta_idx) {
            HeapObj::TypedArray { buffer, .. } => self.immutable_buffers.contains(buffer),
            _ => false,
        }
    }

    pub(crate) fn ta_element_set(&mut self, ta_idx: u32, i: usize, v: Value) -> Result<(), Thrown> {
        let (buffer, kind, byte_offset) = match self.heap.get(ta_idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return Ok(()),
        };
        let size = native::TA_KINDS[kind as usize].1;
        let is_bigint = native::TA_KINDS[kind as usize].2;
        // Coerce BEFORE borrowing the buffer mutably (coercion can run user code).
        let bytes: [u8; 8] = if is_bigint {
            // A BigInt TypedArray element set uses ToBigInt (strict): a Number is a
            // TypeError (unlike the lenient `BigInt(5)` constructor coercion that
            // `to_bigint` implements). undefined/null/Symbol already throw in
            // `to_bigint`; only BigInt/Boolean/String are accepted here.
            if v.is_number() {
                return Err(Thrown::from_static(
                    "TypeError: cannot convert a Number to a BigInt typed-array element",
                ));
            }
            // NumericToRawBytes: wrap to the low 64 bits, two's complement
            // (exact for any magnitude — a Big-tier value wraps correctly).
            let n = self.to_bigint(v)?;
            n.to_u64_wrap().to_le_bytes()
        } else {
            // ToNumber(BigInt) throws in SetTypedArrayElement (the engine's
            // to_number is deliberately lenient on BigInt for comparisons).
            if self.is_bigint_prim(v)
            {
                return Err(Thrown::from_static(
                    "TypeError: cannot convert a BigInt to a number",
                ));
            }
            // ToNumber(value) per SetTypedArrayElement: an object element runs
            // valueOf/@@toPrimitive (which a test may use to resize/detach the buffer
            // — re-checked below) and a Symbol/abrupt completion propagates.
            let f = self.to_number_strict(v)?;
            ta_encode(kind, f)
        };
        // Re-check bounds after coercion (a valueOf could have resized the buffer).
        if i >= self.ta_effective_len(ta_idx).unwrap_or(0) {
            return Ok(());
        }
        if let HeapObj::ArrayBuffer { data, detached } = self.heap.get_mut(buffer) {
            if *detached {
                return Ok(());
            }
            let off = byte_offset + i * size;
            if off + size <= data.len() {
                data[off..off + size].copy_from_slice(&bytes[..size]);
            }
        }
        Ok(())
    }

    /// [`Vm::ta_snapshot`] of a non-BigInt view as the Numbers its Values
    /// hold (`Value::num(x).as_f64()`, so a NaN is the canonical one and -0
    /// stays -0), each element decoded as [`Vm::ta_element_get`] decodes it,
    /// with the view resolved once; an element past the end reads as that
    /// call's `undefined` does, NaN.
    pub(crate) fn ta_read_numbers(&mut self, ta_idx: u32) -> Vec<f64> {
        let len = self.ta_len_kind(ta_idx).0;
        let (buffer, kind, byte_offset) = match self.heap.get(ta_idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return vec![f64::NAN; len],
        };
        debug_assert!(!native::TA_KINDS[kind as usize].2, "a BigInt view holds BigInts");
        let size = native::TA_KINDS[kind as usize].1;
        let eff = self.ta_effective_len(ta_idx).unwrap_or(0);
        let data: &[u8] = match self.heap.get(buffer) {
            HeapObj::ArrayBuffer { data, detached } if !*detached => data,
            _ => &[],
        };
        (0..len)
            .map(|i| {
                let off = byte_offset + i * size;
                if i >= eff || off + size > data.len() {
                    return f64::NAN;
                }
                let b = &data[off..off + size];
                let x = match kind {
                    0 => b[0] as i8 as f64,
                    1 | 2 => b[0] as f64,
                    3 => i16::from_le_bytes([b[0], b[1]]) as f64,
                    4 => u16::from_le_bytes([b[0], b[1]]) as f64,
                    5 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                    6 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                    7 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                    8 => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
                    11 => crate::vm::helpers_num2::f16_bits_to_f64(u16::from_le_bytes([b[0], b[1]])),
                    _ => f64::NAN,
                };
                Value::num(x).as_f64()
            })
            .collect()
    }

    /// [`Vm::ta_element_set`] of a run of Numbers into elements `start..` of a
    /// non-BigInt view, for a caller whose values are already coerced: no
    /// user code runs between the stores, so the view, its effective length
    /// and the buffer's state are read once, and each value is encoded and
    /// stored exactly as the per-element call stores it (an element past the
    /// end is skipped, as there). `fill` and a cross-kind `set` stored every
    /// element through that call, resolving the view each time.
    pub(crate) fn ta_store_numbers(&mut self, ta_idx: u32, start: usize, values: impl Iterator<Item = f64>) {
        let (buffer, kind, byte_offset) = match self.heap.get(ta_idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return,
        };
        debug_assert!(!native::TA_KINDS[kind as usize].2, "a BigInt view stores BigInts");
        let size = native::TA_KINDS[kind as usize].1;
        let len = self.ta_effective_len(ta_idx).unwrap_or(0);
        let HeapObj::ArrayBuffer { data, detached } = self.heap.get_mut(buffer) else {
            return;
        };
        if *detached {
            return;
        }
        for (k, f) in values.enumerate() {
            let i = start + k;
            let off = byte_offset + i * size;
            if i >= len || off + size > data.len() {
                break;
            }
            data[off..off + size].copy_from_slice(&ta_encode(kind, f)[..size]);
        }
    }

    /// Constant-value fill for `TypedArray.prototype.fill` (non-BigInt views):
    /// encodes `f` once and uses `memset` (`slice.fill`) for zero / single-byte
    /// patterns, avoiding per-element `ta_encode` + bounds checks.
    pub(crate) fn ta_fill_number(&mut self, ta_idx: u32, start: usize, end: usize, f: f64) {
        if start >= end {
            return;
        }
        let (buffer, kind, byte_offset) = match self.heap.get(ta_idx) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => (*buffer, *kind, *byte_offset),
            _ => return,
        };
        debug_assert!(!native::TA_KINDS[kind as usize].2, "a BigInt view stores BigInts");
        let size = native::TA_KINDS[kind as usize].1;
        let len = self.ta_effective_len(ta_idx).unwrap_or(0);
        let hi = end.min(len);
        if start >= hi {
            return;
        }
        let HeapObj::ArrayBuffer { data, detached } = self.heap.get_mut(buffer) else {
            return;
        };
        if *detached {
            return;
        }
        let b_start = byte_offset + start * size;
        let b_end = (byte_offset + hi * size).min(data.len());
        if b_start >= b_end {
            return;
        }
        let slice = &mut data[b_start..b_end];
        let enc = ta_encode(kind, f);
        let pat = &enc[..size];
        if size == 1 || pat.iter().all(|&b| b == pat[0]) {
            slice.fill(pat[0]);
        } else {
            for chunk in slice.chunks_exact_mut(size) {
                chunk.copy_from_slice(pat);
            }
        }
    }

    /// The ArrayBuffer/SharedArrayBuffer constructor's observable argument
    /// coercions, split from allocation so the ctor can run them BEFORE
    /// OrdinaryCreateFromConstructor reads newTarget.prototype: ToIndex(length)
    /// (undefined/NaN -> 0, fractional truncates, negative/huge -> RangeError,
    /// objects run ToPrimitive with abrupt propagation), then the options bag's
    /// maxByteLength (ToIndex, must be >= length).
    pub(crate) fn validate_array_buffer_args(
        &mut self,
        args: &[Value],
    ) -> Result<(usize, Option<usize>), Thrown> {
        let n = self.to_index(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        let mut max_byte_length: Option<usize> = None;
        if let Some(&opt) = args.get(1) {
            if self.is_object_value(opt) {
                let mbl = self.get_prop(opt, "maxByteLength")?;
                if mbl != Value::UNDEFINED {
                    let m = self.to_index(mbl)?;
                    if m > MAX_ARRAY_BUFFER_LEN as usize {
                        return Err(Thrown::from_static("RangeError: invalid maxByteLength"));
                    }
                    if m < n {
                        return Err(Thrown::from_static("RangeError: maxByteLength < byteLength"));
                    }
                    max_byte_length = Some(m);
                }
            }
        }
        Ok((n, max_byte_length))
    }

    /// Validate an Atomics receiver/index: the receiver must be an INTEGER
    /// TypedArray (not Uint8Clamped/Float32/Float64), and the index in
    /// `[0, length)`. Returns `(ta_heap_index, element_index, kind)`.
    /// ValidateIntegerTypedArray + ValidateAtomicAccess. The type/kind/shared checks
    /// happen BEFORE the index is coerced (so a poisoned-valueOf index on a wrong
    /// array type throws the spec TypeError, not the index error). `waitable` ⇒ the
    /// view must be Int32Array/BigInt64Array (wait/waitAsync/notify); `needs_shared`
    /// ⇒ its buffer must be a SharedArrayBuffer (wait).
    #[cfg(not(feature = "wasm-single-agent"))]
    pub(crate) fn atomic_validate(
        &mut self,
        ta: Value,
        idx: Value,
        waitable: bool,
        needs_shared: bool,
        is_write: bool,
        revalidate: bool,
    ) -> Result<(u32, usize, u8), Thrown> {
        let ti = match ta.is_heap().then(|| self.heap.get(ta.heap_index())) {
            Some(HeapObj::TypedArray { kind, .. }) => {
                if waitable {
                    if !matches!(*kind, 5 | 9) {
                        return Err(Thrown::from_static(
                            "TypeError: Atomics operation requires an Int32Array or BigInt64Array",
                        ));
                    }
                } else if matches!(*kind, 2 | 7 | 8 | 11) {
                    // Uint8Clamped(2), Float32(7), Float64(8), Float16(11) are not integer types.
                    return Err(Thrown::from_static(
                        "TypeError: Atomics operation requires an integer TypedArray",
                    ));
                }
                ta.heap_index()
            }
            _ => {
                return Err(Thrown::from_static(
                    "TypeError: Atomics operation called on a non-TypedArray",
                ))
            }
        };
        // ValidateTypedArray: a DETACHED backing buffer is a TypeError, raised
        // BEFORE any index/value coercion (their valueOf must not run).
        {
            let buffer = match self.heap.get(ti) {
                HeapObj::TypedArray { buffer, .. } => *buffer,
                _ => 0,
            };
            if matches!(
                self.heap.get(buffer),
                HeapObj::ArrayBuffer { detached: true, .. }
            ) {
                return Err(Thrown::from_static(
                    "TypeError: Cannot perform Atomics operation on a detached ArrayBuffer",
                ));
            }
        }
        if needs_shared {
            let shared = matches!(self.heap.get(ti),
                HeapObj::TypedArray { buffer, .. } if self.shared_buffers.contains(buffer));
            if !shared {
                return Err(Thrown::from_static(
                    "TypeError: Atomics.wait/waitAsync requires a SharedArrayBuffer",
                ));
            }
        }
        // ValidateTypedArray step 4: a ~write~ access on an immutable-buffer-backed
        // view is a TypeError, raised BEFORE the index/value are coerced.
        if is_write {
            let buffer = match self.heap.get(ti) {
                HeapObj::TypedArray { buffer, .. } => *buffer,
                _ => 0,
            };
            if self.immutable_buffers.contains(&buffer) {
                return Err(Thrown::from_static(
                    "TypeError: Cannot perform an Atomics write on an immutable ArrayBuffer",
                ));
            }
        }
        let kind = match self.heap.get(ti) {
            HeapObj::TypedArray { kind, .. } => *kind,
            _ => 0,
        };
        // ValidateAtomicAccess: the length is snapshotted BEFORE
        // ToIndex(requestIndex) — the index coercion may grow/shrink/detach a
        // resizable buffer, and the bounds check uses the PRE-coercion length.
        let len = self.ta_effective_len(ti).unwrap_or(0);
        // ToIndex: RangeError on a negative index, TypeError on Symbol/BigInt.
        let i = self.to_index(idx)?;
        if i >= len {
            return Err(Thrown::from_static("RangeError: Atomics index out of bounds"));
        }
        // `load` revalidates here, after its only coercion (the index); the
        // writing operations do it in atomics_op, after converting their
        // value(s). wait/waitAsync/notify never touch the buffer afterward.
        if revalidate {
            self.atomic_revalidate(ti, i)?;
        }
        Ok((ti, i, kind))
    }

    /// RevalidateAtomicAccess: a coercion that ran after ValidateAtomicAccess
    /// may have detached the buffer or resized it. A detached buffer or an
    /// out-of-bounds view is a TypeError; an element no longer inside the view
    /// is a RangeError. (The spec compares the byte index with the buffer's
    /// length; comparing whole elements also refuses an element the buffer
    /// now cuts in two.)
    #[cfg(not(feature = "wasm-single-agent"))]
    fn atomic_revalidate(&self, ti: u32, i: usize) -> Result<(), Thrown> {
        match self.ta_effective_len(ti) {
            None => Err(Thrown::from_static(
                "TypeError: Cannot perform Atomics operation on a detached or out-of-bounds TypedArray",
            )),
            Some(len) if i >= len => Err(Thrown::from_static("RangeError: Atomics index out of bounds")),
            Some(_) => Ok(()),
        }
    }

    /// The (buffer heap idx, byte address) a wait/notify on `(ta, index)`
    /// keys its waiter-list entry by.
    #[cfg(not(feature = "wasm-single-agent"))]
    fn ta_wait_addr(&self, ti: u32, i: usize) -> (u32, usize) {
        match self.heap.get(ti) {
            HeapObj::TypedArray {
                buffer,
                kind,
                byte_offset,
                ..
            } => {
                let size = native::TA_KINDS[*kind as usize].1 as usize;
                (*buffer, byte_offset + i * size)
            }
            _ => (ti, i),
        }
    }

    /// Execute an `Atomics.<op>` call. Single-threaded, so read-modify-write ops
    /// are plain (non-contended); `wait` never blocks (no notifier → "timed-out")
    /// and `notify` reports 0 woken.
    #[cfg(not(feature = "wasm-single-agent"))]
    pub(crate) fn atomics_op(&mut self, op: &str, args: &[Value]) -> Result<Value, Thrown> {
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let a1 = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let a2 = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        // Operations that take no TypedArray receiver.
        if op == "isLockFree" {
            let n = self.to_integer_or_zero(a0)?;
            return Ok(Value::bool(matches!(n, 1 | 2 | 4 | 8)));
        }
        if op == "pause" {
            // iterationNumber must be undefined or an INTEGRAL Number.
            if a0 != Value::UNDEFINED {
                let bad = !a0.is_number() || {
                    let f = a0.as_f64();
                    f.is_nan() || f.is_infinite() || f.fract() != 0.0
                };
                if bad {
                    return Err(Thrown::from_static(
                        "TypeError: Atomics.pause iterationNumber must be an integral Number",
                    ));
                }
            }
            return Ok(Value::UNDEFINED);
        }
        let waitable = matches!(op, "wait" | "waitAsync" | "notify");
        let needs_shared = matches!(op, "wait" | "waitAsync");
        let is_write = matches!(
            op,
            "store" | "add" | "sub" | "and" | "or" | "xor" | "exchange" | "compareExchange"
        );
        let (ti, i, kind) =
            self.atomic_validate(a0, a1, waitable, needs_shared, is_write, op == "load")?;
        let is_bigint = native::TA_KINDS[kind as usize].2;
        // waitAsync(ta, index, value, timeout) -> { async, value }. value differs
        // -> {async:false, value:"not-equal"}; matches with timeout 0 ->
        // {async:false, value:"timed-out"}; matches with a positive timeout ->
        // {async:true, value:<pending promise>}, registered BOTH in the global
        // waiter registry (any agent's notify can wake it through this Vm's
        // mailbox) and in the local `async_waiters` (deadline bookkeeping).
        if op == "waitAsync" {
            if !matches!(kind, 5 | 9) {
                return Err(Thrown::from_static(
                    "TypeError: Atomics.waitAsync requires an Int32Array or BigInt64Array",
                ));
            }
            let cur = self.ta_element_get(ti, i);
            let (expected, eq) = if is_bigint {
                // ToBigInt64(value): wrap to i64 (kind 9 is the only BigInt kind here).
                let e = self.to_bigint(a2)?.to_i64_wrap() as i128;
                (e, e == self.to_bigint(cur)?.to_i64_wrap() as i128)
            } else {
                let e = self.to_integer_or_zero(a2)? as i128;
                (e, e == (cur.as_f64() as i64) as i128)
            };
            // ToNumber(timeout): NaN/absent -> +Infinity; clamp to >= 0.
            let t_raw = self.to_number_strict(args.get(3).copied().unwrap_or(Value::UNDEFINED))?;
            let timeout = if t_raw.is_nan() {
                f64::INFINITY
            } else {
                t_raw.max(0.0)
            };
            let (buf, addr) = self.ta_wait_addr(ti, i);
            let mem = match self.heap.get(buf) {
                HeapObj::ArrayBuffer { data, .. } => data.shared().cloned(),
                _ => None,
            };
            let (is_async, value) = if let Some(mem) = mem {
                // Truly-shared storage: decide under the registry lock — the
                // element is RE-loaded there (SeqCst), making the check
                // atomic against a racing notify on another thread.
                let key = (std::sync::Arc::as_ptr(&mem) as usize, addr);
                match agents::register_async_waiter(key, timeout, &self.mailbox, || {
                    sab_atomic_op(&mem, kind, addr, "load", 0, 0) as i128 == expected
                }) {
                    agents::AsyncWaitDecision::NotEqual => {
                        (false, self.alloc_str("not-equal".to_string()))
                    }
                    agents::AsyncWaitDecision::TimedOut => {
                        (false, self.alloc_str("timed-out".to_string()))
                    }
                    agents::AsyncWaitDecision::Registered(id) => {
                        let p = self.alloc_promise();
                        self.async_waiters.push((
                            buf,
                            addr,
                            p,
                            agents::finite_deadline(timeout),
                            id,
                        ));
                        (true, Value::heap(p))
                    }
                }
            } else if !eq {
                // Non-shared storage (defensive — atomic_validate required a
                // SAB): single agent, no registry; id 0 = never registered,
                // so its deadline always resolves "timed-out".
                (false, self.alloc_str("not-equal".to_string()))
            } else if timeout == 0.0 {
                (false, self.alloc_str("timed-out".to_string()))
            } else {
                let p = self.alloc_promise();
                self.async_waiters
                    .push((buf, addr, p, agents::finite_deadline(timeout), 0));
                (true, Value::heap(p))
            };
            let mut m = crate::heap::ObjMap::new();
            let attr = crate::heap::PropAttr {
                writable: true,
                enumerable: true,
                configurable: true,
                accessor: false,
                setter: Value::UNDEFINED,
            };
            m.define("async", Value::bool(is_async), attr);
            m.define("value", value, attr);
            let obj = self.heap.alloc(HeapObj::Object(Box::new(m)));
            if self.obj_proto != 0 {
                self.proto_of.insert(obj, Value::heap(self.obj_proto));
            }
            return Ok(Value::heap(obj));
        }
        // wait/notify: the Int32Array/BigInt64Array + SharedArrayBuffer checks
        // already ran in atomic_validate (before the index coercion).
        if op == "wait" || op == "notify" {
            if op == "wait" {
                let cur = self.ta_element_get(ti, i);
                let (expected, eq) = if is_bigint {
                    // ToBigInt64(value): wrap to i64 (kind 9 only).
                    let e = self.to_bigint(a2)?.to_i64_wrap() as i128;
                    (e, e == self.to_bigint(cur)?.to_i64_wrap() as i128)
                } else {
                    let e = self.to_integer_or_zero(a2)? as i128;
                    (e, e == (cur.as_f64() as i64) as i128)
                };
                // ToNumber(timeout) runs next (DoWait step 6) — a Symbol is a
                // TypeError, a poisoned valueOf throws.
                let t_raw =
                    self.to_number_strict(args.get(3).copied().unwrap_or(Value::UNDEFINED))?;
                // DoWait step: a sync wait in an agent that cannot suspend is a
                // TypeError — AFTER the value/timeout coercions, per spec order.
                if !self.can_block {
                    return Err(Thrown::from_static(
                        "TypeError: Atomics.wait cannot suspend in this agent",
                    ));
                }
                // NaN timeout -> +Infinity; clamp to >= 0.
                let timeout = if t_raw.is_nan() {
                    f64::INFINITY
                } else {
                    t_raw.max(0.0)
                };
                let (buf, addr) = self.ta_wait_addr(ti, i);
                let mem = match self.heap.get(buf) {
                    HeapObj::ArrayBuffer { data, .. } => data.shared().cloned(),
                    _ => None,
                };
                // Truly-shared storage: REALLY suspend this agent, FIFO-
                // registered so another agent's notify can wake it. The
                // element is re-loaded (SeqCst) under the registry lock.
                if let Some(mem) = mem {
                    let key = (std::sync::Arc::as_ptr(&mem) as usize, addr);
                    let outcome = agents::sync_wait(key, timeout, || {
                        sab_atomic_op(&mem, kind, addr, "load", 0, 0) as i128 == expected
                    });
                    let s = match outcome {
                        agents::WaitOutcome::NotEqual => "not-equal",
                        agents::WaitOutcome::TimedOut => "timed-out",
                        agents::WaitOutcome::Ok => "ok",
                    };
                    return Ok(self.alloc_str(s.to_string()));
                }
                // Non-shared storage (defensive — atomic_validate required a
                // SAB): single agent, no notifier — an equal value "blocks"
                // for zero time.
                return Ok(self.alloc_str(if eq { "timed-out" } else { "not-equal" }.to_string()));
            }
            // notify(ta, index, count): ToIntegerOrInfinity(count) runs (so a Symbol /
            // throwing valueOf is observed, after the index coercion). Wake up to
            // `count` waiters registered on this (memory, address) FIFO.
            let count = if a2 == Value::UNDEFINED {
                f64::INFINITY
            } else {
                let n = self.to_number_strict(a2)?;
                if n.is_nan() {
                    0.0
                } else {
                    n.trunc().max(0.0)
                }
            };
            let (buf, addr) = self.ta_wait_addr(ti, i);
            let mem = match self.heap.get(buf) {
                HeapObj::ArrayBuffer { data, .. } => data.shared().cloned(),
                _ => None,
            };
            // Truly-shared: pop from the global registry — blocked sync waits
            // on any thread wake there, a remote Vm's waitAsync is delivered
            // through its mailbox, and THIS Vm's own waitAsync entries come
            // back as ids to resolve "ok" in place.
            if let Some(mem) = mem {
                let key = (std::sync::Arc::as_ptr(&mem) as usize, addr);
                let (woken, own) = agents::notify_waiters(key, count, &self.mailbox);
                if !own.is_empty() {
                    let mut to_wake: Vec<u32> = Vec::new();
                    self.async_waiters.retain(|&(_, _, p, _, id)| {
                        if own.contains(&id) {
                            to_wake.push(p);
                            false
                        } else {
                            true
                        }
                    });
                    for p in to_wake {
                        let v = self.alloc_str("ok".to_string());
                        self.resolve(p, v);
                    }
                }
                return Ok(Value::num(woken));
            }
            // Non-shared buffer: no cross-agent waiter can exist (and none of
            // this Vm's either — waitAsync requires a SAB); reports 0 woken.
            let mut woken = 0.0;
            let mut to_wake: Vec<u32> = Vec::new();
            self.async_waiters.retain(|&(b, a, p, _, _)| {
                if woken < count && b == buf && a == addr {
                    to_wake.push(p);
                    woken += 1.0;
                    false
                } else {
                    true
                }
            });
            for p in to_wake {
                let v = self.alloc_str("ok".to_string());
                self.resolve(p, v);
            }
            return Ok(Value::num(woken));
        }
        // load / store / read-modify-write. (Immutable-buffer writes already threw in
        // atomic_validate, before any coercion.) An element backed by a SHARED
        // (SAB) buffer is accessed with REAL atomic instructions (SeqCst) at its
        // byte address, so worker-agent threads observe the op atomically; a
        // Local buffer keeps the plain single-threaded path. The Arc + offset
        // stay valid across the value coercions below (shared storage never
        // moves), and the observable coercion order is identical on both paths.
        let elem_size = native::TA_KINDS[kind as usize].1;
        let sab_target: Option<(std::sync::Arc<crate::heap::SharedMem>, usize)> = match self
            .heap
            .get(ti)
        {
            HeapObj::TypedArray {
                buffer,
                byte_offset,
                ..
            } => {
                let off = byte_offset + i * elem_size;
                match self.heap.get(*buffer) {
                    HeapObj::ArrayBuffer { data, .. } => data.shared().map(|m| (m.clone(), off)),
                    _ => None,
                }
            }
            _ => None,
        };
        if is_bigint {
            let v_b = if op == "load" {
                BigVal::Small(0)
            } else {
                self.to_bigint(a2)?
            };
            let repl_b = if op == "compareExchange" {
                Some(self.to_bigint(args.get(3).copied().unwrap_or(Value::UNDEFINED))?)
            } else {
                None
            };
            // RevalidateAtomicAccess, after every value conversion: a valueOf
            // may have detached or shrunk the buffer.
            if op != "load" {
                self.atomic_revalidate(ti, i)?;
            }
            // NumericToRawBytes: the memory op uses the value wrapped to 64
            // bits (exact for any magnitude, incl. the Big tier); `store`
            // still RETURNS the unwrapped ToBigInt value.
            let v64 = v_b.to_i64_wrap();
            if let Some((mem, off)) = sab_target {
                if off + elem_size <= mem.capacity() {
                    let repl = repl_b.as_ref().map_or(0, |r| r.to_i64_wrap());
                    let old = sab_atomic_op(&mem, kind, off, op, v64, repl);
                    let old_b: i128 = if kind == 9 {
                        old as i128
                    } else {
                        (old as u64) as i128
                    };
                    return Ok(if op == "store" {
                        self.make_bigint_val(v_b)
                    } else {
                        self.make_bigint(old_b)
                    });
                }
            }
            let cur = self.ta_element_get(ti, i);
            // The element value always fits i64/u64, so this is exact.
            let old = self.to_bigint(cur)?.to_i128_sat();
            match op {
                "load" => Ok(self.make_bigint(old)),
                "store" => {
                    let nv = self.make_bigint_val(v_b.clone());
                    self.ta_element_set(ti, i, nv)?;
                    Ok(self.make_bigint_val(v_b))
                }
                "compareExchange" => {
                    let repl = repl_b.unwrap_or(BigVal::Small(0));
                    // NumericToRawBytes: the EXPECTED value compares as the
                    // element type (BigInt64 wraps to i64, BigUint64 to u64).
                    let expected = if kind == 9 {
                        v64 as i128
                    } else {
                        (v64 as u64) as i128
                    };
                    if old == expected {
                        let nv = self.make_bigint_val(repl);
                        self.ta_element_set(ti, i, nv)?;
                    }
                    Ok(self.make_bigint(old))
                }
                _ => {
                    // Mod-2^64 arithmetic: the wrapped operand is equivalent
                    // (ta_element_set wraps the result to the element type).
                    let v_in = v64 as i128;
                    let new = match op {
                        "add" => old.wrapping_add(v_in),
                        "sub" => old.wrapping_sub(v_in),
                        "and" => old & v_in,
                        "or" => old | v_in,
                        "xor" => old ^ v_in,
                        "exchange" => v_in,
                        _ => old,
                    };
                    let nv = self.make_bigint(new);
                    self.ta_element_set(ti, i, nv)?;
                    Ok(self.make_bigint(old))
                }
            }
        } else {
            let v_in = if op == "load" {
                0
            } else {
                self.to_integer_or_zero(a2)?
            };
            let repl = if op == "compareExchange" {
                self.to_integer_or_zero(args.get(3).copied().unwrap_or(Value::UNDEFINED))?
            } else {
                0
            };
            // RevalidateAtomicAccess, after every value conversion.
            if op != "load" {
                self.atomic_revalidate(ti, i)?;
            }
            if let Some((mem, off)) = sab_target {
                if off + elem_size <= mem.capacity() {
                    let old = sab_atomic_op(&mem, kind, off, op, v_in, repl);
                    // The operand wraps to the element type inside the memory
                    // op (NumericToRawBytes); `store` still RETURNS the
                    // unwrapped ToIntegerOrInfinity value.
                    return Ok(if op == "store" {
                        Value::num(v_in as f64)
                    } else {
                        Value::num(old as f64)
                    });
                }
            }
            let cur = self.ta_element_get(ti, i);
            let old_i = cur.as_f64() as i64;
            match op {
                "load" => Ok(cur),
                "store" => {
                    self.ta_element_set(ti, i, Value::num(v_in as f64))?;
                    Ok(Value::num(v_in as f64))
                }
                "compareExchange" => {
                    // NumericToRawBytes: the EXPECTED value wraps to the
                    // element type before comparing (123456789 on an
                    // Int16Array compares as -13035).
                    let expected = match kind {
                        0 => v_in as i8 as i64,
                        1 | 2 => v_in as u8 as i64,
                        3 => v_in as i16 as i64,
                        4 => v_in as u16 as i64,
                        5 => v_in as i32 as i64,
                        6 => v_in as u32 as i64,
                        _ => v_in,
                    };
                    if old_i == expected {
                        self.ta_element_set(ti, i, Value::num(repl as f64))?;
                    }
                    Ok(cur)
                }
                _ => {
                    let new_i = match op {
                        "add" => old_i.wrapping_add(v_in),
                        "sub" => old_i.wrapping_sub(v_in),
                        "and" => old_i & v_in,
                        "or" => old_i | v_in,
                        "xor" => old_i ^ v_in,
                        "exchange" => v_in,
                        _ => old_i,
                    };
                    self.ta_element_set(ti, i, Value::num(new_i as f64))?;
                    Ok(cur)
                }
            }
        }
    }

    /// `new <TA>(length | buffer[,off[,len]] | typedArray | array/iterable)`.
    pub(crate) fn build_typed_array(&mut self, kind: u8, args: &[Value]) -> Result<Value, Thrown> {
        let size = native::TA_KINDS[kind as usize].1;
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        // new TA(buffer, byteOffset?, length?)
        if let Some(buf) = self.as_array_buffer(a0) {
            // byteOffset/length are ToIndex: a negative or out-of-range value is a
            // RangeError (a bare `as usize` would silently saturate -1 to 0).
            let byte_offset = match args.get(1) {
                Some(&v) if v != Value::UNDEFINED => self.to_index_u64(v)?,
                _ => 0,
            };
            // InitializeTypedArrayFromArrayBuffer order: the offset-alignment
            // RangeError precedes the length coercion, and the detached-buffer
            // TypeError (the buffer may have been detached at entry, or by a
            // ToIndex valueOf above) precedes the byte-length RangeErrors --
            // detaching clears the data, which would otherwise mask it.
            // The alignment is of the EXACT offset: a 32-bit `usize` saturates
            // 2^32 to 2^32-1, which is misaligned for every element size > 1.
            if byte_offset % size as u64 != 0 {
                return Err(Thrown::from_static(
                    "RangeError: invalid TypedArray length/offset",
                ));
            }
            // Past `usize` it can only fail the bounds checks below.
            let byte_offset = usize::try_from(byte_offset).unwrap_or(usize::MAX);
            let explicit: Option<usize> = match args.get(2) {
                Some(&v) if v != Value::UNDEFINED => Some(self.to_index(v)?),
                _ => None,
            };
            if matches!(
                self.heap.get(buf),
                HeapObj::ArrayBuffer { detached: true, .. }
            ) {
                return Err(Thrown::from_static(
                    "TypeError: Cannot construct a TypedArray on a detached ArrayBuffer",
                ));
            }
            let buf_len = self.array_buffer_len(buf);
            // A length-tracking view: no explicit length on a resizable buffer.
            let tracking = explicit.is_none() && self.ab_max.contains_key(&buf);
            let length = match explicit {
                Some(l) => l,
                None => {
                    // A length-tracking view FLOORS over the buffer (its length
                    // follows resizes), so only a fixed auto-length view requires
                    // the remaining bytes to divide evenly.
                    if buf_len < byte_offset || (!tracking && (buf_len - byte_offset) % size != 0) {
                        return Err(Thrown::from_static(
                            "RangeError: byte length not a multiple of element size",
                        ));
                    }
                    (buf_len - byte_offset) / size
                }
            };
            let end = length
                .checked_mul(size)
                .and_then(|n| byte_offset.checked_add(n))
                .ok_or_else(|| Thrown::from_static("RangeError: invalid TypedArray length/offset"))?;
            if end > buf_len {
                return Err(Thrown::from_static(
                    "RangeError: invalid TypedArray length/offset",
                ));
            }
            let ta = self.alloc_typed_array(buf, kind, byte_offset, length);
            if tracking {
                self.ta_tracking.insert(ta.heap_index());
            }
            return Ok(ta);
        }
        // new TA(typedArray) / new TA(array | iterable | array-like) → copy
        // element-by-element. Only an OBJECT first argument takes this path; a
        // primitive (Symbol/BigInt/string/number) is a LENGTH argument →
        // ToIndex (a Symbol/BigInt throws TypeError) below.
        if self.is_object_value(a0) && !a0.is_uninitialized() {
            if let Some(src) = self.as_typed_array(a0) {
                return self.typed_array_from_view(kind, src);
            }
            return self.with_host_roots(&[a0], |vm| vm.typed_array_from_object(kind, a0));
        }
        self.typed_array_with_length(kind, a0)
    }

    /// `new <TA>(typedArray)` (InitializeTypedArrayFromTypedArray). A source
    /// whose elements have the bits the target would store is copied as bytes,
    /// as the specification clones the buffer of a same-type source: through
    /// an f64 `Value` a NaN lost its payload. Any other pair converts each
    /// Number once. No user code runs here.
    fn typed_array_from_view(&mut self, kind: u8, src: u32) -> Result<Value, Thrown> {
        let (src_buf, src_kind, src_off) = match self.heap.get(src) {
            HeapObj::TypedArray { buffer, kind, byte_offset, .. } => (*buffer, *kind, *byte_offset),
            _ => return Ok(Value::UNDEFINED),
        };
        // A BigInt<->Number content-type mismatch is a TypeError, and the
        // source length is its EFFECTIVE length (a detached/out-of-bounds
        // view rejects; a length-tracking view follows its buffer).
        if native::TA_KINDS[src_kind as usize].2 != native::TA_KINDS[kind as usize].2 {
            return Err(Thrown::from_static(
                "TypeError: Cannot construct a TypedArray from a source of a different content type",
            ));
        }
        let len = self.ta_effective_len(src).ok_or_else(|| {
            Thrown::from_static(
                "TypeError: Cannot construct a TypedArray from an out-of-bounds or detached source",
            )
        })?;
        self.preflight_native_iteration_work(len as u64)?;
        let size = native::TA_KINDS[kind as usize].1;
        // The integer conversions wrap, so between two kinds of one width they
        // keep the bits — but a negative Int8 clamps to 0 in a Uint8Clamped.
        let same_bits = src_kind == kind
            || matches!(
                (src_kind, kind),
                (0..=2, 0 | 1) | (1, 2) | (3 | 4, 3 | 4) | (5 | 6, 5 | 6) | (9 | 10, 9 | 10)
            );
        if same_bits {
            let buf = self.copy_local_array_buffer(src_buf, src_off, len * size)?;
            return Ok(self.alloc_typed_array(buf, kind, 0, len));
        }
        let buf = self.alloc_array_buffer(len * size)?;
        let ta = self.alloc_typed_array(buf, kind, 0, len);
        let numbers = self.ta_read_numbers(src);
        self.ta_store_numbers(ta.heap_index(), 0, numbers.into_iter());
        Ok(ta)
    }

    /// `new <TA>(iterable | array-like)`. Element getters and conversions run
    /// guest code that can collect, so the new view and the values not stored
    /// yet stay on the host-root stack; the caller's [`Vm::with_host_roots`]
    /// scope releases them.
    fn typed_array_from_object(&mut self, kind: u8, source: Value) -> Result<Value, Thrown> {
        let size = native::TA_KINDS[kind as usize].1;
        // A built-in iterable whose iteration is unobservable is read as it
        // stands. Otherwise `@@iterator` is read ONCE: a callable one is
        // iterated, a defined non-callable one is a TypeError, and without one
        // the source is ARRAY-LIKE (InitializeTypedArrayFromArrayLike: read
        // ToLength(`length`), then indices 0..length).
        let listed = if self.builtin_iter_fast(source, true) {
            Some(self.iterate_to_vec(source)?)
        } else {
            let method = self.get_prop(source, "@@iterator")?;
            if method.is_nullish() {
                None
            } else if self.is_callable(method) {
                self.push_host_root(method);
                Some(self.iterate_with_method(source, method)?)
            } else {
                return Err(Thrown::from_static(
                    "TypeError: object is not iterable ([Symbol.iterator] is not a function)",
                ));
            }
        };
        if let Some(values) = listed {
            let len = values.len();
            let numbers = !native::TA_KINDS[kind as usize].2 && values.iter().all(|v| v.is_number());
            if !numbers {
                self.reserve_host_roots(values.len() + 1)?;
                for &v in &values {
                    self.push_host_root(v);
                }
            }
            let buf = self.alloc_array_buffer(len * size)?;
            let ta = self.alloc_typed_array(buf, kind, 0, len);
            if numbers {
                self.ta_store_numbers(
                    ta.heap_index(),
                    0,
                    values.into_iter().map(|v| v.as_number_f64()),
                );
                return Ok(ta);
            }
            self.push_host_root(ta);
            for (i, v) in values.into_iter().enumerate() {
                self.ta_element_set(ta.heap_index(), i, v)?;
            }
            return Ok(ta);
        }
        let lenv = self.get_prop(source, "length")?;
        let nf = self.to_number_strict(lenv)?;
        let n = if nf.is_nan() || nf <= 0.0 {
            0
        } else if nf > (MAX_ARRAY_BUFFER_LEN / size as i64) as f64 {
            return Err(Thrown::from_static(
                "RangeError: typed array length exceeds the maximum",
            ));
        } else {
            nf as usize
        };
        self.preflight_native_iteration_work(n as u64)?;
        // The view exists before the first element is read, and each element
        // is converted before the next is read.
        let buf = self.alloc_array_buffer(n * size)?;
        let ta = self.alloc_typed_array(buf, kind, 0, n);
        self.push_host_root(ta);
        for i in 0..n {
            let v = self.get_index(source, Value::int(i as i32))?;
            self.ta_element_set(ta.heap_index(), i, v)?;
        }
        Ok(ta)
    }

    /// Primitive length form: validate the element count before multiplication
    /// and use the same budgeted allocation for direct and derived constructors.
    pub(crate) fn typed_array_with_length(&mut self, kind: u8, arg: Value) -> Result<Value, Thrown> {
        let length = self.to_index(arg)?;
        let size = native::TA_KINDS[kind as usize].1;
        if length > MAX_ARRAY_BUFFER_LEN as usize / size {
            return Err(Thrown::from_static(
                "RangeError: typed array length exceeds the maximum",
            ));
        }
        let buf = self.alloc_array_buffer(length * size)?;
        Ok(self.alloc_typed_array(buf, kind, 0, length))
    }

    /// ta_rel_index with strict ToNumber (BigInt/Symbol -> TypeError): resolve a
    /// relative start/end argument against `len` with the negative-from-end clamp.
    pub(crate) fn ta_rel_index_strict(
        &mut self,
        v: Value,
        default: usize,
        len: usize,
    ) -> Result<usize, Thrown> {
        if v == Value::UNDEFINED {
            return Ok(default);
        }
        let n = self.to_number_strict(v)?;
        let n = if n.is_nan() { 0.0 } else { n.trunc() };
        Ok(if n < 0.0 {
            ((len as f64) + n).max(0.0) as usize
        } else {
            (n as usize).min(len)
        })
    }

    /// `new DataView(buffer, byteOffset?, byteLength?)`. A derived constructor
    /// already has a rooted instance slot for its view.
    pub(crate) fn build_data_view(
        &mut self,
        args: &[Value],
        subclass: Option<u32>,
    ) -> Result<Value, Thrown> {
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let buf = self
            .as_array_buffer(a0)
            .ok_or_else(|| Thrown::from_static("TypeError: DataView requires an ArrayBuffer"))?;
        let byte_offset = match args.get(1) {
            Some(&v) if v != Value::UNDEFINED => self.to_index(v)?,
            _ => 0,
        };
        // ToIndex(byteOffset) precedes the detached check (its valueOf runs
        // exactly once, and may itself detach), which precedes the bounds checks.
        if matches!(
            self.heap.get(buf),
            HeapObj::ArrayBuffer { detached: true, .. }
        ) {
            return Err(Thrown::from_static(
                "TypeError: Cannot construct a DataView on a detached ArrayBuffer",
            ));
        }
        let buf_len = self.array_buffer_len(buf);
        if byte_offset > buf_len {
            return Err(Thrown::from_static("RangeError: invalid DataView offset"));
        }
        let auto_length = matches!(args.get(2), None | Some(&Value::UNDEFINED));
        let byte_length = if auto_length {
            buf_len.saturating_sub(byte_offset)
        } else {
            self.to_index(args[2])?
        };
        // Against the room left (`byte_offset <= buf_len` above), not as a
        // sum: on a 32-bit host `1 + (2^32 - 1)` wrapped to 0 and built a
        // 4 GB view of an 8-byte buffer.
        if byte_length > buf_len - byte_offset {
            return Err(Thrown::from_static("RangeError: invalid DataView offset/length"));
        }
        let view = HeapObj::DataView {
            buffer: buf,
            // Only a default view can use guarded intrinsic methods. A
            // subclass gets the old slot version, retired by heap.replace.
            pristine_version: subclass.map_or(0, |idx| self.heap.version_of(idx)),
            byte_offset,
            byte_length,
        };
        let idx = if let Some(idx) = subclass {
            self.heap.replace(idx, view);
            idx
        } else {
            let idx = self.heap.alloc(view);
            if self.dataview_proto != 0 {
                self.proto_of.insert(idx, Value::heap(self.dataview_proto));
            }
            let born = self.heap.version_of(idx);
            if let HeapObj::DataView { pristine_version, .. } = self.heap.get_mut(idx) {
                *pristine_version = born;
            }
            idx
        };
        // An auto-length DataView (no explicit byteLength) over a resizable /
        // growable buffer tracks the buffer's current size (byteLength follows it,
        // and byteLength/byteOffset throw once the offset is out of bounds).
        if auto_length && self.ab_max.contains_key(&buf) {
            self.dv_tracking.insert(idx);
        }
        Ok(Value::heap(idx))
    }

    /// Permanently invalidate a DataView's default-construction proof under the
    /// heap version's existing practical no-wrap contract. Stamp first, then
    /// bump: the live version differs immediately and cannot equal the token
    /// again without 2^32 mutations of this one object.
    pub(crate) fn invalidate_dataview_pristine(&mut self, view_idx: u32) {
        let current = self.heap.version_of(view_idx);
        let stamped = if let HeapObj::DataView {
            pristine_version, ..
        } = self.heap.get_mut(view_idx)
        {
            *pristine_version = current;
            true
        } else {
            false
        };
        if stamped {
            self.heap.bump_version(view_idx);
        }
    }
}

/// One `Atomics.<op>` data access on a truly-shared (SAB-backed) element,
/// performed with REAL atomic instructions (SeqCst everywhere) so concurrent
/// agent threads observe it atomically. `off` is the element's absolute byte
/// offset within `mem`; it is element-size aligned (a TypedArray's
/// `byteOffset` is element-aligned by construction and the SharedMem base is
/// 8-byte aligned). `v`/`repl` are the already-coerced operand(s) — they wrap
/// to the element type here, per NumericToRawBytes. Returns the OLD element
/// value (current value for `load`), sign/zero-extended to `i64` per the
/// element kind; the `store` return is unused (callers return the input).
#[cfg(not(feature = "safe-sandbox"))]
#[cfg(not(feature = "wasm-single-agent"))]
fn sab_atomic_op(
    mem: &crate::heap::SharedMem,
    kind: u8,
    off: usize,
    op: &str,
    v: i64,
    repl: i64,
) -> i64 {
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::atomic::*;
    macro_rules! go {
        ($aty:ty, $ity:ty) => {{
            // SAFETY: `off + size <= capacity` (caller-checked), the pointer is
            // element-aligned (see fn doc), and the allocation is fixed for the
            // life of the Arc — so this reference is valid; concurrent access
            // from other agent threads is exactly what the atomic type permits.
            let a = unsafe { &*(mem.base_ptr().add(off) as *const $aty) };
            let vv = v as $ity;
            let old: $ity = match op {
                "load" => a.load(SeqCst),
                "store" => {
                    a.store(vv, SeqCst);
                    vv
                }
                "add" => a.fetch_add(vv, SeqCst),
                "sub" => a.fetch_sub(vv, SeqCst),
                "and" => a.fetch_and(vv, SeqCst),
                "or" => a.fetch_or(vv, SeqCst),
                "xor" => a.fetch_xor(vv, SeqCst),
                "exchange" => a.swap(vv, SeqCst),
                "compareExchange" => match a.compare_exchange(vv, repl as $ity, SeqCst, SeqCst) {
                    Ok(o) | Err(o) => o,
                },
                _ => a.load(SeqCst),
            };
            old as i64
        }};
    }
    match kind {
        0 => go!(AtomicI8, i8),
        // Kind 2 (Uint8Clamped) never reaches Atomics (rejected in validation).
        1 | 2 => go!(AtomicU8, u8),
        3 => go!(AtomicI16, i16),
        4 => go!(AtomicU16, u16),
        5 => go!(AtomicI32, i32),
        6 => go!(AtomicU32, u32),
        9 => go!(AtomicI64, i64),
        _ => go!(AtomicU64, u64),
    }
}

#[cfg(feature = "safe-sandbox")]
#[cfg(not(feature = "wasm-single-agent"))]
fn sab_atomic_op(
    _mem: &crate::heap::SharedMem,
    _kind: u8,
    _off: usize,
    _op: &str,
    _v: i64,
    _repl: i64,
) -> i64 {
    // SharedArrayBuffer and Atomics are absent from the hardened realm. This
    // keeps internal exhaustive call paths type-correct without exposing raw
    // shared-memory operations to untrusted code.
    0
}

/// Pure-Rust interpreter superinstruction descriptor for counted `Float32Array`
/// / `Float64Array` MAC (`sum += a[base1 + i] * b[base2 + i]`) and SAXPY
/// (`out[base1 + i] += src[base2 + i] * scale`) loops.
///
/// 100% safe Rust — accelerates both native `ZIPP_NOJIT=1` (`loop_tier` +
/// `dispatch_body`) and SoftN browser WASM (`safe-sandbox,wasm-lite`) with
/// zero runtime codegen and bit-exact left-to-right IEEE-754 `f64` arithmetic.
#[cfg(not(feature = "meter-only"))]
#[derive(Clone, Copy)]
pub(crate) struct InterpTaLoop {
    pub(crate) head_ip: u32,
    pub(crate) exit_ip: u32,
    pub(crate) kind: InterpTaLoopKind,
}

#[cfg(not(feature = "meter-only"))]
#[derive(Clone, Copy)]
pub(crate) enum InterpTaLoopKind {
    Mac {
        col: u16,
        cols: u16,
        sum: u16,
        arr1: u16,
        base1: Option<u16>,
        idx1: Option<u16>,
        v1: u16,
        arr2: u16,
        base2: Option<u16>,
        idx2: Option<u16>,
        v2: u16,
        prod: u16,
    },
    Saxpy {
        k: u16,
        width: u16,
        out_obj: u16,
        out_base: Option<u16>,
        out_idx: Option<u16>,
        out_tpk: Option<u16>,
        cur_out: u16,
        prop_obj: Option<(u16, u32, u16)>,
        src_obj: u16,
        src_base: Option<u16>,
        src_idx: Option<u16>,
        v_src: u16,
        scale: u16,
        prod: u16,
        new_out: u16,
    },
    GbdtTree {
        tree: u16,
        trees: u16,
        internal: u16,
        leaf_count: u16,
        row: u16,
        sum: u16,
        split_arr: u16,
        feat_ta: u16,
        thr_arr: u16,
        leaves_arr: u16,
    },
}

#[cfg(not(feature = "meter-only"))]
fn collect_jump_targets(code: &[Instr]) -> Vec<bool> {
    let mut is_target = vec![false; code.len()];
    let mut mark = |t: u32| {
        if let Some(slot) = is_target.get_mut(t as usize) {
            *slot = true;
        }
    };
    for i in code {
        match *i {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. }
            | Instr::JumpFinally { target, .. }
            | Instr::PushFinally { target, .. }
            | Instr::FuseAddIntJump { target, .. }
            | Instr::FuseIntCmpJump { target, .. }
            | Instr::FuseGlobalCmpJump { target, .. }
            | Instr::FuseGlobalIntCmpJump { target, .. }
            | Instr::FuseGlobalIncJump { target, .. }
            | Instr::FuseEqJump { target, .. }
            | Instr::FuseIntEqJump { target, .. }
            | Instr::FuseIntNeJump { target, .. }
            | Instr::FuseConstEqJump { target, .. }
            | Instr::FuseTypeOfJump { target, .. }
            | Instr::FuseNotJump { target, .. }
            | Instr::FuseNullJump { target, .. } => mark(target),
            Instr::PushHandler { catch_target, .. } => mark(catch_target),
            Instr::FuseIntSwitch { .. } | Instr::FuseStrSwitch { .. } => {
                // Conservatively mark everything if a switch exists; functions
                // with switches won't have jump targets inside tight MAC/SAXPY
                // bodies unless targeted, so fall back cleanly on switch tables.
                is_target.fill(true);
                return is_target;
            }
            _ => {}
        }
    }
    is_target
}

#[cfg(not(feature = "meter-only"))]
fn match_interp_ta_mac(code: &[Instr], ip: usize, is_target: &[bool]) -> Option<InterpTaLoop> {
    let Instr::JumpIfNotLt { a: col, b: cols, target: exit_target } = *code.get(ip)? else {
        return None;
    };
    let exit_ip = exit_target as usize;
    if exit_ip < ip + 6 || exit_ip > ip + 10 || exit_ip > code.len() || col == cols {
        return None;
    }
    let loop_end = exit_ip - 1;
    if !matches!(code[loop_end], Instr::Jump { target } if target as usize == ip) {
        return None;
    }
    if is_target[(ip + 1)..=loop_end].iter().any(|&b| b) {
        return None;
    }
    let mut cur = ip + 1;
    let mut base1 = None;
    let mut idx1 = None;
    let mut key1 = col;
    if let Instr::Add { dst, a, b } = *code.get(cur)? {
        if a == col && b != col {
            base1 = Some(b);
            idx1 = Some(dst);
            key1 = dst;
            cur += 1;
        } else if b == col && a != col {
            base1 = Some(a);
            idx1 = Some(dst);
            key1 = dst;
            cur += 1;
        }
    }
    let Instr::GetIndex { dst: v1, obj: arr1, key: gk1 } = *code.get(cur)? else {
        return None;
    };
    if gk1 != key1 {
        return None;
    }
    cur += 1;

    let mut base2 = None;
    let mut idx2 = None;
    let mut key2 = col;
    if let Instr::Add { dst, a, b } = *code.get(cur)? {
        if a == col && b != col {
            base2 = Some(b);
            idx2 = Some(dst);
            key2 = dst;
            cur += 1;
        } else if b == col && a != col {
            base2 = Some(a);
            idx2 = Some(dst);
            key2 = dst;
            cur += 1;
        }
    }
    let Instr::GetIndex { dst: v2, obj: arr2, key: gk2 } = *code.get(cur)? else {
        return None;
    };
    if gk2 != key2 {
        return None;
    }
    cur += 1;

    let Instr::Mul { dst: prod, a: ma, b: mb } = *code.get(cur)? else {
        return None;
    };
    if !((ma == v1 && mb == v2) || (ma == v2 && mb == v1)) {
        return None;
    }
    cur += 1;

    let Instr::Add { dst: sum, a: aa, b: ab } = *code.get(cur)? else {
        return None;
    };
    if !((aa == sum && ab == prod) || (ab == sum && aa == prod)) {
        return None;
    }
    cur += 1;

    let Instr::AddInt { dst: ci_dst, a: ci_a, imm: 1, .. } = *code.get(cur)? else {
        return None;
    };
    if ci_dst != col || ci_a != col || cur + 1 != loop_end {
        return None;
    }
    // Verify no scratch register clobbers a loop-invariant input or live operand.
    let inv = |r: u16| {
        r == col
            || r == cols
            || r == sum
            || r == arr1
            || r == arr2
            || base1 == Some(r)
            || base2 == Some(r)
    };
    if sum == col
        || sum == cols
        || sum == arr1
        || sum == arr2
        || base1 == Some(sum)
        || base2 == Some(sum)
        || base1 == Some(col)
        || base2 == Some(col)
        || arr1 == col
        || arr2 == col
    {
        return None;
    }
    if idx1.is_some_and(inv)
        || inv(v1)
        || idx2.is_some_and(|r| inv(r) || r == v1)
        || inv(v2)
        || v2 == v1
        || inv(prod)
    {
        return None;
    }
    Some(InterpTaLoop {
        head_ip: ip as u32,
        exit_ip: exit_target,
        kind: InterpTaLoopKind::Mac {
            col,
            cols,
            sum,
            arr1,
            base1,
            idx1,
            v1,
            arr2,
            base2,
            idx2,
            v2,
            prod,
        },
    })
}

#[cfg(not(feature = "meter-only"))]
fn match_interp_ta_saxpy(
    code: &[Instr],
    string_constants: &[String],
    ip: usize,
    is_target: &[bool],
) -> Option<InterpTaLoop> {
    let Instr::JumpIfNotLt { a: k, b: width, target: exit_target } = *code.get(ip)? else {
        return None;
    };
    let exit_ip = exit_target as usize;
    if exit_ip < ip + 8 || exit_ip > ip + 15 || exit_ip > code.len() || k == width {
        return None;
    }
    let loop_end = exit_ip - 1;
    if !matches!(code[loop_end], Instr::Jump { target } if target as usize == ip) {
        return None;
    }
    if is_target[(ip + 1)..=loop_end].iter().any(|&b| b) {
        return None;
    }
    let mut cur = ip + 1;
    let mut out_base = None;
    let mut out_idx = None;
    let mut out_key = k;
    if let Instr::Add { dst, a, b } = *code.get(cur)? {
        if a == k && b != k {
            out_base = Some(b);
            out_idx = Some(dst);
            out_key = dst;
            cur += 1;
        } else if b == k && a != k {
            out_base = Some(a);
            out_idx = Some(dst);
            out_key = dst;
            cur += 1;
        }
    }
    let mut out_tpk = None;
    let mut tpk_obj = None;
    if let Instr::ToPropKey { dst, obj, src } = *code.get(cur)? {
        if src == out_key {
            out_tpk = Some(dst);
            tpk_obj = Some(obj);
            out_key = dst;
            cur += 1;
        }
    }
    let Instr::GetIndex { dst: cur_out, obj: out_obj, key: gk_out } = *code.get(cur)? else {
        return None;
    };
    if gk_out != out_key || tpk_obj.is_some_and(|o| o != out_obj) {
        return None;
    }
    cur += 1;

    let mut prop_obj = None;
    if let Instr::GetProp { dst, obj, name } = *code.get(cur)? {
        let key_str = string_constants.get(name as usize)?;
        if !is_private_key(key_str) {
            prop_obj = Some((obj, name, dst));
            cur += 1;
        }
    }

    let mut src_base = None;
    let mut src_idx = None;
    let mut src_key = k;
    if let Instr::Add { dst, a, b } = *code.get(cur)? {
        if a == k && b != k {
            src_base = Some(b);
            src_idx = Some(dst);
            src_key = dst;
            cur += 1;
        } else if b == k && a != k {
            src_base = Some(a);
            src_idx = Some(dst);
            src_key = dst;
            cur += 1;
        }
    }
    let Instr::GetIndex { dst: v_src, obj: src_obj, key: gk_src } = *code.get(cur)? else {
        return None;
    };
    if gk_src != src_key {
        return None;
    }
    if let Some((_, _, pdst)) = prop_obj {
        if src_obj != pdst {
            return None;
        }
    }
    cur += 1;

    let Instr::Mul { dst: prod, a: ma, b: mb } = *code.get(cur)? else {
        return None;
    };
    let scale = if ma == v_src && mb != v_src {
        mb
    } else if mb == v_src && ma != v_src {
        ma
    } else {
        return None;
    };
    cur += 1;

    let Instr::Add { dst: new_out, a: aa, b: ab } = *code.get(cur)? else {
        return None;
    };
    if !((aa == cur_out && ab == prod) || (ab == cur_out && aa == prod)) {
        return None;
    }
    cur += 1;

    let Instr::SetIndex { obj: s_obj, key: s_key, val: s_val } = *code.get(cur)? else {
        return None;
    };
    if s_obj != out_obj || s_key != out_key || s_val != new_out {
        return None;
    }
    cur += 1;

    let Instr::AddInt { dst: ci_dst, a: ci_a, imm: 1, .. } = *code.get(cur)? else {
        return None;
    };
    if ci_dst != k || ci_a != k || cur + 1 != loop_end {
        return None;
    }

    let inv = |r: u16| {
        r == k
            || r == width
            || r == out_obj
            || r == scale
            || out_base == Some(r)
            || src_base == Some(r)
            || prop_obj.is_some_and(|(po, _, _)| r == po)
            || (prop_obj.is_none() && r == src_obj)
    };
    if out_obj == k || scale == k || out_base == Some(k) || src_base == Some(k) {
        return None;
    }
    if out_idx.is_some_and(inv)
        || out_tpk.is_some_and(inv)
        || inv(cur_out)
        || prop_obj.is_some_and(|(_, _, pdst)| inv(pdst) || pdst == out_key || pdst == cur_out)
        || src_idx.is_some_and(|r| inv(r) || r == out_key || r == cur_out || prop_obj.is_some_and(|(_, _, pd)| r == pd))
        || inv(v_src)
        || v_src == out_key
        || v_src == cur_out
        || inv(prod)
        || prod == out_key
        || prod == cur_out
        || inv(new_out)
        || new_out == out_key
    {
        return None;
    }
    Some(InterpTaLoop {
        head_ip: ip as u32,
        exit_ip: exit_target,
        kind: InterpTaLoopKind::Saxpy {
            k,
            width,
            out_obj,
            out_base,
            out_idx,
            out_tpk,
            cur_out,
            prop_obj,
            src_obj,
            src_base,
            src_idx,
            v_src,
            scale,
            prod,
            new_out,
        },
    })
}

/// Conservative forward CFG liveness check: returns `true` iff register `reg`
/// is guaranteed to be overwritten before any read along every path starting at
/// `start_ip` (up to `code.len()`).
#[cfg(not(feature = "meter-only"))]
fn reg_dead_at(code: &[Instr], start_ip: usize, reg: u16) -> bool {
    let mut visited = vec![false; code.len()];
    let mut work = vec![start_ip];
    while let Some(mut cur) = work.pop() {
        while cur < code.len() {
            if visited[cur] {
                break;
            }
            visited[cur] = true;
            let ins = code[cur];
            // Check reads before writes for common opcodes; conservatively
            // return false on any instruction whose register use isn't listed.
            match ins {
                Instr::Return { src } => {
                    if src == reg {
                        return false;
                    }
                    break;
                }
                Instr::ReturnUndefined => break,
                Instr::LoadInt { dst, .. }
                | Instr::LoadConst { dst, .. }
                | Instr::LoadBool { dst, .. }
                | Instr::LoadNull { dst }
                | Instr::LoadUndefined { dst }
                | Instr::LoadGlobal { dst, .. }
                | Instr::UpvalGet { dst, .. } => {
                    if dst == reg {
                        break;
                    }
                    cur += 1;
                }
                Instr::Move { dst, src }
                | Instr::Neg { dst, a: src }
                | Instr::Not { dst, a: src }
                | Instr::BitNot { dst, a: src }
                | Instr::AddInt { dst, a: src, .. }
                | Instr::TypeOf { dst, a: src }
                | Instr::TypeOfIs { dst, a: src, .. }
                | Instr::GetProp { dst, obj: src, .. } => {
                    if src == reg {
                        return false;
                    }
                    if dst == reg {
                        break;
                    }
                    cur += 1;
                }
                Instr::Add { dst, a, b }
                | Instr::Sub { dst, a, b }
                | Instr::Mul { dst, a, b }
                | Instr::Div { dst, a, b }
                | Instr::Mod { dst, a, b }
                | Instr::Bitwise { dst, a, b, .. }
                | Instr::Lt { dst, a, b }
                | Instr::Le { dst, a, b }
                | Instr::Gt { dst, a, b }
                | Instr::Ge { dst, a, b }
                | Instr::Eq { dst, a, b }
                | Instr::Ne { dst, a, b }
                | Instr::LooseEq { dst, a, b }
                | Instr::LooseNe { dst, a, b }
                | Instr::GetIndex { dst, obj: a, key: b } => {
                    if a == reg || b == reg {
                        return false;
                    }
                    if dst == reg {
                        break;
                    }
                    cur += 1;
                }
                Instr::SetIndex { obj, key, val } => {
                    if obj == reg || key == reg || val == reg {
                        return false;
                    }
                    cur += 1;
                }
                Instr::SetProp { obj, val, .. } => {
                    if obj == reg || val == reg {
                        return false;
                    }
                    cur += 1;
                }
                Instr::Jump { target } => {
                    cur = target as usize;
                }
                Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
                    if cond == reg {
                        return false;
                    }
                    work.push(target as usize);
                    cur += 1;
                }
                Instr::JumpIfNotLt { a, b, target } | Instr::JumpIfNotLe { a, b, target } => {
                    if a == reg || b == reg {
                        return false;
                    }
                    work.push(target as usize);
                    cur += 1;
                }
                Instr::MathOp {
                    dst,
                    callee,
                    this_v,
                    arg_base,
                    argc,
                    ..
                } => {
                    if callee == reg
                        || this_v == reg
                        || (reg >= arg_base && reg < arg_base.saturating_add(argc))
                    {
                        return false;
                    }
                    if dst == reg {
                        break;
                    }
                    cur += 1;
                }
                _ => return false,
            }
        }
    }
    true
}

#[cfg(not(feature = "meter-only"))]
fn match_interp_gbdt_tree(code: &[Instr], ip: usize, is_target: &[bool]) -> Option<InterpTaLoop> {
    let exit_ip = ip + 30;
    if exit_ip > code.len() {
        return None;
    }
    let Instr::JumpIfNotLt { a: tree, b: trees, target: exit_target } = code[ip] else {
        return None;
    };
    if exit_target as usize != exit_ip {
        return None;
    }
    let loop_end = ip + 29;
    let Instr::Mul { dst: offset, a: ma, b: mb } = code[ip + 1] else { return None };
    let internal = if ma == tree { mb } else if mb == tree { ma } else { return None };
    let Instr::LoadInt { dst: node, val: 0 } = code[ip + 2] else { return None };
    let Instr::JumpIfNotLt { a: na, b: nb, target: inner_exit } = code[ip + 3] else { return None };
    if na != node || nb != internal || inner_exit as usize != ip + 23 { return None; }
    let Instr::Add { dst: idx1, a: a1, b: b1 } = code[ip + 4] else { return None };
    if !((a1 == offset && b1 == node) || (a1 == node && b1 == offset)) { return None; }
    let Instr::GetIndex { dst: feat_idx, obj: split_arr, key: k1 } = code[ip + 5] else { return None };
    if k1 != idx1 { return None; }
    let Instr::LoadInt { dst: z0, val: 0 } = code[ip + 6] else { return None };
    let Instr::Lt { dst: cond, a: lta, b: ltb } = code[ip + 7] else { return None };
    if lta != feat_idx || ltb != z0 { return None; }
    let Instr::JumpIfTrue { cond: jc1, target: t1 } = code[ip + 8] else { return None };
    if jc1 != cond || t1 as usize != ip + 14 { return None; }
    let Instr::Add { dst: idx2, a: a2, b: b2 } = code[ip + 9] else { return None };
    let row = if a2 == feat_idx { b2 } else if b2 == feat_idx { a2 } else { return None };
    let Instr::GetIndex { dst: feat_val, obj: feat_ta, key: k2 } = code[ip + 10] else { return None };
    if k2 != idx2 { return None; }
    let Instr::Add { dst: idx3, a: a3, b: b3 } = code[ip + 11] else { return None };
    if !((a3 == offset && b3 == node) || (a3 == node && b3 == offset)) { return None; }
    let Instr::GetIndex { dst: thr_val, obj: thr_arr, key: k3 } = code[ip + 12] else { return None };
    if k3 != idx3 { return None; }
    let Instr::Le { dst: cond2, a: lea, b: leb } = code[ip + 13] else { return None };
    if cond2 != cond || lea != feat_val || leb != thr_val { return None; }
    let Instr::JumpIfFalse { cond: jc2, target: t2 } = code[ip + 14] else { return None };
    if jc2 != cond || t2 as usize != ip + 19 { return None; }
    let Instr::LoadInt { dst: c2a, val: 2 } = code[ip + 15] else { return None };
    let Instr::Mul { dst: m2a, a: m2aa, b: m2ab } = code[ip + 16] else { return None };
    if !((m2aa == c2a && m2ab == node) || (m2ab == c2a && m2aa == node)) { return None; }
    let Instr::AddInt { dst: ad1, a: aa1, imm: 1, .. } = code[ip + 17] else { return None };
    if ad1 != node || aa1 != m2a { return None; }
    let Instr::Jump { target: j_latch } = code[ip + 18] else { return None };
    if j_latch as usize != ip + 22 { return None; }
    let Instr::LoadInt { dst: c2b, val: 2 } = code[ip + 19] else { return None };
    let Instr::Mul { dst: m2b, a: m2ba, b: m2bb } = code[ip + 20] else { return None };
    if !((m2ba == c2b && m2bb == node) || (m2bb == c2b && m2ba == node)) { return None; }
    let Instr::AddInt { dst: ad2, a: aa2, imm: 2, .. } = code[ip + 21] else { return None };
    if ad2 != node || aa2 != m2b { return None; }
    let Instr::Jump { target: j_inner } = code[ip + 22] else { return None };
    if j_inner as usize != ip + 3 { return None; }
    let Instr::Mul { dst: tlc, a: lma, b: lmb } = code[ip + 23] else { return None };
    let leaf_count = if lma == tree { lmb } else if lmb == tree { lma } else { return None };
    let Instr::Add { dst: lsum, a: lsa, b: lsb } = code[ip + 24] else { return None };
    if !((lsa == tlc && lsb == node) || (lsb == tlc && lsa == node)) { return None; }
    let Instr::Sub { dst: lidx, a: sba, b: sbb } = code[ip + 25] else { return None };
    if sba != lsum || sbb != internal { return None; }
    let Instr::GetIndex { dst: leaf_val, obj: leaves_arr, key: lk } = code[ip + 26] else { return None };
    if lk != lidx { return None; }
    let Instr::Add { dst: sum, a: suma, b: sumb } = code[ip + 27] else { return None };
    if !((suma == sum && sumb == leaf_val) || (sumb == sum && suma == leaf_val)) { return None; }
    let Instr::AddInt { dst: td, a: ta, imm: 1, .. } = code[ip + 28] else { return None };
    if td != tree || ta != tree { return None; }
    let Instr::Jump { target: j_outer } = code[ip + 29] else { return None };
    if j_outer as usize != ip { return None; }
    for j in (ip + 1)..=loop_end {
        if is_target[j] && !matches!(j - ip, 3 | 14 | 19 | 22 | 23) {
            return None;
        }
    }
    let live = [tree, trees, internal, leaf_count, row, sum, split_arr, feat_ta, thr_arr, leaves_arr];
    if tree == trees || tree == sum || trees == sum || sum == internal || sum == leaf_count || sum == row {
        return None;
    }
    let temps = [offset, node, idx1, feat_idx, z0, cond, idx2, feat_val, idx3, thr_val, c2a, m2a, c2b, m2b, tlc, lsum, lidx, leaf_val];
    for &t in &temps {
        if live.contains(&t) || !reg_dead_at(code, exit_ip, t) {
            return None;
        }
    }
    Some(InterpTaLoop {
        head_ip: ip as u32,
        exit_ip: exit_target,
        kind: InterpTaLoopKind::GbdtTree {
            tree,
            trees,
            internal,
            leaf_count,
            row,
            sum,
            split_arr,
            feat_ta,
            thr_arr,
            leaves_arr,
        },
    })
}

#[cfg(not(feature = "meter-only"))]
pub(crate) fn scan_interp_ta_loops(proto: &crate::bytecode::FuncProto) -> Box<[InterpTaLoop]> {
    let code = &proto.code;
    if code.len() < 8 {
        return Box::new([]);
    }
    let mut is_target: Option<Vec<bool>> = None;
    let mut out = Vec::new();
    for (ip, instr) in code.iter().enumerate() {
        if matches!(instr, Instr::JumpIfNotLt { .. }) {
            let targets = is_target.get_or_insert_with(|| collect_jump_targets(code));
            if let Some(m) = match_interp_ta_mac(code, ip, targets)
                .or_else(|| match_interp_ta_saxpy(code, &proto.string_constants, ip, targets))
                .or_else(|| match_interp_gbdt_tree(code, ip, targets))
            {
                out.push(m);
            }
        }
    }
    out.into_boxed_slice()
}

#[cfg(not(feature = "meter-only"))]
impl<'p> Vm<'p> {
    /// Pure-Rust TA loop descriptors for `func_id`, lazily scanned once.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn interp_ta_loops_for(&mut self, func_id: u32) -> &[InterpTaLoop] {
        let i = func_id as usize;
        if self.interp_ta_loops.get(i).and_then(Option::as_ref).is_none() {
            self.interp_ta_loops_fill(func_id);
        }
        self.interp_ta_loops[i].as_deref().unwrap_or(&[])
    }

    #[cold]
    #[inline(never)]
    fn interp_ta_loops_fill(&mut self, func_id: u32) -> &[InterpTaLoop] {
        let i = func_id as usize;
        if self.interp_ta_loops.len() <= i {
            self.interp_ta_loops.resize_with(self.funcs.len().max(i + 1), || None);
        }
        let scanned = scan_interp_ta_loops(self.func(i));
        self.interp_ta_loops[i] = Some(scanned);
        self.interp_ta_loops[i].as_deref().unwrap_or(&[])
    }

    /// Execute a verified pure-Rust TypedArray MAC/SAXPY loop at `(func_id, head_ip)`.
    /// Returns `Some(exit_ip)` when the loop completed all remaining iterations
    /// with 100% exact register and buffer state; returns `None` (mutating
    /// nothing) if any runtime guard declines.
    #[inline(always)]
    pub(crate) fn interp_ta_loop_at(&mut self, func_id: u32, base: usize, head_ip: usize) -> Option<usize> {
        let i = func_id as usize;
        let desc = match self.interp_ta_loops.get(i) {
            Some(Some(list)) => {
                if list.is_empty() {
                    return None;
                }
                *list.iter().find(|l| l.head_ip as usize == head_ip)?
            }
            _ => {
                let list = self.interp_ta_loops_fill(func_id);
                *list.iter().find(|l| l.head_ip as usize == head_ip)?
            }
        };
        self.exec_interp_ta_loop(func_id, base, desc)
    }

    #[inline(never)]
    fn exec_interp_ta_loop(&mut self, func_id: u32, base: usize, desc: InterpTaLoop) -> Option<usize> {
        match desc.kind {
            InterpTaLoopKind::Mac {
                col,
                cols,
                sum,
                arr1,
                base1,
                idx1,
                v1,
                arr2,
                base2,
                idx2,
                v2,
                prod,
            } => {
                let c_v = self.get(base, col);
                let n_v = self.get(base, cols);
                let sum_v = self.get(base, sum);
                if !c_v.is_int() || !n_v.is_int() || !sum_v.is_number() {
                    return None;
                }
                let c0 = c_v.as_int();
                let c_end = n_v.as_int();
                if c0 < 0 || c_end <= c0 {
                    return None;
                }
                let b1 = match base1 {
                    Some(r) => {
                        let v = self.get(base, r);
                        if !v.is_int() {
                            return None;
                        }
                        let bi = v.as_int();
                        if bi < 0 || bi.checked_add(c_end).is_none() {
                            return None;
                        }
                        bi as usize
                    }
                    None => 0,
                };
                let b2 = match base2 {
                    Some(r) => {
                        let v = self.get(base, r);
                        if !v.is_int() {
                            return None;
                        }
                        let bi = v.as_int();
                        if bi < 0 || bi.checked_add(c_end).is_none() {
                            return None;
                        }
                        bi as usize
                    }
                    None => 0,
                };
                let a1 = self.get(base, arr1);
                let a2 = self.get(base, arr2);
                if !a1.is_heap() || !a2.is_heap() {
                    return None;
                }
                let (i1, i2) = (a1.heap_index(), a2.heap_index());
                let (buf1, kind1, off1, slen1) = match self.heap.get(i1) {
                    HeapObj::TypedArray { buffer, kind, byte_offset, length } if *kind == 7 || *kind == 8 => {
                        (*buffer, *kind, *byte_offset, *length)
                    }
                    _ => return None,
                };
                let (buf2, kind2, off2, slen2) = match self.heap.get(i2) {
                    HeapObj::TypedArray { buffer, kind, byte_offset, length } if *kind == 7 || *kind == 8 => {
                        (*buffer, *kind, *byte_offset, *length)
                    }
                    _ => return None,
                };
                let (d1, d2) = match (self.heap.get(buf1), self.heap.get(buf2)) {
                    (
                        HeapObj::ArrayBuffer { data: d1, detached: false },
                        HeapObj::ArrayBuffer { data: d2, detached: false },
                    ) => (&d1[..], &d2[..]),
                    _ => return None,
                };
                let sh1 = TA_SIZE_SHIFT[kind1 as usize];
                let sh2 = TA_SIZE_SHIFT[kind2 as usize];
                let t1 = d1.get(off1..)?;
                let t2 = d2.get(off2..)?;
                let avail1 = t1.len() >> sh1;
                let avail2 = t2.len() >> sh2;
                let len1 = if self.ta_tracking.is_empty() || !self.ta_tracking.contains(&i1) {
                    if slen1 > avail1 {
                        return None;
                    }
                    slen1
                } else {
                    avail1
                };
                let len2 = if self.ta_tracking.is_empty() || !self.ta_tracking.contains(&i2) {
                    if slen2 > avail2 {
                        return None;
                    }
                    slen2
                } else {
                    avail2
                };
                let (start1, end1) = (b1 + c0 as usize, b1 + c_end as usize);
                let (start2, end2) = (b2 + c0 as usize, b2 + c_end as usize);
                if end1 > len1 || end2 > len2 {
                    return None;
                }
                let s1 = &t1[(start1 << sh1)..(end1 << sh1)];
                let s2 = &t2[(start2 << sh2)..(end2 << sh2)];
                let mut acc = sum_v.as_f64();
                let mut last_x = 0.0f64;
                let mut last_y = 0.0f64;
                let mut last_p = 0.0f64;
                match (kind1, kind2) {
                    (7, 7) => {
                        for (ca, cb) in s1.chunks_exact(4).zip(s2.chunks_exact(4)) {
                            let x = f32::from_le_bytes([ca[0], ca[1], ca[2], ca[3]]) as f64;
                            let y = f32::from_le_bytes([cb[0], cb[1], cb[2], cb[3]]) as f64;
                            let p = x * y;
                            acc += p;
                            last_x = x;
                            last_y = y;
                            last_p = p;
                        }
                    }
                    (8, 8) => {
                        for (ca, cb) in s1.chunks_exact(8).zip(s2.chunks_exact(8)) {
                            let x = f64::from_le_bytes([ca[0], ca[1], ca[2], ca[3], ca[4], ca[5], ca[6], ca[7]]);
                            let y = f64::from_le_bytes([cb[0], cb[1], cb[2], cb[3], cb[4], cb[5], cb[6], cb[7]]);
                            let p = x * y;
                            acc += p;
                            last_x = x;
                            last_y = y;
                            last_p = p;
                        }
                    }
                    (7, 8) => {
                        for (ca, cb) in s1.chunks_exact(4).zip(s2.chunks_exact(8)) {
                            let x = f32::from_le_bytes([ca[0], ca[1], ca[2], ca[3]]) as f64;
                            let y = f64::from_le_bytes([cb[0], cb[1], cb[2], cb[3], cb[4], cb[5], cb[6], cb[7]]);
                            let p = x * y;
                            acc += p;
                            last_x = x;
                            last_y = y;
                            last_p = p;
                        }
                    }
                    _ => {
                        for (ca, cb) in s1.chunks_exact(8).zip(s2.chunks_exact(4)) {
                            let x = f64::from_le_bytes([ca[0], ca[1], ca[2], ca[3], ca[4], ca[5], ca[6], ca[7]]);
                            let y = f32::from_le_bytes([cb[0], cb[1], cb[2], cb[3]]) as f64;
                            let p = x * y;
                            acc += p;
                            last_x = x;
                            last_y = y;
                            last_p = p;
                        }
                    }
                }
                let last_c = c_end - 1;
                if let Some(r) = idx1 {
                    self.set(base, r, Value::int((b1 as i32) + last_c));
                }
                self.set(base, v1, Value::num(last_x));
                if let Some(r) = idx2 {
                    self.set(base, r, Value::int((b2 as i32) + last_c));
                }
                self.set(base, v2, Value::num(last_y));
                self.set(base, prod, Value::num(last_p));
                self.set(base, sum, Value::num(acc));
                self.set(base, col, Value::int(c_end));
                Some(desc.exit_ip as usize)
            }
            InterpTaLoopKind::Saxpy {
                k,
                width,
                out_obj,
                out_base,
                out_idx,
                out_tpk,
                cur_out,
                prop_obj,
                src_obj,
                src_base,
                src_idx,
                v_src,
                scale,
                prod,
                new_out,
            } => {
                let k_v = self.get(base, k);
                let w_v = self.get(base, width);
                let sc_v = self.get(base, scale);
                if !k_v.is_int() || !w_v.is_int() || !sc_v.is_number() {
                    return None;
                }
                let k0 = k_v.as_int();
                let w = w_v.as_int();
                if k0 < 0 || w <= k0 {
                    return None;
                }
                let ob = match out_base {
                    Some(r) => {
                        let v = self.get(base, r);
                        if !v.is_int() {
                            return None;
                        }
                        let bi = v.as_int();
                        if bi < 0 || bi.checked_add(w).is_none() {
                            return None;
                        }
                        bi as usize
                    }
                    None => 0,
                };
                let sb = match src_base {
                    Some(r) => {
                        let v = self.get(base, r);
                        if !v.is_int() {
                            return None;
                        }
                        let bi = v.as_int();
                        if bi < 0 || bi.checked_add(w).is_none() {
                            return None;
                        }
                        bi as usize
                    }
                    None => 0,
                };
                let out_v = self.get(base, out_obj);
                if !out_v.is_heap() {
                    return None;
                }
                let src_v = if let Some((po, name, _)) = prop_obj {
                    let pv = self.get(base, po);
                    if !pv.is_heap() || !self.deferred_ns_state.is_empty() {
                        return None;
                    }
                    let pidx = pv.heap_index();
                    if !self.ic_obj_ok(pidx) {
                        return None;
                    }
                    let key_str: &'p str = self.func(func_id as usize).string_constants[name as usize].as_str();
                    match self.heap.get(pidx) {
                        HeapObj::Object(m) if !m.is_ctor && m.class.is_none() => {
                            let pos = m.pos(key_str)?;
                            if m.is_accessor_at(pos) {
                                return None;
                            }
                            m.val_at(pos)
                        }
                        _ => return None,
                    }
                } else {
                    self.get(base, src_obj)
                };
                if !src_v.is_heap() {
                    return None;
                }
                let (oi, si) = (out_v.heap_index(), src_v.heap_index());
                let (obuf, okind, ooff, oslen) = match self.heap.get(oi) {
                    HeapObj::TypedArray { buffer, kind, byte_offset, length } if *kind == 7 || *kind == 8 => {
                        (*buffer, *kind, *byte_offset, *length)
                    }
                    _ => return None,
                };
                if !self.immutable_buffers.is_empty() && self.immutable_buffers.contains(&obuf) {
                    return None;
                }
                let (sbuf, skind, soff, sslen) = match self.heap.get(si) {
                    HeapObj::TypedArray { buffer, kind, byte_offset, length } if *kind == 7 || *kind == 8 => {
                        (*buffer, *kind, *byte_offset, *length)
                    }
                    _ => return None,
                };
                if obuf == sbuf {
                    return None;
                }
                let osh = TA_SIZE_SHIFT[okind as usize];
                let ssh = TA_SIZE_SHIFT[skind as usize];
                let o_track = !self.ta_tracking.is_empty() && self.ta_tracking.contains(&oi);
                let s_track = !self.ta_tracking.is_empty() && self.ta_tracking.contains(&si);
                let (od, sd) = self.heap.get_two_bufs_mut(obuf, sbuf)?;
                let ot = od.get_mut(ooff..)?;
                let st = sd.get(soff..)?;
                let oavail = ot.len() >> osh;
                let savail = st.len() >> ssh;
                let olen = if !o_track {
                    if oslen > oavail {
                        return None;
                    }
                    oslen
                } else {
                    oavail
                };
                let slen = if !s_track {
                    if sslen > savail {
                        return None;
                    }
                    sslen
                } else {
                    savail
                };
                let (ostart, oend) = (ob + k0 as usize, ob + w as usize);
                let (sstart, send) = (sb + k0 as usize, sb + w as usize);
                if oend > olen || send > slen {
                    return None;
                }
                let oslice = &mut ot[(ostart << osh)..(oend << osh)];
                let sslice = &st[(sstart << ssh)..(send << ssh)];
                let sc = sc_v.as_f64();
                let mut last_cur = 0.0f64;
                let mut last_src = 0.0f64;
                let mut last_prod = 0.0f64;
                let mut last_new = 0.0f64;
                match (okind, skind) {
                    (7, 7) => {
                        for (co, cs) in oslice.chunks_exact_mut(4).zip(sslice.chunks_exact(4)) {
                            let cur = f32::from_le_bytes([co[0], co[1], co[2], co[3]]) as f64;
                            let sv = f32::from_le_bytes([cs[0], cs[1], cs[2], cs[3]]) as f64;
                            let p = sv * sc;
                            let nv = cur + p;
                            co.copy_from_slice(&(nv as f32).to_le_bytes());
                            last_cur = cur;
                            last_src = sv;
                            last_prod = p;
                            last_new = nv;
                        }
                    }
                    (8, 8) => {
                        for (co, cs) in oslice.chunks_exact_mut(8).zip(sslice.chunks_exact(8)) {
                            let cur = f64::from_le_bytes([co[0], co[1], co[2], co[3], co[4], co[5], co[6], co[7]]);
                            let sv = f64::from_le_bytes([cs[0], cs[1], cs[2], cs[3], cs[4], cs[5], cs[6], cs[7]]);
                            let p = sv * sc;
                            let nv = cur + p;
                            co.copy_from_slice(&nv.to_le_bytes());
                            last_cur = cur;
                            last_src = sv;
                            last_prod = p;
                            last_new = nv;
                        }
                    }
                    (7, 8) => {
                        for (co, cs) in oslice.chunks_exact_mut(4).zip(sslice.chunks_exact(8)) {
                            let cur = f32::from_le_bytes([co[0], co[1], co[2], co[3]]) as f64;
                            let sv = f64::from_le_bytes([cs[0], cs[1], cs[2], cs[3], cs[4], cs[5], cs[6], cs[7]]);
                            let p = sv * sc;
                            let nv = cur + p;
                            co.copy_from_slice(&(nv as f32).to_le_bytes());
                            last_cur = cur;
                            last_src = sv;
                            last_prod = p;
                            last_new = nv;
                        }
                    }
                    _ => {
                        for (co, cs) in oslice.chunks_exact_mut(8).zip(sslice.chunks_exact(4)) {
                            let cur = f64::from_le_bytes([co[0], co[1], co[2], co[3], co[4], co[5], co[6], co[7]]);
                            let sv = f32::from_le_bytes([cs[0], cs[1], cs[2], cs[3]]) as f64;
                            let p = sv * sc;
                            let nv = cur + p;
                            co.copy_from_slice(&nv.to_le_bytes());
                            last_cur = cur;
                            last_src = sv;
                            last_prod = p;
                            last_new = nv;
                        }
                    }
                }
                let last_k = w - 1;
                if let Some(r) = out_idx {
                    self.set(base, r, Value::int((ob as i32) + last_k));
                }
                if let Some(r) = out_tpk {
                    self.set(base, r, Value::int((ob as i32) + last_k));
                }
                self.set(base, cur_out, Value::num(last_cur));
                if let Some((_, _, pdst)) = prop_obj {
                    self.set(base, pdst, src_v);
                }
                if let Some(r) = src_idx {
                    self.set(base, r, Value::int((sb as i32) + last_k));
                }
                self.set(base, v_src, Value::num(last_src));
                self.set(base, prod, Value::num(last_prod));
                self.set(base, new_out, Value::num(last_new));
                self.set(base, k, Value::int(w));
                Some(desc.exit_ip as usize)
            }
            InterpTaLoopKind::GbdtTree {
                tree,
                trees,
                internal,
                leaf_count,
                row,
                sum,
                split_arr,
                feat_ta,
                thr_arr,
                leaves_arr,
            } => {
                let t_v = self.get(base, tree);
                let ts_v = self.get(base, trees);
                let int_v = self.get(base, internal);
                let lc_v = self.get(base, leaf_count);
                let row_v = self.get(base, row);
                let sum_v = self.get(base, sum);
                if !t_v.is_int()
                    || !ts_v.is_int()
                    || !int_v.is_int()
                    || !lc_v.is_int()
                    || !row_v.is_int()
                    || !sum_v.is_number()
                {
                    return None;
                }
                let t0 = t_v.as_int();
                let tn = ts_v.as_int();
                let intern = int_v.as_int();
                let lcnt = lc_v.as_int();
                let r0 = row_v.as_int();
                if t0 < 0
                    || tn <= t0
                    || intern <= 0
                    || intern > (i32::MAX / 2 - 2)
                    || lcnt <= 0
                    || r0 < 0
                {
                    return None;
                }
                let total_internal = (tn as usize).checked_mul(intern as usize)?;
                let total_leaves = (tn as usize).checked_mul(lcnt as usize)?;
                if tn.checked_mul(intern).is_none() || tn.checked_mul(lcnt).is_none() {
                    return None;
                }
                let s_v = self.get(base, split_arr);
                let f_v = self.get(base, feat_ta);
                let th_v = self.get(base, thr_arr);
                let lv_v = self.get(base, leaves_arr);
                if !s_v.is_heap() || !f_v.is_heap() || !th_v.is_heap() || !lv_v.is_heap() {
                    return None;
                }
                let (si, fi, thi, lvi) = (
                    s_v.heap_index(),
                    f_v.heap_index(),
                    th_v.heap_index(),
                    lv_v.heap_index(),
                );
                let dense_ok = |idx: u32| -> bool {
                    (self.arr_props.is_empty() || !self.arr_props.contains_key(&idx))
                        && (self.arguments_objs.is_empty() || !self.arguments_objs.contains_key(&idx))
                        && (self.array_js_len.is_empty() || !self.array_js_len.contains_key(&idx))
                };
                if !dense_ok(si) || !dense_ok(thi) || !dense_ok(lvi) {
                    return None;
                }
                let (fbuf, fkind, foff, fslen) = match self.heap.get(fi) {
                    HeapObj::TypedArray { buffer, kind, byte_offset, length } if *kind == 7 || *kind == 8 => {
                        (*buffer, *kind, *byte_offset, *length)
                    }
                    _ => return None,
                };
                let (HeapObj::Array(splits), HeapObj::Array(thrs), HeapObj::Array(leaves)) = (
                    self.heap.get(si),
                    self.heap.get(thi),
                    self.heap.get(lvi),
                ) else {
                    return None;
                };
                if splits.len() < total_internal || thrs.len() < total_internal || leaves.len() < total_leaves {
                    return None;
                }
                let HeapObj::ArrayBuffer { data: fdata, detached: false } = self.heap.get(fbuf) else {
                    return None;
                };
                let fsh = TA_SIZE_SHIFT[fkind as usize];
                let ftail = fdata.get(foff..)?;
                let favail = ftail.len() >> fsh;
                let flen = if self.ta_tracking.is_empty() || !self.ta_tracking.contains(&fi) {
                    if fslen > favail {
                        return None;
                    }
                    fslen
                } else {
                    favail
                };
                let mut acc = sum_v.as_f64();
                let intern_u = intern as usize;
                let lcnt_u = lcnt as usize;
                let row_u = r0 as usize;
                for t in (t0 as usize)..(tn as usize) {
                    let offset = t * intern_u;
                    let mut node = 0usize;
                    while node < intern_u {
                        let feat_v = splits[offset + node];
                        if !feat_v.is_int() {
                            return None;
                        }
                        let feat_i = feat_v.as_int();
                        if feat_i < 0 {
                            node = node * 2 + 1;
                        } else {
                            let fidx = row_u.checked_add(feat_i as usize)?;
                            if fidx >= flen {
                                return None;
                            }
                            let fv = if fkind == 7 {
                                let bo = fidx << 2;
                                f32::from_le_bytes([ftail[bo], ftail[bo + 1], ftail[bo + 2], ftail[bo + 3]]) as f64
                            } else {
                                let bo = fidx << 3;
                                f64::from_le_bytes([
                                    ftail[bo], ftail[bo + 1], ftail[bo + 2], ftail[bo + 3],
                                    ftail[bo + 4], ftail[bo + 5], ftail[bo + 6], ftail[bo + 7],
                                ])
                            };
                            let tv_val = thrs[offset + node];
                            if !tv_val.is_number() {
                                return None;
                            }
                            node = if fv <= tv_val.as_f64() {
                                node * 2 + 1
                            } else {
                                node * 2 + 2
                            };
                        }
                    }
                    let lidx = t * lcnt_u + node - intern_u;
                    let lv = *leaves.get(lidx)?;
                    if !lv.is_number() {
                        return None;
                    }
                    acc += lv.as_f64();
                }
                self.set(base, sum, Value::num(acc));
                self.set(base, tree, Value::int(tn));
                Some(desc.exit_ip as usize)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dataview_proto_slot_matches_the_name_tables() {
        let names = [
            "getInt8", "getUint8", "getInt16", "getUint16", "getInt32", "getUint32", "getFloat32", "getFloat64",
            "getBigInt64", "getBigUint64", "setInt8", "setUint8", "setInt16", "setUint16", "setInt32", "setUint32",
            "setFloat32", "setFloat64", "setBigInt64", "setBigUint64",
        ];
        for n in names {
            let want = dataview_get_kind(n)
                .or_else(|| dataview_set_kind(n))
                .or_else(|| dataview_big_kind(n).map(|(slot, _)| (slot, 0)))
                .map(|(slot, _)| slot);
            assert!(want.is_some(), "{n} is a table name");
            assert_eq!(dataview_proto_slot(n), want, "{n}");
        }
        for n in [
            "", "g", "get", "getInt9", "getUint8x", "getInt64", "getUint33", "getFloat16", "getFloat99", "getBigInt65",
            "setBigUint6x", "gotUint32", "buffer", "byteLength", "getUint3", "GetUint32", "setInt7",
        ] {
            assert_eq!(dataview_proto_slot(n), None, "{n:?}");
        }
    }

    #[test]
    fn ta_proto_method_slot_matches_the_name_table() {
        for (i, n) in native::TA_PROTO_METHODS.iter().enumerate() {
            assert_eq!(ta_proto_method_slot(n), Some(i), "{n}");
        }
        for n in [
            "", "a", "ad", "mop", "sex", "jo1n", "fine", "filt", "sore", "slicE", "length", "buffer", "byteLength",
            "constructor", "toStrong", "toSortex", "subarrax", "@@iterato", "@@toStringTag", "BYTES_PER_ELEMENT",
            "findLastIndey", "toLocaleStrinG", "getUint32",
        ] {
            assert_eq!(ta_proto_method_slot(n), None, "{n:?}");
        }
    }
}
