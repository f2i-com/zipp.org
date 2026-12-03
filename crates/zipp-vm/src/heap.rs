//! Heap object storage.
//!
//! Heap values are referenced by a `u32` index packed into a [`crate::value::Value`].
//! Reference semantics fall out naturally: copying a `Value` copies the index,
//! so `let b = a` makes `a` and `b` alias the same heap slot, and a mutation
//! through either is visible through both — exactly JS object/array semantics.
//!
//! v1 does not reclaim memory (programs are short-lived per `eval`); a real GC
//! slots in here later without touching the value representation. Objects use a
//! simple insertion-ordered property list, which preserves JS string-key
//! enumeration order and is correct (if not yet fast — shapes/inline-caches are
//! a later tier).

use crate::bytecode::{static_key_plans_enabled, PlanHandle, StaticKeyPlan};
use crate::value::Value;
use std::borrow::Cow;
use std::cell::Cell;
#[cfg(not(feature = "safe-sandbox"))]
use std::cell::UnsafeCell;
#[cfg(feature = "safe-sandbox")]
use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Whether two property keys are the same text, compared here.
///
/// `a == b` on two strings is a length compare and a call to `memcmp`, and a
/// property key is six or seven bytes: the call was the cost (4.6% of a loop
/// that fills and empties sixty-key objects, on the index's confirm, the
/// linear scan under twelve keys and the shape tree's edge). Up to sixteen
/// bytes are compared as two overlapping words, or two half-words, or byte
/// by byte under four; longer keys take the call.
#[inline(always)]
pub(crate) fn key_eq(a: &str, b: &str) -> bool {
    key_bytes_eq(a.as_bytes(), b.as_bytes())
}

/// [`key_eq`] on bytes: a property key against a string's WTF-8 bytes, with
/// no UTF-8 view made of the latter.
#[inline(always)]
pub(crate) fn key_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    let n = a.len();
    if n != b.len() {
        return false;
    }
    let word = |s: &[u8], at: usize| u64::from_le_bytes(s[at..at + 8].try_into().unwrap());
    let half = |s: &[u8], at: usize| u32::from_le_bytes(s[at..at + 4].try_into().unwrap());
    match n {
        0 => true,
        1..=3 => {
            let mut i = 0;
            while i < n {
                if a[i] != b[i] {
                    return false;
                }
                i += 1;
            }
            true
        }
        4..=7 => half(a, 0) == half(b, 0) && half(a, n - 4) == half(b, n - 4),
        8..=16 => word(a, 0) == word(b, 0) && word(a, n - 8) == word(b, n - 8),
        _ => a == b,
    }
}

#[inline]
fn vec_capacity_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

fn string_vec_payload(v: &Vec<String>) -> usize {
    vec_capacity_bytes(v)
        .saturating_add(v.iter().fold(0usize, |n, s| n.saturating_add(s.capacity())))
}

fn named_value_vec_payload(v: &Vec<(String, Value)>) -> usize {
    vec_capacity_bytes(v).saturating_add(
        v.iter()
            .fold(0usize, |n, (s, _)| n.saturating_add(s.capacity())),
    )
}

/// Number of keys at which an [`ObjMap`] builds its hash [`PropIndex`].
/// Measured on 2M-op probes (interpreter): LOOKUPS through the index win
/// from ~4 keys up (n=12: -17%, n=64: -42%), but mass CONSTRUCTION
/// (allocate-read-once, the JSON.parse shape) pays the per-object build —
/// +40% at 2 keys, +5% at 8-12, break-even at 16, a WIN from ~24 (the
/// linear pos() per set() turns quadratic). 12 balances the two: small
/// literals never pay, read-heavy/dictionary maps index early, worst-case
/// mass-build loss is ~5% in the narrow 12-15 band. Maintained on append
/// and on remove (backward-shift delete + flat slot sweep — no key bytes
/// re-hashed); dropped only when the map shrinks to half the threshold,
/// the hysteresis keeping a map oscillating at the boundary from
/// rebuilding every time it crosses.
pub const PROP_INDEX_THRESHOLD: usize = 12;

/// [`PROP_INDEX_THRESHOLD`] for a map whose keys are a shared plan (a
/// literal's, or a shape's for a constructor's appends). Such a map is read
/// through caches keyed by its shape, which never consult the index, so it
/// stays unindexed until this wide and a lookup that does reach it scans:
/// building an index per object was a fifth of constructing one with more
/// than twelve fields (Babel's NodePath has seventeen).
const PLANNED_INDEX_THRESHOLD: usize = 64;

/// Most keys a map's shape is rebuilt for after `seal`/`freeze`
/// (`ObjMap::reshape_after_integrity`): each rebuild walks a fresh path of
/// the shape tree, so a large frozen dictionary goes DICT rather than spend
/// the tree's node budget on a layout no cache will share.
const SHAPE_REBUILD_MAX: usize = 64;

/// What a heap audit charges a `PropIndex::HashTree` entry: its 12 bytes in
/// a B-tree node and the node overhead around it, overcounted.
#[cfg(feature = "safe-sandbox")]
const HASH_TREE_ENTRY_BYTES: usize = 48;

/// The bit of an object's version word that marks it as a guarded
/// prototype-chain member (`Heap::guard_version`). Setting it changes the
/// word, so whatever recorded the unmarked version misses once, as after any
/// step; the steps keep it until the slot's occupant goes.
pub(crate) const VERSION_GUARD: u32 = 1 << 31;

/// Whether this build has the stamped chain entries that read
/// `Heap::chain_epoch` (`vm::ic::SiteIc`). Without them no object is ever
/// marked and the version steps carry no epoch test.
const CHAIN_STAMPS: bool = cfg!(all(feature = "jit", not(feature = "safe-sandbox")));

/// [`Heap`]'s fid-mirror sentinel for "not a plain callable": no real
/// FuncProto id reaches `u32::MAX` (function tables are bounds-checked far
/// below it), so the emitted guard can compare against a baked id blindly.
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_NONE: u32 = u32::MAX;

/// The fid-mirror word of a built-in constructor's map (`ObjMap::is_ctor`):
/// no plain callable either, so the emitted call guard never matches it,
/// but distinct from [`FID_MIRROR_NONE`] so the interpreter's mirror-guarded
/// property read (`Vm::ic_get_prop_own_hit`) declines the receivers its
/// caches exclude without loading the map. Below [`FID_MIRROR_CLASS`], with
/// the function ids, so a plain object's word is one compare away
/// (`fid_mirror_plain`).
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_CTOR: u32 = FID_MIRROR_CLASS - 1;

/// The fid-mirror word of a non-empty flat string (`HeapObj::Str` with
/// `units > 0`, paired with `shape == DICT`): lets inline JIT `typeof` and
/// `to_bool` resolve non-empty strings straight from `hot_mirror`, and lets GC
/// tracing skip pushing edge-free flat strings onto the mark stack. Ropes
/// (`HeapObj::Cons`) and empty strings retain `HotMirror::CLEAR` so `Cons`
/// children are always traced and `to_bool("")` stays `false`.
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_STR: u32 = FID_MIRROR_CTOR - 1;
/// Bit 63 tag in `Heap::upvals_mirror[i]` for a pinned `1..=8`-byte flat-ASCII
/// string whose bytes are packed little-endian into bits `0..62` (zero-padded).
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) const STR_MIRROR_INLINE_BIT: u64 = 1u64 << 63;

/// Bit 63 tag in `Heap::upvals_mirror[i]` for a closure with `1..=2` upvalues:
/// cell 0 sits in bits `0..32`, cell 1 (when present) in bits `32..62`.
#[cfg(feature = "jit")]
pub(crate) const UPVAL_MIRROR_PACKED_BIT: u64 = 1u64 << 63;

/// Bits 63|62 tag in `Heap::upvals_mirror[i]` for a closure with `3` inline
/// cell upvalues when all three cell indices fit in 20 bits (`< 1 << 20`):
/// `c0` in bits `0..20`, `c1` in bits `20..40`, `c2` in bits `40..60`.
/// Gives zero-load `UpvalGet` and zero-FFI inline `MakeClosure` for 3-capture
/// closures while falling back to `Upvals::Heap` (bit 63 == 0) above 1M slots.
#[cfg(feature = "jit")]
pub(crate) const UPVAL_MIRROR_PACKED3_BIT: u64 = (1u64 << 63) | (1u64 << 62);

/// Exclusive upper bound on each cell index for 3-cell `UPVAL_MIRROR_PACKED3_BIT`
/// packing (`2^20 = 1,048,576` heap slots).
pub(crate) const PACKED3_CELL_LIMIT: u32 = 1u32 << 20;

/// Maximum number of upvalue cell indices stored inline inside `HeapObj::Closure`
/// with zero heap allocation (`3` on all targets; `1..=2` pack into 32+30 bits
/// and `3` pack into 20+20+20 bits of `upvals_mirror` for zero-load `UpvalGet`).
/// Closures with `>= 4` cell upvalues (or 3 cells with any index `>= 1 << 20`)
/// use pooled `Upvals::Heap(Vec<u32>)` for 1-load `UpvalGet`.
pub(crate) const INLINE_UPVALS_CAP: usize = 3;

/// Maximum number of direct immutable `Value` captures stored inline inside
/// `HeapObj::Closure` (`Upvals::Vals`) with zero `HeapObj::Cell` allocation
/// and zero `Vec` allocation while keeping `size_of::<HeapObj>() == 64`.
pub(crate) const INLINE_VAL_UPVALS_CAP: usize = 3;

/// Inline-first upvalue storage for `HeapObj::Closure`:
/// - `Inline`: `0..=3` mutable cell indices inline (zero heap alloc, zero-load `UpvalGet`)
/// - `Vals`: `1..=3` direct immutable `Value`s inline (zero Cell alloc, zero `Vec` alloc)
/// - `Heap`: `>= 4` mutable cell indices (or 3 cells with index `>= 2^20`) in a pooled `Vec<u32>`
///
/// Every `FuncProto` is statically either all-`Vals` (`upvalues_are_vals()`) or
/// all-cells (`Inline` when `can_inline_cells`, else `Heap`).
#[repr(u8)]
#[derive(Clone, Debug)]
pub(crate) enum Upvals {
    Inline {
        len: u8,
        slots: [u32; INLINE_UPVALS_CAP],
    } = 0,
    Vals {
        len: u8,
        vals: [Value; INLINE_VAL_UPVALS_CAP],
    } = 1,
    Heap(Vec<u32>) = 2,
}

const _: () = assert!(std::mem::size_of::<Upvals>() == 32);

impl Upvals {
    /// True iff cell slice `s` fits in `Upvals::Inline` AND its `upvals_mirror`
    /// zero-load packed encoding (`0..=2` cells with `c1 < 2^30`, or `3` cells
    /// all `< PACKED3_CELL_LIMIT`).
    #[inline]
    pub(crate) fn can_inline_cells(s: &[u32]) -> bool {
        match s.len() {
            0 | 1 => true,
            2 => s[1] < 0x4000_0000,
            3 => (s[0] | s[1] | s[2]) < PACKED3_CELL_LIMIT,
            _ => false,
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self::Inline {
            len: 0,
            slots: [0; INLINE_UPVALS_CAP],
        }
    }

    #[inline]
    pub(crate) fn from_slice(s: &[u32]) -> Self {
        if Self::can_inline_cells(s) {
            let mut slots = [0u32; INLINE_UPVALS_CAP];
            slots[..s.len()].copy_from_slice(s);
            Self::Inline {
                len: s.len() as u8,
                slots,
            }
        } else {
            Self::Heap(s.to_vec())
        }
    }

    #[inline]
    pub(crate) fn from_vals(s: &[Value]) -> Self {
        debug_assert!(!s.is_empty() && s.len() <= INLINE_VAL_UPVALS_CAP);
        let mut vals = [Value::UNDEFINED; INLINE_VAL_UPVALS_CAP];
        vals[..s.len()].copy_from_slice(s);
        Self::Vals {
            len: s.len() as u8,
            vals,
        }
    }

    #[inline]
    pub(crate) fn from_vec(v: Vec<u32>) -> Self {
        if Self::can_inline_cells(&v) {
            Self::from_slice(&v)
        } else {
            Self::Heap(v)
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } | Self::Vals { len, .. } => *len as usize,
            Self::Heap(v) => v.len(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(crate) fn as_vals(&self) -> Option<&[Value]> {
        match self {
            Self::Vals { len, vals } => Some(&vals[..*len as usize]),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn as_cells(&self) -> Option<&[u32]> {
        match self {
            Self::Inline { len, slots } => Some(&slots[..*len as usize]),
            Self::Heap(v) => Some(v.as_slice()),
            Self::Vals { .. } => None,
        }
    }

    #[inline]
    pub(crate) fn is_inline(&self) -> bool {
        matches!(self, Self::Inline { .. } | Self::Vals { .. })
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn set_inline_slice(&mut self, s: &[u32]) {
        debug_assert!(s.len() <= INLINE_UPVALS_CAP);
        match self {
            Self::Inline { len, slots } => {
                slots[..s.len()].copy_from_slice(s);
                *len = s.len() as u8;
            }
            Self::Vals { .. } | Self::Heap(_) => *self = Self::from_slice(s),
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn clear_inline(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            _ => *self = Self::empty(),
        }
    }

    #[inline]
    pub(crate) fn heap_capacity_bytes(&self) -> usize {
        match self {
            Self::Inline { .. } | Self::Vals { .. } => 0,
            Self::Heap(v) => vec_capacity_bytes(v),
        }
    }
}

/// Encode `Heap::upvals_mirror[idx]` / `TiercActivationState::upvals_raw` for a
/// closure at heap slot `idx`:
/// - `0` captures → `0`
/// - `1..=2` cell captures → `UPVAL_MIRROR_PACKED_BIT | c0 | (c1 << 32)`
/// - `3` cell captures (all `< 2^20`) → `UPVAL_MIRROR_PACKED3_BIT | c0 | (c1 << 20) | (c2 << 40)`
/// - `1..=3` direct value captures (`Upvals::Vals`) → `UPVAL_MIRROR_PACKED_BIT | idx`
/// - `>= 4` cell captures (or 3 cells `>= 2^20`) → `Vec::as_ptr() as u64`
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn encode_upvals_mirror(idx: u32, upvalues: &Upvals) -> u64 {
    match upvalues {
        Upvals::Inline { len: 0, .. } | Upvals::Vals { len: 0, .. } => 0,
        Upvals::Inline { len: 1, slots } => UPVAL_MIRROR_PACKED_BIT | (slots[0] as u64),
        Upvals::Inline { len: 2, slots } => {
            debug_assert!(slots[1] < 0x4000_0000);
            UPVAL_MIRROR_PACKED_BIT | (slots[0] as u64) | ((slots[1] as u64) << 32)
        }
        Upvals::Inline { len: 3, slots } => {
            debug_assert!((slots[0] | slots[1] | slots[2]) < PACKED3_CELL_LIMIT);
            UPVAL_MIRROR_PACKED3_BIT
                | (slots[0] as u64)
                | ((slots[1] as u64) << 20)
                | ((slots[2] as u64) << 40)
        }
        Upvals::Inline { .. } => unreachable!("INLINE_UPVALS_CAP == 3"),
        Upvals::Vals { .. } => UPVAL_MIRROR_PACKED_BIT | (idx as u64),
        Upvals::Heap(v) => {
            if v.is_empty() {
                0
            } else {
                v.as_ptr() as u64
            }
        }
    }
}

/// Kind-only fid-mirror tags for pristine `Map`, `Set`, `WeakMap`, `WeakSet`,
/// and `RegExp` instances (`shape == DICT`, `vals == 0`). Cleared back to
/// [`FID_MIRROR_NONE`] by [`Heap::bump_version`] whenever an own property is
/// added to `arr_props`, so a matching tag proves both the receiver's kind and
/// the absence of own shadowing properties in one load.
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_MAP: u32 = FID_MIRROR_STR - 1;
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_SET: u32 = FID_MIRROR_STR - 2;
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_WEAKMAP: u32 = FID_MIRROR_STR - 3;
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_WEAKSET: u32 = FID_MIRROR_STR - 4;
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_REGEXP: u32 = FID_MIRROR_STR - 5;

/// Exclusive upper bound for real `Func`/`Closure` function ids in
/// `HotMirror::fid`. Every sentinel (`FID_MIRROR_REGEXP` ..= `FID_MIRROR_NONE`)
/// sits at or above this value.
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_FUNC_MAX: u32 = FID_MIRROR_REGEXP;

/// The fid-mirror bit of a class instance's map: the word is the bit and its
/// class's heap index (`object_mirror_fid`), so Tier C's class-method lane
/// can check a receiver's class without loading its map. No function id has
/// the bit (function tables stay far below 2^31), so the emitted call guards
/// never match it; [`FID_MIRROR_NONE`] has it too.
#[cfg(feature = "jit")]
pub(crate) const FID_MIRROR_CLASS: u32 = 0x8000_0000;

/// Whether a fid-mirror word is a plain object's: no fid, or a class
/// instance's (`FID_MIRROR_CLASS`). The interpreter's mirror-guarded property
/// paths take these and decline functions and built-in constructors.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn fid_mirror_plain(fid: u32) -> bool {
    fid >= FID_MIRROR_CLASS
}

/// The fid-mirror word of an instance of the class at heap index `class`
/// ([`FID_MIRROR_CLASS`]); [`FID_MIRROR_NONE`] for an index too large to
/// mark, which no heap reaches.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn class_mirror_fid(class: u32) -> u32 {
    if class < FID_MIRROR_NONE & !FID_MIRROR_CLASS {
        FID_MIRROR_CLASS | class
    } else {
        FID_MIRROR_NONE
    }
}

/// Slot sentinel for an empty [`PropIndex`] bucket (a real slot is a `keys`
/// position, far below `u32::MAX`).
const PROP_EMPTY: u32 = u32::MAX;

/// B219 latch: `ZIPP_NO_HASH_ONCE=1` recomputes the property tag at each
/// site instead of threading one through the probe/insert pair.
pub(crate) fn hash_once_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_HASH_ONCE").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// B219: the property tag, exposed for callers that thread one hash through
/// a probe-then-insert pair (see `ObjMap::pos_tagged`).
#[inline]
pub(crate) fn prop_tag_of(key: &str) -> u32 {
    prop_tag(key)
}

/// A per-process random key folded into the ordinary profile's table hashes
/// (this property tag and the Map/Set index's string hash and tag). The
/// FNV-1a/splitmix construction is public, so without a key one collision
/// family computed offline (keys sharing the low tag bits) degrades every VM's
/// object, Map and Set indexes to linear probing. Tags are process-local
/// acceleration — never serialized, and every hit is confirmed against the
/// real key — so a fresh key per process changes no observable behaviour.
#[inline]
pub(crate) fn hash_seed() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEED: AtomicU64 = AtomicU64::new(0);
    #[cold]
    fn init(seed: &AtomicU64) -> u64 {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(0x7a69_7070_5eed);
        // Never 0, which marks "not yet drawn".
        let v = h.finish() | 1;
        match seed.compare_exchange(0, v, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => v,
            Err(drawn) => drawn,
        }
    }
    match SEED.load(Ordering::Relaxed) {
        0 => init(&SEED),
        s => s,
    }
}

/// The hash of a string's bytes that the table hashes start from (this
/// property tag, and the Map/Set index's string hash), keyed by
/// [`hash_seed`]. Eight bytes a step.
///
/// It was FNV-1a: a multiply a byte, each waiting on the one before, so a
/// seven-byte property name was seven multiplies in a row before the
/// avalanche's two, and `o[k]` with a string key spent more on hashing `k`
/// than on finding it. A key of up to eight bytes is now one step.
///
/// Keys of one length never collide here unless they are equal: the bytes
/// map to the words injectively (whole words, then the last eight bytes,
/// which overlap the word before unless the length is a multiple of eight;
/// under eight bytes two overlapping halves, under four the first, middle
/// and last byte), and a step is a bijection of the state for a given word.
/// The length is in the basis, so a key and its prefix start apart. The
/// shift comes BEFORE the multiply in a step: a word's top bit would
/// otherwise pass through the multiply as the top bit alone, whatever the
/// seed, and a second word could cancel it, which is a family of collisions
/// computed offline; folded down first, it changes the product by carries
/// that depend on the state.
#[inline]
pub(crate) fn seeded_bytes_hash(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    #[inline(always)]
    fn step(h: u64, word: u64) -> u64 {
        let h = h ^ word;
        (h ^ (h >> 32)).wrapping_mul(K)
    }
    #[inline(always)]
    fn word(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
    }
    #[inline(always)]
    fn half(bytes: &[u8], at: usize) -> u64 {
        u64::from(u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()))
    }
    let n = bytes.len();
    let mut h: u64 = 0xCBF2_9CE4_8422_2325 ^ hash_seed() ^ (n as u64).wrapping_mul(K);
    if n >= 8 {
        let mut at = 0;
        while at + 8 <= n {
            h = step(h, word(bytes, at));
            at += 8;
        }
        if at < n {
            h = step(h, word(bytes, n - 8));
        }
    } else if n >= 4 {
        h = step(h, half(bytes, 0) | half(bytes, n - 4) << 32);
    } else if n > 0 {
        let w = u64::from(bytes[0]) | u64::from(bytes[n / 2]) << 8 | u64::from(bytes[n - 1]) << 16;
        h = step(h, w);
    }
    h
}

/// The table hash of a property key: [`seeded_bytes_hash`], finished with a
/// splitmix64-style avalanche; the HIGH half is the stored tag and also picks
/// the bucket (`tag & mask`), so growth rehashes straight from stored tags —
/// no key re-reads (same scheme as vm/collections.rs' CollIndex).
#[inline(always)]
pub(crate) fn prop_tag_from_hash(mut h: u64) -> u32 {
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((h ^ (h >> 31)) >> 32) as u32
}

#[inline]
fn prop_tag(key: &str) -> u32 {
    prop_tag_from_hash(seeded_bytes_hash(key.as_bytes()))
}

/// Decrement every occupied entry of `slots` above `slot`: the renumbering a
/// removal owes the entries the owning map's `Vec::remove` shifted down.
///
/// Live slots are positions in a property list, far below 2^31, and
/// `PROP_EMPTY` is `u32::MAX`, which is -1 as an `i32`; so one SIGNED compare
/// against `slot` selects exactly the occupied entries above it, and its
/// all-ones lanes are -1, so adding the mask decrements them. On x86_64 that
/// is written with SSE2 (part of the baseline; not in the safe-sandbox
/// profile, which has no unsafe code) rather than left to the loop vectorizer: a profile-guided build whose training only removed from small
/// maps compiled the plain loop one entry at a time, which made a removal
/// from a 2,000-key dictionary four times slower than without the profile.
#[inline]
fn renumber_above(slots: &mut [u32], slot: u32) {
    debug_assert!(slot < 1 << 31, "renumber_above: slot {slot} is not a position");
    #[cfg(all(target_arch = "x86_64", not(feature = "safe-sandbox")))]
    {
        use std::arch::x86_64::{
            __m128i, _mm_add_epi32, _mm_cmpgt_epi32, _mm_loadu_si128, _mm_set1_epi32,
            _mm_storeu_si128,
        };
        let mut chunks = slots.chunks_exact_mut(8);
        // SAFETY: SSE2 is in every x86_64 target's baseline. Each unaligned
        // load and store covers four u32s inside one 8-element chunk.
        unsafe {
            let pivot = _mm_set1_epi32(slot as i32);
            for chunk in &mut chunks {
                let lo = chunk.as_mut_ptr().cast::<__m128i>();
                let hi = chunk.as_mut_ptr().add(4).cast::<__m128i>();
                let a = _mm_loadu_si128(lo);
                let b = _mm_loadu_si128(hi);
                _mm_storeu_si128(lo, _mm_add_epi32(a, _mm_cmpgt_epi32(a, pivot)));
                _mm_storeu_si128(hi, _mm_add_epi32(b, _mm_cmpgt_epi32(b, pivot)));
            }
        }
        for s in chunks.into_remainder() {
            *s -= ((*s as i32) > slot as i32) as u32;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "safe-sandbox"))))]
    for s in slots.iter_mut() {
        *s -= ((*s as i32) > slot as i32) as u32;
    }
}

/// The slot tables' capacity at their first growth past the boot tables when
/// no resident ceiling governs growth (`Heap::reserve_slot_growth`); later
/// growths quadruple.
#[cfg(not(target_arch = "wasm32"))]
const SLOT_TABLE_FIRST_GROWTH: usize = 1 << 17;

env_off_switch! {
    /// `ZIPP_NO_SLOT_JUMP=1` grows the slot tables by `Vec`'s doubling.
    #[cfg(not(target_arch = "wasm32"))]
    fn slot_jump_enabled() = "ZIPP_NO_SLOT_JUMP"
}

/// Whether this build keeps spare slots at the tables' tail (`Heap::spare`).
/// The checked profile's tables grow by the slot each allocation takes.
const SLOT_SPARES: bool = cfg!(not(feature = "safe-sandbox"));

/// Slots the tables gain at a time once an allocation has to grow them
/// (`Heap::grow_free_slots`).
#[cfg(not(feature = "safe-sandbox"))]
const SLOT_BATCH: usize = 64;

env_off_switch! {
    /// `ZIPP_NO_SLOT_BATCH=1`: the slot tables grow by the one slot each
    /// allocation takes, for an A/B.
    #[cfg(not(feature = "safe-sandbox"))]
    fn slot_batch_enabled() = "ZIPP_NO_SLOT_BATCH"
}

/// A hint that the cache line at `p` is about to be read. A prefetch reads
/// nothing architecturally and cannot fault, so any address will do. Written
/// with SSE on x86_64 (baseline; not in the safe-sandbox profile, which has
/// no unsafe code); nothing elsewhere.
#[inline(always)]
pub(crate) fn prefetch_line<T>(p: *const T) {
    #[cfg(all(target_arch = "x86_64", not(feature = "safe-sandbox")))]
    // SAFETY: PREFETCHT0 is a hint with no architectural effect.
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p.cast::<i8>());
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "safe-sandbox"))))]
    let _ = p;
}

/// Prefetch BOTH cache lines of an [`ObjMap`] (112 bytes: Line 0 holds
/// `shape`/`class`/`vals`; Line 1 holds `keys`/`attrs`/`index`/`numeric_index`/
/// `sealed`/`extra_flags`, which both GC sweeps and `trace_edges` read).
#[inline(always)]
fn prefetch_objmap(m: &ObjMap) {
    let p = (m as *const ObjMap).cast::<u8>();
    prefetch_line(p);
    prefetch_line(p.wrapping_add(64));
}

/// Copy `len` values from `src` to `dst` one 8-byte load at a time. A JIT
/// helper's `src` is the register window compiled code has just stored value
/// by value: `copy_nonoverlapping`'s 16-byte loads span two of those stores,
/// which store-to-load forwarding cannot serve, and stalled every literal.
/// The volatile reads keep the loads 8 bytes wide.
///
/// # Safety
///
/// As `copy_nonoverlapping`: `len` readable values at `src`, writable at
/// `dst`, the two ranges disjoint.
#[cfg(not(feature = "safe-sandbox"))]
#[inline(always)]
unsafe fn copy_vals_by_word(src: *const Value, dst: *mut Value, len: usize) {
    for i in 0..len {
        // SAFETY: this function's contract.
        unsafe { dst.add(i).write(src.add(i).read_volatile()) };
    }
}

/// [`ObjMap`]'s side index for canonical Array-index keys: index -> slot, in
/// [`PropIndex::Split`]'s layout (parallel arrays, linear probing,
/// backward-shift removal) so that a removal renumbers it with the same
/// contiguous [`renumber_above`] sweep. It was a hash map, whose values sit
/// between its keys: renumbering them walked every bucket one at a time, and
/// cost a dictionary with a few hundred integer-like keys half a microsecond
/// per `delete` of any key. Buckets come from Fibonacci hashing (the high bits
/// of the product), so indices that share their low bits, such as multiples
/// of 1024, still spread.
#[derive(Clone, Debug)]
struct NumIndex {
    idx: Vec<u32>,
    /// `PROP_EMPTY` marks a free bucket; `idx[i]` is meaningful only otherwise.
    slots: Vec<u32>,
    /// `32 - log2(capacity)`.
    shift: u32,
    len: usize,
}

impl NumIndex {
    fn with_capacity(cap: usize) -> NumIndex {
        debug_assert!(cap.is_power_of_two() && cap >= 16);
        NumIndex {
            idx: vec![0; cap],
            slots: vec![PROP_EMPTY; cap],
            shift: 32 - cap.trailing_zeros(),
            len: 0,
        }
    }

    fn new() -> NumIndex {
        NumIndex::with_capacity(16)
    }

    #[inline]
    fn bucket(&self, n: u32) -> usize {
        (n.wrapping_mul(0x9E37_79B9) >> self.shift) as usize
    }

    #[inline]
    fn get(&self, n: u32) -> Option<u32> {
        let mask = self.slots.len() - 1;
        let mut i = self.bucket(n);
        loop {
            let s = self.slots[i];
            if s == PROP_EMPTY {
                return None;
            }
            if self.idx[i] == n {
                return Some(s);
            }
            i = (i + 1) & mask;
        }
    }

    /// Record `n` at `slot`, replacing any entry `n` already has.
    fn insert(&mut self, n: u32, slot: u32) {
        if (self.len + 1) * 4 > self.slots.len() * 3 {
            let mut grown = NumIndex::with_capacity(self.slots.len() * 2);
            for (&k, &s) in self.idx.iter().zip(&self.slots) {
                if s != PROP_EMPTY {
                    grown.insert(k, s);
                }
            }
            *self = grown;
        }
        let mask = self.slots.len() - 1;
        let mut i = self.bucket(n);
        loop {
            if self.slots[i] == PROP_EMPTY {
                self.idx[i] = n;
                self.slots[i] = slot;
                self.len += 1;
                return;
            }
            if self.idx[i] == n {
                self.slots[i] = slot;
                return;
            }
            i = (i + 1) & mask;
        }
    }

    /// Forget `n` (absent is fine), backward-shift-deleting its bucket as
    /// [`PropIndex::remove_slot`] does.
    fn remove(&mut self, n: u32) {
        let mask = self.slots.len() - 1;
        let mut j = self.bucket(n);
        loop {
            if self.slots[j] == PROP_EMPTY {
                return;
            }
            if self.idx[j] == n {
                break;
            }
            j = (j + 1) & mask;
        }
        self.slots[j] = PROP_EMPTY;
        self.len -= 1;
        let mut k = (j + 1) & mask;
        loop {
            let ks = self.slots[k];
            if ks == PROP_EMPTY {
                break;
            }
            let ideal = self.bucket(self.idx[k]);
            if (j.wrapping_sub(ideal) & mask) < (k.wrapping_sub(ideal) & mask) {
                self.idx[j] = self.idx[k];
                self.slots[j] = ks;
                self.slots[k] = PROP_EMPTY;
                j = k;
            }
            k = (k + 1) & mask;
        }
    }

    /// The owning map moved each slot `s` to `to[s]` (see `PropIndex::remap`).
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    fn remap(&mut self, to: &[u32]) {
        for s in self.slots.iter_mut() {
            if *s != PROP_EMPTY {
                *s = to[*s as usize];
            }
        }
    }

    fn resident_bytes(&self) -> usize {
        vec_capacity_bytes(&self.idx).saturating_add(vec_capacity_bytes(&self.slots))
    }
}

/// Hash index over an [`ObjMap`]'s `keys`: a flat open-addressing table of
/// `(tag, slot)` pairs with linear probing (the CollIndex shape — 8-byte
/// entries pack eight to a cache line, so a lookup is typically one random
/// line plus one confirming key read). A tag hit is always CONFIRMED with a
/// real compare against `keys[slot]` (the 32-bit tag is lossy). The index is
/// pure acceleration: the `keys`/`vals`/`attrs` Vecs stay authoritative
/// (insertion order — for-in/Object.keys — is untouched), it holds no
/// `Value`s (nothing for the GC to trace), and `None` = linear scan
/// (correct by default). No tombstones: a removal backward-shift-deletes
/// its table entry (probe chains stay contiguous) and then decrements
/// every stored slot above the removed one in a flat integer sweep — the
/// owning map's `Vec::remove` shifted those positions down. Both passes
/// touch only this table; no key is re-hashed (see [`PropIndex::remove_slot`]).
/// W19 M1 — the SPLIT representation latch. `ZIPP_NO_SPLIT_PROPINDEX=1` builds
/// every new index in the pre-wave INTERLEAVED layout, which is retained
/// verbatim as `PropIndex::Inter` — so OFF is not an alternate code path but
/// literally the old data structure and the old loops.
///
/// Read ONCE per index construction (`with_capacity`), never per operation: the
/// variant is fixed for the life of an index, and `grow` preserves it.
#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
fn split_propindex_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_SPLIT_PROPINDEX").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// The two physical layouts of the table. `Inter` is the pre-W19 one, kept so
/// `ZIPP_NO_SPLIT_PROPINDEX=1` restores the old memory layout exactly (a
/// data-layout change has no "code path" to switch off). `Split` is W19 M1.
///
/// WHY SPLIT. `remove_slot` ends in a sweep over EVERY entry, decrementing the
/// stored slots above the removed one. Over an interleaved `Vec<(u32, u32)>`
/// that writes 4 bytes out of every 8 — a strided store LLVM cannot vectorize —
/// and its cost tracks table CAPACITY, not the live key count and not the shift
/// distance: 28.3 ns at cap 128, 104 ns at cap 512 (measured). Over a
/// contiguous `Vec<u32>` the identical predicate vectorizes to 7.4 ns at cap 128
/// and 11.2 ns at cap 512. That sweep is `polymorphic-objects`' single largest
/// interpreter cost: 900k deletes against a 60-key (capacity 128) object.
///
/// A BRANCHLESS-BUT-INTERLEAVED rewrite was measured and is WORSE (28.3 → 30.6
/// ns): the branch predictor was already handling the test, and the strided
/// 4-of-8-byte store is the whole bottleneck. Do not ship that instead.
///
/// The read path is unchanged in cost (interleaved 8.97 ns/find vs split 8.80,
/// 20M lookups over the row's real 60-key / capacity-128 shape): a probe reads
/// `slots[i]` for the empty test and `tags[i]` only to screen a candidate, and
/// the two arrays together are the same bytes as the one they replace but split
/// so the hot sweep touches only half of them.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
pub enum PropIndex {
    /// Hostile-code profile: an exact ordering gives a deterministic
    /// logarithmic lookup bound even when wasm32 cannot supply secret hash
    /// entropy. This one orders the keys' seeded 64-bit hashes
    /// ([`seeded_bytes_hash`]): a lookup compares integers and confirms one
    /// key, and nothing is cloned. The ordering is exact while no two keys
    /// share a hash, so the first insert that would make two share one
    /// reports it and the map rebuilds as [`PropIndex::Tree`]; the bound holds
    /// either way. Keys of up to eight bytes and one length never share one.
    #[cfg(feature = "safe-sandbox")]
    HashTree { entries: BTreeMap<u64, u32> },
    /// The hostile-code fallback: exact string ordering. Keys are cloned
    /// only after the map crosses the index threshold; the authoritative
    /// insertion-ordered vectors remain unchanged. `key_bytes` is the
    /// capacity of the cloned keys (each its length), kept in step so a heap
    /// audit does not walk the tree to size it.
    #[cfg(feature = "safe-sandbox")]
    Tree {
        entries: BTreeMap<String, u32>,
        key_bytes: usize,
    },
    /// Pre-W19: one flat `Vec<(tag, slot)>`.
    Inter {
        table: Vec<(u32, u32)>,
        mask: usize,
        len: usize,
        /// Deleted slots of the owning map that no entry names (see
        /// [`ObjMap::delete_at`]).
        holes: usize,
    },
    /// W19 M1: parallel `tags` / `slots`, same length, same bucket index.
    /// INVARIANT: `tags.len() == slots.len() == mask + 1`, a bucket is occupied
    /// iff `slots[i] != PROP_EMPTY`, and `tags[i]` is meaningful only then.
    Split {
        tags: Vec<u32>,
        slots: Vec<u32>,
        mask: usize,
        len: usize,
        /// As for `Inter`.
        holes: usize,
    },
}

impl PropIndex {
    fn with_capacity(n: usize) -> PropIndex {
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = n;
            return PropIndex::HashTree {
                entries: BTreeMap::new(),
            };
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            // Capacity for `n` entries at < 3/4 load, minimum 32, power of two.
            let cap = (n * 4 / 3 + 1).next_power_of_two().max(32);
            Self::with_capacity_kind(cap, split_propindex_enabled())
        }
    }

    /// `with_capacity` with the layout NAMED rather than latched — the seam the
    /// differential test drives both representations through in one process.
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    fn with_capacity_kind(cap: usize, split: bool) -> PropIndex {
        debug_assert!(cap.is_power_of_two() && cap >= 32);
        if split {
            PropIndex::Split {
                tags: vec![0; cap],
                slots: vec![PROP_EMPTY; cap],
                mask: cap - 1,
                len: 0,
                holes: 0,
            }
        } else {
            PropIndex::Inter {
                table: vec![(0, PROP_EMPTY); cap],
                mask: cap - 1,
                len: 0,
                holes: 0,
            }
        }
    }

    fn build(keys: &[String]) -> Box<PropIndex> {
        let mut ix = PropIndex::with_capacity(keys.len());
        for (i, k) in keys.iter().enumerate() {
            if !ix.insert(k, i as u32) {
                return Self::collided(keys);
            }
        }
        Box::new(ix)
    }

    /// The index for `keys` once two of them have shared a hash: the
    /// string-ordered tree, which has no hash to share. Only the hash-ordered
    /// tree ever reports a collision.
    #[cfg_attr(not(feature = "safe-sandbox"), allow(unused_variables))]
    fn collided(keys: &[String]) -> Box<PropIndex> {
        #[cfg(feature = "safe-sandbox")]
        {
            let mut ix = PropIndex::Tree {
                entries: BTreeMap::new(),
                key_bytes: 0,
            };
            for (i, k) in keys.iter().enumerate() {
                let inserted = ix.insert(k, i as u32);
                debug_assert!(inserted, "the string tree has no collisions");
            }
            Box::new(ix)
        }
        #[cfg(not(feature = "safe-sandbox"))]
        unreachable!("only the safe profile's hash-ordered tree collides")
    }

    /// Position in `keys` of the entry equal to `key`, confirmed by compare.
    #[inline]
    fn find(&self, keys: &[String], key: &str) -> Option<usize> {
        self.find_tagged(keys, key, prop_tag(key))
    }

    /// B219: `find` with the key's tag supplied by the caller. The dynamic
    /// append path (`obj["prefix" + i] = v`) hashes one key for the presence
    /// probe and then again for the table insert; threading the tag pays for
    /// exactly one of those. The tag MUST be `prop_tag(key)` — it is only an
    /// accelerator (every hit is still confirmed by a real string compare), so
    /// a wrong tag can only cause a miss, never a wrong answer.
    #[inline]
    fn find_tagged(&self, keys: &[String], key: &str, tag: u32) -> Option<usize> {
        #[cfg(feature = "safe-sandbox")]
        match self {
            PropIndex::HashTree { entries } => {
                let _ = tag;
                // No two keys share a hash, so a key that is here is the one
                // its hash names; any other key that hashes alike is absent.
                let slot = *entries.get(&seeded_bytes_hash(key.as_bytes()))? as usize;
                return key_eq(&keys[slot], key).then_some(slot);
            }
            PropIndex::Tree { entries, .. } => {
                let _ = tag;
                return entries.get(key).copied().map(|slot| slot as usize);
            }
            _ => {}
        }
        debug_assert_eq!(tag, prop_tag(key), "find_tagged: caller's tag is wrong");
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => unreachable!(),
            PropIndex::Inter { table, mask, .. } => {
                let mask = *mask;
                let Some(table) = table.get(..=mask) else {
                    return None;
                };
                let mut i = tag as usize & mask;
                loop {
                    let (st, ss) = table[i];
                    if ss == PROP_EMPTY {
                        return None;
                    }
                    if st == tag && key_eq(&keys[ss as usize], key) {
                        return Some(ss as usize);
                    }
                    i = (i + 1) & mask;
                }
            }
            PropIndex::Split {
                tags, slots, mask, ..
            } => {
                let mask = *mask;
                let (Some(slots), Some(tags)) = (slots.get(..=mask), tags.get(..=mask)) else {
                    return None;
                };
                let mut i = tag as usize & mask;
                loop {
                    let ss = slots[i];
                    if ss == PROP_EMPTY {
                        return None;
                    }
                    if tags[i] == tag && key_eq(&keys[ss as usize], key) {
                        return Some(ss as usize);
                    }
                    i = (i + 1) & mask;
                }
            }
        }
    }

    #[inline]
    fn cap(&self) -> usize {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { entries } => entries.len(),
            #[cfg(feature = "safe-sandbox")]
            PropIndex::Tree { entries, .. } => entries.len(),
            PropIndex::Inter { mask, .. } | PropIndex::Split { mask, .. } => mask + 1,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { entries } => entries.len(),
            #[cfg(feature = "safe-sandbox")]
            PropIndex::Tree { entries, .. } => entries.len(),
            PropIndex::Inter { len, .. } | PropIndex::Split { len, .. } => *len,
        }
    }

    fn resident_bytes(&self) -> usize {
        match self {
            // As for the string tree, below: an overcount of the node
            // overhead of a 12-byte entry.
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { entries } => std::mem::size_of::<Self>()
                .saturating_add(entries.len().saturating_mul(HASH_TREE_ENTRY_BYTES)),
            #[cfg(feature = "safe-sandbox")]
            PropIndex::Tree { entries, key_bytes } => {
                // std's B-tree node fanout/layout is private. 128 bytes per
                // entry plus owned string capacity deliberately overcounts its
                // current node overhead while keeping heap audits stable.
                debug_assert_eq!(
                    *key_bytes,
                    entries
                        .keys()
                        .fold(0usize, |n, key| n.saturating_add(key.capacity())),
                    "the tree's key_bytes drifted from its keys"
                );
                std::mem::size_of::<Self>()
                    .saturating_add(entries.len().saturating_mul(128))
                    .saturating_add(*key_bytes)
            }
            PropIndex::Inter { table, .. } => vec_capacity_bytes(table),
            PropIndex::Split { tags, slots, .. } => {
                vec_capacity_bytes(tags).saturating_add(vec_capacity_bytes(slots))
            }
        }
    }

    /// About what one more entry for a key of `key_len` bytes adds to
    /// [`Self::resident_bytes`]: the tree's per-entry charge and the clone,
    /// or a flat table's two buckets at its load factor.
    #[inline]
    fn entry_bytes(&self, key_len: usize) -> usize {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } => {
                let _ = key_len;
                HASH_TREE_ENTRY_BYTES
            }
            #[cfg(feature = "safe-sandbox")]
            PropIndex::Tree { .. } => 128 + key_len,
            PropIndex::Inter { .. } | PropIndex::Split { .. } => {
                let _ = key_len;
                2 * std::mem::size_of::<(u32, u32)>()
            }
        }
    }

    /// Record `slot` under `key`. The caller guarantees the key is absent
    /// (every insertion path misses in `pos()` first). `false`: the key was
    /// not recorded because another key has its hash (see `HashTree`), and
    /// the caller rebuilds the index with `collided`.
    #[must_use]
    fn insert(&mut self, key: &str, slot: u32) -> bool {
        self.insert_tagged(key, slot, prop_tag(key))
    }

    /// B219: `insert` with the key's tag supplied by the caller (see
    /// `find_tagged` for why a wrong tag cannot corrupt a lookup).
    #[must_use]
    fn insert_tagged(&mut self, key: &str, slot: u32, tag: u32) -> bool {
        #[cfg(feature = "safe-sandbox")]
        if let PropIndex::HashTree { entries } = self {
            let _ = tag;
            return match entries.entry(seeded_bytes_hash(key.as_bytes())) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(slot);
                    true
                }
                std::collections::btree_map::Entry::Occupied(_) => false,
            };
        }
        #[cfg(feature = "safe-sandbox")]
        if let PropIndex::Tree { entries, key_bytes } = self {
            let _ = tag;
            // The mutation must not live inside `debug_assert!`: its argument
            // is removed in release builds, which would leave every production
            // safe-profile index empty.
            let key = key.to_owned();
            *key_bytes = key_bytes.saturating_add(key.capacity());
            let previous = entries.insert(key, slot);
            debug_assert!(previous.is_none());
            return true;
        }
        if (self.len() + 1) * 4 >= self.cap() * 3 {
            self.grow();
        }
        debug_assert_eq!(tag, prop_tag(key), "insert_tagged: caller's tag is wrong");
        self.insert_raw(tag, slot);
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => unreachable!(),
            PropIndex::Inter { len, .. } | PropIndex::Split { len, .. } => *len += 1,
        }
        true
    }

    fn insert_raw(&mut self, tag: u32, slot: u32) {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => unreachable!(),
            PropIndex::Inter { table, mask, .. } => {
                let mut i = tag as usize & *mask;
                while table[i].1 != PROP_EMPTY {
                    i = (i + 1) & *mask;
                }
                table[i] = (tag, slot);
            }
            PropIndex::Split {
                tags, slots, mask, ..
            } => {
                let mut i = tag as usize & *mask;
                while slots[i] != PROP_EMPTY {
                    i = (i + 1) & *mask;
                }
                tags[i] = tag;
                slots[i] = slot;
            }
        }
    }

    /// Unrecord `slot` (whose key hashes to `tag`) after the owning map's
    /// `Vec::remove(slot)`: backward-shift-delete its table entry, then
    /// decrement every stored slot above `slot` (those keys all shifted down one
    /// position). The caller guarantees the entry exists — `pos()` just found the
    /// key through this very index.
    ///
    /// Both arms run the SAME two passes over the SAME buckets in the same
    /// order; only the physical layout differs. Without `renumber` the second
    /// pass is skipped: the owning map left `slot` in place as a hole, so no
    /// other key moved.
    fn remove_slot(&mut self, tag: u32, slot: u32, renumber: bool) {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => unreachable!(),
            PropIndex::Inter {
                table, mask, len, ..
            } => {
                let mask = *mask;
                // Walk the probe chain to the entry recording `slot` (tags can
                // collide; slot values are unique across the table).
                let mut j = tag as usize & mask;
                while table[j].1 != slot {
                    debug_assert!(table[j].1 != PROP_EMPTY, "remove_slot: entry missing");
                    j = (j + 1) & mask;
                }
                // Backward-shift deletion: free j, then pull forward any later
                // chain entry whose probe path runs through j (an entry at k with
                // ideal bucket b may move iff j ∈ [b, k) cyclically — otherwise a
                // find() probing from b would stop at the new hole before reaching it).
                table[j] = (0, PROP_EMPTY);
                let mut k = (j + 1) & mask;
                loop {
                    let (kt, ks) = table[k];
                    if ks == PROP_EMPTY {
                        break;
                    }
                    let ideal = kt as usize & mask;
                    if (j.wrapping_sub(ideal) & mask) < (k.wrapping_sub(ideal) & mask) {
                        table[j] = (kt, ks);
                        table[k] = (0, PROP_EMPTY);
                        j = k;
                    }
                    k = (k + 1) & mask;
                }
                *len -= 1;
                if renumber {
                    for e in table.iter_mut() {
                        if e.1 != PROP_EMPTY && e.1 > slot {
                            e.1 -= 1;
                        }
                    }
                }
            }
            PropIndex::Split {
                tags,
                slots,
                mask,
                len,
                ..
            } => {
                let mask = *mask;
                let mut j = tag as usize & mask;
                while slots[j] != slot {
                    debug_assert!(slots[j] != PROP_EMPTY, "remove_slot: entry missing");
                    j = (j + 1) & mask;
                }
                tags[j] = 0;
                slots[j] = PROP_EMPTY;
                let mut k = (j + 1) & mask;
                loop {
                    let ks = slots[k];
                    if ks == PROP_EMPTY {
                        break;
                    }
                    let kt = tags[k];
                    let ideal = kt as usize & mask;
                    if (j.wrapping_sub(ideal) & mask) < (k.wrapping_sub(ideal) & mask) {
                        tags[j] = kt;
                        slots[j] = ks;
                        tags[k] = 0;
                        slots[k] = PROP_EMPTY;
                        j = k;
                    }
                    k = (k + 1) & mask;
                }
                *len -= 1;
                // The renumber sweep, and the whole point of the split: one
                // contiguous u32 store per entry.
                if renumber {
                    renumber_above(slots, slot);
                }
            }
        }
    }

    /// Remove one authoritative property slot. The balanced safe-profile
    /// index owns the exact key; the ordinary flat layouts retain their stored
    /// tag/backward-shift protocol. Every later authoritative Vec slot shifts
    /// down in either representation.
    fn remove(&mut self, key: &str, slot: u32) {
        #[cfg(feature = "safe-sandbox")]
        if let PropIndex::HashTree { entries } = self {
            let removed = entries.remove(&seeded_bytes_hash(key.as_bytes()));
            debug_assert_eq!(removed, Some(slot));
            for value in entries.values_mut() {
                if *value > slot {
                    *value -= 1;
                }
            }
            return;
        }
        #[cfg(feature = "safe-sandbox")]
        if let PropIndex::Tree { entries, key_bytes } = self {
            // As above, perform the state change outside the debug-only check.
            let removed = entries.remove_entry(key);
            debug_assert_eq!(removed.as_ref().map(|(_, s)| *s), Some(slot));
            if let Some((key, _)) = removed {
                *key_bytes = key_bytes.saturating_sub(key.capacity());
            }
            for value in entries.values_mut() {
                if *value > slot {
                    *value -= 1;
                }
            }
            return;
        }
        self.remove_slot(prop_tag(key), slot, true);
    }

    /// Holes left by [`ObjMap::delete_at`] in the owning map: slots that no
    /// entry names. Always 0 for the safe profile's trees, which never hold
    /// one.
    #[inline]
    fn holes(&self) -> usize {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => 0,
            PropIndex::Inter { holes, .. } | PropIndex::Split { holes, .. } => *holes,
        }
    }

    /// Unrecord `slot` (`key`'s), which the owning map keeps as a hole: no
    /// other slot moves, so nothing is renumbered. The flat layouts only.
    fn forget(&mut self, key: &str, slot: u32) {
        self.remove_slot(prop_tag(key), slot, false);
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => {
                unreachable!("the safe profile's maps never hold holes")
            }
            PropIndex::Inter { holes, .. } | PropIndex::Split { holes, .. } => *holes += 1,
        }
    }

    /// The owning map dropped its holes, moving each slot `s` to `to[s]`:
    /// rewrite every entry to match.
    fn remap(&mut self, to: &[u32]) {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => {
                unreachable!("the safe profile's maps never hold holes")
            }
            PropIndex::Inter { table, holes, .. } => {
                for e in table.iter_mut() {
                    if e.1 != PROP_EMPTY {
                        e.1 = to[e.1 as usize];
                    }
                }
                *holes = 0;
            }
            PropIndex::Split { slots, holes, .. } => {
                for s in slots.iter_mut() {
                    if *s != PROP_EMPTY {
                        *s = to[*s as usize];
                    }
                }
                *holes = 0;
            }
        }
    }

    /// Double and rehash from the stored tags (bucket = `tag & mask`).
    /// Preserves the variant — an index never changes layout mid-life.
    fn grow(&mut self) {
        match self {
            #[cfg(feature = "safe-sandbox")]
            PropIndex::HashTree { .. } | PropIndex::Tree { .. } => return,
            PropIndex::Inter { table, mask, .. } => {
                let cap = table.len() * 2;
                let old = std::mem::replace(table, vec![(0, PROP_EMPTY); cap]);
                *mask = cap - 1;
                for (tag, slot) in old {
                    if slot != PROP_EMPTY {
                        self.insert_raw(tag, slot);
                    }
                }
            }
            PropIndex::Split {
                tags, slots, mask, ..
            } => {
                let cap = slots.len() * 2;
                let old_tags = std::mem::replace(tags, vec![0; cap]);
                let old_slots = std::mem::replace(slots, vec![PROP_EMPTY; cap]);
                *mask = cap - 1;
                for (tag, slot) in old_tags.into_iter().zip(old_slots) {
                    if slot != PROP_EMPTY {
                        self.insert_raw(tag, slot);
                    }
                }
            }
        }
    }

    /// Debug-only structural check: the arrays are in lockstep, `len` counts the
    /// occupied buckets, every occupied bucket's tag is its key's tag, and every
    /// key round-trips through `find`. A tags/slots desync is a HIT ON THE WRONG
    /// SLOT — a silent wrong answer, not a crash — so this is the assertion that
    /// catches it.
    #[cfg(test)]
    fn verify(&self, keys: &[String]) {
        #[cfg(feature = "safe-sandbox")]
        if let PropIndex::HashTree { entries } = self {
            assert_eq!(entries.len(), keys.len());
            for (slot, key) in keys.iter().enumerate() {
                assert_eq!(
                    entries.get(&seeded_bytes_hash(key.as_bytes())),
                    Some(&(slot as u32))
                );
                assert_eq!(self.find(keys, key), Some(slot));
            }
            return;
        }
        #[cfg(feature = "safe-sandbox")]
        if let PropIndex::Tree { entries, .. } = self {
            assert_eq!(entries.len(), keys.len());
            for (slot, key) in keys.iter().enumerate() {
                assert_eq!(entries.get(key), Some(&(slot as u32)));
                assert_eq!(self.find(keys, key), Some(slot));
            }
            return;
        }
        let cap = self.cap();
        if let PropIndex::Split {
            tags, slots, mask, ..
        } = self
        {
            assert_eq!(tags.len(), slots.len(), "tags/slots length desync");
            assert_eq!(tags.len(), mask + 1, "arrays do not match mask");
        }
        let mut live = 0usize;
        for i in 0..cap {
            let (t, sl) = match self {
                #[cfg(feature = "safe-sandbox")]
                PropIndex::HashTree { .. } | PropIndex::Tree { .. } => unreachable!(),
                PropIndex::Inter { table, .. } => table[i],
                PropIndex::Split { tags, slots, .. } => (tags[i], slots[i]),
            };
            if sl == PROP_EMPTY {
                continue;
            }
            live += 1;
            assert!((sl as usize) < keys.len(), "slot {sl} out of range");
            assert_eq!(
                t,
                prop_tag(&keys[sl as usize]),
                "tag/slot desync at bucket {i}"
            );
        }
        assert_eq!(live, self.len(), "len disagrees with occupancy");
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(self.find(keys, k), Some(i), "key {k:?} lost");
        }
    }
}

/// Does `key` name an ELEMENT of an exotic object — a canonical decimal index,
/// or `"length"`? Deliberately allocation-free (unlike `canonical_index_str`,
/// which round-trips through `to_string`), because it runs on every structural
/// append to every `ObjMap` in the engine.
///
/// Conservative: it accepts any all-digit key with no redundant leading zero,
/// so `"4294967295"` and larger — which are ordinary NAMED properties, not
/// array indices — answer `true`. Over-reporting only costs a fast path.
#[inline]
pub(crate) fn key_names_element(key: &str) -> bool {
    let b = key.as_bytes();
    match b.first() {
        Some(&c) if c.is_ascii_digit() => {
            (b.len() == 1 || c != b'0') && b[1..].iter().all(|c| c.is_ascii_digit())
        }
        _ => key == "length",
    }
}

/// Parse the canonical decimal spelling of an ECMAScript Array index without
/// allocating.  `2^32 - 1` is deliberately excluded: it is a named property,
/// not an Array index, even though it is all decimal digits.
#[inline]
pub(crate) fn canonical_array_index_key(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.is_empty() || (b.len() > 1 && b[0] == b'0') || b.len() > 10 {
        return None;
    }
    let mut n = 0u32;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add((c - b'0') as u32)?;
    }
    (n != u32::MAX).then_some(n)
}

/// W25 sparse numeric side-index latch. `ZIPP_NO_SPARSE_NUM_INDEX=1` restores
/// the old stack-format + string-hash lookup path in the same binary.
#[inline]
fn sparse_num_index_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_SPARSE_NUM_INDEX").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

env_off_switch! {
    /// `ZIPP_NO_VAL_SLAB=1` makes every finalize-born literal carry an owned
    /// `Vec<Value>` (the pre-B187 representation) — the single-binary A/B for
    /// the literal value slab. Latched on first use.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn val_slab_enabled() = "ZIPP_NO_VAL_SLAB"
}

env_off_switch! {
    /// `ZIPP_NO_OBJ_POOL=1` disables the B187 stage-3 `Box<ObjMap>` recycle pool
    /// (every finalize-born literal takes a fresh allocation and every dead shell
    /// ships to the courier, the stage-2 behavior) — the single-binary A/B for
    /// the pool. Latched on first use.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn obj_pool_enabled() = "ZIPP_NO_OBJ_POOL"
}

env_off_switch! {
    /// `ZIPP_NO_OBJ_POOL_SORT=1` skips the address sort at trim (LIFO serve in
    /// push order, the pre-B196a behavior) — the single-binary A/B separating
    /// the sort's own cost from the locality it buys. Latched on first use.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn obj_pool_sort_enabled() = "ZIPP_NO_OBJ_POOL_SORT"
}

env_off_switch! {
    /// `ZIPP_NO_ARR_POOL_SORT=1` skips address-sorting `arr_pool` while keeping
    /// `obj_pool` address-sorted. Latched on first use.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn arr_pool_sort_enabled() = "ZIPP_NO_ARR_POOL_SORT"
}

env_off_switch! {
    /// `ZIPP_NO_OBJ_POOL_RUN_SORT=1` restores the full address sort at every
    /// post-major pool flush. By default the sorter first proves the common
    /// recycle shape -- an already-sorted retained prefix followed by one
    /// monotone sweep run -- and joins those runs in linear time. Any uncertainty
    /// falls back to the exact pre-existing full sort. Latched on first use.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn obj_pool_run_sort_enabled() = "ZIPP_NO_OBJ_POOL_RUN_SORT"
}

/// Address-order one recycle pool while preserving the FULL sort's result.
///
/// `split` is the pool length captured immediately before the sweep began.
/// The prefix must still be sorted from the previous flush; allocations only
/// pop its tail, and the sweep appends the newly-dead entries as a suffix. The
/// common suffix is monotone because those entries were themselves handed out
/// from the sorted tail. We accept only proofs that produce one globally
/// ascending sequence:
///
/// * ascending prefix + ascending suffix with a non-overlapping boundary;
/// * the same after reversing a descending suffix; or
/// * two non-overlapping runs in the opposite range order, joined by rotate.
///
/// A first-major prefix, stale/unsorted prefix, irregular suffix, overlapping
/// ranges, or a split invalidated by trimming takes the old full sort. The
/// bool result is mechanism telemetry only: true means the linear proof won.
#[cfg(not(feature = "safe-sandbox"))]
fn sort_recycle_pool_by_address<T, F>(
    pool: &mut [T],
    split: usize,
    prefix_sorted: bool,
    run_sort_enabled: bool,
    addr: F,
) -> bool
where
    F: Fn(&T) -> usize + Copy,
{
    #[inline]
    fn full<T, F>(pool: &mut [T], addr: F) -> bool
    where
        F: Fn(&T) -> usize + Copy,
    {
        // B271: the fallback shape is a few long monotone runs (pool pops come
        // off the sorted tail in descending order, fresh boxes arrive in
        // roughly ascending order once the pool runs dry), which the
        // run-detecting stable sort merges in about linear time; the
        // unstable sort paid the full n log n for it.
        pool.sort_by_key(|item| addr(item));
        false
    }

    if !run_sort_enabled || !prefix_sorted || split > pool.len() {
        return full(pool, addr);
    }

    // Validate the retained-prefix invariant in release builds too. This is
    // still O(n), versus the O(n log n) comparison sort it licenses us to
    // skip, and makes stale bookkeeping a performance miss rather than an
    // address-order change.
    if pool[..split]
        .windows(2)
        .any(|pair| addr(&pair[0]) > addr(&pair[1]))
    {
        return full(pool, addr);
    }

    let mut rises = false;
    let mut falls = false;
    for pair in pool[split..].windows(2) {
        let left = addr(&pair[0]);
        let right = addr(&pair[1]);
        rises |= left < right;
        falls |= left > right;
        if rises && falls {
            return full(pool, addr);
        }
    }
    if falls {
        pool[split..].reverse();
    }

    if split == 0 || split == pool.len() {
        debug_assert!(pool.windows(2).all(|pair| addr(&pair[0]) <= addr(&pair[1])));
        return true;
    }

    let prefix_last = addr(&pool[split - 1]);
    let suffix_first = addr(&pool[split]);
    if prefix_last <= suffix_first {
        debug_assert!(pool.windows(2).all(|pair| addr(&pair[0]) <= addr(&pair[1])));
        return true;
    }

    // The two individually-sorted runs may be disjoint in the other order.
    // Rotation joins them without allocation and preserves each run exactly.
    let suffix_last = addr(pool.last().expect("non-empty suffix"));
    let prefix_first = addr(&pool[0]);
    if suffix_last <= prefix_first {
        pool.rotate_left(split);
        debug_assert!(pool.windows(2).all(|pair| addr(&pair[0]) <= addr(&pair[1])));
        return true;
    }

    // Interleaving address ranges need a real merge; retaining the existing
    // in-place full sort is smaller and fail-closed for that uncommon shape.
    full(pool, addr)
}

/// Largest element-buffer CAPACITY the array pool retains: bounds both the
/// per-entry memory and the waste when a pop's capacity exceeds the ask.
/// 128 covers common medium DOM/AST query results without spilling to
/// `mi_malloc`/`mi_free`.
pub(crate) const ARR_POOL_MAX_CAP: usize = 128;

#[cfg(not(feature = "safe-sandbox"))]
const ARR_POOL_CLASSES: usize = 6;

#[cfg(not(feature = "safe-sandbox"))]
const ARR_POOL_CAPS: [usize; ARR_POOL_CLASSES] = [4, 8, 16, 32, 64, 128];

#[cfg(not(feature = "safe-sandbox"))]
#[inline(always)]
fn arr_pool_take_class(cap: usize) -> usize {
    debug_assert!((1..=ARR_POOL_MAX_CAP).contains(&cap));
    ((cap.saturating_sub(1) | 3).ilog2() - 1) as usize
}

#[cfg(not(feature = "safe-sandbox"))]
#[inline(always)]
fn arr_pool_push_class(cap: usize) -> usize {
    debug_assert!((ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&cap));
    (cap.ilog2() - 2) as usize
}

/// Largest string byte-buffer CAPACITY the byte pool retains (see
/// `Heap::byte_pool`). Five power-of-two size classes (`32..=512`) cover
/// medium HTML/text/selector strings while remaining demand-gated per class.
pub(crate) const BYTE_POOL_MAX_CAP: usize = 512;

#[cfg(not(feature = "safe-sandbox"))]
const BYTE_POOL_CLASSES: usize = 5;

#[cfg(not(feature = "safe-sandbox"))]
const BYTE_POOL_CAPS: [usize; BYTE_POOL_CLASSES] = [32, 64, 128, 256, 512];

#[cfg(not(feature = "safe-sandbox"))]
#[inline(always)]
fn byte_pool_take_class(cap: usize) -> usize {
    debug_assert!((1..=BYTE_POOL_MAX_CAP).contains(&cap));
    ((cap.saturating_sub(1) | 31).ilog2() - 4) as usize
}

#[cfg(not(feature = "safe-sandbox"))]
#[inline(always)]
fn byte_pool_push_class(cap: usize) -> usize {
    debug_assert!((BYTE_POOL_CAPS[0]..=BYTE_POOL_MAX_CAP).contains(&cap));
    (cap.ilog2() - 5) as usize
}

/// Largest closure upvalue-cell buffer CAPACITY `upval_pool` retains (for `3..=16` upvalues).
#[cfg(not(feature = "safe-sandbox"))]
const UPVAL_POOL_MAX_CAP: usize = 16;

/// Retained-shell FLOOR for the recycle pool (~450 KiB of shells): the trim
/// at each collection-done note keeps `max(2 * served, floor)` shells, so a
/// steady literal-churn loop ramps the pool to its whole inter-sweep window
/// within a few collections (doubling per sweep) while a phase change decays
/// it back toward the floor, the excess riding the same courier batch the
/// shells would have taken untrimmed.
#[cfg(not(feature = "safe-sandbox"))]
const OBJ_POOL_FLOOR: usize = 4096;

/// `ZIPP_NO_ATTRS_ELIDE=1` makes every map carry the explicit attribute
/// vector from birth (`PropAttrs::Mixed`), the pre-elision representation —
/// the single-binary A/B for the all-default elision. Latched on first use.
#[cfg(feature = "meter-only")]
#[inline(always)]
const fn attrs_elide_enabled() -> bool {
    true
}

env_off_switch! {
    #[cfg(not(feature = "meter-only"))]
    #[inline]
    fn attrs_elide_enabled() = "ZIPP_NO_ATTRS_ELIDE"
}

pub fn index_key(buf: &mut [u8; 20], i: usize) -> &str {
    let mut n = i;
    let mut p = buf.len();
    loop {
        p -= 1;
        buf[p] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    // Every byte written is ASCII, so this cannot fail.
    std::str::from_utf8(&buf[p..]).unwrap_or("")
}

mod static_key_stats {
    use super::*;

    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    static OBJECTS: AtomicU64 = AtomicU64::new(0);
    static APPENDS: AtomicU64 = AtomicU64::new(0);
    static MATERIALIZATIONS: AtomicU64 = AtomicU64::new(0);
    static JIT_OBJECTS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub(super) fn enabled() -> bool {
        match STATE.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::env_var_os("ZIPP_STATIC_KEY_STATS").is_some();
                STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }

    #[inline]
    pub(super) fn object() {
        if enabled() {
            OBJECTS.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn append() {
        if enabled() {
            APPENDS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A one-step `FinalizeObject` build commits `n` allocation-free appends
    /// at once; count them so the append figure keeps its per-field meaning
    /// across both lowerings.
    #[inline]
    pub(super) fn bulk_appends(n: usize) {
        if enabled() {
            APPENDS.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn materialize() {
        if enabled() {
            MATERIALIZATIONS.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(super) fn jit_object() {
        if enabled() {
            JIT_OBJECTS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn dump() -> (u64, u64, u64, u64) {
        (
            OBJECTS.load(Ordering::Relaxed),
            APPENDS.load(Ordering::Relaxed),
            MATERIALIZATIONS.load(Ordering::Relaxed),
            JIT_OBJECTS.load(Ordering::Relaxed),
        )
    }
}

/// `(planned object allocations, allocation-free planned appends, defensive
/// materializations, Tier-C planned-object helper allocations)`. Counters are active only with
/// `ZIPP_STATIC_KEY_STATS=1`, so the normal path pays one relaxed latch load.
pub fn static_key_plan_stats() -> (u64, u64, u64, u64) {
    static_key_stats::dump()
}

/// Record that Tier C executed its planned allocation helper. Kept distinct
/// from `OBJECTS` so tests can prove native execution rather than only native
/// compilation; the comparator may still route that helper to owned storage.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) fn note_static_key_jit_object() {
    static_key_stats::jit_object();
}

/// Authoritative insertion-ordered property names. Eligible object literals
/// share an immutable compiler-owned list while independently exposing only
/// the prefix whose values/attributes have actually been appended. Any
/// structural mismatch or mutation materializes that visible prefix first.
#[derive(Clone)]
pub enum PropKeys {
    Owned(Vec<String>),
    Planned {
        all: PlanHandle,
        visible_len: usize,
    },
}

impl Default for PropKeys {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

impl std::fmt::Debug for PropKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_ref().fmt(f)
    }
}

impl PartialEq for PropKeys {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl Eq for PropKeys {}

impl AsRef<[String]> for PropKeys {
    fn as_ref(&self) -> &[String] {
        match self {
            Self::Owned(keys) => keys,
            Self::Planned { all, visible_len } => &all.keys()[..*visible_len],
        }
    }
}

impl Deref for PropKeys {
    type Target = [String];

    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

impl<'a> IntoIterator for &'a PropKeys {
    type Item = &'a String;
    type IntoIter = std::slice::Iter<'a, String>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl PropKeys {
    /// The list's own buffer plus `string_bytes`, the caller's count of the
    /// key strings it owns (see [`ObjMap::key_bytes`]).
    #[inline]
    fn resident_bytes(&self, string_bytes: usize) -> usize {
        match self {
            // A planned list is compiler-owned and shared by every object made
            // from that literal; charging it per object would multiply the same
            // allocation. It is covered by the separate source/code limits.
            Self::Planned { .. } => 0,
            Self::Owned(keys) => vec_capacity_bytes(keys).saturating_add(string_bytes),
        }
    }

    /// The capacity of the key strings this list owns, counted. O(keys).
    fn owned_string_bytes(&self) -> usize {
        match self {
            Self::Planned { .. } => 0,
            Self::Owned(keys) => string_capacity_sum(keys),
        }
    }

    fn planned(plan: StaticKeyPlan) -> Self {
        Self::Planned {
            all: PlanHandle::owned(plan),
            visible_len: 0,
        }
    }

    /// The owned list, materializing a planned prefix first, and the
    /// capacity of the strings that materializing cloned (0 if none).
    fn make_owned(&mut self) -> (&mut Vec<String>, usize) {
        self.make_owned_with_extra(0)
    }

    /// Like `make_owned`, pre-reserving `extra` additional slots when
    /// materializing a `Planned` prefix so an immediate `push` does not
    /// reallocate a freshly-sized buffer.
    fn make_owned_with_extra(&mut self, extra: usize) -> (&mut Vec<String>, usize) {
        let materialized = match self {
            Self::Owned(_) => None,
            Self::Planned { all, visible_len } => {
                let n = *visible_len;
                let cap = if extra == 0 {
                    n
                } else {
                    n.saturating_add(extra).max(4)
                };
                let mut v = Vec::with_capacity(cap);
                v.extend_from_slice(&all.keys()[..n]);
                Some(v)
            }
        };
        let mut cloned = 0;
        if let Some(keys) = materialized {
            cloned = string_capacity_sum(&keys);
            *self = Self::Owned(keys);
            static_key_stats::materialize();
        }
        let Self::Owned(keys) = self else {
            unreachable!("planned keys were materialized")
        };
        (keys, cloned)
    }

    /// Advance an exact compiler-planned key. A mismatch leaves the plan
    /// untouched so the caller can materialize via its ordinary append path.
    fn advance_if_next(&mut self, key: &str) -> bool {
        let Self::Planned { all, visible_len } = self else {
            return false;
        };
        if all.keys().get(*visible_len).map(String::as_str) != Some(key) {
            return false;
        }
        *visible_len += 1;
        static_key_stats::append();
        true
    }

    fn is_planned(&self) -> bool {
        matches!(self, Self::Planned { .. })
    }
}

fn string_capacity_sum(keys: &[String]) -> usize {
    keys.iter()
        .fold(0usize, |n, key| n.saturating_add(key.capacity()))
}

/// [`ObjMap::key_bytes`] for a count of `n`.
fn key_bytes_count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Add `n` bytes to a [`ObjMap::key_bytes`] count; `u32::MAX` sticks.
#[inline]
fn key_bytes_add(count: &mut u32, n: usize) {
    if *count != u32::MAX {
        *count = key_bytes_count((*count as usize).saturating_add(n));
    }
}

/// Take `n` bytes off a [`ObjMap::key_bytes`] count; `u32::MAX` sticks.
#[inline]
fn key_bytes_sub(count: &mut u32, n: usize) {
    if *count != u32::MAX {
        debug_assert!(n <= *count as usize, "key_bytes undercounted");
        *count = count.saturating_sub(key_bytes_count(n));
    }
}

/// Slots a map must have before [`ObjMap::delete_at`] leaves a hole rather
/// than shifting every later slot down: below this the shift is cheaper than
/// skipping holes afterwards.
const HOLE_MIN_SLOTS: usize = 32;

/// `ZIPP_PROP_HOLES`: `0` turns holes off (every delete shifts, as before
/// they existed), `all` makes every delete from any map with owned keys
/// leave one, building the index holes need on demand — the setting the test
/// suites run under to reach every positional reader with one. Anything else,
/// or unset, is the shipped policy. Latched once. The safe profile never
/// holds a hole: its indexes are trees.
fn prop_holes_mode() -> u8 {
    if cfg!(feature = "safe-sandbox") {
        return 0;
    }
    if crate::WASM_STATIC_SWITCHES {
        return 1;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(u8::MAX);
    let s = STATE.load(Ordering::Relaxed);
    if s != u8::MAX {
        return s;
    }
    let mode = match crate::env_var("ZIPP_PROP_HOLES").as_deref() {
        Ok("0") => 0,
        Ok("all") => 2,
        _ => 1,
    };
    STATE.store(mode, Ordering::Relaxed);
    mode
}

/// The slot index of every property of an [`ObjMap`], in order: its slots
/// without the holes [`ObjMap::delete_at`] left. Exact-sized, so collecting
/// through it allocates once, as collecting a slice iterator did.
#[derive(Clone)]
pub struct Slots<'a> {
    /// The value column when the map holds holes (each a
    /// [`Value::PROP_HOLE`]); `None` when every slot is a property.
    vals: Option<&'a [Value]>,
    front: usize,
    back: usize,
    left: usize,
}

impl Iterator for Slots<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        while self.front < self.back {
            let i = self.front;
            self.front += 1;
            if self.vals.is_none_or(|v| v[i].bits() != Value::PROP_HOLE.bits()) {
                self.left -= 1;
                return Some(i);
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl DoubleEndedIterator for Slots<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<usize> {
        while self.front < self.back {
            self.back -= 1;
            let i = self.back;
            if self.vals.is_none_or(|v| v[i].bits() != Value::PROP_HOLE.bits()) {
                self.left -= 1;
                return Some(i);
            }
        }
        None
    }
}

impl ExactSizeIterator for Slots<'_> {}

/// A JS object: insertion-ordered string-keyed properties.
#[derive(Default)]
#[repr(C)]
pub struct ObjMap {
    // `#[repr(C)]`, hot fields first: an inline-cache hit reads `shape`,
    // `class` and `is_ctor` and then `vals`, which in the compiler's order
    // were spread over 80 bytes of the box (two cache lines, sometimes
    // three); here they are its first 40. The size stays 112.
    /// This object's hidden class — see [`crate::shape`]. A redundant summary of
    /// `keys` + `attrs`, maintained by the same methods that mutate them, so an
    /// inline cache can ask "same layout?" with one integer compare instead of
    /// pinning an object IDENTITY (which is what makes the current caches fall
    /// off a cliff past a handful of instances).
    ///
    /// [`shape::DICT`] means "not describable as a sequence of appends" — a key
    /// was deleted, or an existing property's attributes were redefined. Nothing
    /// depends on a shape being present, only on it being correct when it is.
    shape: u32,
    /// Heap index of the class this object is an instance of (`new C()`), used
    /// for prototype-style method lookup and `instanceof`. `None` for a plain
    /// object literal. Own properties (the fields) live in `keys`/`vals`;
    /// methods are resolved through the class, so they stay non-enumerable.
    pub class: Option<u32>,
    /// True for the built-in constructor globals (Object/Array/Map/…), which are
    /// modelled as objects but are callable constructors: `typeof` reports
    /// "function" and they satisfy IsConstructor. False for ordinary objects and
    /// the namespace globals (Reflect/Math/JSON).
    pub is_ctor: bool,
    /// This map is a class's materialized `C.prototype` (`Vm::prototype_of`).
    /// Instances resolve declared members through the `ClassData` member
    /// tables for as long as those tables still describe this object, so every
    /// mutation of it must reach a slow path that can record the divergence
    /// (`Vm::note_class_proto_mutation`): the in-place data-store fast paths
    /// decline such a map, and `mark_class_proto` pins its shape to DICT so no
    /// shape-keyed way can serve it. Fits existing bool padding.
    pub class_proto: bool,
    /// `[[Extensible]]`: whether new own properties may be added. Cleared by
    /// `Object.preventExtensions`/`seal`/`freeze`. Default `true`.
    pub extensible: bool,
    /// `Object.freeze` on an object whose elements live outside this map;
    /// see `sealed`.
    pub frozen: bool,
    /// PRIVATE since the B187 stage-1 migration (like `attrs`/`index`): all
    /// access goes through the `val_*`/`vals_*` methods so the storage can
    /// change underneath — the planned literal-born representation keeps the
    /// contiguity the JIT's scale-8 loads require while dropping the per-
    /// object `Vec` header round-trip.
    vals: ValStore,
    /// PRIVATE since dictionary holes (see [`ObjMap::delete_at`]): a slot of
    /// the list can hold no property, so every read of it goes through the
    /// accessors that know which slots do.
    keys: PropKeys,
    /// Per-property attributes, parallel to `keys`/`vals` (a property descriptor's
    /// writable/enumerable/configurable + accessor get/set). For a DATA property
    /// `vals[i]` is the value; for an ACCESSOR `vals[i]` is the getter and
    /// `attrs[i].setter` the setter. PRIVATE (like `index`): all access goes
    /// through the `attr_*`/`attrs_*` methods below, which is what lets the
    /// common all-default case store nothing — see [`PropAttrs`].
    attrs: PropAttrs,
    /// Lazy hash index over `keys` (see [`PropIndex`]): `None` (linear scan)
    /// until the map reaches [`PROP_INDEX_THRESHOLD`] keys, maintained by
    /// `set`/`define` on append and rebuilt/dropped by `remove`. PRIVATE so
    /// the keys⇄index invariant is owned entirely by this impl block — code
    /// that mutates `keys` structurally must go through these methods.
    /// `Clone` clones the table verbatim, which is valid because the clone
    /// has identical keys at identical slots.
    index: Option<Box<PropIndex>>,
    /// Allocation-free lookup for canonical numeric keys. Sparse Arrays store
    /// present elements in this string-keyed map; hashing a freshly formatted
    /// decimal string on every read dominated their hot path. The table is
    /// created lazily only for maps that actually acquire an Array index, so an
    /// ordinary named-property object pays one nullable pointer and no heap
    /// allocation. Slots point into the authoritative parallel vectors.
    numeric_index: Option<Box<NumIndex>>,
    /// The capacity of the key strings `keys` owns, kept in step by every
    /// change to the list, so a heap audit sizes the map without visiting
    /// each key. That visit was most of an audit: a sandbox embedding with
    /// a heap ceiling spent a quarter of a dictionary-heavy run summing the
    /// keys of 60-property objects. `u32::MAX` means at least that much,
    /// and is counted afresh when asked. Fits existing padding.
    key_bytes: u32,
    /// `[[IsRawJSON]]`: set only on the frozen objects returned by
    /// `JSON.rawJSON`. `JSON.isRawJSON` reports it, and `JSON.stringify` emits
    /// the object's `"rawJSON"` string property verbatim instead of serialising.
    pub is_raw_json: bool,
    /// Explicit Object.seal / Object.freeze markers. For a PLAIN object the
    /// per-property `attrs` already encode sealed/frozen, but an exotic object
    /// whose elements live OUTSIDE this map (a dense Array's Vec, a TypedArray's
    /// buffer) has no per-element attrs, so seal/freeze on it is recorded here
    /// (`frozen` sits with the hot fields above).
    pub sealed: bool,
    /// Does any key in this map name an ELEMENT of the exotic object it hangs
    /// off — a canonical decimal index, or `"length"`? Maintained by the same
    /// three appends and one removal that maintain `shape`, and read only
    /// through [`ObjMap::overlays_elements`].
    ///
    /// It exists because ~15 dense-array fast paths ask "can an element of this
    /// array be shadowed?" and answer it with `arr_props.contains_key(idx)` —
    /// the presence of ANY entry. A RegExp match result always has one (it is
    /// where `index`/`input`/`groups` live) and so falls off every one of them:
    /// `m.map(…)`, `m.slice(1)`, `for (const x of m)`, `JSON.stringify(m)` and
    /// every JIT'd `m[i]` (which deopts to the interpreter). None of those four
    /// names can shadow an element, so the precise question is this bit.
    has_element_key: bool,
    /// Bit 0 (`OBJ_FLAG_PLANNED_FAILED`): a planned literal observed a mutation
    /// or an out-of-order AppendDataProp.
    /// Bit 1 (`OBJ_FLAG_DICT_PINNED`): an exotic/namespace/global/arr_proto map
    /// pinned to dictionary mode for good (`pin_dict` / `pin_mirror_dict`), so
    /// `object_mirror_fid` never sets the plain-object bit (`FID_MIRROR_CLASS`)
    /// even if `refresh_mirror` runs later.
    /// Fits in the single byte formerly held by `planned_append_failed`,
    /// preserving ObjMap's pinned 112-byte size.
    extra_flags: u8,
}

const OBJ_FLAG_PLANNED_FAILED: u8 = 1 << 0;
const OBJ_FLAG_DICT_PINNED: u8 = 1 << 1;
/// Bit 2 (`OBJ_FLAG_INLINE_ADD`): `keys` is `PropKeys::Planned` with a borrowed
/// `PlanHandle`, `vals` is `ValStore::Slab`, `attrs` is `PropAttrs::AllData`,
/// `index` is `None`, `!has_element_key`, and `shape != DICT`. Permits zero-FFI
/// inline property/symbol appends in compiled stubs (`emit_mega_set_prop_stub`,
/// `emit_keyed_memo_set_stub`) while `slab_len < owner.cap`.
pub(crate) const OBJ_FLAG_INLINE_ADD: u8 = 1 << 2;

impl Clone for ObjMap {
    /// Field by field, except `key_bytes`, which is counted again: a cloned
    /// `String`'s capacity is its length, not the original's capacity.
    fn clone(&self) -> Self {
        let keys = self.keys.clone();
        ObjMap {
            key_bytes: key_bytes_count(keys.owned_string_bytes()),
            keys,
            vals: self.vals.clone(),
            attrs: self.attrs.clone(),
            class: self.class,
            extensible: self.extensible,
            is_ctor: self.is_ctor,
            is_raw_json: self.is_raw_json,
            sealed: self.sealed,
            frozen: self.frozen,
            index: self.index.clone(),
            numeric_index: self.numeric_index.clone(),
            has_element_key: self.has_element_key,
            extra_flags: self.extra_flags & !OBJ_FLAG_INLINE_ADD,
            class_proto: self.class_proto,
            shape: self.shape,
        }
    }
}

impl std::fmt::Debug for ObjMap {
    /// Every field but `key_bytes`: two maps with the same properties can
    /// hold different counts, since a planned key list owns no strings.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ObjMap {
            keys,
            vals,
            attrs,
            class,
            extensible,
            is_ctor,
            is_raw_json,
            sealed,
            frozen,
            index,
            numeric_index,
            has_element_key,
            extra_flags,
            class_proto,
            shape,
            key_bytes: _,
        } = self;
        f.debug_struct("ObjMap")
            .field("keys", keys)
            .field("vals", vals)
            .field("attrs", attrs)
            .field("class", class)
            .field("extensible", extensible)
            .field("is_ctor", is_ctor)
            .field("is_raw_json", is_raw_json)
            .field("sealed", sealed)
            .field("frozen", frozen)
            .field("index", index)
            .field("numeric_index", numeric_index)
            .field("has_element_key", has_element_key)
            .field("extra_flags", extra_flags)
            .field("class_proto", class_proto)
            .field("shape", shape)
            .finish()
    }
}

/// The VALUE column of an [`ObjMap`] (B187 stage 2). Ordinary objects own a
/// `Vec<Value>`; a FINALIZE-BORN literal instead borrows a fixed-capacity
/// cell from the heap's stable-chunk [`ValSlab`], which removes the
/// per-object `Vec` allocation, its 24-byte header initialization, and its
/// eventual free — the attributed bulk of the object build floor
/// (B187-scout: 80ns/object of pure construction against node's ~4).
///
/// CONTAINMENT INVARIANT (what makes the raw addresses sound): the `Slab` variant
/// is ONLY ever constructed by [`Heap::alloc_finalized`] and only ever lives
/// inside a heap slot or (B258) attached to a shell in the heap's own recycle
/// pool; every path that removes such an object from its slot (`free_slot`,
/// `replace`) either returns the cell to the slab or parks the shell in the
/// pool, whose every exit returns or refills the cell, the courier never
/// ships it, and VM teardown frees the chunks wholesale. The base
/// pointer aims into a `Box<[Value; VAL_SLAB_CHUNK]>` the heap owns for its
/// whole life — chunk boxes never move or shrink. The owner pointer aims at
/// one class in the heap's boxed class array, which likewise never moves even
/// if its `Heap`/`Vm` does. A structural mutation SPILLS to the `Vec` form,
/// publishes that replacement, and only then returns the old cell through its
/// exact owner. The caller's version bump already invalidates every cached
/// `vals` pointer, which is exactly the discipline the mirrors and identity
/// ways rely on today.
enum ValStore {
    Vec(Vec<Value>),
    /// `base` and the owner address are exposed-provenance pointers stored as
    /// integers. The owner's low five (alignment-guaranteed zero) address bits
    /// carry `len` 1..=16, keeping this variant at two machine words and the
    /// whole enum at the 24-byte `Vec` size. The containment invariant above
    /// is the Send/aliasing argument: the heap is single-threaded and slab
    /// objects never cross threads. Compiled OUT of the hardened
    /// `safe-sandbox` build, which forbids `unsafe`; that build always takes
    /// the `Vec` form.
    #[cfg(not(feature = "safe-sandbox"))]
    Slab {
        base: usize,
        owner_and_len: usize,
    },
}

#[cfg(not(feature = "safe-sandbox"))]
const VAL_SLAB_OWNER_LEN_BITS: usize = 6;
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) const VAL_SLAB_OWNER_LEN_MASK: usize = (1 << VAL_SLAB_OWNER_LEN_BITS) - 1;

impl ValStore {
    #[inline]
    fn is_slab(&self) -> bool {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            matches!(self, ValStore::Slab { .. })
        }
        #[cfg(feature = "safe-sandbox")]
        {
            false
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            ValStore::Vec(v) => v.len(),
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab { owner_and_len, .. } => owner_and_len & VAL_SLAB_OWNER_LEN_MASK,
        }
    }

    #[cfg_attr(feature = "wasm-lite", inline(always))]
    #[cfg_attr(not(feature = "wasm-lite"), inline)]
    fn as_slice(&self) -> &[Value] {
        match self {
            ValStore::Vec(v) => v,
            // SAFETY: the containment invariant — base aims at a live,
            // heap-owned, immovable chunk with at least `len` initialized
            // slots (alloc_finalized wrote them before publishing).
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab {
                base,
                owner_and_len,
            } => unsafe {
                std::slice::from_raw_parts(
                    std::ptr::with_exposed_provenance::<Value>(*base),
                    owner_and_len & VAL_SLAB_OWNER_LEN_MASK,
                )
            },
        }
    }

    #[cfg_attr(feature = "wasm-lite", inline(always))]
    #[cfg_attr(not(feature = "wasm-lite"), inline)]
    fn as_mut_slice(&mut self) -> &mut [Value] {
        match self {
            ValStore::Vec(v) => v,
            // SAFETY: as `as_slice`, plus exclusive access via `&mut self`.
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab {
                base,
                owner_and_len,
            } => unsafe {
                std::slice::from_raw_parts_mut(
                    std::ptr::with_exposed_provenance_mut::<Value>(*base),
                    *owner_and_len & VAL_SLAB_OWNER_LEN_MASK,
                )
            },
        }
    }

    #[inline]
    fn as_ptr(&self) -> *const Value {
        match self {
            ValStore::Vec(v) => v.as_ptr(),
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab { base, .. } => std::ptr::with_exposed_provenance::<Value>(*base),
        }
    }

    #[inline]
    fn get(&self, i: usize) -> Option<&Value> {
        self.as_slice().get(i)
    }

    /// Return `store`'s cell through the stable class owner encoded in it.
    /// The caller must first replace every published reference to that cell.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn return_slab_cell(store: ValStore) {
        let ValStore::Slab {
            base,
            owner_and_len,
        } = store
        else {
            debug_assert!(false, "only a slab store has a cell to return");
            return;
        };
        let owner_addr = owner_and_len & !VAL_SLAB_OWNER_LEN_MASK;
        // SAFETY: `owner_addr` was exposed from the matching class in
        // `Heap::alloc_finalized`. That class lives in a Box for the entire
        // Heap lifetime, and containment guarantees this method runs only on
        // the owning mutator while the Heap is alive. The store was replaced
        // before this call, so no live safe reference can still reach `base`.
        unsafe {
            let owner = std::ptr::with_exposed_provenance_mut::<ValSlabClass>(owner_addr);
            debug_assert!(!owner.is_null());
            (*owner).free_cell(base);
        }
    }

    /// Replace a slab store by an empty owned store and return its cell. Used
    /// before a dead shell can enter the object pool or courier.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn strip_slab(&mut self) {
        if matches!(self, ValStore::Slab { .. }) {
            let old = std::mem::replace(self, ValStore::Vec(Vec::new()));
            Self::return_slab_cell(old);
        }
    }

    /// Structural growth: a `Slab` store fills its cell's free slots in place
    /// and SPILLS to the `Vec` form once the cell is full. The Vec (including
    /// the new value) is fully allocated and published before the old cell
    /// goes home, so allocation failure cannot leave the object pointing at
    /// a returned cell. The caller's key-add version bump invalidates every
    /// cached pointer, per the field doc.
    fn push(&mut self, v: Value) {
        match self {
            ValStore::Vec(vec) => vec.push(v),
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab { base, owner_and_len } => {
                let len = *owner_and_len & VAL_SLAB_OWNER_LEN_MASK;
                // SAFETY: the owner address was exposed from the class that
                // carved this cell, which lives in a Box for the heap's whole
                // life (see `return_slab_cell`).
                let cap = unsafe {
                    (*std::ptr::with_exposed_provenance::<ValSlabClass>(
                        *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK,
                    ))
                    .cap
                };
                if len < cap {
                    // SAFETY: the cell has `cap` slots inside a live chunk and
                    // belongs to this store alone (the containment invariant).
                    unsafe { *std::ptr::with_exposed_provenance_mut::<Value>(*base).add(len) = v };
                    *owner_and_len += 1;
                    return;
                }
                let s = self.as_slice();
                let mut vec = Vec::with_capacity((s.len() * 2).max(8));
                vec.extend_from_slice(s);
                vec.push(v);
                let old = std::mem::replace(self, ValStore::Vec(vec));
                Self::return_slab_cell(old);
            }
        }
    }

    fn remove(&mut self, i: usize) -> Value {
        match self {
            ValStore::Vec(vec) => vec.remove(i),
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab { .. } => {
                let mut vec = self.as_slice().to_vec();
                let out = vec.remove(i);
                let old = std::mem::replace(self, ValStore::Vec(vec));
                Self::return_slab_cell(old);
                out
            }
        }
    }

    #[inline]
    fn capacity_bytes(&self) -> usize {
        match self {
            ValStore::Vec(v) => vec_capacity_bytes(v),
            // Slab memory is owned and counted WHOLESALE at the heap level
            // (`Heap::resident_bytes` adds every chunk), which over-counts
            // unused cells rather than under-counting — the safe direction
            // for the sandbox ceilings.
            #[cfg(not(feature = "safe-sandbox"))]
            ValStore::Slab { .. } => 0,
        }
    }
}

impl std::ops::Index<usize> for ValStore {
    type Output = Value;
    // A size-first build leaves an `#[inline]` hint as a call, and these two
    // are every read and write of an object's value slot.
    #[cfg_attr(feature = "wasm-lite", inline(always))]
    #[cfg_attr(not(feature = "wasm-lite"), inline)]
    fn index(&self, i: usize) -> &Value {
        &self.as_slice()[i]
    }
}

impl std::ops::IndexMut<usize> for ValStore {
    #[cfg_attr(feature = "wasm-lite", inline(always))]
    #[cfg_attr(not(feature = "wasm-lite"), inline)]
    fn index_mut(&mut self, i: usize) -> &mut Value {
        &mut self.as_mut_slice()[i]
    }
}

impl Clone for ValStore {
    /// A clone always materializes the `Vec` form: the containment invariant
    /// ties each slab cell to exactly ONE heap slot, so a copy must not
    /// alias it.
    fn clone(&self) -> Self {
        ValStore::Vec(self.as_slice().to_vec())
    }
}

impl std::fmt::Debug for ValStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl Default for ValStore {
    fn default() -> Self {
        ValStore::Vec(Vec::new())
    }
}

/// Capacity classes for the literal/instance slab: covers 1..=32 fields
/// (including 17-field Babel NodePath/Scope and TypeScript AST nodes).
#[cfg(not(feature = "safe-sandbox"))]
const VAL_SLAB_CLASS_COUNT: usize = 7;

/// Bucket index in `Heap::obj_pool` for recycled shells carrying no slab cell.
#[cfg(not(feature = "safe-sandbox"))]
const OBJ_POOL_OTHER: usize = VAL_SLAB_CLASS_COUNT;

/// Total buckets in `Heap::obj_pool`: one per `ValSlabClass` (0..7) so shells
/// reuse their attached slab cells with zero class mismatch, plus `OBJ_POOL_OTHER`.
#[cfg(not(feature = "safe-sandbox"))]
const OBJ_POOL_BUCKETS: usize = VAL_SLAB_CLASS_COUNT + 1;

/// Keep the small literal classes close to their actual length, plus 24- and
/// 32-slot classes so constructor instances with 17..=32 fields (e.g., Babel's
/// 17-field `NodePath`, `Scope`, TypeScript AST nodes) use contiguous slab
/// cells, `ready_take`, `ready_recycle`, and `obj_pool` instead of spilling to
/// per-object `mi_malloc` `Box<ObjMap>` + `Vec<Value>`.
#[cfg(not(feature = "safe-sandbox"))]
#[inline]
pub(crate) fn val_slab_class(count: usize) -> Option<u8> {
    match count {
        1..=4 => Some(0),
        5 => Some(1),
        6 => Some(2),
        7..=8 => Some(3),
        9..=16 => Some(4),
        17..=24 => Some(5),
        25..=32 => Some(6),
        _ => None,
    }
}

#[cfg(not(feature = "safe-sandbox"))]
#[inline]
fn val_slab_class_cap(class: u8) -> usize {
    match class {
        0 => 4,
        1 => 5,
        2 => 6,
        3 => 8,
        4 => 16,
        5 => 24,
        6 => 32,
        _ => unreachable!("invalid value-slab class {class}"),
    }
}

/// One capacity class of the literal value slab: heap-owned, never-moving
/// chunk boxes carved into fixed-`cap` cells, with a base-pointer free list.
/// Freeing and allocating are a Vec push/pop; chunks are only ever released
/// wholesale when the heap itself drops.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(align(64))]
struct ValSlabClass {
    chunks: Vec<Box<[Value; VAL_SLAB_CHUNK]>>,
    /// Bases of returned cells, ready for reuse.
    free: Vec<usize>,
    /// Next unused offset (in `Value`s) within the LAST chunk.
    cursor: usize,
    /// The slots of every cell this class carves, which an append fills in
    /// place before it spills (`ValStore::push`); 0 spills every append.
    cap: usize,
}

// The tagged-owner representation above depends on all five low address bits
// being zero. Keep this compile-time proof next to the type that supplies it.
#[cfg(not(feature = "safe-sandbox"))]
const _: () = assert!(std::mem::align_of::<ValSlabClass>() >= (1 << VAL_SLAB_OWNER_LEN_BITS));
#[cfg(not(feature = "safe-sandbox"))]
const _: () = assert!(std::mem::size_of::<ValSlabClass>().is_power_of_two());

/// Values per chunk box (32 KiB of `Value`s): big enough that chunk
/// allocation is rare, small enough that a mostly-dead slab is not a large
/// retained overhead.
#[cfg(not(feature = "safe-sandbox"))]
const VAL_SLAB_CHUNK: usize = 4096;

#[cfg(not(feature = "safe-sandbox"))]
impl ValSlabClass {
    const fn new() -> Self {
        Self::with_cap(0)
    }

    const fn with_cap(cap: usize) -> Self {
        ValSlabClass {
            chunks: Vec::new(),
            free: Vec::new(),
            cursor: VAL_SLAB_CHUNK, // forces the first chunk on first use
            cap,
        }
    }

    fn alloc_cell(&mut self, cap: usize) -> usize {
        if let Some(base) = self.free.pop() {
            return base;
        }
        if self.cursor + cap > VAL_SLAB_CHUNK {
            self.grow_chunk();
        }
        let chunk = self.chunks.last_mut().expect("chunk just ensured");
        let base = unsafe { chunk.as_mut_ptr().add(self.cursor) }.expose_provenance();
        self.cursor += cap;
        base
    }

    /// A new chunk, built on the heap where it lives: `Box::new([v; N])`
    /// built its 32 KiB on the stack and copied it over, and inlined, that
    /// frame was every allocating caller's, probed page by page at each call
    /// (`__chkstk`: an object literal's handler reserved 33 KB to make a
    /// two-key object).
    #[cold]
    #[inline(never)]
    fn grow_chunk(&mut self) {
        let chunk: Box<[Value]> = vec![Value::UNDEFINED; VAL_SLAB_CHUNK].into_boxed_slice();
        let chunk: Box<[Value; VAL_SLAB_CHUNK]> = chunk.try_into().expect("VAL_SLAB_CHUNK values");
        self.chunks.push(chunk);
        self.cursor = 0;
    }

    #[inline]
    fn free_cell(&mut self, base: usize) {
        debug_assert!(
            self.chunks.iter().any(|chunk| {
                let start = chunk.as_ptr().expose_provenance();
                let bytes = VAL_SLAB_CHUNK * std::mem::size_of::<Value>();
                let offset = base.wrapping_sub(start);
                offset < bytes && offset.is_multiple_of(std::mem::size_of::<Value>())
            }),
            "ValStore returned a cell to a foreign slab owner"
        );
        debug_assert!(
            !self.free.contains(&base),
            "ValStore returned the same slab cell twice"
        );
        self.free.push(base);
    }

    fn resident_bytes(&self) -> usize {
        self.chunks.len() * VAL_SLAB_CHUNK * std::mem::size_of::<Value>()
            + vec_capacity_bytes(&self.chunks)
            + vec_capacity_bytes(&self.free)
    }
}

/// An empty plain object, made and installed ahead of its use, for a literal
/// or a constructor to take without a call: its slot is a young
/// `HeapObj::Object`, its map holds an empty planned key list and an empty
/// slab cell, and nothing refers to it. Taking one is filling these fields.
///
/// Compiled code reads `map` at +0, `vals` at +8 and `idx` at +16.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ReadyObj {
    /// The `ObjMap`, its box owned by the object's slot.
    map: usize,
    /// The first slot of its value cell.
    vals: usize,
    idx: u32,
}

/// The ready objects of one slab class, `next..end` of `buf`. Compiled code
/// takes from the front through `next`, and falls to a helper at `end`.
///
/// A ready object is an ordinary garbage object until it is taken, so the
/// collector needs nothing for them: a collection just empties the window
/// (`Heap::ready_abandon`), and the sweep frees those left like any others.
///
/// They come from two places. A minor sweep turns the plain objects it finds
/// dead straight into ready ones, up to what the class took in the last
/// epoch (`Heap::ready_recycle`): a short-lived object's slot, map and cell
/// stay together, and tearing them apart to build them again was most of what
/// it cost. Past that, `Heap::ready_refill` makes a batch by the allocating
/// path. An object the sweep made was not counted live until the window that
/// holds it runs out (`uncounted`), which is when the collection trigger looks.
///
/// Compiled code reads `next` at +0 and `end` at +8.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
pub(crate) struct ReadyClass {
    next: usize,
    end: usize,
    /// The first of this window.
    start: usize,
    buf: Vec<ReadyObj>,
    /// How many the next refill makes.
    batch: usize,
    /// Taken this epoch, before this window.
    taken: usize,
    /// How many the next sweep keeps ready.
    demand: usize,
    /// The window's objects are not in `Heap::live` yet.
    uncounted: bool,
}

#[cfg(not(feature = "safe-sandbox"))]
impl ReadyClass {
    /// Take from the whole of `buf`.
    fn open(&mut self) {
        self.start = self.buf.as_ptr().expose_provenance();
        self.next = self.start;
        self.end = self.start + self.buf.len() * std::mem::size_of::<ReadyObj>();
    }
}

/// A pre-allocated empty `HeapObj::Cell` slot pool (`next..end` of `buf`).
/// Compiled `MakeCell`/`MakeCellTdz` pops a slot index (`u32`) inline and
/// stores the initial value directly into `cell_vals_mirror[idx]`.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
pub(crate) struct ReadyCells {
    pub(crate) next: usize,
    pub(crate) end: usize,
    start: usize,
    buf: Vec<u32>,
    batch: usize,
    taken: usize,
    demand: usize,
    uncounted: bool,
}

#[cfg(not(feature = "safe-sandbox"))]
impl ReadyCells {
    fn new() -> Self {
        Self {
            next: 0,
            end: 0,
            start: 0,
            buf: Vec::new(),
            batch: READY_BATCH_MIN,
            taken: 0,
            demand: 0,
            uncounted: false,
        }
    }

    fn open(&mut self) {
        self.start = self.buf.as_ptr().expose_provenance();
        self.next = self.start;
        self.end = self.start + self.buf.len() * std::mem::size_of::<u32>();
    }
}

/// Upvalue capacity supported inline on each ready closure (`0..=8` on 64-bit,
/// `0..=4` on 32-bit, zero heap allocation).
#[allow(dead_code)]
pub(crate) const READY_CLOSURE_UPVALS: usize = INLINE_UPVALS_CAP;

/// Pre-allocated ready closures (`next..end` of `buf` of `u32` slot indices),
/// mirroring [`ReadyCells`]. Each slot already holds an inline `HeapObj::Closure`
/// with `HotMirror::CLEAR`, `this_mirror = UNDEFINED`, `upvals_mirror = 0`.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
pub(crate) struct ReadyClosures {
    pub(crate) next: usize,
    pub(crate) end: usize,
    start: usize,
    buf: Vec<u32>,
    batch: usize,
    taken: usize,
    demand: usize,
    uncounted: bool,
}

#[cfg(not(feature = "safe-sandbox"))]
impl ReadyClosures {
    fn new() -> Self {
        Self {
            next: 0,
            end: 0,
            start: 0,
            buf: Vec::new(),
            batch: READY_BATCH_MIN,
            taken: 0,
            demand: 0,
            uncounted: false,
        }
    }

    fn open(&mut self) {
        self.start = self.buf.as_ptr().expose_provenance();
        self.next = self.start;
        self.end = self.start + self.buf.len() * std::mem::size_of::<u32>();
    }
}

/// Pre-allocated `HeapObj::Func(0)` slots (`next..end` of `buf` of `u32` slot
/// indices), mirroring [`ReadyClosures`]. Each slot already holds `HeapObj::Func(0)`
/// with `HotMirror { shape: DICT, fid: 0, vals: 0 }` and `GEN_YOUNG | GEN_LEAF`.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
pub(crate) struct ReadyFuncs {
    pub(crate) next: usize,
    pub(crate) end: usize,
    start: usize,
    buf: Vec<u32>,
    batch: usize,
    taken: usize,
    demand: usize,
    uncounted: bool,
}

#[cfg(not(feature = "safe-sandbox"))]
impl ReadyFuncs {
    fn new() -> Self {
        Self {
            next: 0,
            end: 0,
            start: 0,
            buf: Vec::new(),
            batch: READY_BATCH_MIN,
            taken: 0,
            demand: 0,
            uncounted: false,
        }
    }

    fn open(&mut self) {
        self.start = self.buf.as_ptr().expose_provenance();
        self.next = self.start;
        self.end = self.start + self.buf.len() * std::mem::size_of::<u32>();
    }
}

/// Capacity of pre-allocated `HeapObj::Array` slots in [`ReadyArrays`].
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) const READY_ARRAY_CAP: usize = 4;

/// Pre-allocated ready dense `HeapObj::Array` slots (`next..end` of `buf` of
/// `u32` slot indices), mirroring [`ReadyClosures`]. Each slot already holds a
/// `HeapObj::Array` with `capacity >= READY_ARRAY_CAP`, `len == 0`,
/// `HotMirror::CLEAR`, and a settled `arr_mirror[idx] = [ptr, 0]`.
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
pub(crate) struct ReadyArrays {
    pub(crate) next: usize,
    pub(crate) end: usize,
    start: usize,
    buf: Vec<u32>,
    batch: usize,
    taken: usize,
    demand: usize,
    uncounted: bool,
}

#[cfg(not(feature = "safe-sandbox"))]
impl ReadyArrays {
    fn new() -> Self {
        Self {
            next: 0,
            end: 0,
            start: 0,
            buf: Vec::new(),
            batch: READY_BATCH_MIN,
            taken: 0,
            demand: 0,
            uncounted: false,
        }
    }

    fn open(&mut self) {
        self.start = self.buf.as_ptr().expose_provenance();
        self.next = self.start;
        self.end = self.start + self.buf.len() * std::mem::size_of::<u32>();
    }
}

/// Probed byte offsets of `HeapObj::Array(Vec<Value>)`'s `ptr`, `cap`, and `len`
/// fields within a 64-byte `HeapObj` slot, for inline `NewArray`, `Array.push`,
/// and `Array.pop`.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[derive(Clone, Copy)]
pub(crate) struct ArrayLayout {
    pub(crate) cap_off: i32,
    pub(crate) len_off: i32,
}

/// Probe and verify [`ArrayLayout`] once; returns `None` (fail-closed to the
/// helper) if this binary's enum/Vec layout disagrees with the probe.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) fn array_layout() -> Option<ArrayLayout> {
    static LAYOUT: std::sync::OnceLock<Option<ArrayLayout>> = std::sync::OnceLock::new();
    *LAYOUT.get_or_init(|| {
        if std::mem::size_of::<HeapObj>() != 64 || std::mem::size_of::<usize>() != 8 {
            return None;
        }
        let probe = |cap: usize, len: usize| -> Option<(i32, i32, i32)> {
            let mut v = Vec::with_capacity(cap);
            for i in 0..len {
                v.push(Value::int(i as i32));
            }
            let ptr = v.as_ptr().expose_provenance();
            let obj = HeapObj::Array(v);
            let words = unsafe {
                std::slice::from_raw_parts(std::ptr::from_ref(&obj).cast::<usize>(), 8)
            };
            let mut ptr_off = None;
            let mut cap_off = None;
            let mut len_off = None;
            for (w_idx, &w) in words.iter().enumerate() {
                let off = (w_idx * 8) as i32;
                if w == ptr && ptr_off.is_none() {
                    ptr_off = Some(off);
                } else if w == cap && cap_off.is_none() {
                    cap_off = Some(off);
                } else if w == len && len_off.is_none() {
                    len_off = Some(off);
                }
            }
            Some((ptr_off?, cap_off?, len_off?))
        };
        let (p1, c1, l1) = probe(7, 3)?;
        let (p2, c2, l2) = probe(19, 11)?;
        if p1 != p2 || c1 != c2 || l1 != l2 || p1 == c1 || p1 == l1 || c1 == l1 {
            return None;
        }
        Some(ArrayLayout {
            cap_off: c1,
            len_off: l1,
        })
    })
}

/// Probed byte offsets of `HeapObj::Closure`'s inline fields within a `HeapObj`
/// slot, for inline `MakeClosure`/`MakeArrow` and `Upvals::Vals` reads.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[derive(Clone, Copy)]
pub(crate) struct ClosureLayout {
    pub(crate) func_off: i32,
    pub(crate) this_off: i32,
    pub(crate) upvals_tag_off: i32,
    pub(crate) inline_len_off: i32,
    pub(crate) inline_slots_off: i32,
    pub(crate) vals_tag: u8,
    pub(crate) vals_len_off: i32,
    pub(crate) vals_off: i32,
}

/// Probe and verify [`ClosureLayout`] once; returns `None` (fail-closed to the
/// helper) if this binary's enum layout disagrees with the probe.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) fn closure_layout() -> Option<ClosureLayout> {
    static LAYOUT: std::sync::OnceLock<Option<ClosureLayout>> = std::sync::OnceLock::new();
    *LAYOUT.get_or_init(|| {
        if std::mem::size_of::<HeapObj>() != 64 {
            return None;
        }
        let obj = HeapObj::Closure {
            func: 0x1234_5678,
            upvalues: Upvals::from_slice(&[11, 22]),
            this_val: Value::UNDEFINED,
        };
        let base = std::ptr::from_ref(&obj).cast::<u8>().expose_provenance();
        let HeapObj::Closure {
            func,
            upvalues,
            this_val,
        } = &obj
        else {
            return None;
        };
        let upvals_tag_off = (std::ptr::from_ref(upvalues).cast::<u8>().expose_provenance() - base) as i32;
        let Upvals::Inline { len, slots } = upvalues else {
            return None;
        };
        let func_off = (std::ptr::from_ref(func).cast::<u8>().expose_provenance() - base) as i32;
        let this_off = (std::ptr::from_ref(this_val).cast::<u8>().expose_provenance() - base) as i32;
        let inline_len_off = (std::ptr::from_ref(len).cast::<u8>().expose_provenance() - base) as i32;
        let inline_slots_off =
            (std::ptr::from_ref(&slots[0]).cast::<u8>().expose_provenance() - base) as i32;

        let obj_vals = HeapObj::Closure {
            func: 0x1234_5678,
            upvalues: Upvals::from_vals(&[Value::int(11), Value::int(22), Value::int(33)]),
            this_val: Value::UNDEFINED,
        };
        let base_v = std::ptr::from_ref(&obj_vals).cast::<u8>().expose_provenance();
        let HeapObj::Closure {
            upvalues: uv_ref,
            ..
        } = &obj_vals
        else {
            return None;
        };
        let upvals_tag_off_v = (std::ptr::from_ref(uv_ref).cast::<u8>().expose_provenance() - base_v) as i32;
        if upvals_tag_off_v != upvals_tag_off {
            return None;
        }
        let vals_tag = unsafe { *std::ptr::from_ref(uv_ref).cast::<u8>() };
        let Upvals::Vals { len: vlen, vals } = uv_ref else {
            return None;
        };
        let vals_len_off = (std::ptr::from_ref(vlen).cast::<u8>().expose_provenance() - base_v) as i32;
        let vals_off = (std::ptr::from_ref(&vals[0]).cast::<u8>().expose_provenance() - base_v) as i32;

        // End-to-end self-verification on a fresh inline HeapObj::Closure (both Inline and Vals).
        let mut probe = HeapObj::Closure {
            func: 0,
            upvalues: Upvals::empty(),
            this_val: Value::UNDEFINED,
        };
        // SAFETY: offsets were just derived from the identical enum variant.
        unsafe {
            let p = std::ptr::from_mut(&mut probe).cast::<u8>();
            *(p.offset(func_off as isize).cast::<u32>()) = 42;
            *(p.offset(this_off as isize).cast::<u64>()) = Value::int(7).bits();
            *(p.offset(inline_len_off as isize)) = 2;
            let sp = p.offset(inline_slots_off as isize).cast::<u32>();
            sp.write(99);
            sp.add(1).write(100);
        }
        let HeapObj::Closure {
            func,
            upvalues,
            this_val,
        } = &probe
        else {
            return None;
        };
        if *func != 42 || *this_val != Value::int(7) || upvalues.as_cells() != Some(&[99, 100][..]) {
            return None;
        }
        let mut probe_v = HeapObj::Closure {
            func: 0,
            upvalues: Upvals::empty(),
            this_val: Value::UNDEFINED,
        };
        unsafe {
            let p = std::ptr::from_mut(&mut probe_v).cast::<u8>();
            *(p.offset(func_off as isize).cast::<u32>()) = 77;
            *(p.offset(this_off as isize).cast::<u64>()) = Value::int(5).bits();
            *(p.offset(upvals_tag_off as isize)) = vals_tag;
            *(p.offset(vals_len_off as isize)) = 3;
            let vp = p.offset(vals_off as isize).cast::<u64>();
            vp.write(Value::int(10).bits());
            vp.add(1).write(Value::int(20).bits());
            vp.add(2).write(Value::int(30).bits());
        }
        let HeapObj::Closure {
            func,
            upvalues,
            this_val,
        } = &probe_v
        else {
            return None;
        };
        if *func != 77
            || *this_val != Value::int(5)
            || upvalues.as_vals() != Some(&[Value::int(10), Value::int(20), Value::int(30)][..])
        {
            return None;
        }
        Some(ClosureLayout {
            func_off,
            this_off,
            upvals_tag_off,
            inline_len_off,
            inline_slots_off,
            vals_tag,
            vals_len_off,
            vals_off,
        })
    })
}

/// Byte offset of the `u32` function ID inside `HeapObj::Func(u32)` when
/// `size_of::<HeapObj>() == 64`, self-verified at startup for inline JIT `MakeFunc`.
#[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
pub(crate) fn func_layout() -> Option<i32> {
    static LAYOUT: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *LAYOUT.get_or_init(|| {
        if std::mem::size_of::<HeapObj>() != 64 {
            return None;
        }
        let obj = HeapObj::Func(0x1234_5678);
        let base = std::ptr::from_ref(&obj).cast::<u8>().expose_provenance();
        let HeapObj::Func(fid) = &obj else {
            return None;
        };
        let off = (std::ptr::from_ref(fid).cast::<u8>().expose_provenance() - base) as i32;
        let mut probe = HeapObj::Func(0);
        // SAFETY: `off` was just derived from the identical enum variant.
        unsafe {
            *(std::ptr::from_mut(&mut probe)
                .cast::<u8>()
                .offset(off as isize)
                .cast::<u32>()) = 42;
        }
        match probe {
            HeapObj::Func(42) => Some(off),
            _ => None,
        }
    })
}

/// A program that allocates a little pays for few; one that keeps allocating
/// reaches this many a refill.
#[cfg(not(feature = "safe-sandbox"))]
const READY_BATCH_MIN: usize = 8;
#[cfg(not(feature = "safe-sandbox"))]
const READY_BATCH_MAX: usize = 256;

/// The key plan of no keys, a ready object's until it is filled.
#[cfg(not(feature = "safe-sandbox"))]
fn empty_key_plan() -> &'static StaticKeyPlan {
    static EMPTY: std::sync::OnceLock<StaticKeyPlan> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| StaticKeyPlan::new(Vec::new()))
}

/// [`ReadyLayout`], from a map in the form a ready object has.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) fn ready_layout() -> ReadyLayout {
    let mut m = ObjMap::new();
    m.ready_keys();
    m.vals = ValStore::Slab {
        base: 0,
        owner_and_len: 0,
    };
    m.attrs = PropAttrs::AllData { len: 0 };
    let at = |p: *const u8, m: &ObjMap| {
        (p.expose_provenance() - std::ptr::from_ref(m).cast::<u8>().expose_provenance()) as i32
    };
    let (mut keys_all, mut keys_len, mut attrs_len, mut vals_base, mut vals_owner_len) =
        (0, 0, 0, 0, 0);
    if let PropKeys::Planned { all, visible_len } = &m.keys {
        keys_all = at(std::ptr::from_ref(all).cast(), &m);
        keys_len = at(std::ptr::from_ref(visible_len).cast(), &m);
    }
    if let PropAttrs::AllData { len } = &m.attrs {
        attrs_len = at(std::ptr::from_ref(len).cast(), &m);
    }
    if let ValStore::Slab {
        base,
        owner_and_len,
    } = &m.vals
    {
        vals_base = at(std::ptr::from_ref(base).cast(), &m);
        vals_owner_len = at(std::ptr::from_ref(owner_and_len).cast(), &m);
    }
    let shape = at(std::ptr::from_ref(&m.shape).cast(), &m);
    let class = at(std::ptr::from_ref(&m.class).cast(), &m);
    let extra_flags = at(std::ptr::from_ref(&m.extra_flags).cast(), &m);
    let extensible = at(std::ptr::from_ref(&m.extensible).cast(), &m);
    let is_ctor = at(std::ptr::from_ref(&m.is_ctor).cast(), &m);
    let class_proto = at(std::ptr::from_ref(&m.class_proto).cast(), &m);
    let val_slab_cap_off = core::mem::offset_of!(ValSlabClass, cap) as i32;
    let obj_stride = std::mem::size_of::<HeapObj>() as i32;
    let sample_box = Box::new(ObjMap::new());
    let sample_addr = std::ptr::from_ref(&*sample_box).expose_provenance();
    let sample_obj = HeapObj::Object(sample_box);
    // SAFETY: reading aligned usize words of a live `HeapObj::Object(Box<ObjMap>)`
    // to locate the `Box<ObjMap>` pointer word inside the enum.
    let obj_words = unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(&sample_obj).cast::<usize>(),
            std::mem::size_of::<HeapObj>() / std::mem::size_of::<usize>(),
        )
    };
    let word_idx = obj_words
        .iter()
        .position(|&w| w == sample_addr)
        .expect("Box<ObjMap> pointer word inside HeapObj::Object");
    let obj_box_off = (word_idx * std::mem::size_of::<usize>()) as i32;
    // The form was written just above: nothing here is left at zero but the
    // shape, the map's first field.
    assert!(
        shape == 0
            && keys_all != 0
            && keys_len != 0
            && attrs_len != 0
            && vals_base != 0
            && vals_owner_len != 0
            && extra_flags != 0
            && extensible != 0
            && is_ctor != 0
            && class_proto != 0
            && obj_stride > 0
            && (obj_stride as usize).is_multiple_of(std::mem::size_of::<usize>())
    );
    assert!(std::mem::size_of::<Option<u32>>() == 8);
    ReadyLayout {
        shape,
        keys_all,
        keys_len,
        attrs_len,
        vals_base,
        vals_owner_len,
        class,
        extra_flags,
        extensible,
        is_ctor,
        class_proto,
        val_slab_cap_off,
        obj_stride,
        obj_box_off,
    }
}

env_off_switch! {
    /// `ZIPP_NO_READY_OBJECTS=1`: every object takes the allocating path (the
    /// same-binary A/B).
    #[cfg(not(feature = "safe-sandbox"))]
    fn ready_objects_enabled() = "ZIPP_NO_READY_OBJECTS"
}

/// Where compiled code writes in a ready object's map. Enum payloads have no
/// `offset_of!`, so these are read off a real map once.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[derive(Clone, Copy)]
pub(crate) struct ReadyLayout {
    pub(crate) shape: i32,
    pub(crate) keys_all: i32,
    pub(crate) keys_len: i32,
    pub(crate) attrs_len: i32,
    pub(crate) vals_base: i32,
    pub(crate) vals_owner_len: i32,
    pub(crate) class: i32,
    pub(crate) extra_flags: i32,
    pub(crate) extensible: i32,
    pub(crate) is_ctor: i32,
    pub(crate) class_proto: i32,
    pub(crate) val_slab_cap_off: i32,
    pub(crate) obj_stride: i32,
    pub(crate) obj_box_off: i32,
}

/// The `ObjMap::class` word and the hot record's fid word of an instance of
/// `class`.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) fn class_words(class: u32) -> (u64, u32) {
    let mut m = ObjMap::new();
    m.class = Some(class);
    // `Option<u32>` is two initialized `u32`s when `Some`.
    // SAFETY: it is 8 bytes, 4-aligned; read unaligned, with no bit invalid.
    let word = unsafe { std::ptr::read_unaligned(std::ptr::from_ref(&m.class).cast::<u64>()) };
    (word, object_mirror_fid(&m))
}

/// The attribute column of an [`ObjMap`], with the all-default case elided.
///
/// Almost every object ever built — literals, class instances, JSON — has
/// nothing but writable/enumerable/configurable data properties, i.e. every
/// slot is exactly [`PropAttr::data()`]. Storing a 16-byte `PropAttr` per
/// property for that case cost one heap allocation (and one free at sweep)
/// per object, ~a third of a small object's allocator traffic — priced by
/// B176's finding that the allocator is where the object rows' time went.
/// `AllData { len }` stores only the count; the first deviating write
/// materializes the real vector and the map stays `Mixed` for life.
///
/// The IC caches raw `&attrs[i].setter` pointers ([`ObjMap::setter_ref`]).
/// That stays sound: a setter can only be cached AFTER an accessor property
/// exists, an accessor is a non-default attribute, so the map materialized
/// BEFORE the pointer was taken — `Mixed` never re-allocates on attribute
/// writes, and key adds (which can grow the vector) bump the object version
/// exactly as they did when they could grow `vals`.
/// Snapshot of a small plain source object for direct `CopyDataProperties`
/// into a non-empty plain target (`{ a: 1, ...src }`, `{ ...a, ...b }`).
pub(crate) enum DirectSpread {
    Planned {
        all: PlanHandle,
        vals: [Value; 32],
        len: usize,
    },
    Owned {
        keys: Vec<String>,
        vals: [Value; 32],
        len: usize,
    },
    Empty,
    Slow,
}

#[derive(Clone, Debug)]
enum PropAttrs {
    /// Every slot is `PropAttr::data()`; only the count is stored.
    AllData { len: u32 },
    /// At least one slot deviated (or the elision latch is off): the full
    /// parallel vector, exactly the pre-elision representation.
    Mixed(Vec<PropAttr>),
}

impl Default for PropAttrs {
    /// An empty column in the latched representation (`ObjMap` derives
    /// `Default`, so this must make the same choice `ObjMap::new` makes).
    fn default() -> Self {
        if attrs_elide_enabled() {
            PropAttrs::AllData { len: 0 }
        } else {
            PropAttrs::Mixed(Vec::new())
        }
    }
}

impl PropAttrs {
    const DEFAULT: PropAttr = PropAttr {
        writable: true,
        enumerable: true,
        configurable: true,
        accessor: false,
        setter: Value::UNDEFINED,
    };

    /// Is `a` bit-identical to the default data attribute? (`setter` compares
    /// by NaN-box bits; only `UNDEFINED` matches.)
    #[inline]
    fn is_default(a: &PropAttr) -> bool {
        a.writable && a.enumerable && a.configurable && !a.accessor && a.setter == Value::UNDEFINED
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            PropAttrs::AllData { len } => *len as usize,
            PropAttrs::Mixed(v) => v.len(),
        }
    }

    /// The slot's attributes; panics out of range in BOTH representations,
    /// preserving the parallel-vector indexing this replaced.
    #[cfg_attr(feature = "wasm-lite", inline(always))]
    #[cfg_attr(not(feature = "wasm-lite"), inline)]
    fn at(&self, i: usize) -> PropAttr {
        match self {
            PropAttrs::AllData { len } => {
                assert!(i < *len as usize, "attr index {i} out of range {len}");
                Self::DEFAULT
            }
            PropAttrs::Mixed(v) => v[i],
        }
    }

    /// The accessor bit alone — no `PropAttr` built, no `assert!` formatting
    /// in the inlined body (which is what keeps `at` out of line on hot
    /// re-checks). `false` for every slot of an all-default map and for an
    /// out-of-range `i`; callers wanting a range panic use `at`.
    #[inline]
    fn is_accessor(&self, i: usize) -> bool {
        match self {
            PropAttrs::AllData { .. } => false,
            PropAttrs::Mixed(v) => v.get(i).is_some_and(|a| a.accessor),
        }
    }

    /// `!attr.accessor && attr.writable` without materializing `PropAttr` or
    /// bounds-panic formatting. `true` for every in-range slot of an all-default map.
    #[inline]
    fn is_writable_data(&self, i: usize) -> bool {
        match self {
            PropAttrs::AllData { len } => i < *len as usize,
            PropAttrs::Mixed(v) => v.get(i).is_some_and(|a| !a.accessor && a.writable),
        }
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn get(&self, i: usize) -> Option<PropAttr> {
        match self {
            PropAttrs::AllData { len } => (i < *len as usize).then_some(Self::DEFAULT),
            PropAttrs::Mixed(v) => v.get(i).copied(),
        }
    }

    /// Switch to the explicit vector (a no-op if already there) and return it.
    fn materialize(&mut self) -> &mut Vec<PropAttr> {
        if let PropAttrs::AllData { len } = *self {
            *self = PropAttrs::Mixed(vec![Self::DEFAULT; len as usize]);
        }
        match self {
            PropAttrs::Mixed(v) => v,
            PropAttrs::AllData { .. } => unreachable!(),
        }
    }

    #[inline]
    fn push(&mut self, a: PropAttr) {
        match self {
            PropAttrs::AllData { len } if Self::is_default(&a) => *len += 1,
            _ => self.materialize().push(a),
        }
    }

    #[inline]
    fn remove(&mut self, i: usize) -> PropAttr {
        match self {
            PropAttrs::AllData { len } => {
                assert!(i < *len as usize, "attr index {i} out of range {len}");
                *len -= 1;
                Self::DEFAULT
            }
            PropAttrs::Mixed(v) => v.remove(i),
        }
    }

    #[inline]
    fn reserve_exact(&mut self, n: usize) {
        if let PropAttrs::Mixed(v) = self {
            v.reserve_exact(n);
        }
    }

    #[inline]
    fn iter(&self) -> impl Iterator<Item = PropAttr> + '_ {
        (0..self.len()).map(move |i| self.at(i))
    }

    #[inline]
    fn capacity_bytes(&self) -> usize {
        match self {
            PropAttrs::AllData { .. } => 0,
            PropAttrs::Mixed(v) => vec_capacity_bytes(v),
        }
    }
}

/// One property's attributes — the ECMAScript property-descriptor flags plus an
/// accessor pair. A data property uses `writable` and the parallel `vals` entry;
/// an accessor (`accessor == true`) uses `vals[i]` as the getter and `setter`.
#[derive(Clone, Copy, Debug)]
pub struct PropAttr {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
    pub accessor: bool,
    /// The setter function for an accessor property (`UNDEFINED` if none / data).
    pub setter: Value,
}

impl PropAttr {
    /// The default attributes for an ordinary created property (`obj.x = v`,
    /// object literals): a writable, enumerable, configurable data property.
    pub fn data() -> PropAttr {
        PropAttr {
            writable: true,
            enumerable: true,
            configurable: true,
            accessor: false,
            setter: Value::UNDEFINED,
        }
    }
}

impl ObjMap {
    #[inline]
    pub(crate) fn resident_bytes(&self) -> usize {
        let key_bytes = if self.key_bytes == u32::MAX {
            self.keys.owned_string_bytes()
        } else {
            self.key_bytes as usize
        };
        debug_assert_eq!(
            key_bytes,
            self.keys.owned_string_bytes(),
            "key_bytes drifted from the keys it counts"
        );
        let mut n = self
            .keys
            .resident_bytes(key_bytes)
            .saturating_add(self.vals.capacity_bytes())
            .saturating_add(self.attrs.capacity_bytes());
        if let Some(index) = &self.index {
            n = n.saturating_add(index.resident_bytes());
        }
        if let Some(index) = &self.numeric_index {
            n = n.saturating_add(index.resident_bytes());
        }
        n
    }

    /// Clear `OBJ_FLAG_INLINE_ADD` whenever a mutation may leave the map
    /// outside the zero-FFI inline-append representation.
    #[inline(always)]
    fn clear_inline_add(&mut self) {
        self.extra_flags &= !OBJ_FLAG_INLINE_ADD;
    }

    /// Recompute `OBJ_FLAG_INLINE_ADD` from the live map fields.
    #[inline(always)]
    fn refresh_inline_add_flag(&mut self) {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let ok = self.shape != crate::shape::DICT
                && !self.has_element_key
                && self.index.is_none()
                && matches!(&self.keys, PropKeys::Planned { all, .. } if all.is_borrowed())
                && self.vals.is_slab()
                && matches!(self.attrs, PropAttrs::AllData { .. });
            if ok {
                self.extra_flags |= OBJ_FLAG_INLINE_ADD;
            } else {
                self.extra_flags &= !OBJ_FLAG_INLINE_ADD;
            }
        }
    }

    /// Append an owned key, counting its string, and any planned prefix the
    /// append materialized, into `key_bytes`.
    fn push_key(&mut self, key: String) {
        self.clear_inline_add();
        let n = key.capacity();
        let index_entry = self
            .index
            .as_ref()
            .map_or(0, |index| index.entry_bytes(key.len()));
        let (keys, cloned) = self.keys.make_owned_with_extra(1);
        keys.push(key);
        key_bytes_add(&mut self.key_bytes, cloned.saturating_add(n));
        // About what an audit would charge the property: its key, its slots
        // in the key and value columns, and its index entry.
        note_grown_in_place(
            n + std::mem::size_of::<String>() + std::mem::size_of::<Value>() + index_entry,
        );
    }

    /// Remove the key at `i`, keeping `key_bytes` in step.
    fn remove_key(&mut self, i: usize) -> String {
        self.clear_inline_add();
        let (keys, cloned) = self.keys.make_owned();
        let key = keys.remove(i);
        key_bytes_add(&mut self.key_bytes, cloned);
        key_bytes_sub(&mut self.key_bytes, key.capacity());
        key
    }

    fn reserve_keys(&mut self, additional: usize) {
        self.clear_inline_add();
        let (keys, cloned) = self.keys.make_owned();
        keys.reserve_exact(additional);
        key_bytes_add(&mut self.key_bytes, cloned);
    }

    /// Make a new empty map's key list the empty plan, the form a ready
    /// object is filled from (see [`ReadyClass`]).
    #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
    fn ready_keys(&mut self) {
        self.keys = PropKeys::Planned {
            all: PlanHandle::of_static(empty_key_plan()),
            visible_len: 0,
        };
        self.refresh_inline_add_flag();
    }

    /// Empty a dead map into the form a ready object has, and say so: `false`,
    /// with nothing changed, for one that holds more than a plain object's
    /// planned keys and slab cell.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn ready_reset(&mut self, empty: &'static StaticKeyPlan, empty_borrow: bool) -> bool {
        if self.shape == crate::shape::DICT
            || !self.extensible
            || self.is_ctor
            || self.class_proto
            || self.frozen
            || self.sealed
            || self.is_raw_json
            || self.has_element_key
            || (self.extra_flags & !OBJ_FLAG_INLINE_ADD) != 0
            || self.index.is_some()
            || self.numeric_index.is_some()
        {
            return false;
        }
        let (PropKeys::Planned { all, visible_len }, ValStore::Slab { owner_and_len, .. }, PropAttrs::AllData { len }) =
            (&mut self.keys, &mut self.vals, &mut self.attrs)
        else {
            return false;
        };
        let handle = if empty_borrow {
            // SAFETY: `empty` is `'static`, so a borrowed handle outlives every map.
            unsafe { PlanHandle::borrowed(empty) }
        } else {
            PlanHandle::owned(empty.clone())
        };
        if all.is_borrowed() {
            // SAFETY: a borrowed handle owns no Arc refcount to drop.
            unsafe { std::ptr::write(all, handle) };
        } else {
            *all = handle;
        }
        *visible_len = 0;
        *owner_and_len &= !VAL_SLAB_OWNER_LEN_MASK;
        *len = 0;
        self.shape = crate::shape::EMPTY;
        self.class = None;
        self.key_bytes = 0;
        self.extra_flags = if empty_borrow { OBJ_FLAG_INLINE_ADD } else { 0 };
        true
    }

    /// Fill a ready object's map with `n` values, already in its cell, as
    /// `plan`'s literal.
    ///
    /// # Safety
    ///
    /// As [`PlanHandle::borrowed`], for `plan`.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    unsafe fn ready_fill(&mut self, plan: &StaticKeyPlan, n: usize, shape: u32) {
        if let PropKeys::Planned { all, visible_len } = &mut self.keys {
            // The handle replaced is the empty plan's, borrowed: no count to
            // give back.
            // SAFETY: this function's contract.
            unsafe { std::ptr::write(all, PlanHandle::borrowed(plan)) };
            *visible_len = n;
        }
        if let ValStore::Slab { owner_and_len, .. } = &mut self.vals {
            *owner_and_len |= n;
        }
        self.attrs = PropAttrs::AllData { len: n as u32 };
        self.shape = shape;
        if shape == crate::shape::DICT {
            self.clear_inline_add();
        }
    }

    /// Replace the whole key list, counting what the new one owns.
    fn set_keys(&mut self, keys: PropKeys) {
        self.clear_inline_add();
        self.key_bytes = key_bytes_count(keys.owned_string_bytes());
        self.keys = keys;
    }

    // ---- accessors ---------------------------------------------------------
    //
    // The three parallel `Vec`s are still public while the hidden-class
    // migration is in flight, but NEW code should go through these. They exist
    // so the layout can change underneath: a shape-based object stores its keys
    // and attributes in a SHARED descriptor rather than per-object vectors, and
    // every read site that names `m.keys[i]` directly would otherwise have to
    // change in the same commit that changes the layout.
    //
    // All of them are `#[inline]` and compile to exactly what the field access
    // compiled to, so converting a call site is a no-op you can land and measure
    // separately from the layout change itself.

    /// Number of own properties.
    #[inline]
    pub fn live_len(&self) -> usize {
        self.keys.len() - self.hole_count()
    }

    /// Whether the map holds no property.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_len() == 0
    }

    /// Number of slots, holes included (see [`ObjMap::delete_at`]): the bound
    /// of a slot index, not a property count.
    #[inline]
    pub fn slot_len(&self) -> usize {
        self.keys.len()
    }

    /// Slots that hold no property (see [`ObjMap::delete_at`]). Only a map
    /// with a flat index holds one.
    #[inline]
    fn hole_count(&self) -> usize {
        match &self.index {
            Some(ix) => ix.holes(),
            None => 0,
        }
    }

    /// Whether any slot holds no property (see [`ObjMap::delete_at`]).
    #[inline]
    pub fn has_holes(&self) -> bool {
        self.hole_count() != 0
    }

    /// Whether slot `i` holds no property. Meaningful for any `i` below
    /// `slot_len()`; only a map that `has_holes` answers `true`.
    #[inline]
    pub fn is_hole(&self, i: usize) -> bool {
        self.vals.as_slice()[i].bits() == Value::PROP_HOLE.bits()
    }

    /// The slot of every property, in order (see [`Slots`]).
    #[inline]
    pub fn slots(&self) -> Slots<'_> {
        let n = self.keys.len();
        let holes = self.hole_count();
        Slots {
            vals: (holes != 0).then(|| self.vals.as_slice()),
            front: 0,
            back: n,
            left: n - holes,
        }
    }

    /// The name of every property, in order.
    #[inline]
    pub fn keys_iter(&self) -> impl DoubleEndedIterator<Item = &String> + ExactSizeIterator + Clone + '_ {
        let keys: &[String] = &self.keys;
        self.slots().map(move |i| &keys[i])
    }

    /// The key list itself, for a caller asking which REPRESENTATION it is
    /// (a planned list is shared with the literal that made it). Its slots
    /// include holes; a planned list never holds one.
    #[cfg_attr(not(feature = "python"), allow(dead_code))]
    #[inline]
    pub(crate) fn prop_keys(&self) -> &PropKeys {
        &self.keys
    }

    /// `(slot, name)` of every property, in order: what
    /// `keys.iter().enumerate()` was before holes.
    #[inline]
    pub fn slot_keys(&self) -> impl DoubleEndedIterator<Item = (usize, &String)> + ExactSizeIterator + Clone + '_ {
        let keys: &[String] = &self.keys;
        self.slots().map(move |i| (i, &keys[i]))
    }

    /// The property name at slot `i`, or `None` past the end or at a hole.
    #[inline]
    pub fn key_get(&self, i: usize) -> Option<&str> {
        let k = self.keys.get(i)?;
        (!self.has_holes() || !self.is_hole(i)).then_some(k.as_str())
    }

    /// The property name at `i`. Panics out of range, exactly like the indexing
    /// it replaces — every caller has already established `i` from `pos()`.
    #[inline]
    pub fn key_at(&self, i: usize) -> &str {
        debug_assert!(!self.has_holes() || !self.is_hole(i), "key_at({i}) read a hole");
        &self.keys[i]
    }

    /// The stored value at `i` — the data value, or the GETTER for an accessor.
    #[cfg_attr(feature = "wasm-lite", inline(always))]
    #[cfg_attr(not(feature = "wasm-lite"), inline)]
    pub fn val_at(&self, i: usize) -> Value {
        debug_assert!(self.vals[i].bits() != Value::PROP_HOLE.bits(), "val_at({i}) read a hole");
        self.vals[i]
    }

    #[inline]
    pub fn attr_at(&self, i: usize) -> PropAttr {
        debug_assert!(!self.has_holes() || !self.is_hole(i), "attr_at({i}) read a hole");
        self.attrs.at(i)
    }

    /// `attr_at(i).accessor` without materializing the `PropAttr` — the one
    /// attribute bit the pristine-intrinsic warm re-checks read per call
    /// (`Vm::promise_pristine_bit_identical`). `false` out of range.
    #[inline]
    pub fn is_accessor_at(&self, i: usize) -> bool {
        self.attrs.is_accessor(i)
    }

    /// `!attr_at(i).accessor && attr_at(i).writable` without materializing `PropAttr`.
    #[inline]
    pub fn is_writable_data_at(&self, i: usize) -> bool {
        self.attrs.is_writable_data(i)
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn attr_get(&self, i: usize) -> Option<PropAttr> {
        self.attrs.get(i)
    }

    /// Number of value slots (parallel to `keys`/attrs; can disagree
    /// transiently mid-append, which some callers deliberately check).
    #[inline]
    pub fn vals_len(&self) -> usize {
        self.vals.len()
    }

    /// Append one value slot — the raw parallel-vec push; the caller owns the
    /// key/attr pushes and shape maintenance, as with the field access this
    /// replaces.
    #[allow(dead_code)] // total-API member; callers are configuration- and test-dependent
    #[inline]
    pub fn push_val(&mut self, v: Value) {
        self.vals.push(v);
        if !self.vals.is_slab() {
            self.clear_inline_add();
        }
    }

    #[allow(dead_code)] // total-API member; callers are configuration- and test-dependent
    #[inline]
    pub fn val_get(&self, i: usize) -> Option<Value> {
        self.vals.get(i).copied()
    }

    #[inline]
    pub fn val_get_ref(&self, i: usize) -> Option<&Value> {
        self.vals.get(i)
    }

    /// Every value slot, contiguously. This shape survives the planned store
    /// change: any future representation must stay contiguous (the JIT bakes
    /// scale-8 indexed loads through `vals_ptr`), so a slice view is the one
    /// read API that cannot be invalidated by it.
    #[inline]
    pub fn vals_slice(&self) -> &[Value] {
        self.vals.as_slice()
    }

    /// Raw base for value-mirror maintenance and IC fills (the non-cfg'd twin
    /// of [`ObjMap::vals_ptr`]).
    #[cfg_attr(not(all(feature = "jit", target_arch = "x86_64")), allow(dead_code))]
    #[inline]
    pub fn vals_ptr_raw(&self) -> *const Value {
        self.vals.as_ptr()
    }

    /// Mutable access to one slot's attributes. Prefer [`ObjMap::set_attr_at`]
    /// for redefinitions (it maintains `shape`); this is the raw parallel-vec
    /// write the direct field access used to be, for the construction and
    /// accessor-install paths whose shape discipline lives at the call site.
    #[inline]
    pub fn attr_mut(&mut self, i: usize) -> &mut PropAttr {
        self.clear_inline_add();
        let n = self.attrs.len();
        assert!(i < n, "attr index {i} out of range {n}");
        &mut self.attrs.materialize()[i]
    }

    /// Append one slot's attributes — the raw parallel-vec push. The caller
    /// owns the key/val pushes and any shape maintenance, exactly as with the
    /// direct field access this replaces. Part of the total accessor API: its
    /// callers are configuration-dependent (JIT emitters, tests), so the
    /// no-JIT sandbox build sees it unused; in the default build its callers
    /// are test code, so the lint sees none either. Kept: it is the ONLY
    /// public append, and the representation flip is meaningless without it.
    #[allow(dead_code)]
    #[inline]
    pub fn push_attr(&mut self, a: PropAttr) {
        self.attrs.push(a);
        if !self.attrs_all_data() {
            self.clear_inline_add();
        }
    }

    /// Every property's attributes in order, by value (`PropAttr` is
    /// `Copy`): one per [`ObjMap::slots`] entry.
    #[inline]
    pub fn attrs_iter(&self) -> impl Iterator<Item = PropAttr> + '_ {
        let holes = self.has_holes();
        self.attrs
            .iter()
            .enumerate()
            .filter(move |&(i, _)| !holes || !self.is_hole(i))
            .map(|(_, a)| a)
    }

    /// Number of attribute slots. Equals `len()` for a consistent map; the
    /// parallel vectors can disagree transiently mid-append, which is exactly
    /// what the callers that ask this are checking.
    #[cfg_attr(not(all(feature = "jit", target_arch = "x86_64")), allow(dead_code))]
    #[inline]
    pub fn attrs_len(&self) -> usize {
        self.attrs.len()
    }

    /// Might any slot hold an accessor (or otherwise deviate from default
    /// data attributes)? `false` is a proof of absence — the all-default
    /// representation cannot store a setter — which lets the GC skip the
    /// setter-tracing walk and enumeration skip per-slot `enumerable` checks.
    /// `true` only means "explicit attributes present", not "has accessors".
    #[inline]
    pub fn may_deviate_attrs(&self) -> bool {
        matches!(self.attrs, PropAttrs::Mixed(_))
    }

    /// The ADDRESS of slot `i`'s setter, for the accessor inline cache, which
    /// stores it and loads through it on later hits (guarded by the object
    /// version, which every key add bumps). Only meaningful for a slot that
    /// holds an accessor — callers check `attr_at(i).accessor` first.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn setter_ref(&self, i: usize) -> &Value {
        match &self.attrs {
            PropAttrs::Mixed(v) => &v[i].setter,
            // Only reachable for an accessor slot, which forces `Mixed`.
            PropAttrs::AllData { .. } => unreachable!("setter_ref on all-default attrs"),
        }
    }

    /// Overwrite the value in an EXISTING slot. Not a structural change: the key
    /// sequence is untouched, so no shape transition and no version bump.
    #[inline]
    pub fn set_val_at(&mut self, i: usize, v: Value) {
        self.vals[i] = v;
    }

    /// Overwrite an existing slot's attributes. Under shapes this becomes a
    /// transition, which is why it is a method rather than a field write.
    #[inline]
    pub fn set_attr_at(&mut self, i: usize, a: PropAttr) {
        let old = self.attrs.at(i);
        if old.writable != a.writable
            || old.enumerable != a.enumerable
            || old.configurable != a.configurable
            || old.accessor != a.accessor
        {
            self.shape_to_dict();
        }
        *self.attr_mut(i) = a;
    }

    /// `(name, value, attrs)` per own property, insertion order.
    #[inline]
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&str, Value, PropAttr)> + ExactSizeIterator {
        self.slots()
            .map(move |i| (&*self.keys[i], self.vals[i], self.attrs.at(i)))
    }

    /// This object's hidden class, or [`shape::DICT`] if it has none.
    #[inline]
    pub fn shape(&self) -> u32 {
        self.shape
    }

    /// Whether `shape()` may be used as a cache guard. `DICT` must never be
    /// compared for equality — two dictionary-mode objects share the sentinel
    /// while having nothing else in common — so this is the single place that
    /// question is answered.
    #[inline]
    pub fn shape_guardable(&self) -> bool {
        self.shape != crate::shape::DICT
    }

    /// Drop to dictionary mode: the layout stopped being a sequence of appends.
    #[inline]
    fn shape_to_dict(&mut self) {
        self.shape = crate::shape::DICT;
        self.clear_inline_add();
    }

    /// Check that this object's shape actually describes it, returning the first
    /// disagreement.
    ///
    /// A shape is a claim: "my keys are these, in this order, with these
    /// descriptor bits". Nothing native reads that claim TODAY, so a stale shape
    /// is invisible — every guard is receiver identity plus a version. The
    /// moment an emitted probe guards on a shape instead, a stale one is a hit
    /// on the wrong slot of the wrong object, silently. This is the check that
    /// makes the claim testable before anything depends on it.
    ///
    /// `DICT` is not checkable and is not meant to be: it is the sentinel for
    /// "no longer describable by appends", shared by every dictionary object,
    /// and `shape_guardable()` already refuses it.
    pub fn verify_shape(&self) -> Result<(), String> {
        #[cfg(not(feature = "safe-sandbox"))]
        if (self.extra_flags & OBJ_FLAG_INLINE_ADD) != 0 {
            let keys_ok = matches!(
                &self.keys,
                PropKeys::Planned { all, visible_len }
                    if all.is_borrowed() && *visible_len == self.vals.len()
            );
            let vals_ok = self.vals.is_slab();
            let attrs_ok = matches!(self.attrs, PropAttrs::AllData { len } if len as usize == self.vals.len());
            if !keys_ok
                || !vals_ok
                || !attrs_ok
                || self.index.is_some()
                || self.has_element_key
                || !self.shape_guardable()
            {
                return Err(format!(
                    "OBJ_FLAG_INLINE_ADD invariant broken on shape {} (keys_ok={keys_ok} vals_ok={vals_ok} attrs_ok={attrs_ok} idx={} elem={})",
                    self.shape,
                    self.index.is_some(),
                    self.has_element_key
                ));
            }
        }
        if !self.shape_guardable() {
            return Ok(());
        }
        let claimed = crate::shape::describe(self.shape);
        if claimed.len() != self.keys.len() {
            return Err(format!(
                "shape {} claims {} properties, object holds {}",
                self.shape,
                claimed.len(),
                self.keys.len()
            ));
        }
        for (i, (key, bits)) in claimed.iter().enumerate() {
            if **key != *self.keys[i] {
                return Err(format!(
                    "shape {} slot {} claims key {:?}, object holds {:?}",
                    self.shape, i, key, self.keys[i]
                ));
            }
            let a = self.attrs.at(i);
            let actual =
                crate::shape::attr_bits(a.writable, a.enumerable, a.configurable, a.accessor);
            if *bits != actual {
                return Err(format!(
                    "shape {} slot {} ({:?}) claims attr bits {:#04b}, object has {:#04b}",
                    self.shape, i, key, bits, actual
                ));
            }
        }
        Ok(())
    }

    /// As `shape_pushed`, but called BEFORE the key is moved into the vector
    /// (so the length assertion is off by one and is skipped).
    #[inline]
    fn shape_pushed_owned(&mut self, key: &str, a: &PropAttr) {
        self.shape = crate::shape::add(
            self.shape,
            key,
            crate::shape::attr_bits(a.writable, a.enumerable, a.configurable, a.accessor),
        );
        if self.shape == crate::shape::DICT {
            self.clear_inline_add();
        }
    }

    /// Extend the shape by the property just appended at the end of `keys`.
    #[inline]
    fn shape_pushed(&mut self, key: &str, a: &PropAttr) {
        self.shape = crate::shape::add(
            self.shape,
            key,
            crate::shape::attr_bits(a.writable, a.enumerable, a.configurable, a.accessor),
        );
        if self.shape == crate::shape::DICT {
            self.clear_inline_add();
        }
        debug_assert!(
            self.shape == crate::shape::DICT
                || crate::shape::len(self.shape) as usize == self.keys.len(),
            "shape drifted from the key vector it summarises"
        );
    }

    /// Raw base of the value vector, for the JIT to bake into a compiled load.
    ///
    /// NAMED rather than inlined at the call sites so the ~7 places that depend
    /// on `vals` being a contiguous `Vec<Value>` — the codegen emits a scale-8
    /// indexed load through this — are greppable. A shape migration must keep
    /// `vals` exactly this shape; that constraint is why the values stay in a
    /// per-object vector while the KEYS move into the shared descriptor.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn vals_ptr(&self) -> *const Value {
        self.vals.as_ptr()
    }

    /// An empty map sized for `n` properties up front — one allocation per
    /// vector instead of the regrowth an object literal otherwise pays as it
    /// appends (a 6-key literal cost ~36ns/key at the tail against ~17ns
    /// steady-state, and that difference is the regrowth).
    pub fn with_capacity(n: usize) -> ObjMap {
        let mut m = ObjMap::new();
        if n > 0 {
            m.reserve_keys(n);
            {
                #[allow(irrefutable_let_patterns)] // one-armed under safe-sandbox
                let ValStore::Vec(v) = &mut m.vals
                else {
                    unreachable!("ctor stores are Vec-born")
                };
                v.reserve_exact(n);
            }
            m.attrs.reserve_exact(n);
        }
        m
    }

    /// [`ObjMap::with_capacity`] for a constructor's instance, whose adds
    /// take their shape's shared key list (`Vm::ic_apply_set`): the values
    /// and attributes are reserved, the key list is not, since the first add
    /// replaces it and a reserved one would be allocated only to be freed.
    pub fn with_value_capacity(n: usize) -> ObjMap {
        let mut m = ObjMap::new();
        if n > 0 {
            {
                #[allow(irrefutable_let_patterns)] // one-armed under safe-sandbox
                let ValStore::Vec(v) = &mut m.vals
                else {
                    unreachable!("ctor stores are Vec-born")
                };
                v.reserve_exact(n);
            }
            m.attrs.reserve_exact(n);
        }
        m
    }

    /// The map `{ ...self }` makes when `self`'s properties can be copied as
    /// they stand: every one a default data property (writable, enumerable,
    /// configurable) and none a symbol. Creating them on an empty object in
    /// [[OwnPropertyKeys]] order (the element keys ascending, then the rest
    /// in insertion order) leaves the rest in this map's order, and every
    /// enumeration orders the element keys itself, so the same keys in the
    /// same order (a planned list is shared, not copied), the same values,
    /// the same shape and indexes are that object. `None` otherwise: the
    /// caller copies property by property.
    pub(crate) fn spread_copy(&self) -> Option<ObjMap> {
        if !matches!(self.attrs, PropAttrs::AllData { .. }) || self.keys.iter().any(|k| k.starts_with("@@")) {
            return None;
        }
        let mut m = ObjMap::new();
        m.set_keys(self.keys.clone());
        m.vals = ValStore::Vec(self.vals_slice().to_vec());
        m.attrs = PropAttrs::AllData {
            len: self.keys.len() as u32,
        };
        m.shape = self.shape;
        m.index = self.index.clone();
        m.numeric_index = self.numeric_index.clone();
        m.has_element_key = self.has_element_key;
        m.extra_flags = self.extra_flags & OBJ_FLAG_PLANNED_FAILED;
        // The copy is a consistent map, holes and all; a fresh literal has
        // no reason to carry them.
        m.compact();
        Some(m)
    }

    /// Snapshot an all-data, hole-free, element-key-free, symbol-free plain
    /// source object (`<= 32` keys) for direct `CopyDataProperties` into a
    /// non-empty plain target (`{ a: 1, ...src }`, `{ ...a, ...b }`).
    pub(crate) fn direct_spread_snapshot(&self) -> DirectSpread {
        if self.is_ctor
            || !matches!(self.attrs, PropAttrs::AllData { .. })
            || self.has_holes()
            || self.has_element_key
            || self.keys.len() > 32
            || self.keys.iter().any(|k| k.starts_with("@@"))
        {
            return DirectSpread::Slow;
        }
        let len = self.keys.len();
        if len == 0 {
            return DirectSpread::Empty;
        }
        let mut vals = [Value::UNDEFINED; 32];
        vals[..len].copy_from_slice(&self.vals_slice()[..len]);
        match &self.keys {
            PropKeys::Planned { all, .. } => DirectSpread::Planned {
                all: all.clone(),
                vals,
                len,
            },
            PropKeys::Owned(keys) => DirectSpread::Owned {
                keys: keys.clone(),
                vals,
                len,
            },
        }
    }

    /// Take `copy` (a [`ObjMap::spread_copy`]) as this empty literal's whole
    /// property store, keeping its own object-level flags. A slab value cell
    /// goes home first, as every structural replacement returns it.
    pub(crate) fn assign_spread_copy(&mut self, copy: ObjMap) {
        debug_assert!(self.keys.is_empty());
        #[cfg(not(feature = "safe-sandbox"))]
        self.vals.strip_slab();
        let (is_raw_json, sealed, frozen, extensible) =
            (self.is_raw_json, self.sealed, self.frozen, self.extensible);
        *self = copy;
        self.is_raw_json = is_raw_json;
        self.sealed = sealed;
        self.frozen = frozen;
        self.extensible = extensible;
    }

    /// Empty object storage backed by a compiler-prepared immutable key list.
    /// The explicit mode seam lets tests compare both representations without
    /// racing the process-wide environment latch.
    pub(crate) fn with_static_key_plan_mode(plan: StaticKeyPlan, enabled: bool) -> ObjMap {
        let n = plan.len();
        if !enabled {
            return ObjMap::with_capacity(n);
        }
        let mut m = ObjMap::new();
        m.set_keys(PropKeys::planned(plan));
        if n > 0 {
            {
                #[allow(irrefutable_let_patterns)] // one-armed under safe-sandbox
                let ValStore::Vec(v) = &mut m.vals
                else {
                    unreachable!("ctor stores are Vec-born")
                };
                v.reserve_exact(n);
            }
            m.attrs.reserve_exact(n);
        }
        static_key_stats::object();
        m
    }

    /// Shipped constructor using the process-latched
    /// `ZIPP_NO_STATIC_KEY_PLANS` comparator.
    pub(crate) fn with_static_key_plan(plan: StaticKeyPlan) -> ObjMap {
        Self::with_static_key_plan_mode(plan, static_key_plans_enabled())
    }

    /// Fully-populated storage for a one-step `FinalizeObject` literal: every
    /// plan key visible, `vals` already complete, all default data attributes.
    ///
    /// `shape` MUST be the exact fold of `shape::add` over the plan's keys with
    /// data-attribute bits (the caller memoizes that fold per plan on its own
    /// thread — shape ids are thread-local). Passing the fold keeps this
    /// constructor equal in every observable respect to `with_static_key_plan`
    /// followed by one `push_static_data` per key, which is the equivalence the
    /// finalize tests pin.
    ///
    /// The caller guarantees `plan.runtime_valid()` and `vals.len() ==
    /// plan.len()`; both are debug-asserted here.
    pub(crate) fn finalized_from_plan(plan: StaticKeyPlan, vals: Vec<Value>, shape: u32) -> ObjMap {
        Self::finalized_from_store(plan, ValStore::Vec(vals), shape)
    }

    /// B239: rebuild a POOLED shell in place as a finalized literal.
    ///
    /// Observably identical to `finalized_from_store` followed by assigning
    /// the result over the shell. It exists because that assignment moves all
    /// fourteen fields and, more importantly, drops the shell's old `keys`
    /// against a fresh `Arc` clone of what at a hot literal site is the SAME
    /// plan — two atomic RMWs per object to end where it started. `ptr_eq`
    /// keeps the `Arc` the shell already holds and that pair disappears.
    ///
    /// EVERY field is named rather than `..`-elided, deliberately: a field
    /// added to `ObjMap` must break this function to compile, because a field
    /// left holding the previous occupant's state is a wrong answer, not a
    /// slow path. The values are `ObjMap::new`'s defaults with exactly what
    /// `finalized_from_store` overwrites applied on top.
    #[cfg(not(feature = "safe-sandbox"))]
    fn refit_finalized(&mut self, plan: &StaticKeyPlan, vals: ValStore, shape: u32) {
        // SAFETY: no borrowed handle is minted.
        unsafe { self.refit_finalized_inner(plan, Some(vals), shape, false) };
        static_key_stats::object();
        static_key_stats::bulk_appends(plan.len());
    }

    /// `refit_finalized` for the construction-latched thin path. That path is
    /// reachable only while static-key telemetry is disabled, so avoid the
    /// two otherwise-redundant atomic latch loads per literal. `None` keeps
    /// the shell's store, which the caller has already filled.
    ///
    /// # Safety
    ///
    /// With `borrow` set, `plan` must meet [`PlanHandle::borrowed`]'s contract.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    unsafe fn refit_finalized_no_stats(
        &mut self,
        plan: &StaticKeyPlan,
        vals: Option<ValStore>,
        shape: u32,
        borrow: bool,
    ) {
        // SAFETY: this function's contract.
        unsafe { self.refit_finalized_inner(plan, vals, shape, borrow) };
    }

    /// `vals: None` keeps the shell's store (`alloc_finalized_thin` has
    /// filled the cell it already holds and set its length): moving a new
    /// store in read it back from the caller's stack with a 16-byte load over
    /// two 8-byte stores, which store-to-load forwarding cannot serve, a
    /// stall on every literal from a pooled shell.
    ///
    /// # Safety
    ///
    /// With `borrow` set, `plan` must meet [`PlanHandle::borrowed`]'s contract.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    unsafe fn refit_finalized_inner(
        &mut self,
        plan: &StaticKeyPlan,
        vals: Option<ValStore>,
        shape: u32,
        borrow: bool,
    ) {
        debug_assert!(plan.runtime_valid());
        debug_assert_eq!(vals.as_ref().unwrap_or(&self.vals).len(), plan.len());
        let n = plan.len();
        let ObjMap {
            keys,
            vals: store,
            attrs,
            class,
            extensible,
            is_ctor,
            is_raw_json,
            sealed,
            frozen,
            index,
            numeric_index,
            has_element_key,
            extra_flags,
            class_proto,
            shape: shape_slot,
            key_bytes,
        } = self;
        // Whatever the list was, it is the plan's below, which owns no strings.
        *key_bytes = 0;
        match keys {
            PropKeys::Planned { all, visible_len } if all.is(plan) => {
                *visible_len = n;
            }
            _ => {
                *keys = PropKeys::Planned {
                    all: if borrow {
                        // SAFETY: this function's contract.
                        unsafe { PlanHandle::borrowed(plan) }
                    } else {
                        PlanHandle::owned(plan.clone())
                    },
                    visible_len: n,
                }
            }
        }
        if let Some(vals) = vals {
            *store = vals;
        }
        *attrs = PropAttrs::AllData { len: n as u32 };
        *class = None;
        *extensible = true;
        *is_ctor = false;
        *is_raw_json = false;
        *sealed = false;
        *frozen = false;
        *index = None;
        *numeric_index = None;
        *has_element_key = plan.has_element_key();
        *extra_flags = 0;
        *class_proto = false;
        *shape_slot = shape;
        // The same cold tails `finalized_from_store` builds, on the same
        // conditions.
        if self.has_element_key && sparse_num_index_enabled() {
            let mut numeric = Box::new(NumIndex::new());
            for (slot, key) in self.keys.as_ref().iter().enumerate() {
                if let Some(idx) = canonical_array_index_key(key) {
                    numeric.insert(idx, slot as u32);
                }
            }
            self.numeric_index = Some(numeric);
        }
        if n >= PLANNED_INDEX_THRESHOLD {
            self.index = Some(PropIndex::build(&self.keys));
        }
        self.refresh_inline_add_flag();
    }

    /// Store-generic finalize constructor (B187 stage 2): identical to
    /// `finalized_from_plan` in every observable respect, over either value
    /// representation. Only [`Heap::alloc_finalized`] passes a `Slab` store.
    /// 100% safe-Rust equivalent of `refit_finalized_inner` for `safe-sandbox`
    /// (`zipp-wasm`): reuses the pooled `Box<ObjMap>`, its `ValStore::Vec`
    /// allocation, and its `PlanHandle` when the plan matches, avoiding both
    /// `dlmalloc` round-trips and `Arc` refcount traffic on hot literals.
    #[cfg(feature = "safe-sandbox")]
    fn refit_finalized_safe(&mut self, plan: &StaticKeyPlan, vals: &[Value], shape: u32) {
        debug_assert!(plan.runtime_valid());
        debug_assert_eq!(vals.len(), plan.len());
        let n = plan.len();
        let has_element_key = plan.has_element_key();
        self.key_bytes = 0;
        match &mut self.keys {
            PropKeys::Planned { all, visible_len } if all.is(plan) => {
                *visible_len = n;
            }
            _ => {
                self.keys = PropKeys::Planned {
                    all: PlanHandle::owned(plan.clone()),
                    visible_len: n,
                };
            }
        }
        match &mut self.vals {
            ValStore::Vec(v) => {
                v.clear();
                v.extend_from_slice(vals);
            }
        }
        self.attrs = PropAttrs::AllData { len: n as u32 };
        self.class = None;
        self.extensible = true;
        self.is_ctor = false;
        self.is_raw_json = false;
        self.sealed = false;
        self.frozen = false;
        self.index = None;
        self.numeric_index = None;
        self.has_element_key = has_element_key;
        self.extra_flags = 0;
        self.class_proto = false;
        self.shape = shape;
        if has_element_key && sparse_num_index_enabled() {
            let mut numeric = Box::new(NumIndex::new());
            for (slot, key) in self.keys.as_ref().iter().enumerate() {
                if let Some(idx) = canonical_array_index_key(key) {
                    numeric.insert(idx, slot as u32);
                }
            }
            self.numeric_index = Some(numeric);
        }
        if n >= PLANNED_INDEX_THRESHOLD {
            self.index = Some(PropIndex::build(&self.keys));
        }
        static_key_stats::object();
        static_key_stats::bulk_appends(n);
    }

    #[cfg(feature = "safe-sandbox")]
    fn reset_empty_safe(&mut self, cap: usize, class: Option<u32>) {
        self.key_bytes = 0;
        match &mut self.keys {
            PropKeys::Owned(k) => k.clear(),
            _ => self.keys = PropKeys::Owned(Vec::new()),
        }
        match &mut self.vals {
            ValStore::Vec(v) => {
                v.clear();
                if v.capacity() < cap {
                    v.reserve(cap);
                }
            }
        }
        self.attrs = PropAttrs::AllData { len: 0 };
        self.class = class;
        self.extensible = true;
        self.is_ctor = false;
        self.is_raw_json = false;
        self.sealed = false;
        self.frozen = false;
        self.index = None;
        self.numeric_index = None;
        self.has_element_key = false;
        self.extra_flags = 0;
        self.class_proto = false;
        self.shape = crate::shape::EMPTY;
    }

    #[cfg(feature = "safe-sandbox")]
    fn reset_planned_safe(&mut self, plan: StaticKeyPlan) {
        let cap = plan.len();
        self.key_bytes = 0;
        match &mut self.keys {
            PropKeys::Planned { all, visible_len } if all.is(&plan) => {
                *visible_len = 0;
            }
            _ => {
                self.keys = PropKeys::Planned {
                    all: PlanHandle::owned(plan),
                    visible_len: 0,
                };
            }
        }
        match &mut self.vals {
            ValStore::Vec(v) => {
                v.clear();
                if v.capacity() < cap {
                    v.reserve(cap);
                }
            }
        }
        self.attrs = PropAttrs::AllData { len: 0 };
        self.class = None;
        self.extensible = true;
        self.is_ctor = false;
        self.is_raw_json = false;
        self.sealed = false;
        self.frozen = false;
        self.index = None;
        self.numeric_index = None;
        self.has_element_key = false;
        self.extra_flags = 0;
        self.class_proto = false;
        self.shape = crate::shape::EMPTY;
        static_key_stats::object();
    }

    fn finalized_from_store(plan: StaticKeyPlan, vals: ValStore, shape: u32) -> ObjMap {
        let n = plan.len();
        let m = Self::finalized_from_store_inner(PlanHandle::owned(plan), vals, shape);
        static_key_stats::object();
        static_key_stats::bulk_appends(n);
        m
    }

    /// `finalized_from_store` without static-key telemetry probes. See
    /// `refit_finalized_no_stats`.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn finalized_from_store_no_stats(plan: PlanHandle, vals: ValStore, shape: u32) -> ObjMap {
        Self::finalized_from_store_inner(plan, vals, shape)
    }

    fn finalized_from_store_inner(plan: PlanHandle, vals: ValStore, shape: u32) -> ObjMap {
        debug_assert!(plan.runtime_valid());
        debug_assert_eq!(vals.len(), plan.len());
        let n = plan.len();
        let has_element_key = plan.has_element_key();
        let mut m = ObjMap::new();
        m.set_keys(PropKeys::Planned {
            all: plan,
            visible_len: n,
        });
        m.vals = vals;
        m.attrs = PropAttrs::AllData { len: n as u32 };
        m.shape = shape;
        m.has_element_key = has_element_key;
        // The cold tails the per-append `index_appended` would have built: the
        // numeric side index for element-naming keys, and the key index past
        // the probe threshold. Both are rare for finalize-eligible literals.
        if has_element_key && sparse_num_index_enabled() {
            let mut numeric = Box::new(NumIndex::new());
            for (slot, key) in m.keys.as_ref().iter().enumerate() {
                if let Some(idx) = canonical_array_index_key(key) {
                    numeric.insert(idx, slot as u32);
                }
            }
            m.numeric_index = Some(numeric);
        }
        if n >= PLANNED_INDEX_THRESHOLD {
            m.index = Some(PropIndex::build(&m.keys));
        }
        m.refresh_inline_add_flag();
        m
    }

    /// A map used as an engine-internal SIDE TABLE — an Array's or RegExp's
    /// named properties, a function's own properties — rather than as a JS
    /// object's own storage.
    ///
    /// It starts in dictionary mode and stays there, because it can never be the
    /// receiver of a shape-keyed guard (those only ever see `HeapObj::Object`)
    /// and maintaining a shape for it is pure cost. That cost is not
    /// hypothetical: a sparse array's side table is keyed by index STRINGS, so
    /// every element mints a fresh shape and every append misses the transition
    /// scan. `json-large` built 54,390 shapes with a fan-out of 313 that way,
    /// for +9% on the bench.
    pub fn new_side_table() -> ObjMap {
        let mut m = ObjMap::new();
        m.shape = crate::shape::DICT;
        m
    }

    /// Side table initialized with a single ordinary data property (`fn_props`),
    /// avoiding default-capacity over-allocation and redundant key probes.
    pub fn side_table_single(key: String, val: Value) -> ObjMap {
        let mut m = ObjMap::new_side_table();
        let has_elem = key_names_element(&key);
        m.key_bytes = key_bytes_count(key.capacity());
        m.keys = PropKeys::Owned(vec![key]);
        m.vals = ValStore::Vec(vec![val]);
        if attrs_elide_enabled() {
            m.attrs = PropAttrs::AllData { len: 1 };
        } else {
            m.attrs = PropAttrs::Mixed(vec![PropAttr::data()]);
        }
        m.has_element_key = has_elem;
        m
    }

    /// Side table initialized with a single ordinary data property backed by a
    /// shared `StaticKeyPlan`, avoiding both `String` cloning and `Vec<String>`
    /// allocation on repeated single-property `fn_props` writes (e.g.
    /// `query.shouldTestNextSiblings = ...`).
    ///
    /// # Safety
    /// When `borrow` is true, `plan` must outlive this `ObjMap` (true for VM
    /// `shape_key_plans`, which live until VM drop after heap drop).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) unsafe fn side_table_single_planned(
        val: Value,
        plan: &StaticKeyPlan,
        borrow: bool,
    ) -> ObjMap {
        debug_assert!(plan.len() == 1 && !plan.has_element_key());
        let mut m = ObjMap::new_side_table();
        m.keys = PropKeys::Planned {
            all: if borrow {
                unsafe { PlanHandle::borrowed(plan) }
            } else {
                PlanHandle::owned(plan.clone())
            },
            visible_len: 1,
        };
        m.vals = ValStore::Vec(vec![val]);
        if attrs_elide_enabled() {
            m.attrs = PropAttrs::AllData { len: 1 };
        } else {
            m.attrs = PropAttrs::Mixed(vec![PropAttr::data()]);
        }
        m
    }

    /// Single-property planned side-table `ObjMap` with custom `PropAttr`
    /// (e.g. `Object.defineProperty(fn, "name", { value: ... })`), avoiding
    /// `Vec<String>` + `String` key heap allocations.
    #[inline]
    pub(crate) fn side_table_single_planned_with_attr(
        val: Value,
        attr: PropAttr,
        plan: &'static StaticKeyPlan,
    ) -> ObjMap {
        debug_assert!(plan.len() == 1 && canonical_array_index_key(&plan.keys()[0]).is_none());
        let mut m = ObjMap::new_side_table();
        m.keys = PropKeys::Planned {
            all: PlanHandle::of_static(plan),
            visible_len: 1,
        };
        m.has_element_key = plan.has_element_key();
        m.vals = ValStore::Vec(vec![val]);
        if attrs_elide_enabled()
            && attr.writable
            && attr.enumerable
            && attr.configurable
            && !attr.accessor
        {
            m.attrs = PropAttrs::AllData { len: 1 };
        } else {
            m.attrs = PropAttrs::Mixed(vec![attr]);
        }
        m
    }

    /// Fresh empty object ready for planned slab appends (`ready_refill` /
    /// `alloc_ctor_object_new`), initializing `PropKeys::Planned` and
    /// `OBJ_FLAG_INLINE_ADD` directly without a throwaway `ObjMap::new()` +
    /// `ready_keys()` overwrite.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn new_ready(vals: ValStore, class: Option<u32>, empty: &'static StaticKeyPlan) -> ObjMap {
        let handle = PlanHandle::of_static(empty);
        let inline_ok = handle.is_borrowed() && attrs_elide_enabled() && vals.is_slab();
        ObjMap {
            keys: PropKeys::Planned {
                all: handle,
                visible_len: 0,
            },
            vals,
            attrs: if attrs_elide_enabled() {
                PropAttrs::AllData { len: 0 }
            } else {
                PropAttrs::Mixed(Vec::new())
            },
            class,
            extensible: true,
            is_ctor: false,
            is_raw_json: false,
            sealed: false,
            frozen: false,
            index: None,
            numeric_index: None,
            has_element_key: false,
            extra_flags: if inline_ok { OBJ_FLAG_INLINE_ADD } else { 0 },
            class_proto: false,
            shape: crate::shape::EMPTY,
            key_bytes: 0,
        }
    }

    /// Reinitialize a pooled shell in place as a ready empty object with `vals`
    /// and `class`, skipping `ObjMap::new()`, `drop_in_place<ObjMap>`, and the
    /// extra `ready_keys()` pass on the common planned-slab shell.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn reset_for_ready(&mut self, vals: ValStore, class: Option<u32>, empty: &'static StaticKeyPlan) {
        let handle = PlanHandle::of_static(empty);
        let inline_ok = handle.is_borrowed() && attrs_elide_enabled() && vals.is_slab();
        match &mut self.keys {
            PropKeys::Planned { all, visible_len } => {
                *all = handle;
                *visible_len = 0;
            }
            _ => {
                self.keys = PropKeys::Planned {
                    all: handle,
                    visible_len: 0,
                };
            }
        }
        self.vals = vals;
        match &mut self.attrs {
            PropAttrs::AllData { len } if attrs_elide_enabled() => *len = 0,
            _ => {
                self.attrs = if attrs_elide_enabled() {
                    PropAttrs::AllData { len: 0 }
                } else {
                    PropAttrs::Mixed(Vec::new())
                };
            }
        }
        self.class = class;
        self.extensible = true;
        self.is_ctor = false;
        self.is_raw_json = false;
        self.sealed = false;
        self.frozen = false;
        if self.index.is_some() {
            self.index = None;
        }
        if self.numeric_index.is_some() {
            self.numeric_index = None;
        }
        self.has_element_key = false;
        self.extra_flags = if inline_ok { OBJ_FLAG_INLINE_ADD } else { 0 };
        self.class_proto = false;
        self.shape = crate::shape::EMPTY;
        self.key_bytes = 0;
    }

    /// The own properties of an `arguments` object (`Vm::build_arguments_object`):
    /// `length` and `@@iterator` as hidden writable data, then `callee` with
    /// `callee_attr`. The map three `define`s on a `new_side_table` leave,
    /// with the key list shared through one plan instead of three new
    /// strings and a growing key vector per call (planned keys materialize
    /// on the first structural change, as a literal's do).
    pub(crate) fn arguments_side_table(
        length: Value,
        iterator: Value,
        callee: Value,
        callee_attr: PropAttr,
    ) -> ObjMap {
        let plan = arguments_side_plan();
        let hidden = PropAttr {
            writable: true,
            enumerable: false,
            configurable: true,
            accessor: false,
            setter: Value::UNDEFINED,
        };
        let mut m = ObjMap::new_side_table();
        m.set_keys(PropKeys::Planned {
            all: PlanHandle::of_static(plan),
            visible_len: 3,
        });
        m.vals = ValStore::Vec(vec![length, iterator, callee]);
        m.attrs = PropAttrs::Mixed(vec![hidden, hidden, callee_attr]);
        // `length` counts as an element-shadowing key (`key_names_element`),
        // which is what makes the element paths decline an arguments object.
        m.has_element_key = plan.keys().iter().any(|k| key_names_element(k));
        m
    }

    /// `new_side_table` with pre-sized vectors — for the regex match-result
    /// entry, which appends exactly `index`/`input`/`groups` (+`indices` with
    /// /d) per match. That site used `with_capacity`, whose shape starts at
    /// the EMPTY root — so every match ran 3-4 REAL `shape::add` transitions
    /// (a TLS table probe each) for a map that can never serve a shape guard.
    /// Every other side table already starts DICT, where `push_data`'s shape
    /// maintenance is one branch; this closes the accidental exception.
    pub fn side_table_with_capacity(n: usize) -> ObjMap {
        let mut m = ObjMap::new_side_table();
        if n > 0 {
            m.reserve_keys(n);
            {
                #[allow(irrefutable_let_patterns)] // one-armed under safe-sandbox
                let ValStore::Vec(v) = &mut m.vals
                else {
                    unreachable!("ctor stores are Vec-born")
                };
                v.reserve_exact(n);
            }
            m.attrs.reserve_exact(n);
        }
        m
    }

    pub fn new() -> ObjMap {
        ObjMap {
            keys: PropKeys::default(),
            vals: ValStore::Vec(Vec::new()),
            attrs: if attrs_elide_enabled() {
                PropAttrs::AllData { len: 0 }
            } else {
                PropAttrs::Mixed(Vec::new())
            },
            class: None,
            extensible: true,
            is_ctor: false,
            is_raw_json: false,
            sealed: false,
            frozen: false,
            index: None,
            numeric_index: None,
            has_element_key: false,
            extra_flags: 0,
            class_proto: false,
            shape: crate::shape::EMPTY,
            key_bytes: 0,
        }
    }

    #[inline(always)]
    fn planned_append_failed(&self) -> bool {
        (self.extra_flags & OBJ_FLAG_PLANNED_FAILED) != 0
    }

    #[inline(always)]
    fn mark_planned_append_failed(&mut self) {
        self.extra_flags |= OBJ_FLAG_PLANNED_FAILED;
    }

    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn is_dict_pinned(&self) -> bool {
        (self.extra_flags & OBJ_FLAG_DICT_PINNED) != 0
    }

    /// Flag this map as a class's materialized prototype (see
    /// [`ObjMap::class_proto`]) and drop it to dictionary mode for good, so no
    /// shape-keyed cache way can ever write through it.
    pub fn mark_class_proto(&mut self) {
        self.class_proto = true;
        self.shape_to_dict();
    }

    /// Drop this map to dictionary mode for good: an object whose
    /// properties are not all in its map (a module namespace's live
    /// bindings, deferred namespaces, globalThis, arr_proto) can then never
    /// match a shape-keyed cache way or plain-object mirror probe.
    pub fn pin_dict(&mut self) {
        self.extra_flags |= OBJ_FLAG_DICT_PINNED;
        self.shape_to_dict();
    }

    /// Can this side table shadow, hide, or constrain an ELEMENT (or `length`)
    /// of the exotic object it belongs to? The precise form of the
    /// `arr_props.contains_key(idx)` test that the dense-array fast paths use —
    /// see [`ObjMap::has_element_key`]. Non-extensible/sealed/frozen counts
    /// because an in-place `items[i]` store on a frozen array must not silently
    /// succeed; `!extensible` subsumes both markers (`seal`/`freeze` clear it).
    ///
    /// Conservative direction is `true`: a `false` here licenses a dense path,
    /// so anything uncertain must answer `true`.
    #[inline]
    pub fn overlays_elements(&self) -> bool {
        self.has_element_key || !self.extensible
    }

    /// Whether every property has the default data attributes (writable,
    /// enumerable, configurable, not an accessor).
    #[inline]
    pub(crate) fn attrs_all_data(&self) -> bool {
        matches!(self.attrs, PropAttrs::AllData { .. })
    }

    /// Whether any key here names an element — see [`ObjMap::has_element_key`].
    /// Unlike [`ObjMap::overlays_elements`] this ignores the integrity flags, for
    /// the one caller that is asking a pure key question (`array_index_override`).
    #[inline]
    pub fn has_element_key(&self) -> bool {
        self.has_element_key
    }

    /// Whether this is an arguments object's side table holding exactly the
    /// three properties it was made with (`arguments_side_table`): the
    /// shared plan, all three visible. Any add appends past the plan and any
    /// delete materializes the keys, so no other key (an index above all)
    /// can be present.
    pub(crate) fn is_pristine_arguments_table(&self) -> bool {
        matches!(&self.keys, PropKeys::Planned { all, visible_len: 3 } if all.is(arguments_side_plan()))
    }

    /// `Object.isSealed`: not extensible and every own property non-configurable.
    pub fn is_sealed(&self) -> bool {
        !self.extensible && self.attrs.iter().all(|a| !a.configurable)
    }

    /// `Object.isFrozen`: sealed and every own data property non-writable.
    pub fn is_frozen(&self) -> bool {
        !self.extensible
            && self
                .attrs
                .iter()
                .all(|a| !a.configurable && (a.accessor || !a.writable))
    }

    /// `Object.seal`: clear extensibility and make every own property non-configurable.
    pub fn seal(&mut self) {
        // A sealed map takes no more deletes: drop its holes once.
        self.compact();
        self.clear_inline_add();
        self.extensible = false;
        self.sealed = true;
        for a in self.attrs.materialize() {
            a.configurable = false;
        }
        self.reshape_after_integrity(); // every property's `configurable` changed
    }

    /// `Object.freeze`: seal, and make every own data property non-writable too.
    pub fn freeze(&mut self) {
        self.compact();
        self.clear_inline_add();
        self.extensible = false;
        self.sealed = true;
        self.frozen = true;
        for a in self.attrs.materialize() {
            a.configurable = false;
            if !a.accessor {
                a.writable = false;
            }
        }
        self.reshape_after_integrity(); // every property's `configurable`/`writable` changed
    }

    /// After `seal`/`freeze` changed every property's descriptor bits at
    /// once: the shape an object built with these keys and bits from the
    /// start has, rebuilt by appending them from the root. Shapes carry the
    /// bits, so the rebuilt shape is no writable layout's; and they do not
    /// carry extensibility, which every append path checks for itself (as it
    /// must for `Object.preventExtensions`, which keeps the shape). A frozen
    /// configuration object therefore keeps the shape-keyed property caches
    /// instead of a key lookup per read. A map that was already DICT (a side
    /// table, a deleted key), a class prototype (pinned DICT) and one past
    /// [`SHAPE_REBUILD_MAX`] keys go DICT.
    fn reshape_after_integrity(&mut self) {
        if !self.shape_guardable() || self.class_proto || self.keys.len() > SHAPE_REBUILD_MAX {
            self.shape_to_dict();
            return;
        }
        let mut shape = crate::shape::EMPTY;
        for i in 0..self.keys.len() {
            let a = self.attrs.at(i);
            shape = crate::shape::add(
                shape,
                &self.keys[i],
                crate::shape::attr_bits(a.writable, a.enumerable, a.configurable, a.accessor),
            );
        }
        self.shape = shape;
    }

    #[inline]
    pub fn pos(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(ix) => ix.find(&self.keys, key),
            None => self.keys.iter().position(|k| key_eq(k, key)),
        }
    }

    /// Whether a lookup here hashes the key (the map has its index): a
    /// caller that may append can then hash once for both.
    #[inline]
    pub(crate) fn is_indexed(&self) -> bool {
        self.index.is_some()
    }

    /// B219: `pos` with the key's tag supplied by the caller, for the append
    /// path that will re-use the same tag for the table insert. The unindexed
    /// arm ignores it (a linear scan hashes nothing).
    #[inline]
    pub(crate) fn pos_tagged(&self, key: &str, tag: u32) -> Option<usize> {
        match &self.index {
            Some(ix) => ix.find_tagged(&self.keys, key, tag),
            None => self.keys.iter().position(|k| key_eq(k, key)),
        }
    }

    /// Whether `key` is the exact next entry in an intact compiler key plan.
    ///
    /// This is a PURE absence proof for the Tier-C append helper: a valid plan
    /// contains unique keys, and an intact planned map exposes exactly its
    /// already-built prefix. Therefore the next planned key cannot already be
    /// present and the helper may skip `pos()` before committing it. Every
    /// invariant is rechecked here so malformed internal state falls back to
    /// the ordinary lookup/deopt path rather than licensing an unchecked push.
    #[cfg(any(test, all(feature = "jit", target_arch = "x86_64")))]
    #[inline]
    pub(crate) fn planned_next_static_key(&self, key: &str) -> bool {
        if self.planned_append_failed() {
            return false;
        }
        let PropKeys::Planned { all, visible_len } = &self.keys else {
            return false;
        };
        all.runtime_valid()
            && self.vals.len() == *visible_len
            && self.attrs.len() == *visible_len
            && all.keys().get(*visible_len).map(String::as_str) == Some(key)
    }

    /// Position of a canonical Array-index key. With the W25 side index on,
    /// absence of the table is also proof that this map has no numeric keys.
    /// The off-switch is the exact pre-wave spelling/hash lookup.
    #[inline]
    pub fn element_pos(&self, index: usize) -> Option<usize> {
        if sparse_num_index_enabled() {
            let index = u32::try_from(index).ok()?;
            if index == u32::MAX {
                return None;
            }
            return self
                .numeric_index
                .as_ref()?
                .get(index)
                .map(|slot| slot as usize);
        }
        let mut buf = [0u8; 20];
        self.pos(index_key(&mut buf, index))
    }

    /// Maintain the index across the append of `keys`' LAST entry: insert it
    /// when the index exists, build the index when the map just reached the
    /// threshold. Every structural append (set/define) funnels through here.
    #[inline]
    fn index_appended(&mut self) {
        // The tag is for an existing index only; below the threshold no
        // index is kept and the key's hash went unused on every append.
        let tag = match &self.index {
            Some(_) => prop_tag(&self.keys[self.keys.len() - 1]),
            None => 0,
        };
        self.index_appended_tagged(tag);
    }

    /// B219: `index_appended` with the just-pushed key's tag already known.
    fn index_appended_tagged(&mut self, tag: u32) {
        let slot = self.keys.len() - 1;
        if sparse_num_index_enabled() {
            if let Some(n) = canonical_array_index_key(&self.keys[slot]) {
                self.numeric_index
                    .get_or_insert_with(|| Box::new(NumIndex::new()))
                    .insert(n, slot as u32);
            }
        }
        if let Some(ix) = &mut self.index {
            if !ix.insert_tagged(&self.keys[slot], slot as u32, tag) {
                self.index = Some(PropIndex::collided(&self.keys));
            }
        } else if self.keys.len() >= self.index_threshold() {
            self.index = Some(PropIndex::build(&self.keys));
            self.clear_inline_add();
        }
    }

    /// The key count at which this map builds its index: later for a map
    /// whose keys are a shared plan (see [`PLANNED_INDEX_THRESHOLD`]).
    #[inline]
    fn index_threshold(&self) -> usize {
        if self.keys.is_planned() {
            PLANNED_INDEX_THRESHOLD
        } else {
            PROP_INDEX_THRESHOLD
        }
    }

    /// The raw stored value for `key` (a data value, or an accessor's getter).
    /// Callers that must honour accessors check `attrs[i].accessor` first.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.pos(key).map(|i| self.vals[i])
    }

    /// Set `key = val` as a DATA property. Returns `true` if a NEW key was
    /// appended (which may have reallocated `vals`), `false` if an existing slot
    /// was overwritten. New keys get default data attributes; existing keys keep
    /// their attributes (only the value changes). The JIT inline cache uses the
    /// return to bump the object's version on a key-add.
    pub fn set(&mut self, key: &str, val: Value) -> bool {
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        if let Some(i) = self.pos(key) {
            self.vals[i] = val;
            false
        } else {
            self.push_key(key.to_string());
            self.vals.push(val);
            self.attrs.push(PropAttr::data());
            self.shape_pushed(key, &PropAttr::data());
            self.has_element_key |= key_names_element(key);
            self.index_appended();
            true
        }
    }

    /// The append branch of [`ObjMap::set`] for a caller that has proved `key`
    /// absent and knows the shape the append reaches: `shape_after` is what
    /// `crate::shape::add(self.shape(), key, <data bits>)` returned for the same
    /// shape and key before. The JIT's add ways (`helpers_misc::AddWay`) take
    /// it, skipping the key scan and the transition lookup; the shape tree is
    /// never pruned, so a transition once taken names the same node for the
    /// life of the process.
    ///
    /// `plan`, when given, is the key list of `shape_after` itself
    /// (`shape::keys_of`): the keys this object has are exactly its prefix,
    /// because they are what `self.shape()` names, so the object takes the
    /// shared list instead of a new `String` per key.
    pub(crate) fn append_data_shaped(
        &mut self,
        key: &str,
        val: Value,
        shape_after: u32,
        plan: Option<StaticKeyPlan>,
    ) {
        debug_assert!(self.pos(key).is_none());
        debug_assert_eq!(
            crate::shape::add(
                self.shape,
                key,
                crate::shape::attr_bits(true, true, true, false)
            ),
            shape_after
        );
        let n = self.keys.len();
        match plan {
            Some(all) if all.len() == n + 1 => {
                debug_assert!(all.keys()[..n] == *self.keys.as_ref() && all.keys()[n] == key);
                self.set_keys(PropKeys::Planned {
                    all: PlanHandle::owned(all),
                    visible_len: n + 1,
                });
            }
            _ => {
                if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
                self.push_key(key.to_string());
            }
        }
        self.vals.push(val);
        self.attrs.push(PropAttr::data());
        self.shape = shape_after;
        self.has_element_key |= key_names_element(key);
        self.index_appended();
    }

    /// [`ObjMap::append_data_shaped`] for an append whose shape has a shared
    /// key list: `plan` is `shape::keys_of(shape_after)` as a plan (so this
    /// map's keys are its prefix) and names no element (`shape_key_plan`
    /// refuses one that does). The map takes it borrowed when `borrow` is set,
    /// and so pays no reference count, and skips the element-key parse and
    /// numeric index an owned key needs: a constructor's adds spent a tenth
    /// of `new F()` on the count and the parse alone.
    ///
    /// # Safety
    ///
    /// With `borrow` set, `plan` must meet [`PlanHandle::borrowed`]'s
    /// contract.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) unsafe fn append_data_planned(
        &mut self,
        key: &str,
        val: Value,
        shape_after: u32,
        plan: &StaticKeyPlan,
        borrow: bool,
    ) {
        let n = self.keys.len();
        debug_assert!(self.pos(key).is_none());
        debug_assert!(plan.len() == n + 1 && !plan.has_element_key());
        debug_assert!(plan.keys()[..n] == *self.keys.as_ref() && plan.keys()[n] == key);
        match &mut self.keys {
            PropKeys::Planned { all, visible_len } if all.is(plan) => *visible_len = n + 1,
            // The previous shape's plan: rebind the handle where it lies, as
            // `set_keys` would leave it (a planned list owns no strings).
            // Moving a whole new `PropKeys` in stored it as two words and
            // reloaded it as one wider move: a stalled store-forward on every
            // add of a constructor's `this.x = ...` chain, an eighth of it.
            PropKeys::Planned { all, visible_len } => {
                *all = if borrow {
                    // SAFETY: this function's contract.
                    unsafe { PlanHandle::borrowed(plan) }
                } else {
                    PlanHandle::owned(plan.clone())
                };
                *visible_len = n + 1;
                self.key_bytes = key_bytes_count(0);
            }
            _ => self.set_keys(PropKeys::Planned {
                all: if borrow {
                    // SAFETY: this function's contract.
                    unsafe { PlanHandle::borrowed(plan) }
                } else {
                    PlanHandle::owned(plan.clone())
                },
                visible_len: n + 1,
            }),
        }
        self.vals.push(val);
        self.attrs.push(PropAttr::data());
        self.shape = shape_after;
        if let Some(ix) = &mut self.index {
            if !ix.insert_tagged(key, n as u32, prop_tag(key)) {
                self.index = Some(PropIndex::collided(&self.keys));
            }
        } else if n + 1 >= PLANNED_INDEX_THRESHOLD {
            self.index = Some(PropIndex::build(&self.keys));
        }
        self.refresh_inline_add_flag();
    }

    /// [`ObjMap::set`] for a caller that already OWNS the key string: on the
    /// first-insertion path the `String` moves into `keys` instead of being cloned
    /// out of a `&str` and dropped.
    ///
    /// Same contract as `set` in every respect — data attributes for a new key,
    /// attributes preserved on overwrite, `true` iff a key was appended (so the
    /// caller still bumps the object's version, since an append can realloc
    /// `vals`). A duplicate key overwrites the existing slot IN PLACE, keeping its
    /// original insertion position, and the incoming `String` is dropped.
    ///
    /// `JSON.parse` is the motivating caller: it builds `Vec<(String, Value)>` and
    /// then handed each key to `set` as a `&str`, so every first insertion
    /// allocated a second copy of a string the parser had already allocated.
    pub fn set_owned(&mut self, key: String, val: Value) -> bool {
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        if let Some(i) = self.pos(&key) {
            self.vals[i] = val;
            false
        } else {
            self.push_data(key, val);
            true
        }
    }

    /// Define `key` with explicit attributes (`Object.defineProperty`, or a method
    /// with non-default enumerability). Overwrites any existing slot. Returns
    /// `true` if a new key was appended.
    pub fn define(&mut self, key: &str, val: Value, attr: PropAttr) -> bool {
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        if let Some(i) = self.pos(key) {
            // Redefining an EXISTING property's attributes is not an append, so
            // the transition tree cannot describe the result — unless nothing
            // shape-relevant actually changed, which is the common case
            // (`Object.defineProperty` re-stating the same flags, or only the
            // setter half of an accessor moving).
            let old = self.attrs.at(i);
            let changed = old.writable != attr.writable
                || old.enumerable != attr.enumerable
                || old.configurable != attr.configurable
                || old.accessor != attr.accessor;
            self.vals[i] = val;
            // Raw slot write (shape handled below); materializes only when the
            // incoming attributes actually deviate from the stored defaults.
            if !(matches!(self.attrs, PropAttrs::AllData { .. }) && PropAttrs::is_default(&attr)) {
                self.clear_inline_add();
                self.attrs.materialize()[i] = attr;
            }
            if changed {
                self.shape_to_dict();
            }
            false
        } else {
            self.push_key(key.to_string());
            self.vals.push(val);
            self.attrs.push(attr);
            self.shape_pushed(key, &attr);
            self.has_element_key |= key_names_element(key);
            self.index_appended();
            true
        }
    }

    /// Append a NEW data property the caller has already proven absent (via
    /// `pos`); consumes the key, skipping `set`'s re-lookup and re-clone. The
    /// caller MUST bump the object's version (a key add reallocs `vals`).
    pub fn push_data(&mut self, key: String, val: Value) {
        let tag = prop_tag(&key);
        self.push_data_tagged(key, val, tag);
    }

    /// B219: `push_data` with the key's tag already computed by the caller —
    /// the dynamic-append path hashes the key for its presence probe and then
    /// hands the same tag here for the table insert.
    pub(crate) fn push_data_tagged(&mut self, key: String, val: Value, tag: u32) {
        debug_assert_eq!(
            tag,
            prop_tag(&key),
            "push_data_tagged: caller's tag is wrong"
        );
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        self.shape_pushed_owned(&key, &PropAttr::data());
        self.has_element_key |= key_names_element(&key);
        self.push_key(key);
        self.vals.push(val);
        self.attrs.push(PropAttr::data());
        self.index_appended_tagged(tag);
    }

    /// Append a compiler-proved static data property without allocating or
    /// cloning its name when it is the next key in this object's plan. Any
    /// mismatch (including malformed bytecode) falls back to the exact owned
    /// append path, materializing only the already-visible prefix.
    pub fn push_static_data(&mut self, key: &str, val: Value) {
        if !self.planned_append_failed() && self.keys.advance_if_next(key) {
            self.vals.push(val);
            self.attrs.push(PropAttr::data());
            self.shape_pushed(key, &PropAttr::data());
            self.has_element_key |= key_names_element(key);
            self.index_appended();
            if !self.vals.is_slab() || self.has_element_key {
                self.clear_inline_add();
            }
            return;
        }
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        if self.planned_append_failed() {
            self.define(key, val, PropAttr::data());
        } else {
            // Legacy NewObject + compiler-proved AppendDataProp: retain the
            // historical no-lookup push used by the OFF comparator.
            self.push_data(key.to_string(), val);
        }
    }

    /// [`ObjMap::push_static_data`] with a VM-cached post-append shape
    /// (`cached_after != 0`), bypassing thread-local `shape::add` (`LocalKey::with`)
    /// on repeated object-literal appends. Returns the resulting shape.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn push_static_data_cached(&mut self, key: &str, val: Value, cached_after: u32) -> u32 {
        if !self.planned_append_failed() && self.keys.advance_if_next(key) {
            self.vals.push(val);
            self.attrs.push(PropAttr::data());
            if cached_after != 0 {
                self.shape = cached_after;
                debug_assert!(
                    self.shape == crate::shape::DICT
                        || crate::shape::len(self.shape) as usize == self.keys.len(),
                    "cached shape drifted from the key vector it summarises"
                );
            } else {
                self.shape_pushed(key, &PropAttr::data());
            }
            self.has_element_key |= key_names_element(key);
            self.index_appended();
            if !self.vals.is_slab() || self.has_element_key || self.shape == crate::shape::DICT {
                self.clear_inline_add();
            }
            return self.shape;
        }
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        if self.planned_append_failed() {
            self.define(key, val, PropAttr::data());
        } else {
            self.push_data(key.to_string(), val);
        }
        self.shape
    }

    /// Remove `key`'s own property; returns whether it existed. Shifts later
    /// slots, so the caller MUST bump the object's version (a JIT inline cache
    /// may have recorded a now-stale slot index for another key).
    pub fn remove(&mut self, key: &str) -> bool {
        match self.pos(key) {
            Some(i) => {
                self.remove_at(i);
                true
            }
            None => false,
        }
    }

    /// `remove` with the slot ALREADY resolved. Split out (W19 M2) so a caller
    /// that has just run `pos()` for its own reasons -- the ordinary-object
    /// delete fast path, which must read `attrs[i].configurable` first -- does
    /// not pay a second hash lookup to remove the same key. Pure refactor: the
    /// body below is `remove`'s former body verbatim, in the same order.
    ///
    /// `i` MUST be a property's slot. Every later property moves down one
    /// slot; a map holding holes drops them first, so it holds none after.
    /// B220: returns the removed key's String so a caller with the Heap in
    /// hand can recycle the buffer (`Heap::recycle_key_buf`). Callers that do
    /// not want it simply drop the value, exactly as before.
    pub fn remove_at(&mut self, mut i: usize) -> String {
        if self.has_holes() {
            i -= (0..i).filter(|&j| self.is_hole(j)).count();
            self.compact();
        }
        // A hole in the middle of the sequence: every later property's slot
        // shifts down, so no shape in the tree describes the result.
        self.shape_to_dict();
        if self.keys.is_planned() {
            self.mark_planned_append_failed();
        }
        let key = self.remove_key(i);
        self.vals.remove(i);
        self.attrs.remove(i);
        if let Some(numeric) = &mut self.numeric_index {
            if let Some(n) = canonical_array_index_key(&key) {
                numeric.remove(n);
            }
            // `Vec::remove` shifted every later property down by one.
            renumber_above(&mut numeric.slots, i as u32);
        }
        if let Some(ix) = &mut self.index {
            if self.keys.len() < PROP_INDEX_THRESHOLD / 2 {
                self.index = None;
            } else {
                ix.remove(&key, i as u32);
            }
        }
        self.element_key_removed(&key);
        key
    }

    /// The delete operator's `remove_at`: the same removal, except that a map
    /// big enough for the shift to dominate the delete keeps the slot as a
    /// HOLE — its key emptied, its value [`Value::PROP_HOLE`], its index
    /// entries gone — so no other property moves and nothing is renumbered.
    /// Holes are dropped in one pass once they are half the slots (or by any
    /// `remove_at`), which keeps a delete amortized O(1) where shifting every
    /// later slot made a dictionary emptied key by key quadratic.
    ///
    /// A hole is a slot without a property, so every reader that walks slots
    /// skips them ([`ObjMap::slots`], [`ObjMap::iter`], [`ObjMap::keys_iter`]);
    /// a slot from `pos()` or a cache is never one. Only maps that cannot
    /// carry a shape another object shares hold them: owned keys, a value
    /// vector, a flat index (which counts them).
    pub fn delete_at(&mut self, i: usize) -> String {
        if !self.hole_ok() {
            return self.remove_at(i);
        }
        self.shape_to_dict();
        let PropKeys::Owned(keys) = &mut self.keys else {
            unreachable!("hole_ok requires owned keys")
        };
        let key = std::mem::take(&mut keys[i]);
        key_bytes_sub(&mut self.key_bytes, key.capacity());
        self.vals[i] = Value::PROP_HOLE;
        if let PropAttrs::Mixed(attrs) = &mut self.attrs {
            attrs[i] = PropAttrs::DEFAULT;
        }
        if let Some(numeric) = &mut self.numeric_index {
            if let Some(n) = canonical_array_index_key(&key) {
                numeric.remove(n);
            }
        }
        self.index
            .as_mut()
            .expect("hole_ok requires an index")
            .forget(&key, i as u32);
        self.element_key_removed(&key);
        if self.hole_count() * 2 > self.keys.len() {
            self.compact();
        }
        key
    }

    /// [`ObjMap::remove`] for the delete operator: [`ObjMap::delete_at`]
    /// at `key`'s slot.
    pub fn delete_key(&mut self, key: &str) -> bool {
        match self.pos(key) {
            Some(i) => {
                self.delete_at(i);
                true
            }
            None => false,
        }
    }

    /// Whether [`ObjMap::delete_at`] may leave a hole here, building the
    /// index a hole needs first when `ZIPP_PROP_HOLES=all`.
    fn hole_ok(&mut self) -> bool {
        let mode = prop_holes_mode();
        if mode == 0
            || self.class_proto
            || !matches!(self.keys, PropKeys::Owned(_))
            || !matches!(self.vals, ValStore::Vec(_))
        {
            return false;
        }
        if mode == 2 && self.index.is_none() && self.keys.len() > 1 {
            self.index = Some(PropIndex::build(&self.keys));
            self.clear_inline_add();
        }
        matches!(
            self.index.as_deref(),
            Some(PropIndex::Inter { .. } | PropIndex::Split { .. })
        ) && (mode == 2 || self.keys.len() >= HOLE_MIN_SLOTS)
    }

    /// Drop every hole in one pass: each property moves down past the holes
    /// before it, in order, and both indexes are rewritten to match.
    pub(crate) fn compact(&mut self) {
        if !self.has_holes() {
            return;
        }
        let ObjMap {
            keys,
            vals,
            attrs,
            index,
            numeric_index,
            ..
        } = self;
        let PropKeys::Owned(keys) = keys else {
            unreachable!("holes are owned-key maps only")
        };
        #[allow(irrefutable_let_patterns)] // one-armed under safe-sandbox
        let ValStore::Vec(vals) = vals
        else {
            unreachable!("holes are value-vector maps only")
        };
        let n = keys.len();
        let mut to = vec![PROP_EMPTY; n];
        let mut w = 0usize;
        for r in 0..n {
            if vals[r].bits() == Value::PROP_HOLE.bits() {
                continue;
            }
            to[r] = w as u32;
            if r != w {
                // Every slot in `w..r` is a hole's or one already moved out,
                // so the key swapped back is an empty hole key.
                keys.swap(r, w);
                vals[w] = vals[r];
                if let PropAttrs::Mixed(a) = attrs {
                    a[w] = a[r];
                }
            }
            w += 1;
        }
        keys.truncate(w);
        vals.truncate(w);
        match attrs {
            PropAttrs::Mixed(a) => a.truncate(w),
            PropAttrs::AllData { len } => *len = w as u32,
        }
        if let Some(ix) = index {
            ix.remap(&to);
        }
        if let Some(numeric) = numeric_index {
            numeric.remap(&to);
        }
    }

    /// Clear `has_element_key` when `key`, just removed, was the last key
    /// naming an element.
    ///
    /// Removing the last element-naming key must clear the bit, or a
    /// `delete arr[0]` would leave every dense fast path shut off for the
    /// life of the object. Recompute rather than count: deletion is rare
    /// and a stale count is a silent wrong answer. With the numeric side
    /// index on, the index holds every canonical index key (`element_pos`
    /// answers from it alone), so the question is whether it still holds
    /// one or `"length"` remains, not a scan of every key.
    fn element_key_removed(&mut self, key: &str) {
        if self.has_element_key && key_names_element(key) {
            self.has_element_key = if sparse_num_index_enabled() {
                self.numeric_index.as_ref().is_some_and(|n| n.len > 0) || self.pos("length").is_some()
            } else {
                self.keys_iter().any(|k| key_names_element(k))
            };
        }
    }

    /// Remove every Array-index key `drop(index, attrs)` selects, in ONE pass:
    /// the survivors are re-appended in order, with their attributes, to a
    /// fresh side table that keeps this map's flags. `remove` shifts every
    /// later slot and rescans the keys, so shedding `k` of `n` keys through it
    /// is `O(k·n)`; a sparse array going back to its dense store sheds tens of
    /// thousands at once. Returns the removed `(index, value, attrs)` in table
    /// order. For side tables only (the result's shape is DICT); the caller
    /// bumps the object's version when anything was removed.
    pub(crate) fn remove_elements_where(
        &mut self,
        mut drop: impl FnMut(usize, PropAttr) -> bool,
    ) -> Vec<(usize, Value, PropAttr)> {
        let mut gone = Vec::new();
        let mut kept = ObjMap::new_side_table();
        for (k, v, a) in self.iter() {
            if let Some(n) = canonical_array_index_key(k) {
                if drop(n as usize, a) {
                    gone.push((n as usize, v, a));
                    continue;
                }
            }
            kept.define(k, v, a);
        }
        if !gone.is_empty() {
            kept.class = self.class;
            kept.extensible = self.extensible;
            kept.is_ctor = self.is_ctor;
            kept.is_raw_json = self.is_raw_json;
            kept.sealed = self.sealed;
            kept.frozen = self.frozen;
            kept.class_proto = self.class_proto;
            *self = kept;
        }
        gone
    }
}

/// A flat (contiguous) JS string with cached metadata so `.length` and indexing
/// are O(1) for the common all-ASCII case. `bytes` holds WTF-8: well-formed
/// UTF-8 for the overwhelmingly common case, PLUS lone surrogates (which JS
/// strings can contain but UTF-8 prohibits) encoded as the 3-byte sequence
/// UTF-8 *would* use for their code point: `0xED 0xA0-0xBF 0x80-0xBF` (high
/// halves `0xED 0xA0-0xAF ..`, low halves `0xED 0xB0-0xBF ..`). The buffer is
/// kept CANONICAL — an encoded high surrogate is never immediately followed by
/// an encoded low surrogate (that pair is always stored as the astral scalar's
/// 4-byte encoding; see `wtf8_push`/`wtf8_push_cp`) — so byte equality remains
/// content equality. The fields are PRIVATE: every access funnels through the
/// accessors below, which decode WTF-8 (never `from_utf8_unchecked` over
/// surrogate bytes — that would be UB through `str`'s validity invariant).
/// `units` caches the length in UTF-16 CODE UNITS — the measure of every
/// JS-observable string position (`.length`, `charCodeAt`, `slice`, …); a lone
/// surrogate is 1 unit, an astral scalar 2. `ascii` flags the all-ASCII case,
/// where the i-th unit is the i-th byte — O(1) random access. `wellformed`
/// (no lone surrogates ⇔ the bytes are valid UTF-8) is computed once at
/// construction; only well-formed strings may be viewed as `&str`.
///
/// `cursor` is the position memo for non-ASCII indexing: the code-point
/// boundary most recently located by `seek`, packed as
/// `unit position << 32 | byte offset`. It is an accelerator, never an
/// authority — every reader re-decodes at the boundary it names — and it is
/// always a boundary of the CURRENT bytes: constructors start it at (0, 0),
/// appends keep every existing boundary, no path shortens a buffer in place,
/// and the one append that rewrites its tail (a surrogate seam merge) resets
/// it. Interior mutability keeps the read leaves `&self`, which the JIT
/// helpers and the `&Heap` accessors require.
#[derive(Clone, Debug)]
pub struct JsStr {
    bytes: StrBytes,
    /// `u32` (every string is bounded by `MAX_STRING_UNITS`, 1 << 28) so the
    /// memo fits the same 40-byte layout the former `usize` field used.
    units: u32,
    ascii: bool,
    wellformed: bool,
    /// Bit zero freezes every concat-memo result against in-place mutation;
    /// bit one marks only a size-bounded B212 head as eligible for B253's
    /// one-link suffix memo. Replacing B212's former `bool` with this `u8`
    /// keeps the one-byte constructor initialization.
    memo_state: u8,
    cursor: Cell<u64>,
    /// Code-point boundaries every [`SEEK_MARK_STRIDE`] units, packed like
    /// `cursor`, made by `seek` the first time it has to walk farther than
    /// [`SEEK_MARKS_DISTANCE`] from every anchor: the boundary at or before
    /// unit `k * SEEK_MARK_STRIDE` is entry `k`. Like `cursor` an
    /// accelerator, and kept to the same rule: appends leave every recorded
    /// boundary in place (entries past the end at the time are simply
    /// absent), and the seam merge that rewrites a tail drops them.
    marks: std::cell::OnceCell<Box<Vec<u64>>>,
}

/// Unit distance between the boundaries [`JsStr`]'s `marks` record.
const SEEK_MARK_STRIDE: usize = 128;

/// How far `JsStr::seek` walks from its nearest anchor before it records
/// the string's boundaries instead: a scan that moves by small steps never
/// pays for them, and a random search in a long non-ASCII string walks at
/// most a stride.
const SEEK_MARKS_DISTANCE: usize = 1024;

/// The boundaries of WTF-8 `bytes` that `JsStr::marks` holds.
fn seek_marks(bytes: &[u8]) -> Vec<u64> {
    let mut marks = Vec::new();
    let (mut pos, mut bi) = (0usize, 0usize);
    let mut prev = 0u64;
    loop {
        let cur = ((pos as u64) << 32) | bi as u64;
        while marks.len() * SEEK_MARK_STRIDE <= pos {
            // Short of `pos` only when an astral scalar stepped over the
            // target; the boundary before it is then the one at or before.
            let target = marks.len() * SEEK_MARK_STRIDE;
            marks.push(if target == pos { cur } else { prev });
        }
        if bi >= bytes.len() {
            break;
        }
        let (cp, blen) = wtf8_decode(bytes, bi);
        prev = cur;
        pos += cp_units(cp);
        bi += blen;
    }
    marks
}

/// Inline small-string byte capacity for `StrBytes` on 64-bit little-endian
/// non-sandbox targets (0 elsewhere so callers can branch on `<= STR_INLINE_CAP`).
#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
pub(crate) const STR_INLINE_CAP: usize = 23;
#[cfg(not(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little")))]
pub(crate) const STR_INLINE_CAP: usize = 0;

/// The bytes of a [`JsStr`].
///
/// Under `safe-sandbox` a well-formed string keeps them as a `String`. That
/// profile forbids `from_utf8_unchecked`, so viewing a `Vec<u8>` as `&str`
/// went through the checked conversion, which validates the whole buffer on
/// every view: a RegExp `exec` views its subject once per match, and
/// `s.match(/\d+/g)` over 23 KB spent 55% of its time re-validating text that
/// was validated when it was built. Here the type carries that proof, and
/// only a string holding a lone surrogate, which is not UTF-8, is plain
/// bytes. `JsStr::wellformed` is true exactly when the bytes are `Utf8`.
#[cfg(feature = "safe-sandbox")]
#[derive(Clone, Debug)]
enum StrBytes {
    Utf8(String),
    Wtf8(Vec<u8>),
}

/// The bytes of a [`JsStr`] on 32-bit / big-endian non-sandbox targets.
#[cfg(all(
    not(feature = "safe-sandbox"),
    not(all(target_pointer_width = "64", target_endian = "little"))
))]
#[derive(Clone, Debug)]
struct StrBytes(Vec<u8>);

/// 24-byte `StrBytes` with 23-byte inline Small String Optimization (SSO) on
/// 64-bit little-endian targets: byte 23's MSB (`0x80`) distinguishes inline
/// (`0x80 | len`, `len <= 23`) from heap (`cap <= isize::MAX`, so byte 23 < `0x80`).
/// Keeps `size_of::<StrBytes>() == 24` (identical to `Vec<u8>`) while avoiding
/// `mi_malloc`/`mi_free` and pointer indirection for all strings `<= 23` bytes.
#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
#[derive(Clone, Copy)]
#[repr(C)]
struct HeapStr {
    ptr: *mut u8,
    len: usize,
    cap: usize,
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
#[derive(Clone, Copy)]
#[repr(C)]
struct InlineStr {
    buf: [u8; STR_INLINE_CAP],
    tag: u8,
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
#[repr(C)]
union StrBytes {
    heap: HeapStr,
    inline: InlineStr,
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
const _: () = {
    assert!(std::mem::size_of::<StrBytes>() == 24);
    assert!(std::mem::align_of::<StrBytes>() == 8);
};

// SAFETY: `StrBytes` exclusively owns its heap allocation (equivalent to `Vec<u8>`)
// or stores bytes inline with no pointers.
#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
unsafe impl Send for StrBytes {}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
impl Drop for StrBytes {
    #[inline]
    fn drop(&mut self) {
        if !self.is_inline() {
            // SAFETY: non-inline `StrBytes` holds the raw parts of a `Vec<u8>`.
            unsafe {
                let h = self.heap;
                if h.cap > 0 {
                    drop(Vec::from_raw_parts(h.ptr, h.len, h.cap));
                }
            }
        }
    }
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
impl Clone for StrBytes {
    #[inline]
    fn clone(&self) -> Self {
        if self.is_inline() {
            StrBytes {
                inline: unsafe { self.inline },
            }
        } else {
            Self::from_slice(self.as_slice())
        }
    }
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
impl std::fmt::Debug for StrBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_slice(), f)
    }
}

#[cfg(feature = "safe-sandbox")]
impl StrBytes {
    #[inline]
    fn from_text(text: String) -> StrBytes {
        StrBytes::Utf8(text)
    }

    /// Bytes the caller holds to be UTF-8. They are checked once, here; a
    /// buffer that fails stays plain bytes and `is_text_or` reports it.
    #[inline]
    fn from_utf8(bytes: Vec<u8>) -> StrBytes {
        match String::from_utf8(bytes) {
            Ok(text) => StrBytes::Utf8(text),
            Err(error) => StrBytes::Wtf8(error.into_bytes()),
        }
    }

    #[inline]
    fn from_wtf8(bytes: Vec<u8>) -> StrBytes {
        StrBytes::Wtf8(bytes)
    }

    #[inline]
    fn with_capacity(capacity: usize, text: bool) -> StrBytes {
        if text {
            StrBytes::Utf8(String::with_capacity(capacity))
        } else {
            StrBytes::Wtf8(Vec::with_capacity(capacity))
        }
    }

    /// Whether the bytes are known UTF-8. `claimed` is what the caller's own
    /// scan found; the unchecked profile has nothing else to go by.
    #[inline]
    fn is_text_or(&self, _claimed: bool) -> bool {
        matches!(self, StrBytes::Utf8(_))
    }

    #[inline]
    fn capacity(&self) -> usize {
        match self {
            StrBytes::Utf8(text) => text.capacity(),
            StrBytes::Wtf8(bytes) => bytes.capacity(),
        }
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        match self {
            StrBytes::Utf8(text) => text.reserve(additional),
            StrBytes::Wtf8(bytes) => bytes.reserve(additional),
        }
    }

    #[inline]
    fn push_ascii(&mut self, byte: u8) {
        match self {
            // Masked, so the push is known to be of one byte.
            StrBytes::Utf8(text) => text.push(char::from(byte & 0x7F)),
            StrBytes::Wtf8(bytes) => bytes.push(byte),
        }
    }

    /// Append bytes the caller holds to be ASCII. A short run (an integer's
    /// digits, a separator) goes byte by byte, which costs less than the
    /// call that checks a slice; a long one is checked as `push_utf8` does.
    /// Lite is built for size, where each of those pushes is a call of its
    /// own (`s += "ab" + i` ran 6% slower that way), so there every run is
    /// checked as a slice.
    #[inline]
    fn push_ascii_bytes(&mut self, add: &[u8]) {
        #[cfg(not(feature = "wasm-lite"))]
        if add.len() <= 16 {
            if let StrBytes::Utf8(text) = self {
                text.reserve(add.len());
                for &byte in add {
                    text.push(char::from(byte & 0x7F));
                }
                return;
            }
        }
        self.push_utf8(add);
    }

    #[inline]
    fn push_text(&mut self, add: &str) {
        match self {
            StrBytes::Utf8(text) => text.push_str(add),
            StrBytes::Wtf8(bytes) => bytes.extend_from_slice(add.as_bytes()),
        }
    }

    /// Append bytes the caller holds to be UTF-8 (checked, as `from_utf8`).
    #[inline]
    fn push_utf8(&mut self, add: &[u8]) {
        if let StrBytes::Utf8(text) = self {
            if let Ok(add) = std::str::from_utf8(add) {
                text.push_str(add);
                return;
            }
        }
        self.wtf8_mut().extend_from_slice(add);
    }

    /// Append another string's bytes; text onto text stays text unchecked.
    #[inline]
    fn push_all(&mut self, add: &StrBytes) {
        match (self, add) {
            (StrBytes::Utf8(text), StrBytes::Utf8(add)) => text.push_str(add),
            (this, add) => this.wtf8_mut().extend_from_slice(add),
        }
    }

    /// The bytes `a..b`, which the caller holds to lie on character
    /// boundaries of a well-formed string (any range of an ASCII one).
    #[inline]
    fn slice(&self, a: usize, b: usize) -> StrBytes {
        match self {
            StrBytes::Utf8(text) => match text.get(a..b) {
                Some(part) => StrBytes::Utf8(part.to_owned()),
                None => StrBytes::from_utf8(text.as_bytes()[a..b].to_vec()),
            },
            StrBytes::Wtf8(bytes) => StrBytes::from_utf8(bytes[a..b].to_vec()),
        }
    }

    /// The buffer, for an edit that can leave it not UTF-8. The caller
    /// follows with `settle`.
    fn wtf8_mut(&mut self) -> &mut Vec<u8> {
        if let StrBytes::Utf8(text) = self {
            let bytes = std::mem::take(text).into_bytes();
            *self = StrBytes::Wtf8(bytes);
        }
        match self {
            StrBytes::Wtf8(bytes) => bytes,
            StrBytes::Utf8(_) => unreachable!("made plain bytes above"),
        }
    }

    /// After `wtf8_mut`: hold the bytes as text again if the caller found
    /// them well formed. Returns whether they are.
    fn settle(&mut self, wellformed: bool) -> bool {
        if wellformed {
            if let StrBytes::Wtf8(bytes) = self {
                *self = StrBytes::from_utf8(std::mem::take(bytes));
            }
        }
        matches!(self, StrBytes::Utf8(_))
    }

    #[inline]
    fn from_utf8_slice(bytes: &[u8]) -> StrBytes {
        match std::str::from_utf8(bytes) {
            Ok(text) => StrBytes::Utf8(text.to_owned()),
            Err(_) => StrBytes::Wtf8(bytes.to_vec()),
        }
    }

    #[inline]
    fn from_text_slice(text: &str) -> StrBytes {
        StrBytes::Utf8(text.to_owned())
    }

    #[inline]
    #[allow(dead_code)]
    fn is_inline(&self) -> bool {
        false
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn ensure_heap_capacity(&mut self, target_capacity: usize) -> (*mut u8, usize, usize) {
        let bytes = self.wtf8_mut();
        if bytes.capacity() < target_capacity {
            bytes.reserve(target_capacity.saturating_sub(bytes.len()));
        }
        (bytes.as_mut_ptr(), bytes.len(), bytes.capacity())
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    unsafe fn commit_heap_len(&mut self, allocation: *mut u8, new_len: usize) -> bool {
        let bytes = self.wtf8_mut();
        if bytes.as_mut_ptr() != allocation || new_len < bytes.len() || new_len > bytes.capacity() {
            return false;
        }
        unsafe { bytes.set_len(new_len) };
        true
    }

    #[inline]
    fn push_wtf8_merged(&mut self, add: &[u8]) {
        wtf8_push(self.wtf8_mut(), add);
    }
}

#[cfg(all(
    not(feature = "safe-sandbox"),
    not(all(target_pointer_width = "64", target_endian = "little"))
))]
impl StrBytes {
    #[inline]
    fn from_text(text: String) -> StrBytes {
        StrBytes(text.into_bytes())
    }

    #[inline]
    fn from_text_slice(text: &str) -> StrBytes {
        StrBytes(text.as_bytes().to_vec())
    }

    #[inline]
    fn from_utf8(bytes: Vec<u8>) -> StrBytes {
        StrBytes(bytes)
    }

    #[inline]
    fn from_utf8_slice(bytes: &[u8]) -> StrBytes {
        StrBytes(bytes.to_vec())
    }

    #[inline]
    fn from_wtf8(bytes: Vec<u8>) -> StrBytes {
        StrBytes(bytes)
    }

    #[inline]
    fn with_capacity(capacity: usize, _text: bool) -> StrBytes {
        StrBytes(Vec::with_capacity(capacity))
    }

    #[inline]
    fn is_text_or(&self, claimed: bool) -> bool {
        claimed
    }

    #[inline]
    fn is_inline(&self) -> bool {
        false
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.0.capacity()
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.0.reserve(additional);
    }

    #[inline]
    fn push_ascii(&mut self, byte: u8) {
        self.0.push(byte);
    }

    #[inline]
    fn push_ascii_bytes(&mut self, add: &[u8]) {
        self.0.extend_from_slice(add);
    }

    #[inline]
    fn push_text(&mut self, add: &str) {
        self.0.extend_from_slice(add.as_bytes());
    }

    #[inline]
    fn push_utf8(&mut self, add: &[u8]) {
        self.0.extend_from_slice(add);
    }

    #[inline]
    fn push_all(&mut self, add: &StrBytes) {
        self.0.extend_from_slice(&add.0);
    }

    #[inline]
    fn slice(&self, a: usize, b: usize) -> StrBytes {
        StrBytes(self.0[a..b].to_vec())
    }

    #[inline]
    fn into_vec(self) -> Vec<u8> {
        self.0
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn ensure_heap_capacity(&mut self, target_capacity: usize) -> (*mut u8, usize, usize) {
        if self.0.capacity() < target_capacity {
            self.0.reserve(target_capacity.saturating_sub(self.0.len()));
        }
        (self.0.as_mut_ptr(), self.0.len(), self.0.capacity())
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    unsafe fn commit_heap_len(&mut self, allocation: *mut u8, new_len: usize) -> bool {
        if self.0.as_mut_ptr() != allocation || new_len < self.0.len() || new_len > self.0.capacity() {
            return false;
        }
        unsafe { self.0.set_len(new_len) };
        true
    }

    #[inline]
    fn push_wtf8_merged(&mut self, add: &[u8]) {
        wtf8_push(&mut self.0, add);
    }

    #[inline]
    fn settle(&mut self, wellformed: bool) -> bool {
        wellformed
    }
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
impl StrBytes {
    #[inline(always)]
    fn is_inline(&self) -> bool {
        // SAFETY: both union variants initialize byte 23 (inline.tag MSB == 1, heap.cap MSB == 0).
        unsafe { (self.inline.tag & 0x80) != 0 }
    }

    #[inline(always)]
    fn inline_len(&self) -> usize {
        debug_assert!(self.is_inline());
        unsafe { (self.inline.tag & 0x7F) as usize }
    }

    #[inline(always)]
    fn empty_inline() -> StrBytes {
        StrBytes {
            inline: InlineStr {
                buf: [0u8; STR_INLINE_CAP],
                tag: 0x80,
            },
        }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        if self.is_inline() {
            unsafe { &self.inline.buf[..(self.inline.tag & 0x7F) as usize] }
        } else {
            unsafe { std::slice::from_raw_parts(self.heap.ptr, self.heap.len) }
        }
    }

    #[inline]
    fn from_vec(v: Vec<u8>) -> StrBytes {
        let cap = v.capacity();
        if cap == 0 {
            return Self::empty_inline();
        }
        debug_assert!(cap <= isize::MAX as usize);
        let mut v = std::mem::ManuallyDrop::new(v);
        StrBytes {
            heap: HeapStr {
                ptr: v.as_mut_ptr(),
                len: v.len(),
                cap,
            },
        }
    }

    #[inline]
    fn from_slice(s: &[u8]) -> StrBytes {
        let len = s.len();
        if len <= STR_INLINE_CAP {
            let mut buf = [0u8; STR_INLINE_CAP];
            // SAFETY: `len <= STR_INLINE_CAP`, non-overlapping stack buffer.
            unsafe {
                std::ptr::copy_nonoverlapping(s.as_ptr(), buf.as_mut_ptr(), len);
            }
            StrBytes {
                inline: InlineStr {
                    buf,
                    tag: 0x80 | (len as u8),
                },
            }
        } else {
            Self::from_vec(s.to_vec())
        }
    }

    #[inline(always)]
    fn from_two_slices_inline(a: &[u8], b: &[u8]) -> StrBytes {
        let al = a.len();
        let bl = b.len();
        let total = al + bl;
        debug_assert!(total <= STR_INLINE_CAP);
        let mut buf = [0u8; STR_INLINE_CAP];
        // SAFETY: `al + bl <= STR_INLINE_CAP`, non-overlapping stack buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(a.as_ptr(), buf.as_mut_ptr(), al);
            std::ptr::copy_nonoverlapping(b.as_ptr(), buf.as_mut_ptr().add(al), bl);
        }
        StrBytes {
            inline: InlineStr {
                buf,
                tag: 0x80 | (total as u8),
            },
        }
    }

    #[inline]
    fn take_vec(&mut self) -> Vec<u8> {
        if self.is_inline() {
            let v = self.as_slice().to_vec();
            *self = Self::empty_inline();
            v
        } else {
            let h = unsafe { self.heap };
            // Replace with inline tombstone before rebuilding `Vec` so panics cannot double-free.
            self.inline = InlineStr {
                buf: [0u8; STR_INLINE_CAP],
                tag: 0x80,
            };
            if h.cap > 0 {
                unsafe { Vec::from_raw_parts(h.ptr, h.len, h.cap) }
            } else {
                Vec::new()
            }
        }
    }

    #[inline]
    fn into_vec(mut self) -> Vec<u8> {
        self.take_vec()
    }

    #[inline]
    fn from_text(text: String) -> StrBytes {
        Self::from_vec(text.into_bytes())
    }

    #[inline]
    fn from_text_slice(text: &str) -> StrBytes {
        Self::from_slice(text.as_bytes())
    }

    #[inline]
    fn from_utf8(bytes: Vec<u8>) -> StrBytes {
        Self::from_vec(bytes)
    }

    #[inline]
    fn from_utf8_slice(bytes: &[u8]) -> StrBytes {
        Self::from_slice(bytes)
    }

    #[inline]
    fn from_wtf8(bytes: Vec<u8>) -> StrBytes {
        Self::from_vec(bytes)
    }

    #[inline]
    fn with_capacity(capacity: usize, _text: bool) -> StrBytes {
        if capacity <= STR_INLINE_CAP {
            Self::empty_inline()
        } else {
            Self::from_vec(Vec::with_capacity(capacity))
        }
    }

    #[inline]
    fn is_text_or(&self, claimed: bool) -> bool {
        claimed
    }

    #[inline]
    fn capacity(&self) -> usize {
        if self.is_inline() {
            0
        } else {
            unsafe { self.heap.cap }
        }
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        if self.is_inline() {
            let len = self.inline_len();
            if len.saturating_add(additional) <= STR_INLINE_CAP {
                return;
            }
            let mut v = Vec::with_capacity(len.saturating_add(additional));
            v.extend_from_slice(self.as_slice());
            *self = Self::from_vec(v);
        } else {
            let h = unsafe { self.heap };
            if h.cap - h.len >= additional {
                return;
            }
            let mut v = self.take_vec();
            v.reserve(additional);
            *self = Self::from_vec(v);
        }
    }

    #[inline]
    fn push_ascii(&mut self, byte: u8) {
        if self.is_inline() {
            let len = self.inline_len();
            if len < STR_INLINE_CAP {
                unsafe {
                    self.inline.buf[len] = byte;
                    self.inline.tag = 0x80 | ((len + 1) as u8);
                }
                return;
            }
            let mut v = Vec::with_capacity(32);
            v.extend_from_slice(self.as_slice());
            v.push(byte);
            *self = Self::from_vec(v);
        } else {
            let h = unsafe { self.heap };
            if h.len < h.cap {
                unsafe {
                    *h.ptr.add(h.len) = byte;
                    self.heap.len = h.len + 1;
                }
            } else {
                let mut v = self.take_vec();
                v.push(byte);
                *self = Self::from_vec(v);
            }
        }
    }

    #[inline]
    fn push_slice(&mut self, add: &[u8]) {
        if add.is_empty() {
            return;
        }
        if self.is_inline() {
            let len = self.inline_len();
            let new_len = len + add.len();
            if new_len <= STR_INLINE_CAP {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        add.as_ptr(),
                        self.inline.buf.as_mut_ptr().add(len),
                        add.len(),
                    );
                    self.inline.tag = 0x80 | (new_len as u8);
                }
                return;
            }
            let mut v = Vec::with_capacity(new_len.next_power_of_two().max(32));
            v.extend_from_slice(self.as_slice());
            v.extend_from_slice(add);
            *self = Self::from_vec(v);
        } else {
            let h = unsafe { self.heap };
            if add.len() <= h.cap - h.len {
                unsafe {
                    std::ptr::copy_nonoverlapping(add.as_ptr(), h.ptr.add(h.len), add.len());
                    self.heap.len = h.len + add.len();
                }
            } else {
                let mut v = self.take_vec();
                v.extend_from_slice(add);
                *self = Self::from_vec(v);
            }
        }
    }

    #[inline]
    fn push_ascii_bytes(&mut self, add: &[u8]) {
        self.push_slice(add);
    }

    #[inline]
    fn push_text(&mut self, add: &str) {
        self.push_slice(add.as_bytes());
    }

    #[inline]
    fn push_utf8(&mut self, add: &[u8]) {
        self.push_slice(add);
    }

    #[inline]
    fn push_all(&mut self, add: &StrBytes) {
        self.push_slice(add.as_slice());
    }

    #[inline]
    fn slice(&self, a: usize, b: usize) -> StrBytes {
        Self::from_slice(&self.as_slice()[a..b])
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn ensure_heap(&mut self) {
        if self.is_inline() {
            let v = self.as_slice().to_vec();
            *self = Self::from_vec(v);
        }
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn ensure_heap_capacity(&mut self, target_capacity: usize) -> (*mut u8, usize, usize) {
        if self.is_inline() {
            let len = self.inline_len();
            let cap = target_capacity.max(len).max(32);
            let mut v = Vec::with_capacity(cap);
            v.extend_from_slice(self.as_slice());
            *self = Self::from_vec(v);
        } else if unsafe { self.heap.cap } < target_capacity {
            let mut v = self.take_vec();
            v.reserve(target_capacity.saturating_sub(v.len()));
            *self = Self::from_vec(v);
        }
        unsafe { (self.heap.ptr, self.heap.len, self.heap.cap) }
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    unsafe fn commit_heap_len(&mut self, allocation: *mut u8, new_len: usize) -> bool {
        if self.is_inline() {
            return false;
        }
        let h = unsafe { self.heap };
        if h.ptr != allocation || new_len < h.len || new_len > h.cap {
            return false;
        }
        self.heap.len = new_len;
        true
    }

    #[inline]
    fn push_wtf8_merged(&mut self, add: &[u8]) {
        let mut v = self.take_vec();
        wtf8_push(&mut v, add);
        *self = Self::from_vec(v);
    }

    #[inline]
    fn settle(&mut self, wellformed: bool) -> bool {
        wellformed
    }
}

impl std::ops::Deref for StrBytes {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        #[cfg(feature = "safe-sandbox")]
        return match self {
            StrBytes::Utf8(text) => text.as_bytes(),
            StrBytes::Wtf8(bytes) => bytes,
        };
        #[cfg(all(
            not(feature = "safe-sandbox"),
            not(all(target_pointer_width = "64", target_endian = "little"))
        ))]
        return &self.0;
        #[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
        return self.as_slice();
    }
}

const STR_MEMO_FROZEN: u8 = 1;
#[cfg(not(feature = "safe-sandbox"))]
const STR_MEMO_SUFFIX_HEAD: u8 = 2;
/// Bit 2 of `JsStr::memo_state`: set iff the string holds any UTF-16 surrogate
/// code unit (a 4-byte astral scalar `>= 0xF0` in UTF-8, or a lone surrogate
/// in WTF-8). Gives O(1) `has_surrogate()` and O(1) BMP `py_str_len()`.
const STR_MEMO_HAS_SURROGATE: u8 = 4;

/// UTF-16 code units contributed by one Unicode scalar: 1 for BMP, 2 for an
/// astral (supplementary-plane) scalar. This is THE unit/scalar switch — every
/// positional helper below counts through it.
#[inline]
pub fn char_units(c: char) -> usize {
    c.len_utf16()
}

/// UTF-16 code-unit length of a well-formed `&str`.
pub fn str_units(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().map(char_units).sum()
    }
}

// ── WTF-8 primitives ──
// The byte-level helpers every accessor builds on. All of them treat the
// surrogate range exactly like any other 3-byte sequence; none of them ever
// construct a `&str` over the bytes.

/// UTF-16 code units contributed by code point `cp` (1 for BMP — including a
/// lone surrogate — 2 for an astral scalar).
#[inline]
pub fn cp_units(cp: u32) -> usize {
    if cp < 0x10000 {
        1
    } else {
        2
    }
}

/// The `off`-th UTF-16 unit of code point `cp` (`off` 0 = the code point
/// itself / the high surrogate; 1 = the low surrogate of an astral scalar).
#[inline]
fn unit_of_cp(cp: u32, off: usize) -> u16 {
    if cp < 0x10000 {
        cp as u16
    } else {
        let v = cp - 0x10000;
        if off == 0 {
            0xD800 | (v >> 10) as u16
        } else {
            0xDC00 | (v & 0x3FF) as u16
        }
    }
}

/// Decode the code point whose encoding starts at byte `i` of WTF-8 buffer `b`
/// (which must be a lead position of a valid sequence — the engine only builds
/// valid WTF-8). Returns `(code point, encoded byte length)`. A surrogate
/// decodes like any 3-byte sequence — the one place WTF-8 differs from UTF-8.
#[inline]
pub fn wtf8_decode(b: &[u8], i: usize) -> (u32, usize) {
    let b0 = b[i] as u32;
    if b0 < 0x80 {
        (b0, 1)
    } else if b0 < 0xE0 {
        (((b0 & 0x1F) << 6) | (b[i + 1] as u32 & 0x3F), 2)
    } else if b0 < 0xF0 {
        (
            (((b0 & 0x0F) << 12) | ((b[i + 1] as u32 & 0x3F) << 6)) | (b[i + 2] as u32 & 0x3F),
            3,
        )
    } else {
        (
            ((b0 & 0x07) << 18)
                | ((b[i + 1] as u32 & 0x3F) << 12)
                | ((b[i + 2] as u32 & 0x3F) << 6)
                | (b[i + 3] as u32 & 0x3F),
            4,
        )
    }
}

/// UTF-16 unit count of a WTF-8 buffer: one per lead byte, plus one extra per
/// 4-byte (astral) sequence. A 3-byte lone-surrogate encoding counts 1.
///
/// On x86_64 (outside the safe-sandbox profile, which has no unsafe code)
/// the count runs sixteen bytes at a time with SSE2, in byte
/// lanes summed every 127 blocks: left to the vectorizer, the `usize` sum
/// widened each byte to a 64-bit lane, two bytes per instruction, and
/// converting a search's byte offset back to a unit index over a long
/// non-ASCII string was most of its cost.
pub fn wtf8_units(b: &[u8]) -> usize {
    fn scalar(b: &[u8]) -> usize {
        b.iter()
            .map(|&x| ((x & 0xC0) != 0x80) as usize + (x >= 0xF0) as usize)
            .sum()
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "safe-sandbox")))]
    {
        use std::arch::x86_64::{
            __m128i, _mm_add_epi64, _mm_cmpeq_epi8, _mm_cmpgt_epi8, _mm_cvtsi128_si64,
            _mm_loadu_si128, _mm_max_epu8, _mm_sad_epu8, _mm_set1_epi8, _mm_setzero_si128,
            _mm_srli_si128, _mm_sub_epi8,
        };
        let mut blocks = b.chunks_exact(16);
        let mut total = 0usize;
        // SAFETY: SSE2 is in every x86_64 target's baseline; each unaligned
        // load reads one 16-byte block inside `b`.
        unsafe {
            // As i8, continuation bytes 0x80..=0xBF are -128..=-65 and every
            // other byte is above -65; a 4-byte lead is 0xF0 or more unsigned.
            let continuation_max = _mm_set1_epi8(-65);
            let astral_lead = _mm_set1_epi8(0xF0u8 as i8);
            let zero = _mm_setzero_si128();
            loop {
                // Each block adds at most 2 to a lane: 127 blocks fit a byte.
                let mut acc = _mm_setzero_si128();
                let mut n = 0;
                while n < 127 {
                    let Some(block) = blocks.next() else { break };
                    let v = _mm_loadu_si128(block.as_ptr().cast::<__m128i>());
                    let lead = _mm_cmpgt_epi8(v, continuation_max);
                    let astral = _mm_cmpeq_epi8(_mm_max_epu8(v, astral_lead), v);
                    // A set lane is -1, so subtracting it counts one.
                    acc = _mm_sub_epi8(_mm_sub_epi8(acc, lead), astral);
                    n += 1;
                }
                if n == 0 {
                    break;
                }
                let sums = _mm_sad_epu8(acc, zero);
                let both = _mm_add_epi64(sums, _mm_srli_si128::<8>(sums));
                total += _mm_cvtsi128_si64(both) as usize;
            }
        }
        total + scalar(blocks.remainder())
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "safe-sandbox"))))]
    scalar(b)
}

/// Whether WTF-8 buffer `b` contains NO surrogate encodings — for engine-built
/// buffers this is exactly "the bytes are valid UTF-8".
pub fn wtf8_is_wellformed(b: &[u8]) -> bool {
    !b.windows(2)
        .any(|w| w[0] == 0xED && (0xA0..=0xBF).contains(&w[1]))
}

/// Raw WTF-8 encode of `cp` (a surrogate allowed) onto `out` — NO seam
/// canonicalization (use `wtf8_push_cp` when `cp` may be a low surrogate
/// completing a trailing high).
fn push_cp_raw(out: &mut Vec<u8>, cp: u32) {
    if cp < 0x80 {
        out.push(cp as u8);
    } else if cp < 0x800 {
        out.push(0xC0 | (cp >> 6) as u8);
        out.push(0x80 | (cp & 0x3F) as u8);
    } else if cp < 0x10000 {
        out.push(0xE0 | (cp >> 12) as u8);
        out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
        out.push(0x80 | (cp & 0x3F) as u8);
    } else {
        out.push(0xF0 | (cp >> 18) as u8);
        out.push(0x80 | ((cp >> 12) & 0x3F) as u8);
        out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
        out.push(0x80 | (cp & 0x3F) as u8);
    }
}

/// Push code point `cp` (a surrogate allowed) onto WTF-8 buffer `out`,
/// CANONICALIZING: a low surrogate that completes a trailing high surrogate
/// merges into the astral scalar's 4-byte encoding — exactly the JS rule that
/// `'\uD800' + '\uDC00'` is the 1-code-point string `'\u{10000}'`.
pub fn wtf8_push_cp(out: &mut Vec<u8>, cp: u32) {
    if (0xDC00..=0xDFFF).contains(&cp) {
        let n = out.len();
        if n >= 3 && out[n - 3] == 0xED && (0xA0..=0xAF).contains(&out[n - 2]) {
            let (hi, _) = wtf8_decode(out, n - 3);
            out.truncate(n - 3);
            push_cp_raw(out, 0x10000 + ((hi - 0xD800) << 10) + (cp - 0xDC00));
            return;
        }
    }
    push_cp_raw(out, cp);
}

/// Append WTF-8 `seg` onto WTF-8 `out`, canonicalizing the SEAM: a trailing
/// high surrogate in `out` followed by a leading low surrogate in `seg` merges
/// into the astral 4-byte encoding (unit count is unaffected: 1+1 halves = the
/// astral scalar's 2 units, so rope length math stays additive). The common
/// case bails on one byte compare (an ASCII tail can't end a surrogate).
pub fn wtf8_push(out: &mut Vec<u8>, seg: &[u8]) {
    let n = out.len();
    if n >= 3
        && seg.len() >= 3
        && *out.last().unwrap() >= 0x80
        && out[n - 3] == 0xED
        && (0xA0..=0xAF).contains(&out[n - 2])
        && seg[0] == 0xED
        && (0xB0..=0xBF).contains(&seg[1])
    {
        let (hi, _) = wtf8_decode(out, n - 3);
        let (lo, _) = wtf8_decode(seg, 0);
        out.truncate(n - 3);
        push_cp_raw(out, 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00));
        out.extend_from_slice(&seg[3..]);
        return;
    }
    out.extend_from_slice(seg);
}

/// Iterate the UTF-16 code units of a WTF-8 buffer: BMP code points (including
/// lone surrogates) yield their own value; an astral scalar yields its two
/// halves. This is the UTF-16 view every JS string comparison/order is defined
/// over.
pub fn wtf8_units_iter(b: &[u8]) -> impl Iterator<Item = u16> + '_ {
    let mut i = 0usize;
    let mut low: Option<u16> = None;
    std::iter::from_fn(move || {
        if let Some(u) = low.take() {
            return Some(u);
        }
        if i >= b.len() {
            return None;
        }
        let (cp, len) = wtf8_decode(b, i);
        i += len;
        if cp >= 0x10000 {
            low = Some(unit_of_cp(cp, 1));
            Some(unit_of_cp(cp, 0))
        } else {
            Some(cp as u16)
        }
    })
}

/// Iterate the code points of a WTF-8 buffer (a lone surrogate yields its
/// surrogate value 0xD800–0xDFFF — NOT a `char`, which can't hold it).
pub fn wtf8_code_points(b: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let mut i = 0usize;
    std::iter::from_fn(move || {
        if i >= b.len() {
            return None;
        }
        let (cp, len) = wtf8_decode(b, i);
        i += len;
        Some(cp)
    })
}

/// Owned LOSSY `String` of a WTF-8 buffer: each lone-surrogate triple becomes
/// U+FFFD. Both encodings are 3 bytes, so byte offsets and unit positions in
/// the lossy form are IDENTICAL to the exact form — position math computed on
/// the lossy view remains valid for the WTF-8 original.
pub fn wtf8_to_lossy_string(b: &[u8]) -> String {
    wtf8_into_lossy_string(b.to_vec())
}

/// Decode oxc's lone-surrogate marker encoding into WTF-8 bytes. The parser
/// cooks a string/template literal containing lone-surrogate escapes (e.g.
/// `'\uD800'`) into text where each lone surrogate is the 5-char marker
/// `\u{FFFD}XXXX` (4 lowercase hex = the code unit) and a LITERAL U+FFFD is
/// `\u{FFFD}fffd`, setting `.lone_surrogates` on the AST node. Only flagged
/// literals are decoded (an unflagged string may contain genuine U+FFFD +
/// hex-looking text). Output is canonical WTF-8 via `wtf8_push_cp`.
pub fn decode_lone_surrogate_markers(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\u{FFFD}' {
            let rest = it.as_str();
            if rest.len() >= 4 && rest.as_bytes()[..4].iter().all(|b| b.is_ascii_hexdigit()) {
                let cu = u32::from_str_radix(&rest[..4], 16).unwrap();
                for _ in 0..4 {
                    it.next();
                }
                wtf8_push_cp(&mut out, cu);
                continue;
            }
            // Defensive: an unmarked U+FFFD (oxc escapes them all when the
            // flag is set) passes through literally.
        }
        wtf8_push_cp(&mut out, c as u32);
    }
    out
}

/// Inverse of [`decode_lone_surrogate_markers`]: encode WTF-8 bytes into the
/// oxc lone-surrogate MARKER form — each lone surrogate becomes the 5-char
/// marker `\u{FFFD}XXXX` (4 lowercase hex = the code unit) and a LITERAL
/// U+FFFD becomes `\u{FFFD}fffd` (so an unmarked U+FFFD can never be
/// mistaken for a marker). Used when the compiler recovers exact pattern
/// bytes for a regex literal whose lossy parse text contained U+FFFD: the
/// result feeds `add_string_const_wtf8`, and `resolve_const`'s decode
/// round-trips it back to these exact bytes.
pub fn encode_lone_surrogate_markers(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() + 8);
    for cp in wtf8_code_points(b) {
        match char::from_u32(cp) {
            // A lone surrogate (no `char` exists for it) → marker.
            None => {
                out.push('\u{FFFD}');
                out.push_str(&format!("{cp:04x}"));
            }
            Some('\u{FFFD}') => out.push_str("\u{FFFD}fffd"),
            Some(c) => out.push(c),
        }
    }
    out
}

/// Consuming form of [`wtf8_to_lossy_string`] (patches the buffer in place).
pub fn wtf8_into_lossy_string(mut v: Vec<u8>) -> String {
    let mut i = 0;
    while i + 2 < v.len() {
        if v[i] == 0xED && (0xA0..=0xBF).contains(&v[i + 1]) {
            // U+FFFD's UTF-8 encoding, also 3 bytes.
            v[i] = 0xEF;
            v[i + 1] = 0xBF;
            v[i + 2] = 0xBD;
            i += 3;
        } else {
            i += 1;
        }
    }
    // Engine-built buffers are valid UTF-8 after the patch; degrade any
    // unexpected residue through the checked lossy path rather than UB.
    match String::from_utf8(v) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(&e.into_bytes()).into_owned(),
    }
}

impl JsStr {
    /// Construct from a (necessarily well-formed) Rust `String` — the common
    /// path for every string the engine builds out of `&str` material.
    pub fn new(bytes: String) -> JsStr {
        let ascii = bytes.is_ascii();
        let (units, memo_state) = if ascii {
            (bytes.len(), 0u8)
        } else {
            let has_sur = bytes.as_bytes().iter().any(|&b| b >= 0xF0);
            (
                str_units(&bytes),
                if has_sur { STR_MEMO_HAS_SURROGATE } else { 0 },
            )
        };
        JsStr {
            bytes: StrBytes::from_text(bytes),
            units: units as u32,
            ascii,
            wellformed: true,
            memo_state,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// Construct from a `&str` slice without heap allocation when `s.len() <= STR_INLINE_CAP`.
    #[inline]
    pub fn from_str_slice(s: &str) -> JsStr {
        let ascii = s.is_ascii();
        let (units, memo_state) = if ascii {
            (s.len(), 0u8)
        } else {
            let has_sur = s.as_bytes().iter().any(|&b| b >= 0xF0);
            (
                str_units(s),
                if has_sur { STR_MEMO_HAS_SURROGATE } else { 0 },
            )
        };
        let bytes = StrBytes::from_text_slice(s);
        JsStr {
            units: units as u32,
            ascii,
            wellformed: bytes.is_text_or(true),
            bytes,
            memo_state,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// Construct from known-ASCII bytes without heap allocation when `bytes.len() <= STR_INLINE_CAP`.
    #[inline]
    pub(crate) fn from_ascii_slice(bytes: &[u8]) -> JsStr {
        debug_assert!(bytes.is_ascii(), "from_ascii_slice: caller's ascii proof failed");
        let units = bytes.len() as u32;
        let bytes = StrBytes::from_utf8_slice(bytes);
        JsStr {
            units,
            wellformed: bytes.is_text_or(true),
            bytes,
            ascii: true,
            memo_state: 0,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// Construct from WTF-8 bytes (the creation sites that can produce lone
    /// surrogates: literal marker decode, fromCharCode/fromCodePoint,
    /// JSON.parse, slicing, rope flattening). The buffer must be valid,
    /// CANONICAL WTF-8 — every producer in the engine builds it through
    /// `wtf8_push`/`wtf8_push_cp`/`slice_units`, which maintain that.
    /// W11 (B124): construct from bytes the CALLER proves are ASCII — skips
    /// `from_wtf8`'s linear rescan. The one caller class is a slice of a
    /// known-ascii subject (a slice of ascii is ascii by construction);
    /// regex-log-scan takes ~1.8M such slices per run.
    pub fn from_ascii(bytes: Vec<u8>) -> JsStr {
        debug_assert!(bytes.is_ascii(), "from_ascii: caller's ascii proof failed");
        let units = bytes.len() as u32;
        let bytes = StrBytes::from_utf8(bytes);
        JsStr {
            units,
            wellformed: bytes.is_text_or(true),
            bytes,
            ascii: true,
            memo_state: 0,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// The empty string, without an allocation or a scan. (The in-place
    /// appends that used it as a placeholder borrow two slots at once now:
    /// `Heap::append_str_slot`.)
    #[cfg(test)]
    #[inline]
    pub fn empty() -> JsStr {
        JsStr {
            bytes: StrBytes::from_text(String::new()),
            units: 0,
            ascii: true,
            wellformed: true,
            memo_state: 0,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// Construct from valid UTF-8 bytes whose UTF-16 unit length and ASCII /
    /// astral-surrogate metadata the caller already computed (e.g. `Array.join`
    /// over flat well-formed strings), skipping `from_wtf8`'s linear rescan.
    #[inline]
    pub(crate) fn from_utf8_known(
        bytes: Vec<u8>,
        units: usize,
        ascii: bool,
        has_surrogate: bool,
    ) -> JsStr {
        debug_assert_eq!(bytes.is_ascii(), ascii);
        debug_assert!(std::str::from_utf8(&bytes).is_ok());
        debug_assert_eq!(wtf8_units(&bytes), units);
        let bytes = StrBytes::from_utf8(bytes);
        JsStr {
            units: units as u32,
            ascii,
            wellformed: bytes.is_text_or(true),
            bytes,
            memo_state: if has_surrogate { STR_MEMO_HAS_SURROGATE } else { 0 },
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    pub fn from_wtf8(bytes: Vec<u8>) -> JsStr {
        if bytes.is_ascii() {
            return JsStr::from_ascii(bytes);
        }
        let wellformed = wtf8_is_wellformed(&bytes);
        debug_assert!(
            !wellformed || std::str::from_utf8(&bytes).is_ok(),
            "from_wtf8: surrogate-free buffer must be valid UTF-8"
        );
        debug_assert!(
            {
                // Canonical form: no encoded high surrogate immediately
                // followed by an encoded low surrogate.
                !bytes.windows(6).any(|w| {
                    w[0] == 0xED
                        && (0xA0..=0xAF).contains(&w[1])
                        && w[3] == 0xED
                        && (0xB0..=0xBF).contains(&w[4])
                })
            },
            "from_wtf8: non-canonical surrogate pair encoding"
        );
        let units = wtf8_units(&bytes);
        let has_sur = !wellformed || bytes.iter().any(|&b| b >= 0xF0);
        let bytes = if wellformed {
            StrBytes::from_utf8(bytes)
        } else {
            StrBytes::from_wtf8(bytes)
        };
        JsStr {
            units: units as u32,
            ascii: false,
            wellformed: bytes.is_text_or(wellformed),
            bytes,
            memo_state: if has_sur { STR_MEMO_HAS_SURROGATE } else { 0 },
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// `left + right` for two well-formed strings: no seam can need
    /// canonicalizing, and the cached metadata composes, so nothing is
    /// scanned.
    fn concat_wellformed(left: &JsStr, right: &JsStr, units: usize) -> JsStr {
        debug_assert!(left.wellformed && right.wellformed);
        #[cfg(all(
            not(feature = "safe-sandbox"),
            target_pointer_width = "64",
            target_endian = "little"
        ))]
        let bytes = {
            let lb = left.as_bytes();
            let rb = right.as_bytes();
            if lb.len() + rb.len() <= STR_INLINE_CAP {
                StrBytes::from_two_slices_inline(lb, rb)
            } else {
                let mut v = Vec::with_capacity(lb.len() + rb.len());
                v.extend_from_slice(lb);
                v.extend_from_slice(rb);
                StrBytes::from_vec(v)
            }
        };
        #[cfg(not(all(
            not(feature = "safe-sandbox"),
            target_pointer_width = "64",
            target_endian = "little"
        )))]
        let bytes = {
            let mut bytes = StrBytes::with_capacity(left.bytes.len() + right.bytes.len(), true);
            bytes.push_all(&left.bytes);
            bytes.push_all(&right.bytes);
            bytes
        };
        JsStr {
            units: units as u32,
            ascii: left.ascii && right.ascii,
            wellformed: bytes.is_text_or(true),
            bytes,
            memo_state: (left.memo_state | right.memo_state) & STR_MEMO_HAS_SURROGATE,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// [`JsStr::concat_wellformed`] writing into a caller-supplied recycled
    /// byte buffer (`Heap::byte_pool`), avoiding per-concat `mi_malloc`.
    #[inline]
    fn concat_wellformed_in_buf(
        left: &JsStr,
        right: &JsStr,
        units: usize,
        mut buf: Vec<u8>,
    ) -> JsStr {
        debug_assert!(left.wellformed && right.wellformed);
        buf.extend_from_slice(left.as_bytes());
        buf.extend_from_slice(right.as_bytes());
        let ascii = left.ascii && right.ascii;
        let bytes = StrBytes::from_utf8(buf);
        JsStr {
            units: units as u32,
            ascii,
            wellformed: bytes.is_text_or(true),
            bytes,
            memo_state: (left.memo_state | right.memo_state) & STR_MEMO_HAS_SURROGATE,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// `head + self + tail`, where the raw sides are ASCII (an int's decimal
    /// form). An ASCII seam can never canonicalize, so the bytes join as they
    /// are even when `self` holds lone surrogates.
    fn with_ascii_affixes(&self, head: &[u8], tail: &[u8]) -> JsStr {
        debug_assert!(head.is_ascii() && tail.is_ascii());
        let mut bytes =
            StrBytes::with_capacity(head.len() + self.bytes.len() + tail.len(), self.wellformed);
        if !head.is_empty() {
            bytes.push_ascii_bytes(head);
        }
        bytes.push_all(&self.bytes);
        if !tail.is_empty() {
            bytes.push_ascii_bytes(tail);
        }
        JsStr {
            units: (head.len() + self.units() + tail.len()) as u32,
            ascii: self.ascii,
            wellformed: bytes.is_text_or(self.wellformed),
            bytes,
            memo_state: self.memo_state & STR_MEMO_HAS_SURROGATE,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// [`JsStr::with_ascii_affixes`] writing into a caller-supplied recycled
    /// byte buffer (`Heap::byte_pool`), avoiding per-concat `mi_malloc`.
    #[inline]
    fn with_ascii_affixes_in_buf(&self, head: &[u8], tail: &[u8], mut buf: Vec<u8>) -> JsStr {
        debug_assert!(head.is_ascii() && tail.is_ascii());
        if !head.is_empty() {
            buf.extend_from_slice(head);
        }
        buf.extend_from_slice(self.as_bytes());
        if !tail.is_empty() {
            buf.extend_from_slice(tail);
        }
        let bytes = if self.wellformed {
            StrBytes::from_utf8(buf)
        } else {
            StrBytes::from_wtf8(buf)
        };
        JsStr {
            units: (head.len() + self.units() + tail.len()) as u32,
            ascii: self.ascii,
            wellformed: bytes.is_text_or(self.wellformed),
            bytes,
            memo_state: self.memo_state & STR_MEMO_HAS_SURROGATE,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// A 1-code-point string (`cp` may be a lone surrogate).
    pub fn from_code_point(cp: u32) -> JsStr {
        let mut buf = [0u8; 4];
        let len = if cp < 0x80 {
            buf[0] = cp as u8;
            1
        } else if cp < 0x800 {
            buf[0] = 0xC0 | ((cp >> 6) as u8);
            buf[1] = 0x80 | ((cp & 0x3F) as u8);
            2
        } else if cp < 0x10000 {
            buf[0] = 0xE0 | ((cp >> 12) as u8);
            buf[1] = 0x80 | (((cp >> 6) & 0x3F) as u8);
            buf[2] = 0x80 | ((cp & 0x3F) as u8);
            3
        } else {
            buf[0] = 0xF0 | ((cp >> 18) as u8);
            buf[1] = 0x80 | (((cp >> 12) & 0x3F) as u8);
            buf[2] = 0x80 | (((cp >> 6) & 0x3F) as u8);
            buf[3] = 0x80 | ((cp & 0x3F) as u8);
            4
        };
        let bytes = StrBytes::from_utf8_slice(&buf[..len]);
        let ascii = cp < 0x80;
        let is_sur = (0xD800..=0xDFFF).contains(&cp);
        let wellformed = !is_sur;
        let has_sur = is_sur || cp >= 0x10000;
        JsStr {
            units: cp_units(cp) as u32,
            ascii,
            wellformed: bytes.is_text_or(wellformed),
            bytes,
            memo_state: if has_sur { STR_MEMO_HAS_SURROGATE } else { 0 },
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// The content as `&str` — ONLY for well-formed strings (the type's
    /// validity invariant forbids surrogate bytes). Callers that can see a
    /// lone-surrogate string use `as_str_lossy` (observation paths: display,
    /// parsing, regex input, …) or the WTF-8 accessors (exact paths).
    /// Panics on a non-well-formed string — every call site must guarantee
    /// well-formedness (e.g. just constructed from `&str` material).
    #[allow(dead_code)]
    #[inline]
    pub fn as_str_wf(&self) -> &str {
        assert!(
            self.wellformed,
            "as_str_wf on a string containing lone surrogates"
        );
        // A well-formed string's bytes are held as text (see `StrBytes`).
        #[cfg(feature = "safe-sandbox")]
        return match &self.bytes {
            StrBytes::Utf8(text) => text,
            StrBytes::Wtf8(_) => panic!("well-formed JsStr invariant"),
        };
        // SAFETY: `wellformed` records that `bytes` holds no surrogate
        // encodings; the bytes otherwise originate from safe `String`s or the
        // engine's WTF-8 encoders, so they are valid UTF-8 (checked by
        // `from_wtf8`'s debug assertion).
        #[cfg(not(feature = "safe-sandbox"))]
        return unsafe { std::str::from_utf8_unchecked(&self.bytes) };
    }

    /// The content as `&str`, LOSSY for the lone-surrogate case (each lone
    /// surrogate reads as U+FFFD — same byte length, so positions computed on
    /// the lossy view remain valid for the exact bytes). Borrowed (free) for
    /// well-formed strings — the overwhelmingly common case.
    #[inline]
    pub fn as_str_lossy(&self) -> Cow<'_, str> {
        #[cfg(feature = "safe-sandbox")]
        return match &self.bytes {
            StrBytes::Utf8(text) => Cow::Borrowed(text),
            StrBytes::Wtf8(bytes) => Cow::Owned(wtf8_to_lossy_string(bytes)),
        };
        #[cfg(not(feature = "safe-sandbox"))]
        if self.wellformed {
            // SAFETY: as in `as_str_wf` — `wellformed` ⇒ valid UTF-8.
            Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(&self.bytes) })
        } else {
            Cow::Owned(wtf8_to_lossy_string(&self.bytes))
        }
    }

    /// Owned lossy `String` (see `as_str_lossy`).
    pub fn to_lossy_string(&self) -> String {
        self.as_str_lossy().into_owned()
    }

    /// The raw WTF-8 bytes. NOT necessarily valid UTF-8 — never view them as
    /// `&str`; decode with the `wtf8_*` helpers.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Length in UTF-16 code units — the JS `.length`.
    #[inline]
    pub fn units(&self) -> usize {
        self.units as usize
    }

    #[inline]
    pub fn is_ascii(&self) -> bool {
        self.ascii
    }

    /// No lone surrogates (`String.prototype.isWellFormed`) — O(1), computed
    /// at construction.
    #[inline]
    pub fn is_wellformed(&self) -> bool {
        self.wellformed
    }

    /// Reserve raw backing bytes for a caller that has already proved the
    /// appended pieces' exact byte lengths. Metadata is unchanged until the
    /// subsequent `push_*` calls. Used by the proven-linear right-pair append
    /// to make both leaves share one capacity growth.
    #[inline]
    pub(crate) fn reserve_bytes(&mut self, additional: usize) {
        debug_assert!(!self.frozen(), "reserved a frozen concat-memo string");
        self.bytes.reserve(additional);
    }

    /// Is this a memo-served (aliased, never-grow-in-place) result?
    #[inline]
    pub(crate) fn frozen(&self) -> bool {
        self.memo_state & STR_MEMO_FROZEN != 0
    }

    /// Mark a string the engine hands out by handle to many holders, so that
    /// no in-place grower takes it for its own: every one of them declines a
    /// frozen accumulator and builds a fresh string.
    #[inline]
    pub(crate) fn freeze_shared(&mut self) {
        self.memo_state |= STR_MEMO_FROZEN;
    }

    /// True only for a size-bounded B212 `const + int` result. B253 may use
    /// this stable head once; its own frozen results deliberately clear the
    /// provenance so suffix chaining remains bounded to one link.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    #[inline]
    fn suffix_memo_head(&self) -> bool {
        self.memo_state & STR_MEMO_SUFFIX_HEAD != 0
    }

    /// True iff this string holds any UTF-16 surrogate unit (astral scalar or
    /// lone surrogate). O(1) from `memo_state` bit 2.
    #[cfg(feature = "python")]
    #[inline]
    pub(crate) fn has_surrogate(&self) -> bool {
        self.memo_state & STR_MEMO_HAS_SURROGATE != 0
    }

    /// Fast byte range of code point indices `[lo, hi)` in a well-formed BMP
    /// string (`self.wellformed && !self.has_surrogate()`), using `JsStr::seek`.
    #[cfg(feature = "python")]
    #[inline]
    pub(crate) fn bmp_byte_range(&self, lo: usize, hi: usize) -> (usize, usize) {
        debug_assert!(self.wellformed && !self.has_surrogate());
        let (_, ba) = self.seek(lo);
        let (_, bb) = self.seek(hi);
        (ba, bb)
    }

    /// Build a slice from a known well-formed, surrogate-free (BMP) UTF-8 slice
    /// of exact length `units`, skipping `wtf8_is_wellformed`/`wtf8_units` scans.
    #[cfg(feature = "python")]
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn from_bmp_utf8(bytes: Vec<u8>, units: usize) -> JsStr {
        let ascii = bytes.len() == units;
        let bytes = StrBytes::from_utf8(bytes);
        JsStr {
            units: units as u32,
            ascii,
            wellformed: bytes.is_text_or(true),
            bytes,
            memo_state: 0,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    /// Borrowed-slice twin of [`JsStr::from_bmp_utf8`]: stores inline with zero
    /// heap allocation when `bytes.len() <= STR_INLINE_CAP`.
    #[cfg(feature = "python")]
    #[inline]
    pub(crate) fn from_bmp_utf8_slice(bytes: &[u8], units: usize) -> JsStr {
        let ascii = bytes.len() == units;
        let bytes = StrBytes::from_utf8_slice(bytes);
        JsStr {
            units: units as u32,
            ascii,
            wellformed: bytes.is_text_or(true),
            bytes,
            memo_state: 0,
            cursor: Cell::new(0),
            marks: std::cell::OnceCell::new(),
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn freeze_for_concat_memo(&mut self, suffix_head: bool) {
        self.memo_state = (self.memo_state & STR_MEMO_HAS_SURROGATE)
            | STR_MEMO_FROZEN
            | if suffix_head { STR_MEMO_SUFFIX_HEAD } else { 0 };
    }

    /// Cached seeded content hash (`seeded_bytes_hash(self.as_bytes())`).
    /// For ASCII strings, `self.cursor` is never used by UTF-16 seeking, so it
    /// caches the 64-bit hash in place at zero struct-size cost.
    #[inline]
    pub(crate) fn seeded_hash(&self) -> u64 {
        if self.ascii {
            let cached = self.cursor.get();
            if cached != 0 {
                return cached;
            }
            let h = seeded_bytes_hash(self.as_bytes());
            if h != 0 {
                self.cursor.set(h);
            }
            h
        } else {
            seeded_bytes_hash(self.as_bytes())
        }
    }

    /// Append one ASCII byte (the `s += digit` fast path), updating metadata.
    #[inline]
    pub fn push_ascii(&mut self, b: u8) {
        debug_assert!(b < 128);
        debug_assert!(!self.frozen(), "mutated a frozen concat-memo string");
        if self.ascii {
            self.cursor.set(0);
        }
        self.bytes.push_ascii(b);
        self.units += 1;
    }

    // (was #[cfg(test)]; the B210 courier size gate reads it at runtime)
    pub(crate) fn byte_capacity(&self) -> usize {
        self.bytes.capacity()
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn ensure_heap(&mut self) {
        #[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
        self.bytes.ensure_heap();
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn is_inline(&self) -> bool {
        self.bytes.is_inline()
    }

    /// The bytes the seek marks hold, if made: at most a sixteenth of the
    /// string's own (one u64 per 128 units, each at least a byte).
    pub(crate) fn marks_bytes(&self) -> usize {
        self.marks.get().map_or(0, |m| {
            std::mem::size_of::<Vec<u64>>().saturating_add(vec_capacity_bytes(m))
        })
    }

    /// The byte buffer itself (the sweep's `Heap::byte_pool` keeps it).
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn into_byte_buf(self) -> Vec<u8> {
        self.bytes.into_vec()
    }

    /// Prepare this proven-linear flat ASCII string for a native append
    /// cursor. The returned allocation pointer stays valid until another
    /// operation mutates this string's `Vec`; the cursor planner admits no
    /// such operation (nor any allocation/call/observation of the builder)
    /// before its matching commit.
    ///
    /// `target_capacity` is advisory. Reserving here, while the `Vec` length
    /// is still authoritative, makes every later native byte store a simple
    /// capacity-guarded write into initialized-on-commit spare storage.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn prepare_ascii_append_cursor(
        &mut self,
        target_capacity: usize,
    ) -> Option<(*mut u8, usize, usize)> {
        if !self.ascii || self.frozen() {
            return None;
        }
        Some(self.bytes.ensure_heap_capacity(target_capacity))
    }

    /// Publish bytes written by [`Self::prepare_ascii_append_cursor`].
    ///
    /// # Safety
    ///
    /// Every byte in `old_len..new_len` must have been initialized through
    /// the returned allocation pointer, that allocation must not have moved,
    /// and no safe reference may have observed the string while its physical
    /// bytes were ahead of its logical length. The Tier-C cursor planner and
    /// shared native epilogue jointly establish those conditions.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) unsafe fn commit_ascii_append_cursor(
        &mut self,
        allocation: *mut u8,
        new_len: usize,
    ) -> bool {
        let old_len = self.bytes.len();
        if !self.ascii || self.frozen() {
            return false;
        }
        // SAFETY: the caller's contract proves the newly exposed range was
        // initialized in-bounds through this exact allocation.
        if !unsafe { self.bytes.commit_heap_len(allocation, new_len) } {
            return false;
        }
        self.units += (new_len - old_len) as u32;
        self.cursor.set(0);
        true
    }

    /// Append a well-formed string, updating the cached metadata. No seam
    /// canonicalization is needed: a `&str` can never START with a low
    /// surrogate, so a trailing high surrogate in `self` stays lone.
    /// (Currently unreferenced — the append path goes through `push_wtf8` —
    /// kept as the natural `&str` entry of the accessor layer.)
    #[allow(dead_code)]
    pub fn push_str(&mut self, add: &str) {
        debug_assert!(!self.frozen(), "mutated a frozen concat-memo string");
        if self.ascii {
            self.cursor.set(0);
        }
        self.units += str_units(add) as u32;
        if !add.is_ascii() {
            self.ascii = false;
            if add.as_bytes().iter().any(|&b| b >= 0xF0) {
                self.memo_state |= STR_MEMO_HAS_SURROGATE;
            }
        }
        self.bytes.push_text(add);
    }

    /// Append another string (`acc += other`). Two well-formed strings join
    /// on their cached metadata: no seam is possible and nothing is scanned.
    pub fn push_js(&mut self, add: &JsStr) {
        if self.wellformed && add.wellformed {
            debug_assert!(!self.frozen(), "mutated a frozen concat-memo string");
            if self.ascii {
                self.cursor.set(0);
            }
            self.units += add.units;
            self.ascii &= add.ascii;
            self.memo_state |= add.memo_state & STR_MEMO_HAS_SURROGATE;
            self.bytes.push_all(&add.bytes);
            self.wellformed = self.bytes.is_text_or(true);
        } else {
            self.push_wtf8(&add.bytes);
        }
    }

    /// Append WTF-8 bytes (an exact `+=` of another string's content),
    /// canonicalizing the seam. Unit length stays additive across the merge.
    pub fn push_wtf8(&mut self, add: &[u8]) {
        debug_assert!(!self.frozen(), "mutated a frozen concat-memo string");
        if self.ascii {
            self.cursor.set(0);
        }
        if add.is_ascii() {
            // ASCII joins no seam and changes neither flag, whatever it is
            // appended to. (Onto a string with a lone surrogate this used to
            // take the branch below and rescan the whole buffer.)
            self.units += add.len() as u32;
            self.bytes.push_ascii_bytes(add);
            self.wellformed = self.bytes.is_text_or(self.wellformed);
            return;
        }
        self.units += wtf8_units(add) as u32;
        if self.wellformed && wtf8_is_wellformed(add) {
            // Surrogate-free on both sides: plain append, no seam possible.
            self.ascii = false;
            if add.iter().any(|&b| b >= 0xF0) {
                self.memo_state |= STR_MEMO_HAS_SURROGATE;
            }
            self.bytes.push_utf8(add);
            self.wellformed = self.bytes.is_text_or(true);
        } else {
            self.ascii = false;
            self.memo_state |= STR_MEMO_HAS_SURROGATE;
            self.bytes.push_wtf8_merged(add);
            let wellformed = wtf8_is_wellformed(&self.bytes);
            self.wellformed = self.bytes.settle(wellformed);
            // A seam merge rewrites the tail, and the memo may name a
            // boundary at the old end that now falls inside the merged
            // scalar: start over from byte zero. The marks may name it too.
            self.cursor.set(0);
            self.marks = std::cell::OnceCell::new();
        }
    }

    /// The code-point boundary at or before unit position `i` (clamped to
    /// the end) of a NON-ASCII string, as `(unit position, byte offset)`.
    ///
    /// The walk starts from whichever of the string's start, its end, or the
    /// position memo is nearest — decoding forward, or stepping back over
    /// continuation bytes (WTF-8 is self-synchronizing) — and leaves the memo
    /// on the answer. A scan that moves by small steps in either direction
    /// therefore pays O(step) per call rather than O(i) from byte zero, which
    /// made every `charCodeAt(i)` / `s[i]` / one-unit `slice` loop over
    /// non-ASCII text quadratic: on the wasm build a 64K-unit sequential
    /// scan took 4.5 s against 2.5 ms for the same loop over ASCII, and a
    /// word tokenizer over 64K mostly-ASCII units with a few accents 7.6 s.
    /// Random access far from every anchor walks from the nearest of the
    /// string's `marks` instead, made the first time it is needed:
    /// `indexOf` from scattered positions in a 16,000-unit document had
    /// walked a quarter of it on every call.
    fn seek(&self, i: usize) -> (usize, usize) {
        debug_assert!(!self.ascii);
        let units = self.units as usize;
        let i = i.min(units);
        let memo = self.cursor.get();
        let (mpos, mbyte) = ((memo >> 32) as usize, memo as u32 as usize);
        let from_memo = mpos.abs_diff(i);
        let (mut pos, mut bi) = if from_memo <= i && from_memo <= units - i {
            (mpos, mbyte)
        } else if i <= units - i {
            (0, 0)
        } else {
            (units, self.bytes.len())
        };
        let dist = pos.abs_diff(i);
        if dist > SEEK_MARK_STRIDE {
            // Made once a walk would be long; once made, the nearer of the
            // mark and the memo (a search that found a match leaves the memo
            // there, up to SEEK_MARKS_DISTANCE from the next start).
            let marks = if dist > SEEK_MARKS_DISTANCE {
                Some(&**self.marks.get_or_init(|| Box::new(seek_marks(&self.bytes))))
            } else {
                self.marks.get().map(|m| &**m)
            };
            if let Some(&m) = marks.and_then(|marks| marks.get(i / SEEK_MARK_STRIDE)) {
                // At or before `i`, by at most a stride and a pair.
                if i - ((m >> 32) as usize) < dist {
                    (pos, bi) = ((m >> 32) as usize, m as u32 as usize);
                }
            }
        }
        // A lead byte gives both the sequence's length and its unit count (two
        // for a 4-byte astral scalar), so the walk decodes nothing, and an
        // ASCII stretch is crossed eight bytes at a time.
        let bytes: &[u8] = &self.bytes;
        while pos < i {
            if i - pos >= 8 {
                if let Some(word) = bytes.get(bi..bi + 8) {
                    let word = u64::from_le_bytes(word.try_into().unwrap_or([0x80; 8]));
                    if word & 0x8080_8080_8080_8080 == 0 {
                        pos += 8;
                        bi += 8;
                        continue;
                    }
                }
            }
            let b0 = bytes[bi];
            let (blen, n) = if b0 < 0x80 {
                (1, 1)
            } else if b0 < 0xE0 {
                (2, 1)
            } else if b0 < 0xF0 {
                (3, 1)
            } else {
                (4, 2)
            };
            if pos + n > i {
                // `i` addresses the trail half of this astral scalar.
                break;
            }
            pos += n;
            bi += blen;
        }
        while pos > i {
            bi -= 1;
            while bytes[bi] & 0xC0 == 0x80 {
                bi -= 1;
            }
            pos -= 1 + usize::from(bytes[bi] >= 0xF0);
        }
        self.cursor.set(((pos as u64) << 32) | bi as u64);
        (pos, bi)
    }

    /// Leave the position memo at a code-point boundary the caller has just
    /// found: unit `pos` starts at byte `byte`. A find-all loop's next
    /// `indexOf(needle, at + 1)` then seeks one step instead of walking from
    /// where the previous search started. No-op on ASCII (no memo needed).
    #[inline]
    pub fn note_boundary(&self, pos: usize, byte: usize) {
        if !self.ascii && pos <= self.units as usize && byte <= self.bytes.len() {
            debug_assert!(byte == self.bytes.len() || self.bytes[byte] & 0xC0 != 0x80);
            self.cursor.set(((pos as u64) << 32) | byte as u64);
        }
    }

    /// Locate unit position `i`: the code point containing it and `i`'s offset
    /// within that code point's units (0 = lead, 1 = the trail of an astral
    /// pair). O(1) for ASCII; otherwise the distance from the nearest of the
    /// string's ends and the position memo (see `seek`).
    fn locate_unit(&self, i: usize) -> Option<(u32, usize)> {
        if self.ascii {
            return self.bytes.get(i).map(|&b| (b as u32, 0));
        }
        if i >= self.units as usize {
            return None;
        }
        let (pos, bi) = self.seek(i);
        let (cp, _) = wtf8_decode(&self.bytes, bi);
        Some((cp, i - pos))
    }

    /// The UTF-16 code unit at unit position `i` (a lone surrogate's own
    /// value; a surrogate half for an astral scalar) — `charCodeAt` semantics.
    pub fn unit_at(&self, i: usize) -> Option<u16> {
        self.locate_unit(i).map(|(cp, off)| unit_of_cp(cp, off))
    }

    /// CodePointAt(unit position) per spec: the FULL code point when `i`
    /// addresses a lead unit, the trail surrogate's value mid-pair, and a lone
    /// surrogate's own value.
    pub fn code_point_at(&self, i: usize) -> Option<u32> {
        self.locate_unit(i).map(|(cp, off)| {
            if off == 0 {
                cp
            } else {
                unit_of_cp(cp, 1) as u32
            }
        })
    }

    /// Substring by UNIT positions `[a, b)`. A bound that splits a surrogate
    /// pair yields the REAL covered half (a 1-unit lone-surrogate string).
    /// The output of slicing a canonical buffer is canonical: a low half cut
    /// from one scalar can only be FOLLOWED by what followed that scalar, and
    /// a high half can only END the slice.
    pub fn slice_units(&self, a: usize, b: usize) -> JsStr {
        if self.ascii {
            // A range of an ASCII string is ASCII: nothing is scanned again.
            let b = b.min(self.bytes.len());
            let a = a.min(b);
            let bytes = self.bytes.slice(a, b);
            return JsStr {
                units: (b - a) as u32,
                ascii: true,
                wellformed: bytes.is_text_or(true),
                bytes,
                memo_state: 0,
                cursor: Cell::new(0),
                marks: std::cell::OnceCell::new(),
            };
        }
        let units = self.units as usize;
        let (a, b) = (a.min(units), b.min(units));
        if a >= b {
            return JsStr::from_wtf8(Vec::new());
        }
        // Both endpoints resolve through the position memo, and the second
        // seek walks forward from the first, so the call costs O(b - a) plus
        // the distance from the memo — not O(b) from byte zero — and leaves
        // the memo at `b`, where a scanning loop reads next.
        let (pa, mut ba) = self.seek(a);
        let mut trail = None;
        if pa < a {
            // `a` addresses the trail half of the astral scalar at `ba`.
            let (cp, blen) = wtf8_decode(&self.bytes, ba);
            trail = Some(unit_of_cp(cp, 1) as u32);
            ba += blen;
        }
        let (pb, bb) = self.seek(b);
        let mut out: Vec<u8> = Vec::with_capacity(bb - ba + 6);
        if let Some(u) = trail {
            push_cp_raw(&mut out, u);
        }
        out.extend_from_slice(&self.bytes[ba..bb]);
        if pb < b {
            // `b` splits the astral scalar at `bb`: the window keeps its lead half.
            let (cp, _) = wtf8_decode(&self.bytes, bb);
            push_cp_raw(&mut out, unit_of_cp(cp, 0) as u32);
        }
        JsStr::from_wtf8(out)
    }

    /// Byte bounds of unit position `u` (clamped to the length): `(floor, ceil)`
    /// are equal at a scalar boundary, and a `u` between the halves of an
    /// astral pair gives that scalar's start and end. Resolved through the
    /// position memo, so a scan that advances by small steps
    /// (`indexOf(x, i + 1)`, a segment iterator) pays for the step, not a walk
    /// from byte 0.
    pub fn unit_byte_bounds(&self, u: usize) -> (usize, usize) {
        if self.ascii {
            let b = u.min(self.bytes.len());
            return (b, b);
        }
        let (pos, bi) = self.seek(u);
        if pos >= u.min(self.units as usize) {
            (bi, bi)
        } else {
            (bi, bi + wtf8_decode(&self.bytes, bi).1)
        }
    }

    /// Iterate the code points (for-of/spread semantics — one item per code
    /// point; a lone surrogate yields its 0xD800–0xDFFF value).
    pub fn code_points(&self) -> impl Iterator<Item = u32> + '_ {
        wtf8_code_points(&self.bytes)
    }

    /// Iterate the UTF-16 code units (split('') / string-spread semantics —
    /// an astral scalar contributes its two halves).
    pub fn units_iter(&self) -> impl Iterator<Item = u16> + '_ {
        wtf8_units_iter(&self.bytes)
    }

    /// One for-of step at unit position `pos`: the code point starting there
    /// and the position one CODE POINT later (units advance by 1 or 2). `None`
    /// once past the end.
    pub fn cp_step(&self, pos: usize) -> Option<(u32, usize)> {
        self.locate_unit(pos)
            .map(|(cp, off)| (cp, pos - off + cp_units(cp)))
    }
}

/// A generator's execution state. `Suspended(ip)` parks at the bytecode index of
/// the `Yield` that paused it (resume re-decodes that op to deliver the sent
/// value into its `dst`, then continues at `ip + 1`); `ip == 0` is the
/// not-yet-started state (the first `next()` runs from the top).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenState {
    Suspended(usize),
    Running,
    Completed,
}

/// An active `try` handler in a frame, innermost last. A `Catch` lands a thrown
/// value in `reg` and jumps to `target`. A `Finally` is visited on EVERY exit
/// from its protected region — throw, `return`, or normal completion — running
/// the finally block (at `target`) with a completion record deposited into
/// `kind_reg` (0 normal, 1 return, 2 throw) and `val_reg` (the return value /
/// thrown reason), which `EndFinally` then resumes.
#[derive(Clone, Copy, Debug)]
pub enum Handler {
    Catch {
        target: u32,
        reg: u16,
    },
    Finally {
        target: u32,
        kind_reg: u16,
        val_reg: u16,
    },
}

/// A Promise's settlement state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

/// Which Promise combinator a `Combinator` is tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CombKind {
    /// `Promise.all` — fulfil with all values, or reject on the first rejection.
    All,
    /// `Promise.allSettled` — fulfil with `{status, value|reason}` records.
    AllSettled,
    /// `Promise.race` — settle as the first input settles.
    Race,
    /// `Promise.any` — first fulfilment, or an AggregateError if all reject.
    Any,
    /// `Promise.allKeyed` — like `all`, but over an object's own enumerable keys;
    /// fulfils with a null-prototype object mapping each key to its value.
    AllKeyed,
    /// `Promise.allSettledKeyed` — like `allSettled` over an object's keys; fulfils
    /// with a null-prototype object mapping each key to its `{status, …}` record.
    AllSettledKeyed,
}

/// One SUBSCRIPTION to a pending promise: both handlers registered together.
///
/// When the promise settles, the handler matching the settlement runs as a
/// microtask and its outcome settles `dependent`. An `undefined` handler is a
/// pass-through (the value/reason forwards to `dependent` unchanged) -- that is
/// how the spec's Identity and Thrower defaults are represented here, so they
/// cost nothing rather than being real function objects.
///
/// The two handlers are ONE record because every site that registers them does
/// so in a pair: `.then(f)` supplies `f` and a pass-through rejection,
/// `.catch(g)` the reverse, and `await` a pair of async resumes. They used to
/// live in two parallel `Vec<Reaction>` on the promise, which made the common
/// single-subscriber case allocate two buffers to store two halves of this.
#[derive(Clone, Debug)]
pub struct ReactionPair {
    pub on_fulfilled: Value,
    pub on_rejected: Value,
    pub dependent: u32,
    /// A `.finally(cb)` reaction: run the handler (no args) for its side effect,
    /// then forward the ORIGINAL value/reason (a throw in it overrides).
    pub finally: bool,
    /// An `await` subscription: `dependent` is the suspended async ACTIVATION's
    /// heap index, resumed (value or thrown rejection) instead of running a
    /// callback.
    pub is_async: bool,
    /// Allocation-free intrinsic `Promise.all` fulfilment target. `dependent`
    /// is the `Combinator`, `on_fulfilled` is its non-negative element index
    /// encoded as an Int, and `on_rejected` remains the native result
    /// capability's reject function. Settlement still queues one FIFO job.
    pub is_combinator_all: bool,
}

/// A pending promise's subscriber list.
///
/// `One` is the case that matters and it holds the subscription INLINE, with no
/// heap allocation: a `.then` chain link, an `await`, and every `Promise.all`
/// element subscribe exactly once. `Many` appears only when the same promise is
/// subscribed to more than once, and then allocates once rather than twice.
///
/// Insertion order is the observable part -- settlement drains in registration
/// order onto a FIFO microtask queue, which is what fixes promise tick ordering
/// -- so `push` appends and `One -> Many` keeps the first record first.
#[derive(Clone, Debug, Default)]
pub enum Reactions {
    #[default]
    None,
    One(ReactionPair),
    Many(Vec<ReactionPair>),
}

impl Reactions {
    /// Always inlined natively, so the caller's pair is built where it is
    /// stored: out of line, it was built on the stack and copied in with
    /// 16-byte loads over 8-byte stores, which cannot forward (3% of
    /// await-sustained). WebAssembly keeps the one copy (1 KB of Lite).
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn push(&mut self, r: ReactionPair) {
        match self {
            Reactions::None => *self = Reactions::One(r),
            Reactions::One(_) => {
                let Reactions::One(first) = std::mem::take(self) else {
                    unreachable!("matched One")
                };
                *self = Reactions::Many(vec![first, r]);
            }
            Reactions::Many(v) => v.push(r),
        }
    }

    /// Borrowed view for tracing. `One` is a one-element slice via
    /// `slice::from_ref`, so the GC walks all three shapes with one loop.
    #[inline]
    pub fn as_slice(&self) -> &[ReactionPair] {
        match self {
            Reactions::None => &[],
            Reactions::One(r) => std::slice::from_ref(r),
            Reactions::Many(v) => v.as_slice(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self, Reactions::None)
    }
}

/// By-value drain for settlement. Deliberately NOT `into_vec()`: that would
/// allocate a `Vec` at settle time to replace the allocations this type exists
/// to remove, turning two allocations per subscription into one per settlement
/// instead of none.
pub enum ReactionsIter {
    Done,
    One(ReactionPair),
    Many(std::vec::IntoIter<ReactionPair>),
}

impl Iterator for ReactionsIter {
    type Item = ReactionPair;

    #[inline]
    fn next(&mut self) -> Option<ReactionPair> {
        match std::mem::replace(self, ReactionsIter::Done) {
            ReactionsIter::Done => None,
            ReactionsIter::One(r) => Some(r),
            ReactionsIter::Many(mut it) => {
                let next = it.next();
                *self = ReactionsIter::Many(it);
                next
            }
        }
    }
}

impl IntoIterator for Reactions {
    type Item = ReactionPair;
    type IntoIter = ReactionsIter;

    #[inline]
    fn into_iter(self) -> ReactionsIter {
        match self {
            Reactions::None => ReactionsIter::Done,
            Reactions::One(r) => ReactionsIter::One(r),
            Reactions::Many(v) => ReactionsIter::Many(v.into_iter()),
        }
    }
}

/// Boxed payload of a [`HeapObj::Class`] (see that variant's docs). Kept behind a
/// `Box` so the rarely-allocated class object — 8 fields incl. a `String`, three
/// `Vec`s and an `ObjMap` — does not inflate `size_of::<HeapObj>()` for the hot,
/// tiny variants (`Cons`/`Str`/`Array`/`Object`) that pay it on every alloc.
#[derive(Clone, Debug)]
pub struct ClassData {
    pub name: String,
    pub ctor: Option<u32>,
    /// Whether `ctor` is an explicit constructor (its body calls `super`
    /// itself) vs. a fields-only proto (the `new` path runs the parent ctor).
    pub has_explicit_ctor: bool,
    /// Whether this class declares any private members (`brand_private_names`
    /// has an entry for `private_brand`). Immutable after `MakeClass`; lets
    /// `brand_instance`, `private_init_checked`, and `class_brands_instances`
    /// skip all brand-table lookups for ordinary classes.
    pub has_private_names: bool,
    pub methods: Vec<(String, Value)>,
    /// `get x()` accessors, invoked with `this` = instance on property read.
    pub getters: Vec<(String, Value)>,
    /// `set x(v)` accessors, invoked with `this` = instance on property write.
    pub setters: Vec<(String, Value)>,
    /// Public instance prototype keys in SOURCE order (see `ClassDef::proto_order`)
    /// — the order `C.prototype`'s property map is built in, which the three
    /// kind-grouped lists above cannot express on their own.
    pub proto_order: Vec<String>,
    /// Static members — own properties of the class value (`C.method`,
    /// `C.field`). Methods start here; static fields are added by SetProp.
    pub statics: ObjMap,
    /// `static get`/`set` accessors, invoked with `this` = the class value on
    /// read/write of a static property.
    pub static_getters: Vec<(String, Value)>,
    pub static_setters: Vec<(String, Value)>,
    /// Heap index of the superclass value (`class C extends P`), for
    /// inherited method/getter lookup and `instanceof` up the chain.
    pub parent: Option<u32>,
    /// `class C extends null {}`: derived-class semantics (super required in
    /// an explicit ctor; implicit super throws) with a null prototype parent.
    pub extends_null: bool,
    /// Computed instance-field keys (`[expr] = v`), evaluated ONCE at class
    /// definition (in source order) and read per-instance by the `FieldInit` op
    /// during construction. Empty for classes with no computed instance fields.
    pub computed_field_keys: Vec<Value>,
    /// Exact `class … { … }` source text, for `Function.prototype.toString`.
    pub source: crate::bytecode::SourceText,
    /// Upvalue cells captured by the constructor (incl. its field initializers)
    /// from the frame where the class was defined — supplied when `new` runs the
    /// ctor. Empty unless the class is nested in a function and its ctor/fields
    /// close over a local of that function.
    pub ctor_upvalues: Vec<u32>,
    /// Fields-initializer thunk for a DERIVED class with an explicit ctor: run
    /// by the SuperCtor ops on `this` right after `super()` completes (spec
    /// InitializeInstanceElements timing). `None` when the ctor layout carries
    /// entry inits (base/implicit classes) or there are no instance fields.
    pub field_thunk: Option<u32>,
    /// Upvalue cells for `field_thunk`, captured at MakeClass like
    /// `ctor_upvalues` (field initializers may close over enclosing locals).
    pub field_thunk_upvalues: Vec<u32>,
    /// The function value `new` calls `ctor` through (`ctor` over
    /// `ctor_upvalues`, with the class's brand chain), made at the first
    /// construction and kept (`Vm::class_body_fn`); `UNDEFINED` before. It is
    /// never handed to guest code: it is only a frame's callee.
    pub ctor_fn: crate::value::Value,
    /// The same for `field_thunk`.
    pub thunk_fn: crate::value::Value,
    /// A fresh per-EVALUATION private brand id, minted at MakeClass, giving each
    /// class evaluation a distinct private-name identity (so two classes that both
    /// declare `#m` don't collide). 0 = unbranded.
    pub private_brand: u64,
    /// The compile-time class id this value was materialized from — the same id
    /// `MakeClass` and the decorator ops carry. Lets running code identify WHICH
    /// evaluation of a class it belongs to (`class_values` only remembers the
    /// most recent one).
    pub class_id: u32,
    /// Live decoration state, allocated by `MakeClass` only when the class's
    /// `ClassDef` carries a decorator plan. `None` for every undecorated class
    /// (i.e. all of them today), so nothing on the hot class path pays for it.
    pub dec: Option<Box<DecState>>,
    /// Sticky: `C.prototype` was mutated in a way `methods`/`getters`/
    /// `setters` no longer describe (a declared member — this level's or an
    /// ancestor's — was assigned, redefined or deleted on it, or the object was
    /// frozen/sealed/re-prototyped). Member lookups that reach this level stop
    /// trusting the tables and continue on the live prototype object instead.
    /// Set only by `Vm::note_class_proto_mutation`, which also advances
    /// `Vm::class_proto_epoch` so class-keyed caches filled from the tables miss.
    pub proto_dirty: bool,
    /// Sticky: some instance of this class carries an explicit `[[Prototype]]`
    /// (`Object.setPrototypeOf(instance, …)`, or `Reflect.construct` with a
    /// foreign newTarget). Lookups on this class's instances must then consult
    /// the instance's `proto_of` entry before the member tables.
    pub reproto_instances: bool,
    /// The shape `statics` had when it was last proven to hold no
    /// `@@hasInstance` (with no static accessors at all), or `shape::DICT`.
    /// Shapes are never reissued, so while `statics` keeps that shape the
    /// proof stands (`Vm::instanceof_fast`).
    pub no_has_instance_shape: std::cell::Cell<u32>,
    /// How many private entries (brands and fields) an instance of this
    /// class gets from its construction along `parent`, counted at its first
    /// (`Vm::private_slots_hint`); 0 before. Only a capacity: a chain
    /// re-prototyped since costs a regrowth, nothing more.
    pub private_slots: std::cell::Cell<u32>,
}

/// The per-EVALUATION decoration state of a decorated class: what the decorator
/// calls produced, read back by the field-initializer and extra-initializer ops.
///
/// Lives on `ClassData` rather than beside the compile-time `ClassDef` because
/// every entry here is a `Value` produced by USER code at class-definition time —
/// two evaluations of the same `class` source have different ones.
#[derive(Clone, Debug)]
pub struct DecState {
    /// Per decorated element (indexed by its position in
    /// `ClassDef::dec_plan.elements`): `elementRecord.[[Initializers]]`, i.e. the
    /// initializer chain the element's field / auto-accessor decorators returned.
    /// The spec PREPENDS each one, so the OUTERMOST decorator's initializer ends
    /// up first and runs first: `@a @b x = V` yields `b(a(V))`. Applied left to
    /// right to the field's initial value with `this` = the receiver. Empty for a
    /// method/getter/setter.
    pub field_inits: Vec<Vec<Value>>,
    /// Per decorated element: `elementRecord.[[ExtraInitializers]]` — the
    /// `addInitializer` callbacks of a FIELD or ACCESSOR element. These are
    /// per-element, not shared: InitializeFieldOrAccessor runs them with
    /// `this` = the receiver immediately AFTER that one element is defined, so a
    /// `@dec x` initializer sees `this.x` already set (and a later field not yet).
    pub elem_extra: Vec<Vec<Value>>,
    /// Per decorated element: the ToPropertyKey'd key, recorded when the element's
    /// ClassElementName is evaluated. A computed key is not knowable at compile
    /// time, and `context.name` must be the very Symbol/String the key evaluated to.
    pub keys: Vec<Value>,
    /// `instanceMethodExtraInitializers`: the `addInitializer` callbacks of
    /// INSTANCE METHOD / GETTER / SETTER elements only. Run with `this` = the new
    /// instance at the head of instance element initialization, before any field.
    pub instance_extra: Vec<Value>,
    /// `staticMethodExtraInitializers`: same, for STATIC method/getter/setter
    /// elements. Run with `this` = the (decorated) class after class decoration
    /// and before the static field initializers.
    pub static_extra: Vec<Value>,
    /// …and from the CLASS decorators, run with `this` = the (decorated) class
    /// after static elements — the last step of ClassDefinitionEvaluation.
    pub class_extra: Vec<Value>,
    /// The class's `[Symbol.metadata]` object, shared by every `context.metadata`
    /// of this evaluation (decorator-metadata proposal). Its [[Prototype]] is the
    /// superclass's own metadata object, so a subclass's decorators read through
    /// to the base class's metadata. `UNDEFINED` until MakeClass creates it.
    pub metadata: Value,
    /// The `decorationState.[[Finished]]` guard, as a GENERATION counter.
    ///
    /// The spec creates a FRESH `decorationState` per decorator call and finishes
    /// it the instant that decorator returns, so a context object stashed by one
    /// decorator is already closed when the NEXT one runs — not merely when the
    /// class is done. Each `addInitializer` closure captures the generation it was
    /// built at; the counter is bumped after every decorator call, so a stale
    /// context's `addInitializer` throws a TypeError exactly when the spec says.
    pub gen: u32,
    /// The value a class decorator returned in place of the class, or `UNDEFINED`
    /// when the class was not replaced. `LoadClassValue` resolves the class's own
    /// INNER binding through this: ClassDefinitionEvaluation performs
    /// `classEnv.InitializeBinding(classBinding, F)` AFTER `F` is set to the
    /// decorated value, so `class C { static who() { return C } }` under
    /// `@replace` must see the replacement, not the class it was handed.
    pub replacement: Value,
}

impl DecState {
    /// Sized for `n` decorated elements, so `field_inits`/`keys` can be indexed
    /// by element index without bounds juggling at every use site.
    pub fn new(n: usize) -> Self {
        DecState {
            field_inits: vec![Vec::new(); n],
            elem_extra: vec![Vec::new(); n],
            keys: vec![Value::UNDEFINED; n],
            instance_extra: Vec::new(),
            static_extra: Vec::new(),
            class_extra: Vec::new(),
            metadata: Value::UNDEFINED,
            gen: 0,
            replacement: Value::UNDEFINED,
        }
    }
}

/// Boxed payload of a [`HeapObj::AsyncState`] (see that variant's docs). Boxed for
/// the same reason as [`ClassData`]: it carries two `Vec`s and so is one of the
/// largest variants, but is allocated only when an `async` function suspends.
#[derive(Clone, Debug)]
pub struct AsyncStateData {
    pub func: u32,
    pub closure: u32,
    /// The creating function, traced with this activation and reused on resume.
    pub callee: Value,
    pub state: GenState,
    pub regs: Vec<Value>,
    pub result: u32,
    pub handlers: Vec<Handler>,
}

/// One pending request on an async generator (spec AsyncGeneratorRequest): the
/// completion kind a `.next()`/`.throw()`/`.return()` call wants delivered, its
/// argument, and the result promise that call returned. Requests are serviced
/// FIFO by `async_gen_service_queue`. GC: `arg` and `promise` are traced via the
/// owning [`AsyncGenState`]'s edge arm in `gc.rs`.
#[derive(Clone, Debug)]
pub struct AsyncGenRequest {
    /// 0 = next, 1 = throw, 2 = return.
    pub kind: u8,
    pub arg: Value,
    pub promise: u32,
}

/// Payload of [`HeapObj::AsyncGenerator`] (an `async function*` activation). Like
/// a generator (suspend/resume on `yield`) AND an async activation (suspend on
/// `await`), so it carries the saved window + handlers like both. `queue` holds
/// the pending `.next()`/`.return()`/`.throw()` requests awaiting the next
/// yield/return (FIFO) — each call returns a Promise.
#[derive(Clone, Debug)]
pub struct AsyncGenState {
    pub func: u32,
    pub closure: u32,
    pub state: GenState,
    pub regs: Vec<Value>,
    pub handlers: Vec<Handler>,
    /// Pending requests, FIFO. The argument must be stored (not just the promise)
    /// because a request can be QUEUED while the generator is awaiting/running, and
    /// the value must be delivered when the request is finally serviced.
    pub queue: std::collections::VecDeque<AsyncGenRequest>,
    /// Spec state "awaiting-return": the front request is a `.return(v)` whose
    /// argument is being awaited (AsyncGeneratorAwaitReturn / the Await step of
    /// UnwrapYieldResumption). While set, new requests only enqueue; the await's
    /// settlement re-enters `drive_async_gen`, which routes it.
    pub awaiting_return: bool,
}

/// An ArrayBuffer's byte storage. A plain `ArrayBuffer` owns its bytes per-VM
/// (`Local`); a `SharedArrayBuffer` holds an `Arc` to process-shared memory
/// (`Shared`) so agents on other threads alias the SAME bytes — cloning the
/// heap object (or handing the buffer to a worker agent) clones the Arc, never
/// the memory, which is exactly SharedArrayBuffer semantics. `Deref<[u8]>` /
/// `DerefMut` make almost every byte access (`data.len()`, `&data[a..b]`,
/// `data[i] = x`, `copy_from_slice`) work unchanged on both variants.
#[derive(Clone, Debug)]
pub enum AbData {
    Local(Vec<u8>),
    /// Never built in a single-agent safe-sandbox build (WebAssembly), whose
    /// SharedArrayBuffer is agent-local.
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    Shared(std::sync::Arc<SharedMem>),
    /// Bytes owned outside the heap: a WebAssembly memory's, which its
    /// runtime owns (vm/webassembly). Never resized through the buffer; when
    /// the memory grows and its bytes move, the runtime detaches this buffer
    /// and makes a new one, as the JS API specifies for `Memory.grow`.
    #[cfg(feature = "webassembly")]
    External(ExternalBytes),
}

/// The window an `AbData::External` buffer sees: an address and a length,
/// valid until the owner detaches the buffer (see that variant).
#[cfg(feature = "webassembly")]
#[derive(Clone, Copy, Debug)]
pub struct ExternalBytes {
    /// The address, as an integer so the heap stays `Send`.
    pub ptr: usize,
    pub len: usize,
}

/// The process-shared byte store behind a `SharedArrayBuffer`. The backing
/// allocation is FIXED at construction (a growable SAB preallocates
/// `maxByteLength` bytes, zeroed); only the visible byte length moves, via an
/// atomic store, so `grow` never reallocates and raw pointers held by other
/// agent threads stay valid forever (the `Arc` keeps the allocation alive).
/// Storage is allocated as `u64` words so the base is 8-byte aligned: Atomics
/// element accesses cast interior pointers to `AtomicU8`..`AtomicU64`, and a
/// TypedArray's `byteOffset` is element-size aligned by construction.
pub struct SharedMem {
    #[cfg(not(feature = "safe-sandbox"))]
    buf: UnsafeCell<Box<[u64]>>,
    #[cfg(feature = "safe-sandbox")]
    buf: Box<[u8]>,
    /// Fixed capacity in bytes (== `maxByteLength`; == the initial length for a
    /// non-growable SAB).
    cap: usize,
    /// Current visible byte length (`grow` stores Release; readers load Acquire).
    len: AtomicUsize,
}

// SAFETY: `SharedMem` is the engine's model of JS shared memory, which is racy
// BY SPEC (ECMA-262 memory model): concurrent non-atomic accesses to a
// SharedArrayBuffer may tear, and that is a permitted outcome for non-atomic
// ops. The allocation itself is fixed (never moved/freed while an Arc holds
// it) and `len` only changes through an atomic. Atomic ops (Atomics.*) go
// through real atomic instructions on interior pointers, never through the
// plain slice views.
#[cfg(not(feature = "safe-sandbox"))]
unsafe impl Send for SharedMem {}
#[cfg(not(feature = "safe-sandbox"))]
unsafe impl Sync for SharedMem {}

impl SharedMem {
    /// Allocate `cap` bytes of zeroed shared storage with `len` initially
    /// visible (`len <= cap`; a non-growable SAB passes `len == cap`). Unused
    /// in the safe-sandbox profile, whose SharedArrayBuffer is agent-local.
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    pub fn try_new(len: usize, cap: usize) -> Result<SharedMem, std::collections::TryReserveError> {
        #[cfg(not(feature = "safe-sandbox"))]
        let words = cap.div_ceil(8).max(1);
        #[cfg(not(feature = "safe-sandbox"))]
        let buf = {
            let mut v = Vec::new();
            v.try_reserve_exact(words)?;
            v.resize(words, 0u64);
            v.into_boxed_slice()
        };
        #[cfg(feature = "safe-sandbox")]
        let buf = {
            let mut v = Vec::new();
            v.try_reserve_exact(cap.max(1))?;
            v.resize(cap.max(1), 0u8);
            v.into_boxed_slice()
        };
        Ok(SharedMem {
            #[cfg(not(feature = "safe-sandbox"))]
            buf: UnsafeCell::new(buf),
            #[cfg(feature = "safe-sandbox")]
            buf,
            cap,
            len: AtomicUsize::new(len.min(cap)),
        })
    }
    /// The current visible byte length.
    #[inline]
    pub fn byte_len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }
    /// Fixed capacity in bytes (`maxByteLength`).
    #[inline]
    pub fn capacity(&self) -> usize {
        self.cap
    }
    /// Move the visible length (clamped to capacity). `grow` only ever raises
    /// it; the shrink direction (engine-internal quirk paths only — spec SABs
    /// never shrink) zeroes the dropped tail so a later grow re-exposes zeroes,
    /// matching `Vec::resize` semantics on the Local variant.
    pub fn set_byte_len(&self, n: usize) {
        let n = n.min(self.cap);
        #[cfg(feature = "safe-sandbox")]
        {
            // SharedArrayBuffer is not exposed by the safe profile. Keep the
            // representation memory-safe if an internal path still constructs
            // one; no mutable alias or cross-thread byte access is available.
            self.len.store(n, Ordering::Release);
            return;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        let old = self.len.swap(n, Ordering::AcqRel);
        #[cfg(not(feature = "safe-sandbox"))]
        if n < old {
            // SAFETY: n..old is within the fixed allocation; single-VM quirk
            // path (no concurrent agents reach a shrinking SAB).
            unsafe {
                std::ptr::write_bytes(self.base_ptr().add(n), 0, old - n);
            }
        }
    }
    /// Grow the visible byte length without ever moving it backwards. A
    /// concurrent agent may win the race with a larger growth between the
    /// caller's validation and this update, so retry against the newly observed
    /// length and reject the request if it has become a shrink.
    pub fn grow_byte_len(&self, n: usize) -> bool {
        if n > self.cap {
            return false;
        }
        let mut current = self.len.load(Ordering::SeqCst);
        loop {
            if n < current {
                return false;
            }
            if n == current {
                return true;
            }
            match self
                .len
                .compare_exchange(current, n, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }
    /// Raw base pointer (8-byte aligned) — for the Atomics element accesses.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn base_ptr(&self) -> *mut u8 {
        unsafe { (*self.buf.get()).as_mut_ptr() as *mut u8 }
    }
    #[inline]
    fn as_slice(&self) -> &[u8] {
        #[cfg(feature = "safe-sandbox")]
        return &self.buf[..self.byte_len()];
        #[cfg(not(feature = "safe-sandbox"))]
        {
            // SAFETY: the allocation is fixed and outlives `self`; see the
            // Send/Sync note for why cross-thread tearing is acceptable here.
            unsafe { std::slice::from_raw_parts(self.base_ptr(), self.byte_len()) }
        }
    }
}

impl std::fmt::Debug for SharedMem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedMem")
            .field("len", &self.byte_len())
            .field("cap", &self.cap)
            .finish_non_exhaustive()
    }
}

impl AbData {
    /// Current byte length (Shared: the visible length, not the capacity).
    /// One arm inline, as `deref`'s (see there).
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            AbData::Local(v) => v.len(),
            #[cfg(not(feature = "webassembly"))]
            AbData::Shared(m) => m.byte_len(),
            #[cfg(feature = "webassembly")]
            _ => self.other_len(),
        }
    }

    /// `len` of a store that is not a `Local` one, out of line.
    #[cfg(feature = "webassembly")]
    #[cold]
    #[inline(never)]
    fn other_len(&self) -> usize {
        match self {
            AbData::Local(v) => v.len(),
            AbData::Shared(m) => m.byte_len(),
            AbData::External(e) => e.len,
        }
    }

    /// Bytes reserved by the backing allocation (not merely the currently
    /// visible length of a growable buffer).
    #[inline]
    pub fn resident_bytes(&self) -> usize {
        match self {
            AbData::Local(v) => v.capacity(),
            AbData::Shared(m) => m.capacity(),
            // Owned and accounted for by the WebAssembly runtime.
            #[cfg(feature = "webassembly")]
            AbData::External(_) => 0,
        }
    }
    #[inline]
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The mutable `Vec` for STRUCTURAL mutations (detach-clear / resize /
    /// transfer) — `None` for a Shared buffer, whose allocation is fixed
    /// (callers either error first or route length changes via
    /// [`AbData::resize_bytes`]). Reserved for paths that must distinguish the
    /// variants; the current sites all go through `resize_bytes`.
    #[inline]
    #[allow(dead_code)]
    pub fn local_mut(&mut self) -> Option<&mut Vec<u8>> {
        match self {
            AbData::Local(v) => Some(v),
            AbData::Shared(_) => None,
            #[cfg(feature = "webassembly")]
            AbData::External(_) => None,
        }
    }
    /// The shared store, when this is a SharedArrayBuffer's data.
    #[inline]
    pub fn shared(&self) -> Option<&std::sync::Arc<SharedMem>> {
        match self {
            AbData::Local(_) => None,
            #[cfg(feature = "webassembly")]
            AbData::External(_) => None,
            AbData::Shared(m) => Some(m),
        }
    }
    /// Structural resize to `n` bytes: Local resizes the Vec (zero-filling
    /// growth); Shared stores the new visible length (the allocation is
    /// preallocated to `maxByteLength` — callers validate `n <= max`).
    pub fn resize_bytes(&mut self, n: usize) {
        note_buffer_moved();
        match self {
            AbData::Local(v) => v.resize(n, 0u8),
            AbData::Shared(m) => m.set_byte_len(n),
            // Only ever cleared, by a detach: the bytes stay the owner's.
            #[cfg(feature = "webassembly")]
            AbData::External(e) => e.len = e.len.min(n),
        }
    }
    /// Monotonic counterpart to [`AbData::resize_bytes`], used by
    /// `SharedArrayBuffer.prototype.grow`. Returns false when `n` is below the
    /// live length (including a concurrent growth observed by SharedMem's CAS).
    pub fn grow_bytes(&mut self, n: usize) -> bool {
        note_buffer_moved();
        match self {
            AbData::Local(v) => {
                if n < v.len() {
                    false
                } else {
                    v.resize(n, 0u8);
                    true
                }
            }
            AbData::Shared(m) => m.grow_byte_len(n),
            #[cfg(feature = "webassembly")]
            AbData::External(_) => false,
        }
    }
}

/// Advanced whenever an ArrayBuffer's bytes may move or stop being its own:
/// every resize, growth and detach goes through [`AbData::resize_bytes`] or
/// [`AbData::grow_bytes`], and a WebAssembly memory's detach calls this
/// itself. Compiled code keeps a typed array's element base across calls
/// (Tier C's receiver cache, `jit_get_index_ta_fill`) only while this is the
/// value it read with it. Process-wide, so a VM on another thread can only
/// make the caches miss more often. Starts at 1: a zeroed cache slot never
/// matches it.
pub(crate) static TA_DATA_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// See [`TA_DATA_EPOCH`].
#[inline]
pub(crate) fn note_buffer_moved() {
    TA_DATA_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

impl From<Vec<u8>> for AbData {
    #[inline]
    fn from(v: Vec<u8>) -> AbData {
        AbData::Local(v)
    }
}

impl std::ops::Deref for AbData {
    type Target = [u8];
    // Every TypedArray and DataView element access reads its buffer through
    // here, so this must stay small enough to inline into those helpers: a
    // third arm inline (`External`) left it, and the DataView leaves around
    // it, out of line (dataview-binary +4.6%, a program with no WebAssembly
    // in it). An ordinary buffer is the one arm here; a shared one and a
    // WebAssembly memory's are read out of line (`AbData::other_bytes`).
    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            AbData::Local(v) => v,
            #[cfg(not(feature = "webassembly"))]
            AbData::Shared(m) => m.as_slice(),
            #[cfg(feature = "webassembly")]
            _ => self.other_bytes(),
        }
    }
}

impl std::ops::DerefMut for AbData {
    // As `deref`.
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            AbData::Local(v) => v,
            #[cfg(not(feature = "webassembly"))]
            AbData::Shared(m) => shared_bytes_mut(m),
            #[cfg(feature = "webassembly")]
            _ => self.other_bytes_mut(),
        }
    }
}

/// A SharedArrayBuffer's bytes, mutable.
#[inline]
fn shared_bytes_mut(m: &SharedMem) -> &mut [u8] {
    // SAFETY (engine contract): JS SharedArrayBuffer memory is racy by spec
    // — tearing on concurrent non-atomic access is a permitted outcome, so
    // handing out a byte view of shared memory is sound for the engine's
    // usage. Within one VM the heap hands out only one buffer borrow at a
    // time; Atomics ops never use this path (they use real atomic
    // instructions on SharedMem directly).
    #[cfg(not(feature = "safe-sandbox"))]
    return unsafe { std::slice::from_raw_parts_mut(m.base_ptr(), m.byte_len()) };
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = m;
        panic!("SharedArrayBuffer mutation is disabled by the safe-sandbox profile")
    }
}

#[cfg(feature = "webassembly")]
impl AbData {
    /// `deref` of a store that is not a `Local` one, out of line (see there).
    #[cold]
    #[inline(never)]
    fn other_bytes(&self) -> &[u8] {
        match self {
            AbData::Local(v) => v,
            AbData::Shared(m) => m.as_slice(),
            AbData::External(e) if e.len == 0 => &[],
            // SAFETY: the owner keeps `len` bytes at `ptr` alive and in place
            // for as long as this buffer is attached (see `External`).
            AbData::External(e) => unsafe { std::slice::from_raw_parts(e.ptr as *const u8, e.len) },
        }
    }

    /// `deref_mut` of a store that is not a `Local` one, out of line.
    #[cold]
    #[inline(never)]
    fn other_bytes_mut(&mut self) -> &mut [u8] {
        match self {
            AbData::Local(v) => v,
            AbData::Shared(m) => shared_bytes_mut(m),
            AbData::External(e) if e.len == 0 => &mut [],
            // SAFETY: as for `other_bytes`; the heap hands out one borrow at
            // a time.
            AbData::External(e) => unsafe { std::slice::from_raw_parts_mut(e.ptr as *mut u8, e.len) },
        }
    }
}

/// Payload of `HeapObj::Generator`: a suspended generator (`function*`). Owns
/// a DETACHED register window (off the contiguous live `regs` Vec, so the
/// JIT's pinned-capacity invariant holds while parked); `func`/`closure`
/// re-create the frame on resume, and `state` carries the resume ip /
/// completion. `handlers` preserves the frame's active `try` handlers across
/// a yield, so `gen.throw(e)` resumes into an enclosing `try`/`catch` (and
/// `gen.return(v)` can run `finally`).
#[derive(Clone, Debug)]
pub struct GeneratorData {
    pub func: u32,
    pub closure: u32,
    pub state: GenState,
    pub regs: Vec<Value>,
    pub handlers: Vec<Handler>,
    /// The function value whose call made the generator (`undefined` when
    /// none was recorded): every resumed frame's callee, which a named
    /// function expression's own name and the private brand chain read.
    /// Traced with the window. It was a side table, probed on every resume.
    pub callee: Value,
}

/// Payload of `HeapObj::RegExp`: a JS `RegExp`, its [`RegExpCore`] (reached
/// through `Deref`: `re.regex`, `re.source`, `re.flags`, `re.ascii_twin`) and
/// its `last_index`, the writable `lastIndex` own data property — stored as a
/// raw `Value` (not a coerced offset) so an assigned object survives until
/// `exec`/the @@-methods apply ToLength, invoking its `valueOf` at the
/// spec-mandated time.
#[derive(Clone, Debug)]
pub struct RegExpData {
    /// Shared by every object made from the same program: each evaluation of
    /// a regex literal, and the matcher `matchAll` clones per call (the
    /// iterator has to advance a `lastIndex` independently of the source
    /// regex, and that object is observable to a user `exec` as its receiver,
    /// so the clone cannot be elided). One reference count for the lot: with
    /// a count of their own, the four parts cost every literal evaluation
    /// four atomic increments, and four decrements when it died.
    pub core: std::sync::Arc<RegExpCore>,
    pub last_index: Value,
}

impl std::ops::Deref for RegExpData {
    type Target = RegExpCore;

    #[inline(always)]
    fn deref(&self) -> &RegExpCore {
        &self.core
    }
}

/// What a RegExp is apart from its `lastIndex`. `regex` is the compiled
/// `regress` engine (ECMAScript regex); `source` is the pattern text, `flags`
/// the JS flag string (`"gi"`). `RegExp.prototype.compile` gives its receiver
/// a new core; a core itself never changes but for `ascii_twin`.
///
/// `source` and `flags` are `Arc<str>`, not `String`, so that a new core for
/// the same pattern (`RegExp(re)`, a species clone) shares its text instead of
/// copying it. MEASURED: −2.0pp of `regex-log-scan` (B70).
///
/// `ascii_twin` is the lazily-built BYTE-OPTIMIZED twin compile (regress
/// `from_unicode_byteopt`) used by the ASCII-subject fast path, cached here
/// so a hot exec reads it with one `heap.get` instead of a per-exec
/// side-table probe, and built once for every object sharing the core:
/// unset = not yet computed, `None` = compile failed (fall back to `regex`),
/// `Some(arc)` = the twin. Holds no `Value`s (an `Arc<regress::Regex>` is a
/// pure compiled program), so GC need not trace it.
/// Cached precomputed literal matcher for a pure, non-empty, case-sensitive,
/// surrogate-free literal regex (`RegExpCore::pure_literal`).
#[cfg(not(feature = "safe-sandbox"))]
pub struct RegExpPureLiteral {
    pub finder: Box<memchr::memmem::Finder<'static>>,
    pub utf16_len: usize,
}

#[cfg(not(feature = "safe-sandbox"))]
impl std::fmt::Debug for RegExpPureLiteral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegExpPureLiteral")
            .field("needle_len", &self.finder.needle().len())
            .field("utf16_len", &self.utf16_len)
            .finish()
    }
}

/// Deterministic, non-backtracking fast matcher for zero-capture ASCII regex
/// patterns (`RegExpCore::ascii_plan`), invoked ONLY on all-ASCII subjects
/// (`byte < 128`). Covers the dominant web/DOM/text regex shapes (`/\s+/g`,
/// `/\s+/`, `/^\s+/`, `/\s+$/`, `/^\s+|\s+$/g`, `/[...]+/g`, `/[^...]+/g`,
/// `/\n{2,}/`, `/^www\./`, `/\n$/`, `/<[^>]+>/g`, `/&(?:nbsp|amp|...);/g`,
/// `/foo|bar/i`) without touching `regress::classicalbacktrack`.
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsciiPlanMatch {
    Found(usize, usize),
    Miss,
    Fallback,
}

/// Single deterministic step inside [`RegExpAsciiPlan::DetSeq`].
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub enum DetStep {
    /// Greedy `min..=max` of 128-bit ASCII `lut` (`tbl`: the same class as
    /// `lut_nibble_tbl` writes it, for the block scan).
    Class { lut: [u64; 2], tbl: [u8; 16], min: u32, max: u32 },
    /// Optional non-capturing group `(?: sep_lut class{min,max} )?` (`min >= 1`),
    /// taken iff `sep_lut` matches and is followed by `>= min` bytes of `lut`.
    OptSepClass { sep_lut: [u64; 2], lut: [u64; 2], tbl: [u8; 16], min: u32, max: u32 },
}

#[cfg(not(feature = "safe-sandbox"))]
impl DetStep {
    #[inline(always)]
    fn min_len(&self) -> u32 {
        match *self {
            DetStep::Class { min, .. } => min,
            DetStep::OptSepClass { .. } => 0,
        }
    }
}

#[cfg(not(feature = "safe-sandbox"))]
#[derive(Debug)]
pub enum RegExpAsciiPlan {
    None,
    /// Greedy `min..=max` repetition (`min >= 1`) of a 128-bit ASCII byte class.
    CharClass { lut: [u64; 2], min: u32, max: u32 },
    /// Non-multiline `^` followed by greedy `min..=max` (`min >= 1`) of `lut`.
    StartClass { lut: [u64; 2], min: u32, max: u32 },
    /// Non-multiline greedy `min..=max` (`min >= 1`) of `lut` followed by `$`.
    EndClass { lut: [u64; 2], min: u32, max: u32 },
    /// Non-multiline `^C*$` or `^C+$` (full-string class match).
    FullClass { lut: [u64; 2], min: u32 },
    /// Non-multiline `^prefix + C$` (e.g. `/^h[1-6]$/`).
    FullLiteralClass { prefix: Box<[u8]>, lut: [u64; 2], ci: bool },
    /// Non-multiline `^C+|C+$` (leading/trailing trim).
    TrimBoth { lut: [u64; 2] },
    /// Non-multiline `^literal` (`!bytes.is_empty()`).
    StartLiteral { bytes: Box<[u8]>, ci: bool },
    /// Non-multiline `literal$` (`!bytes.is_empty()`).
    EndLiteral { bytes: Box<[u8]>, ci: bool },
    /// Exact ASCII newline alternation `\r?\n|\r` or `\r\n|\n|\r`.
    Newline,
    /// Non-multiline `css-what` `reName` (`/^[^#\\]?(?:\\(?:[\da-f]{1,6}\s?|.)|[\w\u00B0-\uFFFF-])+/`):
    /// deterministic on ASCII without `\`, returns `AsciiPlanMatch::Fallback` if `\` is encountered.
    CssNameNoEscape,
    /// Non-empty `prefix` + greedy `min..=max` of `lut` + optional 1-byte `suffix`
    /// where `suffix` (if any) is disjoint from `lut` (zero backtracking, O(n)).
    PrefixClassSuffix {
        prefix: Box<[u8]>,
        lut: [u64; 2],
        min: u32,
        max: u32,
        suffix: Option<u8>,
        ci: bool,
    },
    /// Optional `prefix` + leftmost-first literal alternation + optional `suffix`
    /// where every branch has total length >= 1.
    LiteralAlt {
        prefix: Box<[u8]>,
        alts: Box<[Box<[u8]>]>,
        suffix: Box<[u8]>,
        first_lut: [u64; 2],
        single_first: Option<u8>,
        ci: bool,
    },
    /// Deterministic non-backtracking sequence of ASCII classes and optional
    /// separator-prefixed classes (e.g. `/[A-Za-z_$][\w$]*/`, `/\d+(?:\.\d+)?/`,
    /// `/^-?\d+(?:\.\d+)?$/`). Every non-fixed step is proven disjoint from its
    /// follow-set.
    DetSeq {
        anchor_start: bool,
        anchor_end: bool,
        steps: Box<[DetStep]>,
        first_lut: [u64; 2],
        first_tbl: [u8; 16],
        single_first: Option<u8>,
    },
    /// Escaped delimited literal `open (?: body | escape esc_body )* close`
    /// (e.g. `/"(?:[^"\\\n]|\\.)*"/`), where `body_lut` contains neither `close`
    /// nor `escape` (zero backtracking, O(n)).
    EscapedDelim {
        open: u8,
        escape: u8,
        body_lut: [u64; 2],
        esc_lut: [u64; 2],
        close: u8,
        min_iters: u32,
    },
    /// Pairwise-disjoint top-level alternation of unanchored non-empty plans
    /// (e.g. `/[ \t\n]+|\/\/[^\n]*\n/`). At any byte position at most one branch
    /// can match, preserving leftmost-first semantics in O(1) dispatch.
    DisjointAlt {
        branches: Box<[RegExpAsciiPlan]>,
        branch_firsts: Box<[[u64; 2]]>,
        union_lut: [u64; 2],
    },
}

#[cfg(not(feature = "safe-sandbox"))]
impl RegExpAsciiPlan {
    #[inline(always)]
    fn lut_nibble_tbl(lut: [u64; 2]) -> [u8; 16] {
        let mut tbl = [0u8; 16];
        let mut b = 0u8;
        while b < 128 {
            if Self::lut_has(lut, b) {
                tbl[(b & 0x0F) as usize] |= 1u8 << (b >> 4);
            }
            b += 1;
        }
        tbl
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    fn has_ssse3() -> bool {
        use std::sync::atomic::{AtomicU8, Ordering};
        static CACHE: AtomicU8 = AtomicU8::new(0);
        match CACHE.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = std::arch::is_x86_feature_detected!("ssse3");
                CACHE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    fn has_avx2() -> bool {
        use std::sync::atomic::{AtomicU8, Ordering};
        static CACHE: AtomicU8 = AtomicU8::new(0);
        match CACHE.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = std::arch::is_x86_feature_detected!("avx2");
                CACHE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    unsafe fn find_lut_ssse3(tbl: &[u8; 16], hay: &[u8], start: usize) -> Option<usize> {
        use std::arch::x86_64::*;
        const BIT_LO: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
        let tbl_v = _mm_loadu_si128(tbl.as_ptr() as *const __m128i);
        let bit_v = _mm_loadu_si128(BIT_LO.as_ptr() as *const __m128i);
        let mask_0f = _mm_set1_epi8(0x0F);
        let zero = _mm_setzero_si128();
        let ptr = hay.as_ptr();
        let len = hay.len();
        let mut off = start;
        while off + 16 <= len {
            let v = _mm_loadu_si128(ptr.add(off) as *const __m128i);
            let lo = _mm_and_si128(v, mask_0f);
            let hi = _mm_and_si128(_mm_srli_epi16(v, 4), mask_0f);
            let hit = _mm_and_si128(_mm_shuffle_epi8(tbl_v, lo), _mm_shuffle_epi8(bit_v, hi));
            let m = (!_mm_movemask_epi8(_mm_cmpeq_epi8(hit, zero))) & 0xFFFF;
            if m != 0 {
                return Some(off + m.trailing_zeros() as usize);
            }
            off += 16;
        }
        None
    }

    /// Find the first byte at or after `start` in all-ASCII `hay` matching `lut`,
    /// using an inline short-gap scalar check followed by 16-byte SSSE3 `pshufb`.
    #[inline]
    fn find_first_in_lut(lut: [u64; 2], tbl: &[u8; 16], hay: &[u8], start: usize) -> Option<usize> {
        let len = hay.len();
        let mut i = start;
        // Fast path for tiny inter-match gaps (1–4 bytes, e.g. spaces between tokens).
        let fast_end = (start + 4).min(len);
        while i < fast_end {
            if Self::lut_has(lut, hay[i]) {
                return Some(i);
            }
            i += 1;
        }
        #[cfg(target_arch = "x86_64")]
        if len - i >= 16 && Self::has_ssse3() {
            // SAFETY: SSSE3 checked above; `i <= len`.
            if let Some(hit) = unsafe { Self::find_lut_ssse3(tbl, hay, i) } {
                return Some(hit);
            }
            i = i + ((len - i) & !15);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = tbl;
        while i < len {
            if Self::lut_has(lut, hay[i]) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[inline(always)]
    pub(crate) fn lut_has(lut: [u64; 2], b: u8) -> bool {
        debug_assert!(b < 128);
        let word = (b >> 6) as usize;
        let bit = b & 63;
        ((lut[word] >> bit) & 1) != 0
    }

    #[inline(always)]
    fn lut_set(lut: &mut [u64; 2], b: u8) {
        if b < 128 {
            lut[(b >> 6) as usize] |= 1u64 << (b & 63);
        }
    }

    #[inline(always)]
    fn lut_set_ci(lut: &mut [u64; 2], b: u8, ci: bool) {
        Self::lut_set(lut, b);
        if ci && b.is_ascii_alphabetic() {
            Self::lut_set(lut, b ^ 0x20);
        }
    }

    #[inline(always)]
    fn lut_fold_ci(lut: &mut [u64; 2]) {
        for b in b'a'..=b'z' {
            if Self::lut_has(*lut, b) || Self::lut_has(*lut, b - 32) {
                Self::lut_set(lut, b);
                Self::lut_set(lut, b - 32);
            }
        }
    }

    #[inline(always)]
    pub(crate) fn eq_slice(a: &[u8], b: &[u8], ci: bool) -> bool {
        if a.len() != b.len() {
            return false;
        }
        if !ci {
            a == b
        } else {
            a.eq_ignore_ascii_case(b)
        }
    }

    /// True if this plan can match a zero-length span `(0, 0)` (only `FullClass { min: 0 }`).
    #[inline(always)]
    pub fn can_match_empty(&self) -> bool {
        matches!(self, RegExpAsciiPlan::FullClass { min: 0, .. })
    }

    /// [`Self::find_next_checked`] with a `DetSeq` plan's search called from
    /// the caller's frame: for the caller that runs once per `exec` or
    /// `test`, where the dispatch over every plan was a call of its own.
    /// `hay` is ASCII, as for every search of a plan.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline(always)]
    pub fn find_next_checked_direct(&self, hay: &[u8], pos: usize, sticky: bool) -> AsciiPlanMatch {
        if let RegExpAsciiPlan::DetSeq {
            anchor_start,
            anchor_end,
            steps,
            first_lut,
            first_tbl,
            single_first,
        } = self
        {
            let len = hay.len();
            if pos > len {
                return AsciiPlanMatch::Miss;
            }
            if *anchor_start || sticky {
                let st = if *anchor_start { 0 } else { pos };
                if (*anchor_start && pos != 0) || st >= len || !Self::lut_has(*first_lut, hay[st]) {
                    return AsciiPlanMatch::Miss;
                }
                return match Self::det_seq_at(steps, hay, st, *anchor_end) {
                    Some(en) => AsciiPlanMatch::Found(st, en),
                    None => AsciiPlanMatch::Miss,
                };
            }
            return match Self::det_seq_find(steps, *anchor_end, *first_lut, first_tbl, *single_first, hay, pos) {
                Some((st, en)) => AsciiPlanMatch::Found(st, en),
                None => AsciiPlanMatch::Miss,
            };
        }
        // A sticky attempt whose first byte no match of the plan can start
        // with: a tokenizer tries its rules in turn at one offset, and most
        // of those tries end here instead of two calls further on.
        if sticky {
            let first = match self {
                RegExpAsciiPlan::CharClass { lut, .. } => Some(*lut),
                RegExpAsciiPlan::DisjointAlt { union_lut, .. } => Some(*union_lut),
                RegExpAsciiPlan::EscapedDelim { open, .. } if *open < 128 => {
                    let mut lut = [0u64; 2];
                    lut[(*open >> 6) as usize] = 1u64 << (*open & 63);
                    Some(lut)
                }
                _ => None,
            };
            if let Some(lut) = first {
                if pos >= hay.len() || !Self::lut_has(lut, hay[pos]) {
                    return AsciiPlanMatch::Miss;
                }
            }
        }
        self.find_next_checked(hay, pos, sticky)
    }

    /// Find the leftmost match at or after `pos` (`sticky`: only at `pos`) on an all-ASCII `hay`.
    #[inline]
    pub fn find_next_checked(&self, hay: &[u8], pos: usize, sticky: bool) -> AsciiPlanMatch {
        let len = hay.len();
        if pos > len {
            return AsciiPlanMatch::Miss;
        }
        match self {
            RegExpAsciiPlan::None => AsciiPlanMatch::Fallback,
            RegExpAsciiPlan::CssNameNoEscape => {
                if pos != 0 || len == 0 {
                    return AsciiPlanMatch::Miss;
                }
                let b0 = hay[0];
                if b0 == b'\\' {
                    return AsciiPlanMatch::Fallback;
                }
                if b0 == b'#' {
                    return AsciiPlanMatch::Miss;
                }
                #[inline(always)]
                fn is_wd(b: u8) -> bool {
                    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
                }
                if len > 1 {
                    let b1 = hay[1];
                    if b1 == b'\\' {
                        return AsciiPlanMatch::Fallback;
                    }
                    if is_wd(b1) {
                        let mut i = 2usize;
                        while i < len && is_wd(hay[i]) {
                            i += 1;
                        }
                        if i < len && hay[i] == b'\\' {
                            return AsciiPlanMatch::Fallback;
                        }
                        return AsciiPlanMatch::Found(0, i);
                    }
                }
                if is_wd(b0) {
                    AsciiPlanMatch::Found(0, 1)
                } else {
                    AsciiPlanMatch::Miss
                }
            }
            RegExpAsciiPlan::Newline => {
                if pos >= len {
                    return AsciiPlanMatch::Miss;
                }
                if sticky {
                    let b = hay[pos];
                    if b == b'\n' {
                        AsciiPlanMatch::Found(pos, pos + 1)
                    } else if b == b'\r' {
                        let en = pos + 1 + usize::from(hay.get(pos + 1) == Some(&b'\n'));
                        AsciiPlanMatch::Found(pos, en)
                    } else {
                        AsciiPlanMatch::Miss
                    }
                } else {
                    let Some(rel) = memchr::memchr2(b'\n', b'\r', &hay[pos..]) else {
                        return AsciiPlanMatch::Miss;
                    };
                    let st = pos + rel;
                    if hay[st] == b'\r' && hay.get(st + 1) == Some(&b'\n') {
                        AsciiPlanMatch::Found(st, st + 2)
                    } else {
                        AsciiPlanMatch::Found(st, st + 1)
                    }
                }
            }
            RegExpAsciiPlan::FullClass { lut, min } => {
                if pos != 0 || len < *min as usize {
                    return AsciiPlanMatch::Miss;
                }
                let lut = *lut;
                if hay.iter().all(|&b| Self::lut_has(lut, b)) {
                    AsciiPlanMatch::Found(0, len)
                } else {
                    AsciiPlanMatch::Miss
                }
            }
            RegExpAsciiPlan::FullLiteralClass { prefix, lut, ci } => {
                if pos == 0
                    && len == prefix.len() + 1
                    && Self::eq_slice(&hay[..prefix.len()], prefix, *ci)
                    && Self::lut_has(*lut, hay[prefix.len()])
                {
                    AsciiPlanMatch::Found(0, len)
                } else {
                    AsciiPlanMatch::Miss
                }
            }
            // `det_seq_find` alone, without `find_next`'s frame (every
            // plan's arm lives in that function, and its prologue saves the
            // registers of the widest).
            RegExpAsciiPlan::DetSeq {
                anchor_start,
                anchor_end,
                steps,
                first_lut,
                first_tbl,
                single_first,
            } => {
                if *anchor_start || sticky {
                    let st = if *anchor_start { 0 } else { pos };
                    if (*anchor_start && pos != 0) || st >= len || !Self::lut_has(*first_lut, hay[st]) {
                        return AsciiPlanMatch::Miss;
                    }
                    return match Self::det_seq_at(steps, hay, st, *anchor_end) {
                        Some(en) => AsciiPlanMatch::Found(st, en),
                        None => AsciiPlanMatch::Miss,
                    };
                }
                match Self::det_seq_find(steps, *anchor_end, *first_lut, first_tbl, *single_first, hay, pos) {
                    Some((st, en)) => AsciiPlanMatch::Found(st, en),
                    None => AsciiPlanMatch::Miss,
                }
            }
            _ => match self.find_next(hay, pos, sticky) {
                Some((st, en)) => AsciiPlanMatch::Found(st, en),
                None => AsciiPlanMatch::Miss,
            },
        }
    }

    /// Every match a global search of all-ASCII `hay` finds, in order:
    /// `f(start, end)` for each, the search resuming at `end` (one past
    /// `start` after an empty match). `false` when the plan declined
    /// (`AsciiPlanMatch::Fallback`); `f` may have run before that.
    ///
    /// The search is [`Self::find_next_checked`] called again and again. A
    /// `DetSeq` plan gets its loop written out here instead: an identifier
    /// or a number is a few bytes long, and three calls a match on the way
    /// to those bytes cost several times what reading them does.
    #[inline]
    pub fn for_each_match(&self, hay: &[u8], mut f: impl FnMut(usize, usize)) -> bool {
        let len = hay.len();
        if let RegExpAsciiPlan::DetSeq {
            anchor_start: false,
            anchor_end,
            steps,
            first_lut,
            first_tbl,
            single_first,
        } = self
        {
            #[cfg(target_arch = "x86_64")]
            if Self::has_ssse3() {
                // SAFETY: SSSE3 checked above.
                unsafe {
                    Self::det_seq_each_ssse3(steps, *anchor_end, *first_lut, first_tbl, *single_first, hay, &mut f)
                };
                return true;
            }
            let mut cur = 0usize;
            while cur < len {
                let st = if let Some(b0) = *single_first {
                    match memchr::memchr(b0, &hay[cur..]) {
                        Some(rel) => cur + rel,
                        None => break,
                    }
                } else {
                    match Self::find_first_in_lut(*first_lut, first_tbl, hay, cur) {
                        Some(st) => st,
                        None => break,
                    }
                };
                match Self::det_seq_at_inl(steps, hay, st, *anchor_end) {
                    Some(en) => {
                        f(st, en);
                        cur = if en == st { st + 1 } else { en };
                    }
                    None => cur = st + 1,
                }
            }
            return true;
        }
        let allow_empty = self.can_match_empty();
        let mut pos = 0usize;
        while if allow_empty { pos <= len } else { pos < len } {
            match self.find_next_checked(hay, pos, false) {
                AsciiPlanMatch::Found(st, en) => {
                    f(st, en);
                    pos = if en == st { st + 1 } else { en };
                }
                AsciiPlanMatch::Miss => break,
                AsciiPlanMatch::Fallback => return false,
            }
        }
        true
    }

    /// One attempt of a `DetSeq` plan at `st`: the end of the match.
    #[inline(never)]
    fn det_seq_at(steps: &[DetStep], hay: &[u8], st: usize, anchor_end: bool) -> Option<usize> {
        Self::det_seq_at_inl(steps, hay, st, anchor_end)
    }

    /// Where the run of `tbl`'s class that starts at `i` ends, `lim` at most.
    ///
    /// Sixteen bytes are classified at once and the run's end is the first
    /// bit of the mask: a token of any length under sixteen costs the same,
    /// where a byte loop mispredicts its exit on most tokens.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    #[inline]
    unsafe fn run_end_ssse3(tbl: &[u8; 16], lut: [u64; 2], hay: &[u8], mut i: usize, lim: usize) -> usize {
        use std::arch::x86_64::*;
        const BIT_LO: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
        let len = hay.len();
        // SAFETY: every load is of sixteen bytes that end at or before `len`.
        unsafe {
            let tbl_v = _mm_loadu_si128(tbl.as_ptr() as *const __m128i);
            let bit_v = _mm_loadu_si128(BIT_LO.as_ptr() as *const __m128i);
            let mask_0f = _mm_set1_epi8(0x0F);
            let zero = _mm_setzero_si128();
            let ptr = hay.as_ptr();
            while i < lim && i + 16 <= len {
                let v = _mm_loadu_si128(ptr.add(i) as *const __m128i);
                let lo = _mm_and_si128(v, mask_0f);
                let hi = _mm_and_si128(_mm_srli_epi16(v, 4), mask_0f);
                let hit = _mm_and_si128(_mm_shuffle_epi8(tbl_v, lo), _mm_shuffle_epi8(bit_v, hi));
                let out = (_mm_movemask_epi8(_mm_cmpeq_epi8(hit, zero)) as u32) & 0xFFFF;
                if out != 0 {
                    return (i + out.trailing_zeros() as usize).min(lim);
                }
                i += 16;
            }
        }
        while i < lim && Self::lut_has(lut, hay[i]) {
            i += 1;
        }
        i.min(lim)
    }

    /// The first byte of `tbl`'s class at or after `i`.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    #[inline]
    unsafe fn first_in_class_ssse3(tbl: &[u8; 16], lut: [u64; 2], hay: &[u8], mut i: usize) -> Option<usize> {
        use std::arch::x86_64::*;
        const BIT_LO: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
        let len = hay.len();
        // SAFETY: every load is of sixteen bytes that end at or before `len`.
        unsafe {
            let tbl_v = _mm_loadu_si128(tbl.as_ptr() as *const __m128i);
            let bit_v = _mm_loadu_si128(BIT_LO.as_ptr() as *const __m128i);
            let mask_0f = _mm_set1_epi8(0x0F);
            let zero = _mm_setzero_si128();
            let ptr = hay.as_ptr();
            while i + 16 <= len {
                let v = _mm_loadu_si128(ptr.add(i) as *const __m128i);
                let lo = _mm_and_si128(v, mask_0f);
                let hi = _mm_and_si128(_mm_srli_epi16(v, 4), mask_0f);
                let hit = _mm_and_si128(_mm_shuffle_epi8(tbl_v, lo), _mm_shuffle_epi8(bit_v, hi));
                let m = (!(_mm_movemask_epi8(_mm_cmpeq_epi8(hit, zero)) as u32)) & 0xFFFF;
                if m != 0 {
                    return Some(i + m.trailing_zeros() as usize);
                }
                i += 16;
            }
        }
        while i < len {
            if Self::lut_has(lut, hay[i]) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// [`Self::first_in_class_ssse3`], thirty-two bytes at a time while they
    /// last: the gap between two numbers in source text is longer than
    /// sixteen bytes about as often as not, and each extra trip round the
    /// block loop is a branch the predictor cannot learn.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn first_in_class_avx2(tbl: &[u8; 16], lut: [u64; 2], hay: &[u8], mut i: usize) -> Option<usize> {
        use std::arch::x86_64::*;
        const BIT_LO: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
        let len = hay.len();
        // SAFETY: every load is of thirty-two bytes that end at or before `len`.
        unsafe {
            let tbl_v = _mm256_broadcastsi128_si256(_mm_loadu_si128(tbl.as_ptr() as *const __m128i));
            let bit_v = _mm256_broadcastsi128_si256(_mm_loadu_si128(BIT_LO.as_ptr() as *const __m128i));
            let mask_0f = _mm256_set1_epi8(0x0F);
            let zero = _mm256_setzero_si256();
            let ptr = hay.as_ptr();
            while i + 32 <= len {
                let v = _mm256_loadu_si256(ptr.add(i) as *const __m256i);
                let lo = _mm256_and_si256(v, mask_0f);
                let hi = _mm256_and_si256(_mm256_srli_epi16(v, 4), mask_0f);
                let hit = _mm256_and_si256(_mm256_shuffle_epi8(tbl_v, lo), _mm256_shuffle_epi8(bit_v, hi));
                let m = !(_mm256_movemask_epi8(_mm256_cmpeq_epi8(hit, zero)) as u32);
                if m != 0 {
                    return Some(i + m.trailing_zeros() as usize);
                }
                i += 32;
            }
            Self::first_in_class_ssse3(tbl, lut, hay, i)
        }
    }

    /// [`Self::det_seq_find_ssse3`] with the wider first-byte search.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn det_seq_find_avx2(
        steps: &[DetStep],
        anchor_end: bool,
        first_lut: [u64; 2],
        first_tbl: &[u8; 16],
        single_first: Option<u8>,
        hay: &[u8],
        pos: usize,
    ) -> Option<(usize, usize)> {
        let len = hay.len();
        let mut cur = pos;
        while cur < len {
            let st = if let Some(b0) = single_first {
                cur + memchr::memchr(b0, &hay[cur..])?
            } else {
                // SAFETY: the caller's feature check covers these calls.
                unsafe { Self::first_in_class_avx2(first_tbl, first_lut, hay, cur)? }
            };
            if let Some(en) = unsafe { Self::det_seq_at_ssse3(steps, hay, st, anchor_end) } {
                return Some((st, en));
            }
            cur = st + 1;
        }
        None
    }

    /// [`Self::det_seq_at_inl`] with its runs measured a block at a time.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    #[inline]
    unsafe fn det_seq_at_ssse3(steps: &[DetStep], hay: &[u8], st: usize, anchor_end: bool) -> Option<usize> {
        let len = hay.len();
        let mut i = st;
        for step in steps.iter() {
            match step {
                DetStep::Class { lut, tbl, min, max } => {
                    let lim = i.saturating_add(*max as usize).min(len);
                    // SAFETY: the caller's feature check covers this call.
                    let end = unsafe { Self::run_end_ssse3(tbl, *lut, hay, i, lim) };
                    if end - i < *min as usize {
                        return None;
                    }
                    i = end;
                }
                DetStep::OptSepClass { sep_lut, lut, tbl, min, max } => {
                    if i < len && Self::lut_has(*sep_lut, hay[i]) {
                        let min_u = *min as usize;
                        let after_sep = i + 1;
                        if after_sep + min_u <= len {
                            let lim = after_sep.saturating_add(*max as usize).min(len);
                            // SAFETY: as above.
                            let j = unsafe { Self::run_end_ssse3(tbl, *lut, hay, after_sep, lim) };
                            if j - after_sep >= min_u {
                                i = j;
                            }
                        }
                    }
                }
            }
        }
        if anchor_end && i != len {
            return None;
        }
        Some(i)
    }

    /// [`Self::det_seq_find`] a block at a time.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    unsafe fn det_seq_find_ssse3(
        steps: &[DetStep],
        anchor_end: bool,
        first_lut: [u64; 2],
        first_tbl: &[u8; 16],
        single_first: Option<u8>,
        hay: &[u8],
        pos: usize,
    ) -> Option<(usize, usize)> {
        let len = hay.len();
        let mut cur = pos;
        while cur < len {
            let st = if let Some(b0) = single_first {
                cur + memchr::memchr(b0, &hay[cur..])?
            } else {
                // SAFETY: the caller's feature check covers these calls.
                unsafe { Self::first_in_class_ssse3(first_tbl, first_lut, hay, cur)? }
            };
            if let Some(en) = unsafe { Self::det_seq_at_ssse3(steps, hay, st, anchor_end) } {
                return Some((st, en));
            }
            cur = st + 1;
        }
        None
    }

    /// The `DetSeq` loop of [`Self::for_each_match`] a block at a time.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    unsafe fn det_seq_each_ssse3<F: FnMut(usize, usize)>(
        steps: &[DetStep],
        anchor_end: bool,
        first_lut: [u64; 2],
        first_tbl: &[u8; 16],
        single_first: Option<u8>,
        hay: &[u8],
        f: &mut F,
    ) {
        let len = hay.len();
        let mut cur = 0usize;
        while cur < len {
            let st = if let Some(b0) = single_first {
                match memchr::memchr(b0, &hay[cur..]) {
                    Some(rel) => cur + rel,
                    None => return,
                }
            } else {
                // SAFETY: the caller's feature check covers these calls.
                match unsafe { Self::first_in_class_ssse3(first_tbl, first_lut, hay, cur) } {
                    Some(st) => st,
                    None => return,
                }
            };
            match unsafe { Self::det_seq_at_ssse3(steps, hay, st, anchor_end) } {
                Some(en) => {
                    f(st, en);
                    cur = if en == st { st + 1 } else { en };
                }
                None => cur = st + 1,
            }
        }
    }

    /// The leftmost match of an unanchored `DetSeq` plan at or after `pos`:
    /// the widest block search this machine has, called from the caller's
    /// frame.
    #[inline(always)]
    fn det_seq_find(
        steps: &[DetStep],
        anchor_end: bool,
        first_lut: [u64; 2],
        first_tbl: &[u8; 16],
        single_first: Option<u8>,
        hay: &[u8],
        pos: usize,
    ) -> Option<(usize, usize)> {
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: each call follows its feature check.
            if Self::has_avx2() {
                return unsafe {
                    Self::det_seq_find_avx2(steps, anchor_end, first_lut, first_tbl, single_first, hay, pos)
                };
            }
            if Self::has_ssse3() {
                return unsafe {
                    Self::det_seq_find_ssse3(steps, anchor_end, first_lut, first_tbl, single_first, hay, pos)
                };
            }
        }
        Self::det_seq_find_scalar(steps, anchor_end, first_lut, first_tbl, single_first, hay, pos)
    }

    /// [`Self::det_seq_find`] a byte at a time.
    #[inline(never)]
    fn det_seq_find_scalar(
        steps: &[DetStep],
        anchor_end: bool,
        first_lut: [u64; 2],
        first_tbl: &[u8; 16],
        single_first: Option<u8>,
        hay: &[u8],
        pos: usize,
    ) -> Option<(usize, usize)> {
        let len = hay.len();
        let mut cur = pos;
        while cur < len {
            let st = if let Some(b0) = single_first {
                cur + memchr::memchr(b0, &hay[cur..])?
            } else {
                Self::find_first_in_lut(first_lut, first_tbl, hay, cur)?
            };
            if let Some(en) = Self::det_seq_at_inl(steps, hay, st, anchor_end) {
                return Some((st, en));
            }
            cur = st + 1;
        }
        None
    }

    /// [`Self::det_seq_at`] in the caller's frame, for a search loop.
    #[inline(always)]
    fn det_seq_at_inl(steps: &[DetStep], hay: &[u8], st: usize, anchor_end: bool) -> Option<usize> {
        let len = hay.len();
        let mut i = st;
        for step in steps.iter() {
            match *step {
                DetStep::Class { lut, min, max, .. } => {
                    let lim = i.saturating_add(max as usize).min(len);
                    let start_i = i;
                    while i < lim && Self::lut_has(lut, hay[i]) {
                        i += 1;
                    }
                    if i - start_i < min as usize {
                        return None;
                    }
                }
                DetStep::OptSepClass { sep_lut, lut, min, max, .. } => {
                    if i < len && Self::lut_has(sep_lut, hay[i]) {
                        let min_u = min as usize;
                        let after_sep = i + 1;
                        if after_sep + min_u <= len {
                            let lim = after_sep.saturating_add(max as usize).min(len);
                            let mut j = after_sep;
                            while j < lim && Self::lut_has(lut, hay[j]) {
                                j += 1;
                            }
                            if j - after_sep >= min_u {
                                i = j;
                            }
                        }
                    }
                }
            }
        }
        if anchor_end && i != len {
            return None;
        }
        Some(i)
    }

    /// Find the leftmost match `(start, end)` at or after `pos` (`sticky`: only
    /// at `pos`) on an all-ASCII `hay`. Every returned match has `end > start`
    /// except `FullClass { min: 0 }` on empty input.
    #[inline]
    pub fn find_next(&self, hay: &[u8], pos: usize, sticky: bool) -> Option<(usize, usize)> {
        let len = hay.len();
        if pos > len {
            return None;
        }
        match self {
            RegExpAsciiPlan::None | RegExpAsciiPlan::CssNameNoEscape => None,
            RegExpAsciiPlan::Newline
            | RegExpAsciiPlan::FullClass { .. }
            | RegExpAsciiPlan::FullLiteralClass { .. } => match self.find_next_checked(hay, pos, sticky) {
                AsciiPlanMatch::Found(st, en) => Some((st, en)),
                _ => None,
            },
            RegExpAsciiPlan::CharClass { lut, min, max } => {
                let lut = *lut;
                let min = *min as usize;
                let max = *max as usize;
                if sticky {
                    let mut i = pos;
                    let lim = pos.saturating_add(max).min(len);
                    while i < lim && Self::lut_has(lut, hay[i]) {
                        i += 1;
                    }
                    return (i - pos >= min).then_some((pos, i));
                }
                let mut i = pos;
                while i < len {
                    if !Self::lut_has(lut, hay[i]) {
                        i += 1;
                        continue;
                    }
                    let start = i;
                    i += 1;
                    let lim = start.saturating_add(max).min(len);
                    while i < lim && Self::lut_has(lut, hay[i]) {
                        i += 1;
                    }
                    if i - start >= min {
                        return Some((start, i));
                    }
                    // Run ended before `min` (so `hay[i]` is not in `lut`, or `i == len`):
                    // no position inside `start..i` can reach `min`.
                    i += 1;
                }
                None
            }
            RegExpAsciiPlan::StartClass { lut, min, max } => {
                if pos != 0 {
                    return None;
                }
                let lut = *lut;
                let lim = (*max as usize).min(len);
                let mut i = 0usize;
                while i < lim && Self::lut_has(lut, hay[i]) {
                    i += 1;
                }
                (i >= *min as usize).then_some((0, i))
            }
            RegExpAsciiPlan::EndClass { lut, min, max } => {
                let lut = *lut;
                let mut start = len;
                while start > pos && Self::lut_has(lut, hay[start - 1]) {
                    start -= 1;
                }
                let run = len - start;
                if run < *min as usize {
                    return None;
                }
                let max_u = *max as usize;
                let st = if run > max_u { len - max_u } else { start };
                (!sticky || st == pos).then_some((st, len))
            }
            RegExpAsciiPlan::TrimBoth { lut } => {
                let lut = *lut;
                if pos == 0 && len > 0 && Self::lut_has(lut, hay[0]) {
                    let mut i = 1usize;
                    while i < len && Self::lut_has(lut, hay[i]) {
                        i += 1;
                    }
                    return Some((0, i));
                }
                let mut start = len;
                while start > pos && Self::lut_has(lut, hay[start - 1]) {
                    start -= 1;
                }
                if start < len && (!sticky || start == pos) {
                    Some((start, len))
                } else {
                    None
                }
            }
            RegExpAsciiPlan::StartLiteral { bytes, ci } => {
                if pos == 0 && len >= bytes.len() && Self::eq_slice(&hay[..bytes.len()], bytes, *ci) {
                    Some((0, bytes.len()))
                } else {
                    None
                }
            }
            RegExpAsciiPlan::EndLiteral { bytes, ci } => {
                if len < bytes.len() {
                    return None;
                }
                let st = len - bytes.len();
                if st >= pos && (!sticky || st == pos) && Self::eq_slice(&hay[st..], bytes, *ci) {
                    Some((st, len))
                } else {
                    None
                }
            }
            RegExpAsciiPlan::PrefixClassSuffix {
                prefix,
                lut,
                min,
                max,
                suffix,
                ci,
            } => {
                let plen = prefix.len();
                let slen = usize::from(suffix.is_some());
                let min_u = *min as usize;
                let max_u = *max as usize;
                let lut = *lut;
                let ci = *ci;
                let p0 = prefix[0];
                let mut cur = pos;
                while cur + plen + min_u + slen <= len {
                    let st = if sticky {
                        if !Self::eq_slice(&hay[cur..cur + plen], prefix, ci) {
                            return None;
                        }
                        cur
                    } else if !ci {
                        let rel = memchr::memchr(p0, &hay[cur..len - (plen - 1 + min_u + slen)])?;
                        let cand = cur + rel;
                        if plen > 1 && &hay[cand + 1..cand + plen] != &prefix[1..] {
                            cur = cand + 1;
                            continue;
                        }
                        cand
                    } else {
                        let mut cand = cur;
                        let stop = len - (plen + min_u + slen) + 1;
                        while cand < stop && !hay[cand].eq_ignore_ascii_case(&p0) {
                            cand += 1;
                        }
                        if cand >= stop {
                            return None;
                        }
                        if plen > 1 && !hay[cand + 1..cand + plen].eq_ignore_ascii_case(&prefix[1..]) {
                            cur = cand + 1;
                            continue;
                        }
                        cand
                    };
                    let after_p = st + plen;
                    let lim = after_p.saturating_add(max_u).min(len);
                    let mut i = after_p;
                    while i < lim && Self::lut_has(lut, hay[i]) {
                        i += 1;
                    }
                    let ok_suf = match *suffix {
                        None => true,
                        Some(sb) => i < len && (if ci { hay[i].eq_ignore_ascii_case(&sb) } else { hay[i] == sb }),
                    };
                    if i - after_p >= min_u && ok_suf {
                        return Some((st, i + slen));
                    }
                    if sticky {
                        return None;
                    }
                    if suffix.is_some() && i == len && lim == len {
                        // Every byte in `after_p..len` is in `lut`, and `suffix` is
                        // disjoint from `lut`, so `suffix` does not exist in the tail.
                        return None;
                    }
                    cur = st + 1;
                }
                None
            }
            RegExpAsciiPlan::LiteralAlt {
                prefix,
                alts,
                suffix,
                first_lut,
                single_first,
                ci,
            } => {
                let plen = prefix.len();
                let slen = suffix.len();
                let ci = *ci;
                let mut cur = pos;
                while cur < len {
                    let st = if sticky {
                        cur
                    } else if let Some(b0) = *single_first {
                        cur + memchr::memchr(b0, &hay[cur..])?
                    } else {
                        let lut = *first_lut;
                        let mut i = cur;
                        while i < len && !Self::lut_has(lut, hay[i]) {
                            i += 1;
                        }
                        if i >= len {
                            return None;
                        }
                        i
                    };
                    if st + plen + slen <= len && Self::eq_slice(&hay[st..st + plen], prefix, ci) {
                        let mid = st + plen;
                        for alt in alts.iter() {
                            let alen = alt.len();
                            if mid + alen + slen <= len
                                && Self::eq_slice(&hay[mid..mid + alen], alt, ci)
                                && (slen == 0
                                    || Self::eq_slice(&hay[mid + alen..mid + alen + slen], suffix, ci))
                            {
                                return Some((st, mid + alen + slen));
                            }
                        }
                    }
                    if sticky {
                        return None;
                    }
                    cur = st + 1;
                }
                None
            }
            RegExpAsciiPlan::DetSeq {
                anchor_start,
                anchor_end,
                steps,
                first_lut,
                first_tbl,
                single_first,
            } => {
                let try_at = |st: usize| -> Option<(usize, usize)> {
                    Self::det_seq_at_inl(steps, hay, st, *anchor_end).map(|en| (st, en))
                };
                if *anchor_start {
                    if pos != 0 || len == 0 || !Self::lut_has(*first_lut, hay[0]) {
                        return None;
                    }
                    return try_at(0);
                }
                if sticky {
                    if pos >= len || !Self::lut_has(*first_lut, hay[pos]) {
                        return None;
                    }
                    return try_at(pos);
                }
                Self::det_seq_find(steps, *anchor_end, *first_lut, first_tbl, *single_first, hay, pos)
            }
            RegExpAsciiPlan::EscapedDelim {
                open,
                escape,
                body_lut,
                esc_lut,
                close,
                min_iters,
            } => {
                let open = *open;
                let escape = *escape;
                let close = *close;
                let body_lut = *body_lut;
                let esc_lut = *esc_lut;
                let min_iters = *min_iters;
                let try_at = |st: usize| -> Option<(usize, usize)> {
                    if st >= len || hay[st] != open {
                        return None;
                    }
                    let mut i = st + 1;
                    let mut iters = 0u32;
                    while i < len {
                        let b = hay[i];
                        if b == close {
                            return (iters >= min_iters).then_some((st, i + 1));
                        }
                        if b == escape {
                            if i + 1 < len && Self::lut_has(esc_lut, hay[i + 1]) {
                                i += 2;
                                iters = iters.saturating_add(1);
                                continue;
                            }
                            return None;
                        }
                        if Self::lut_has(body_lut, b) {
                            i += 1;
                            iters = iters.saturating_add(1);
                            continue;
                        }
                        return None;
                    }
                    None
                };
                if sticky {
                    return try_at(pos);
                }
                let mut cur = pos;
                while cur < len {
                    let st = cur + memchr::memchr(open, &hay[cur..])?;
                    if let Some(m) = try_at(st) {
                        return Some(m);
                    }
                    cur = st + 1;
                }
                None
            }
            RegExpAsciiPlan::DisjointAlt {
                branches,
                branch_firsts,
                union_lut,
            } => {
                let union_lut = *union_lut;
                if sticky {
                    if pos >= len {
                        return None;
                    }
                    let b = hay[pos];
                    if !Self::lut_has(union_lut, b) {
                        return None;
                    }
                    for (br, flut) in branches.iter().zip(branch_firsts.iter()) {
                        if Self::lut_has(*flut, b) {
                            return br.find_next(hay, pos, true);
                        }
                    }
                    return None;
                }
                let mut i = pos;
                while i < len {
                    let b = hay[i];
                    if Self::lut_has(union_lut, b) {
                        for (br, flut) in branches.iter().zip(branch_firsts.iter()) {
                            if Self::lut_has(*flut, b) {
                                if let Some(m) = br.find_next(hay, i, true) {
                                    return Some(m);
                                }
                                break;
                            }
                        }
                    }
                    i += 1;
                }
                None
            }
        }
    }

    /// Sound first-byte LUT for unanchored, non-empty plans (used by `DisjointAlt`).
    fn first_byte_lut(&self) -> Option<[u64; 2]> {
        match self {
            RegExpAsciiPlan::CharClass { lut, .. } => Some(*lut),
            RegExpAsciiPlan::Newline => {
                let mut lut = [0u64; 2];
                Self::lut_set(&mut lut, b'\n');
                Self::lut_set(&mut lut, b'\r');
                Some(lut)
            }
            RegExpAsciiPlan::PrefixClassSuffix { prefix, ci, .. } => {
                let mut lut = [0u64; 2];
                Self::lut_set_ci(&mut lut, prefix[0], *ci);
                Some(lut)
            }
            RegExpAsciiPlan::LiteralAlt { first_lut, .. } => Some(*first_lut),
            RegExpAsciiPlan::DetSeq {
                anchor_start: false,
                anchor_end: false,
                first_lut,
                ..
            } => Some(*first_lut),
            RegExpAsciiPlan::EscapedDelim { open, .. } => {
                let mut lut = [0u64; 2];
                Self::lut_set(&mut lut, *open);
                Some(lut)
            }
            _ => None,
        }
    }

    pub fn compile(source: &str, flags: &str) -> Self {
        if flags.contains('v') || source.is_empty() {
            return RegExpAsciiPlan::None;
        }
        let ci = flags.contains('i');
        let multiline = flags.contains('m');
        let dot_all = flags.contains('s');
        let unicode = flags.contains('u');
        Self::compile_inner(source, ci, multiline, dot_all, unicode, true)
            .unwrap_or(RegExpAsciiPlan::None)
    }

    fn parse_hex(bytes: &[u8], i: usize, n: usize) -> Option<u32> {
        if i + n > bytes.len() {
            return None;
        }
        let mut v = 0u32;
        for &b in &bytes[i..i + n] {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a' + 10) as u32,
                b'A'..=b'F' => (b - b'A' + 10) as u32,
                _ => return None,
            };
            v = (v << 4) | d;
        }
        Some(v)
    }

    #[inline(always)]
    const fn letter_lut() -> [u64; 2] {
        // 'A'-'Z' (65..=90 -> hi 1..=26), 'a'-'z' (97..=122 -> hi 33..=58)
        let hi = (((1u64 << 26) - 1) << 1) | (((1u64 << 26) - 1) << 33);
        [0, hi]
    }

    #[inline(always)]
    const fn lower_lut() -> [u64; 2] {
        [0, ((1u64 << 26) - 1) << 33]
    }

    #[inline(always)]
    const fn upper_lut() -> [u64; 2] {
        [0, ((1u64 << 26) - 1) << 1]
    }

    /// Parse one escape sequence starting right AFTER `\`.
    /// Returns `(AtomKind, next_index)`.
    fn parse_escape(
        bytes: &[u8],
        i: usize,
        in_class: bool,
        unicode: bool,
    ) -> Option<(AsciiAtom, usize)> {
        let &b = bytes.get(i)?;
        match b {
            b's' => Some((AsciiAtom::Lut(Self::ws_lut()), i + 1)),
            b'S' => Some((AsciiAtom::Lut(Self::invert_lut(Self::ws_lut())), i + 1)),
            b'd' => Some((AsciiAtom::Lut(Self::digit_lut()), i + 1)),
            b'D' => Some((AsciiAtom::Lut(Self::invert_lut(Self::digit_lut())), i + 1)),
            b'w' => Some((AsciiAtom::Lut(Self::word_lut()), i + 1)),
            b'W' => Some((AsciiAtom::Lut(Self::invert_lut(Self::word_lut())), i + 1)),
            b't' => Some((AsciiAtom::Cp(0x09), i + 1)),
            b'n' => Some((AsciiAtom::Cp(0x0A), i + 1)),
            b'v' => Some((AsciiAtom::Cp(0x0B), i + 1)),
            b'f' => Some((AsciiAtom::Cp(0x0C), i + 1)),
            b'r' => Some((AsciiAtom::Cp(0x0D), i + 1)),
            b'b' if in_class => Some((AsciiAtom::Cp(0x08), i + 1)),
            b'0' => {
                if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    return None;
                }
                Some((AsciiAtom::Cp(0), i + 1))
            }
            b'p' if unicode && bytes.get(i + 1) == Some(&b'{') => {
                let start = i + 2;
                let mut j = start;
                while j < bytes.len() && bytes[j] != b'}' {
                    j += 1;
                }
                if bytes.get(j) != Some(&b'}') {
                    return None;
                }
                let prop = &bytes[start..j];
                let lut = match prop {
                    b"L" | b"Letter" => Self::letter_lut(),
                    b"N" | b"Number" | b"Nd" | b"Decimal_Number" => Self::digit_lut(),
                    b"Ll" | b"Lowercase_Letter" => Self::lower_lut(),
                    b"Lu" | b"Uppercase_Letter" => Self::upper_lut(),
                    b"ASCII" | b"Ascii" => [!0u64, !0u64],
                    b"White_Space" | b"WSpace" => Self::ws_lut(),
                    b"Script=Han"
                    | b"sc=Han"
                    | b"Script=Hiragana"
                    | b"sc=Hiragana"
                    | b"Script=Katakana"
                    | b"sc=Katakana"
                    | b"Script=Hangul"
                    | b"sc=Hangul" => [0, 0],
                    _ => return None,
                };
                Some((AsciiAtom::Lut(lut), j + 1))
            }
            b'x' => {
                let cp = Self::parse_hex(bytes, i + 1, 2)?;
                Some((AsciiAtom::Cp(cp), i + 3))
            }
            b'u' => {
                if bytes.get(i + 1) == Some(&b'{') {
                    // Braced `\u{...}` is a Unicode escape ONLY under `/u`/`/v`;
                    // in Annex B non-unicode mode `\u` is literal `'u'` followed
                    // by a `{n}` quantifier (Test262 `unicode-braced.js`).
                    if !unicode {
                        return None;
                    }
                    let mut j = i + 2;
                    let mut cp = 0u32;
                    let mut digits = 0usize;
                    while j < bytes.len() && bytes[j] != b'}' {
                        let d = match bytes[j] {
                            b'0'..=b'9' => (bytes[j] - b'0') as u32,
                            b'a'..=b'f' => (bytes[j] - b'a' + 10) as u32,
                            b'A'..=b'F' => (bytes[j] - b'A' + 10) as u32,
                            _ => return None,
                        };
                        cp = cp.checked_mul(16)?.checked_add(d)?;
                        if cp > 0x10FFFF {
                            return None;
                        }
                        digits += 1;
                        j += 1;
                    }
                    if digits == 0 || bytes.get(j) != Some(&b'}') {
                        return None;
                    }
                    Some((AsciiAtom::Cp(cp), j + 1))
                } else {
                    let cp = Self::parse_hex(bytes, i + 1, 4)?;
                    if (0xD800..=0xDFFF).contains(&cp) {
                        return None;
                    }
                    Some((AsciiAtom::Cp(cp), i + 5))
                }
            }
            // ASCII punctuation identity escapes (`\.`, `\/`, `\\`, `\-`, `\[`, etc.).
            _ if b < 128 && !b.is_ascii_alphanumeric() && b != b'_' => {
                Some((AsciiAtom::Cp(b as u32), i + 1))
            }
            _ => None,
        }
    }

    #[inline(always)]
    const fn ws_lut() -> [u64; 2] {
        // \t(9), \n(10), \v(11), \f(12), \r(13), ' '(32)
        [(1u64 << 9) | (1u64 << 10) | (1u64 << 11) | (1u64 << 12) | (1u64 << 13) | (1u64 << 32), 0]
    }

    #[inline(always)]
    const fn digit_lut() -> [u64; 2] {
        // '0'(48)..='9'(57)
        [((1u64 << 10) - 1) << 48, 0]
    }

    #[inline(always)]
    const fn word_lut() -> [u64; 2] {
        // '0'-'9' (48..=57), 'A'-'Z' (65..=90 -> hi 1..=26), '_' (95 -> hi 31), 'a'-'z' (97..=122 -> hi 33..=58)
        let lo = ((1u64 << 10) - 1) << 48;
        let hi = (((1u64 << 26) - 1) << 1) | (1u64 << 31) | (((1u64 << 26) - 1) << 33);
        [lo, hi]
    }

    #[inline(always)]
    const fn dot_lut(dot_all: bool) -> [u64; 2] {
        if dot_all {
            [!0u64, !0u64]
        } else {
            [!((1u64 << 10) | (1u64 << 13)), !0u64]
        }
    }

    #[inline(always)]
    const fn invert_lut(lut: [u64; 2]) -> [u64; 2] {
        [!lut[0], !lut[1]]
    }

    /// Parse `[...]` starting AT `[`. Returns `(lut, next_index)`.
    /// Non-ASCII code points inside `[...]` are decoded via UTF-8 and safely
    /// ignored for ASCII haystacks (declining only `U+017F`/`U+212A` under `/ui`).
    fn parse_class(
        source: &str,
        start: usize,
        ci: bool,
        unicode: bool,
    ) -> Option<([u64; 2], usize)> {
        let bytes = source.as_bytes();
        let mut i = start + 1;
        let neg = if bytes.get(i) == Some(&b'^') {
            i += 1;
            true
        } else {
            false
        };
        let mut lut = [0u64; 2];
        while i < bytes.len() && bytes[i] != b']' {
            let (atom, next_i) = if bytes[i] == b'\\' {
                Self::parse_escape(bytes, i + 1, true, unicode)?
            } else if bytes[i] < 0x80 {
                (AsciiAtom::Cp(bytes[i] as u32), i + 1)
            } else {
                let ch = source[i..].chars().next()?;
                (AsciiAtom::Cp(ch as u32), i + ch.len_utf8())
            };
            i = next_i;
            // Range `lo-hi` when next byte is `-` and followed by non-`]`.
            if bytes.get(i) == Some(&b'-') && bytes.get(i + 1).is_some_and(|&c| c != b']') {
                let AsciiAtom::Cp(lo) = atom else {
                    return None;
                };
                i += 1;
                let (hi_atom, next_hi) = if bytes[i] == b'\\' {
                    Self::parse_escape(bytes, i + 1, true, unicode)?
                } else if bytes[i] < 0x80 {
                    (AsciiAtom::Cp(bytes[i] as u32), i + 1)
                } else {
                    let ch = source[i..].chars().next()?;
                    (AsciiAtom::Cp(ch as u32), i + ch.len_utf8())
                };
                let AsciiAtom::Cp(hi) = hi_atom else {
                    return None;
                };
                if lo > hi {
                    return None;
                }
                if ci && unicode && ((lo <= 0x017F && hi >= 0x017F) || (lo <= 0x212A && hi >= 0x212A)) {
                    return None;
                }
                if lo < 128 {
                    for b in (lo as u8)..=(hi.min(127) as u8) {
                        Self::lut_set(&mut lut, b);
                    }
                }
                i = next_hi;
            } else {
                match atom {
                    AsciiAtom::Cp(cp) => {
                        if ci && unicode && (cp == 0x017F || cp == 0x212A) {
                            return None;
                        }
                        if cp < 128 {
                            Self::lut_set(&mut lut, cp as u8);
                        }
                    }
                    AsciiAtom::Lut(sub) => {
                        lut[0] |= sub[0];
                        lut[1] |= sub[1];
                    }
                }
            }
        }
        if bytes.get(i) != Some(&b']') {
            return None;
        }
        if ci {
            Self::lut_fold_ci(&mut lut);
        }
        if neg {
            lut = Self::invert_lut(lut);
        }
        Some((lut, i + 1))
    }

    /// Parse optional greedy quantifier at `i`. Returns `((min, max), next_i)`.
    /// Declines lazy quantifiers (`*?`, `+?`, `??`, `{...}?`).
    fn parse_quant(bytes: &[u8], i: usize) -> Option<((u32, u32), usize)> {
        let Some(&b) = bytes.get(i) else {
            return Some(((1, 1), i));
        };
        let (range, next) = match b {
            b'+' => ((1, u32::MAX), i + 1),
            b'*' => ((0, u32::MAX), i + 1),
            b'?' => ((0, 1), i + 1),
            b'{' => {
                let mut j = i + 1;
                let mut min = 0u32;
                let mut digits = 0usize;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    min = min.checked_mul(10)?.checked_add((bytes[j] - b'0') as u32)?;
                    digits += 1;
                    j += 1;
                }
                if digits == 0 {
                    return None;
                }
                let max = match bytes.get(j) {
                    Some(&b'}') => {
                        j += 1;
                        min
                    }
                    Some(&b',') => {
                        j += 1;
                        if bytes.get(j) == Some(&b'}') {
                            j += 1;
                            u32::MAX
                        } else {
                            let mut m = 0u32;
                            let mut md = 0usize;
                            while j < bytes.len() && bytes[j].is_ascii_digit() {
                                m = m.checked_mul(10)?.checked_add((bytes[j] - b'0') as u32)?;
                                md += 1;
                                j += 1;
                            }
                            if md == 0 || bytes.get(j) != Some(&b'}') || m < min {
                                return None;
                            }
                            j += 1;
                            m
                        }
                    }
                    _ => return None,
                };
                ((min, max), j)
            }
            _ => return Some(((1, 1), i)),
        };
        if bytes.get(next) == Some(&b'?') {
            return None;
        }
        Some((range, next))
    }

    /// Parse a single class/literal atom at `i` (not anchors, not `|`, not `(`/`)`).
    fn parse_single_atom(
        source: &str,
        i: usize,
        ci: bool,
        dot_all: bool,
        unicode: bool,
    ) -> Option<(AsciiPiece, usize)> {
        let bytes = source.as_bytes();
        let &b = bytes.get(i)?;
        if b >= 0x80 {
            return None;
        }
        let (piece, next) = match b {
            b'[' => {
                let (lut, ni) = Self::parse_class(source, i, ci, unicode)?;
                (AsciiPiece::Class(lut), ni)
            }
            b'.' => (AsciiPiece::Class(Self::dot_lut(dot_all)), i + 1),
            b'\\' => {
                let (atom, ni) = Self::parse_escape(bytes, i + 1, false, unicode)?;
                match atom {
                    AsciiAtom::Cp(cp) if cp < 128 => (AsciiPiece::Byte(cp as u8), ni),
                    AsciiAtom::Cp(_) => return None,
                    AsciiAtom::Lut(mut lut) => {
                        if ci {
                            Self::lut_fold_ci(&mut lut);
                        }
                        (AsciiPiece::Class(lut), ni)
                    }
                }
            }
            b'^' | b'$' | b'|' | b'(' | b')' | b'*' | b'+' | b'?' | b'{' | b'}' => return None,
            _ => (AsciiPiece::Byte(b), i + 1),
        };
        Some((piece, next))
    }

    /// Parse a flat sequence of literal bytes (stops at `end` or `|`/`)`/`$`).
    fn parse_literal_run(
        bytes: &[u8],
        mut i: usize,
        end: usize,
        unicode: bool,
    ) -> Option<(Vec<u8>, usize)> {
        let mut out = Vec::new();
        while i < end {
            let b = bytes[i];
            if b >= 0x80 {
                return None;
            }
            if matches!(b, b'|' | b')' | b'$' | b'(' | b'[' | b'.' | b'^') {
                break;
            }
            let (ch, next) = if b == b'\\' {
                if matches!(bytes.get(i + 1), Some(b'b' | b'B')) {
                    break;
                }
                match Self::parse_escape(bytes, i + 1, false, unicode)? {
                    (AsciiAtom::Cp(cp), ni) if cp < 128 => (cp as u8, ni),
                    (AsciiAtom::Lut(_), _) => break,
                    _ => return None,
                }
            } else if matches!(b, b'*' | b'+' | b'?' | b'{' | b'}') {
                return None;
            } else {
                (b, i + 1)
            };
            // If a quantifier follows this literal byte, stop BEFORE it (not a pure literal run).
            if next < end && matches!(bytes[next], b'*' | b'+' | b'?' | b'{') {
                break;
            }
            out.push(ch);
            i = next;
        }
        Some((out, i))
    }

    /// Find the first top-level `|` (outside `[...]` and `(...)` and escapes), if any.
    fn find_top_level_pipe(bytes: &[u8]) -> Option<usize> {
        let mut i = 0usize;
        let mut depth = 0u32;
        let mut in_class = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' {
                i += 2;
                continue;
            }
            if in_class {
                if b == b']' {
                    in_class = false;
                }
            } else {
                match b {
                    b'[' => in_class = true,
                    b'(' => depth += 1,
                    b')' => depth = depth.saturating_sub(1),
                    b'|' if depth == 0 => return Some(i),
                    _ => {}
                }
            }
            i += 1;
        }
        None
    }

    fn compile_det_seq(
        source: &str,
        ci: bool,
        multiline: bool,
        dot_all: bool,
        unicode: bool,
    ) -> Option<RegExpAsciiPlan> {
        let bytes = source.as_bytes();
        let len = bytes.len();
        if len == 0 || Self::find_top_level_pipe(bytes).is_some() {
            return None;
        }
        let mut start = 0usize;
        let mut end = len;
        let mut anchor_start = false;
        let mut anchor_end = false;
        if !multiline && bytes[0] == b'^' {
            anchor_start = true;
            start = 1;
        }
        if !multiline && end > start && bytes[end - 1] == b'$' {
            let mut bs = 0usize;
            let mut k = end - 1;
            while k > start && bytes[k - 1] == b'\\' {
                bs += 1;
                k -= 1;
            }
            if bs % 2 == 0 {
                anchor_end = true;
                end -= 1;
            }
        }
        if start >= end {
            return None;
        }
        let body = &source[..end];
        let body_bytes = body.as_bytes();
        let mut steps: Vec<DetStep> = Vec::with_capacity(6);
        let mut i = start;
        while i < end {
            if steps.len() >= 8 {
                return None;
            }
            if body_bytes.get(i..i + 3) == Some(b"(?:") {
                // Optional non-capturing `(?: sep_atom class_atom{min,max} )?` (`min >= 1`).
                let (sep_piece, si) = Self::parse_single_atom(body, i + 3, ci, dot_all, unicode)?;
                let sep_lut = sep_piece.to_lut(ci);
                if sep_lut == [0, 0] || si >= end {
                    return None;
                }
                let (cls_piece, ci_end) = Self::parse_single_atom(body, si, ci, dot_all, unicode)?;
                let ((min, max), qi) = Self::parse_quant(body_bytes, ci_end)?;
                if min < 1 || qi + 1 >= end || body_bytes[qi] != b')' || body_bytes[qi + 1] != b'?' {
                    return None;
                }
                if body_bytes.get(qi + 2) == Some(&b'?') {
                    return None;
                }
                let lut = cls_piece.to_lut(ci);
                if lut == [0, 0] {
                    return None;
                }
                steps.push(DetStep::OptSepClass { sep_lut, lut, tbl: Self::lut_nibble_tbl(lut), min, max });
                i = qi + 2;
            } else {
                let (piece, ni) = Self::parse_single_atom(body, i, ci, dot_all, unicode)?;
                let ((min, max), qi) = Self::parse_quant(body_bytes, ni)?;
                let lut = piece.to_lut(ci);
                if lut == [0, 0] || max == 0 {
                    return None;
                }
                steps.push(DetStep::Class { lut, tbl: Self::lut_nibble_tbl(lut), min, max });
                i = qi;
            }
        }
        if steps.len() < 2 || !steps.iter().any(|s| s.min_len() >= 1) {
            return None;
        }
        // Require a mandatory leading step when unanchored so `first_lut` stays
        // tight and leading-optional patterns (like `/\s*[,;]\s*/`) keep using
        // `zipp-regress`'s `suffix_start` SIMD prefilter.
        if !anchor_start && steps[0].min_len() == 0 {
            return None;
        }
        let mut follow = [0u64; 2];
        for step in steps.iter().rev() {
            match *step {
                DetStep::Class { lut, min, max, .. } => {
                    if min != max && ((lut[0] & follow[0]) != 0 || (lut[1] & follow[1]) != 0) {
                        return None;
                    }
                    if min >= 1 {
                        follow = lut;
                    } else {
                        follow[0] |= lut[0];
                        follow[1] |= lut[1];
                    }
                }
                DetStep::OptSepClass { sep_lut, lut, min, max, .. } => {
                    if (sep_lut[0] & follow[0]) != 0 || (sep_lut[1] & follow[1]) != 0 {
                        return None;
                    }
                    if min != max && ((lut[0] & follow[0]) != 0 || (lut[1] & follow[1]) != 0) {
                        return None;
                    }
                    follow[0] |= sep_lut[0];
                    follow[1] |= sep_lut[1];
                }
            }
        }
        if follow == [0, 0] {
            return None;
        }
        let single_first = if follow[0].count_ones() + follow[1].count_ones() == 1 {
            Some(if follow[0] != 0 {
                follow[0].trailing_zeros() as u8
            } else {
                64 + follow[1].trailing_zeros() as u8
            })
        } else {
            None
        };
        Some(RegExpAsciiPlan::DetSeq {
            anchor_start,
            anchor_end,
            steps: steps.into_boxed_slice(),
            first_lut: follow,
            first_tbl: Self::lut_nibble_tbl(follow),
            single_first,
        })
    }

    fn compile_escaped_delim(
        source: &str,
        ci: bool,
        dot_all: bool,
        unicode: bool,
    ) -> Option<RegExpAsciiPlan> {
        let bytes = source.as_bytes();
        let len = bytes.len();
        let (AsciiPiece::Byte(open), i) = Self::parse_single_atom(source, 0, ci, dot_all, unicode)?
        else {
            return None;
        };
        if (ci && open.is_ascii_alphabetic()) || bytes.get(i..i + 3) != Some(b"(?:") {
            return None;
        }
        let mut j = i + 3;
        let mut in_class = false;
        let mut pipe: Option<usize> = None;
        while j < len {
            let b = bytes[j];
            if b == b'\\' {
                j += 2;
                continue;
            }
            if in_class {
                if b == b']' {
                    in_class = false;
                }
            } else {
                match b {
                    b'[' => in_class = true,
                    b'(' => return None,
                    b')' => break,
                    b'|' => {
                        if pipe.is_some() {
                            return None;
                        }
                        pipe = Some(j);
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        let pipe = pipe?;
        if j >= len || bytes[j] != b')' {
            return None;
        }
        let min_iters = match bytes.get(j + 1) {
            Some(&b'*') => 0u32,
            Some(&b'+') => 1u32,
            _ => return None,
        };
        if bytes.get(j + 2) == Some(&b'?') {
            return None;
        }
        let (AsciiPiece::Byte(close), ci_end) =
            Self::parse_single_atom(source, j + 2, ci, dot_all, unicode)?
        else {
            return None;
        };
        if ci_end != len || (ci && close.is_ascii_alphabetic()) {
            return None;
        }
        let arm_a = &source[i + 3..pipe];
        let arm_b = &source[pipe + 1..j];
        let parse_body = |arm: &str| -> Option<[u64; 2]> {
            let (piece, next) = Self::parse_single_atom(arm, 0, ci, dot_all, unicode)?;
            if next != arm.len() {
                return None;
            }
            let lut = piece.to_lut(ci);
            (lut != [0, 0]).then_some(lut)
        };
        let parse_esc = |arm: &str| -> Option<(u8, [u64; 2])> {
            let (AsciiPiece::Byte(esc), n1) = Self::parse_single_atom(arm, 0, ci, dot_all, unicode)?
            else {
                return None;
            };
            if ci && esc.is_ascii_alphabetic() {
                return None;
            }
            let (piece2, n2) = Self::parse_single_atom(arm, n1, ci, dot_all, unicode)?;
            if n2 != arm.len() {
                return None;
            }
            let lut = piece2.to_lut(ci);
            (lut != [0, 0]).then_some((esc, lut))
        };
        let (body_lut, escape, esc_lut) = if let (Some(bl), Some((esc, el))) =
            (parse_body(arm_a), parse_esc(arm_b))
        {
            (bl, esc, el)
        } else if let (Some(bl), Some((esc, el))) = (parse_body(arm_b), parse_esc(arm_a)) {
            (bl, esc, el)
        } else {
            return None;
        };
        if close == escape || Self::lut_has(body_lut, close) || Self::lut_has(body_lut, escape) {
            return None;
        }
        Some(RegExpAsciiPlan::EscapedDelim {
            open,
            escape,
            body_lut,
            esc_lut,
            close,
            min_iters,
        })
    }

    fn compile_disjoint_alt(
        source: &str,
        ci: bool,
        multiline: bool,
        dot_all: bool,
        unicode: bool,
    ) -> Option<RegExpAsciiPlan> {
        if multiline {
            return None;
        }
        let bytes = source.as_bytes();
        let mut parts: Vec<&str> = Vec::with_capacity(4);
        let mut seg_start = 0usize;
        let mut i = 0usize;
        let mut depth = 0u32;
        let mut in_class = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' {
                i += 2;
                continue;
            }
            if in_class {
                if b == b']' {
                    in_class = false;
                }
            } else {
                match b {
                    b'[' => in_class = true,
                    b'(' => depth += 1,
                    b')' => depth = depth.saturating_sub(1),
                    b'|' if depth == 0 => {
                        if parts.len() >= 8 {
                            return None;
                        }
                        parts.push(&source[seg_start..i]);
                        seg_start = i + 1;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        if parts.is_empty() {
            return None;
        }
        parts.push(&source[seg_start..]);
        if parts.len() < 2 || parts.len() > 8 || parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        let mut branches = Vec::with_capacity(parts.len());
        let mut branch_firsts = Vec::with_capacity(parts.len());
        let mut union_lut = [0u64; 2];
        for part in parts {
            let plan = Self::compile_inner(part, ci, multiline, dot_all, unicode, false)?;
            if plan.can_match_empty() {
                return None;
            }
            let flut = plan.first_byte_lut()?;
            if (union_lut[0] & flut[0]) != 0 || (union_lut[1] & flut[1]) != 0 {
                return None;
            }
            union_lut[0] |= flut[0];
            union_lut[1] |= flut[1];
            branches.push(plan);
            branch_firsts.push(flut);
        }
        Some(RegExpAsciiPlan::DisjointAlt {
            branches: branches.into_boxed_slice(),
            branch_firsts: branch_firsts.into_boxed_slice(),
            union_lut,
        })
    }

    fn compile_inner(
        source: &str,
        ci: bool,
        multiline: bool,
        dot_all: bool,
        unicode: bool,
        allow_alt: bool,
    ) -> Option<RegExpAsciiPlan> {
        let bytes = source.as_bytes();
        let len = bytes.len();

        // 0. Exact hot-pattern shortcuts:
        //    - `\r?\n|\r` or `\r\n|\n|\r` (42k calls/doc in webforai line splitting)
        if source == r"\r?\n|\r" || source == r"\r\n|\n|\r" {
            return Some(RegExpAsciiPlan::Newline);
        }
        //    - `css-what` `reName` (`/^[^#\\]?(?:\\(?:[\da-f]{1,6}\s?|.)|[\w\u00B0-\uFFFF-])+/`):
        //      deterministic on ASCII without `\` (15k calls/doc in defuddle).
        if !multiline
            && !ci
            && (source == r"^[^#\\]?(?:\\(?:[\da-f]{1,6}\s?|.)|[\w\u00B0-\uFFFF-])+"
                || source == "^[^#\\\\]?(?:\\\\(?:[\\da-f]{1,6}\\s?|.)|[\\w\u{00B0}-\u{FFFF}-])+")
        {
            return Some(RegExpAsciiPlan::CssNameNoEscape);
        }

        // 1. Check `^C+|C+$` (TrimBoth) when !multiline.
        if !multiline && bytes[0] == b'^' && bytes[len - 1] == b'$' {
            if let Some((piece1, i1)) = Self::parse_single_atom(source, 1, ci, dot_all, unicode) {
                if bytes.get(i1) == Some(&b'+') && bytes.get(i1 + 1) == Some(&b'|') {
                    if let Some((piece2, i2)) =
                        Self::parse_single_atom(source, i1 + 2, ci, dot_all, unicode)
                    {
                        if bytes.get(i2) == Some(&b'+') && i2 + 1 == len - 1 {
                            let l1 = piece1.to_lut(ci);
                            let l2 = piece2.to_lut(ci);
                            if l1 == l2 && l1 != [0, 0] {
                                return Some(RegExpAsciiPlan::TrimBoth { lut: l1 });
                            }
                        }
                    }
                }
            }
            // Full-string anchored `^C*$` or `^C+$` (`min == 0` or `min == 1`, `max == u32::MAX`).
            if let Some((piece, ni)) = Self::parse_single_atom(source, 1, ci, dot_all, unicode) {
                if let Some(((min, max), qi)) = Self::parse_quant(bytes, ni) {
                    if qi == len - 1 && max == u32::MAX && min <= 1 {
                        let lut = piece.to_lut(ci);
                        if lut != [0, 0] {
                            return Some(RegExpAsciiPlan::FullClass { lut, min });
                        }
                    }
                }
            }
            // Full-string anchored `^prefix + C$` (e.g. `/^h[1-6]$/`).
            if let Some((pref, pi)) = Self::parse_literal_run(bytes, 1, len - 1, unicode) {
                if !pref.is_empty() && pi < len - 1 {
                    if let Some((piece, ni)) =
                        Self::parse_single_atom(source, pi, ci, dot_all, unicode)
                    {
                        if ni == len - 1 {
                            let lut = piece.to_lut(ci);
                            if lut != [0, 0] {
                                return Some(RegExpAsciiPlan::FullLiteralClass {
                                    prefix: pref.into_boxed_slice(),
                                    lut,
                                    ci,
                                });
                            }
                        }
                    }
                }
            }
        }

        // 2. Anchored start (`^...`, !multiline) or anchored end (`...$`, !multiline).
        if !multiline && bytes[0] == b'^' && len > 1 {
            // Try `^C{min,max}` (single class atom + quant covering full pattern).
            if let Some((piece, ni)) = Self::parse_single_atom(source, 1, ci, dot_all, unicode) {
                if let Some(((min, max), qi)) = Self::parse_quant(bytes, ni) {
                    if qi == len && min >= 1 {
                        let lut = piece.to_lut(ci);
                        if lut != [0, 0] {
                            return Some(RegExpAsciiPlan::StartClass { lut, min, max });
                        }
                    }
                }
            }
            // Try `^literal` (non-empty).
            if let Some((lit, end)) = Self::parse_literal_run(bytes, 1, len, unicode) {
                if end == len && !lit.is_empty() {
                    return Some(RegExpAsciiPlan::StartLiteral {
                        bytes: lit.into_boxed_slice(),
                        ci,
                    });
                }
            }
            return Self::compile_det_seq(source, ci, multiline, dot_all, unicode);
        }
        if !multiline && bytes[len - 1] == b'$' && len > 1 && (len < 2 || bytes[len - 2] != b'\\') {
            // Try `C{min,max}$`.
            if let Some((piece, ni)) = Self::parse_single_atom(source, 0, ci, dot_all, unicode) {
                if let Some(((min, max), qi)) = Self::parse_quant(bytes, ni) {
                    if qi == len - 1 && min >= 1 {
                        let lut = piece.to_lut(ci);
                        if lut != [0, 0] {
                            return Some(RegExpAsciiPlan::EndClass { lut, min, max });
                        }
                    }
                }
            }
            // Try `literal$`.
            if let Some((lit, end)) = Self::parse_literal_run(bytes, 0, len - 1, unicode) {
                if end == len - 1 && !lit.is_empty() {
                    return Some(RegExpAsciiPlan::EndLiteral {
                        bytes: lit.into_boxed_slice(),
                        ci,
                    });
                }
            }
            return Self::compile_det_seq(source, ci, multiline, dot_all, unicode);
        }

        // 3. Unanchored single class/atom with quantifier `C`, `C+`, `C{m,n}` (`min >= 1`).
        if let Some((piece, ni)) = Self::parse_single_atom(source, 0, ci, dot_all, unicode) {
            if let Some(((min, max), qi)) = Self::parse_quant(bytes, ni) {
                if qi == len && min >= 1 {
                    let lut = piece.to_lut(ci);
                    if lut != [0, 0] {
                        return Some(RegExpAsciiPlan::CharClass { lut, min, max });
                    }
                }
            }
            // Top-level 2-branch alternation `A|B` where `A` matches NO ASCII bytes
            // (e.g. `/[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]|[\p{L}\p{N}]+/gu`):
            // on an ASCII haystack, `A` can never match, so compile `B` directly!
            if let Some(((min1, _), qi1)) = Self::parse_quant(bytes, ni) {
                if min1 >= 1
                    && piece.to_lut(ci) == [0, 0]
                    && bytes.get(qi1) == Some(&b'|')
                    && qi1 + 1 < len
                {
                    return Self::compile_inner(
                        &source[qi1 + 1..],
                        ci,
                        multiline,
                        dot_all,
                        unicode,
                        allow_alt,
                    );
                }
            }
        }

        // 4. `prefix + class{min,max} + optional 1-byte suffix` (`/<[^>]+>/g`, `/,w_\d+/g`).
        if let Some((prefix, pi)) = Self::parse_literal_run(bytes, 0, len, unicode) {
            if !prefix.is_empty() && pi < len {
                if let Some((piece, ci_end)) =
                    Self::parse_single_atom(source, pi, ci, dot_all, unicode)
                {
                    if let Some(((min, max), qi)) = Self::parse_quant(bytes, ci_end) {
                        let lut = piece.to_lut(ci);
                        if lut != [0, 0] && (min >= 1 || qi < len) {
                            if qi == len {
                                return Some(RegExpAsciiPlan::PrefixClassSuffix {
                                    prefix: prefix.into_boxed_slice(),
                                    lut,
                                    min,
                                    max,
                                    suffix: None,
                                    ci,
                                });
                            }
                            if let Some((suf, si)) = Self::parse_literal_run(bytes, qi, len, unicode) {
                                if si == len && suf.len() == 1 {
                                    let sb = suf[0];
                                    let disjoint = !Self::lut_has(lut, sb)
                                        && (!ci
                                            || !sb.is_ascii_alphabetic()
                                            || !Self::lut_has(lut, sb ^ 0x20));
                                    if disjoint {
                                        return Some(RegExpAsciiPlan::PrefixClassSuffix {
                                            prefix: prefix.into_boxed_slice(),
                                            lut,
                                            min,
                                            max,
                                            suffix: Some(sb),
                                            ci,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 5. Literal alternation: either top-level `a|b|c` (or single case-insensitive
        //    literal `/foo/i`), OR `prefix(?:a|b|c)suffix` (e.g. `/&(?:nbsp|amp|...);/g`).
        let lit_alt_parts = Self::parse_literal_run(bytes, 0, len, unicode).and_then(|(pref, pi)| {
            if pi == len {
                // Pure ASCII literal (case-insensitive reaches here when `pure_literal_finder`
                // declined; case-sensitive is already handled by `pure_literal_finder`).
                if !pref.is_empty() && ci {
                    Some((Vec::new(), bytes, Vec::new()))
                } else {
                    None
                }
            } else if bytes.get(pi..pi + 3) == Some(b"(?:") {
                let mut close = pi + 3;
                while close < len && bytes[close] != b')' {
                    if bytes[close] == b'\\' {
                        close += 2;
                    } else if bytes[close] == b'(' {
                        return None;
                    } else {
                        close += 1;
                    }
                }
                if close >= len || bytes[close] != b')' {
                    return None;
                }
                let (suf, si) = Self::parse_literal_run(bytes, close + 1, len, unicode)?;
                if si != len {
                    return None;
                }
                Some((pref, &bytes[pi + 3..close], suf))
            } else if bytes[pi] == b'|' {
                Some((Vec::new(), bytes, Vec::new()))
            } else {
                None
            }
        });
        if let Some((prefix, alt_slice, suffix)) = lit_alt_parts {
            let mut alts: Vec<Box<[u8]>> = Vec::new();
            let mut cur = 0usize;
            let mut ok = true;
            loop {
                let Some((lit, next)) =
                    Self::parse_literal_run(alt_slice, cur, alt_slice.len(), unicode)
                else {
                    ok = false;
                    break;
                };
                if prefix.len() + lit.len() + suffix.len() == 0 {
                    ok = false;
                    break;
                }
                alts.push(lit.into_boxed_slice());
                if next == alt_slice.len() {
                    break;
                }
                if alt_slice[next] != b'|' {
                    ok = false;
                    break;
                }
                cur = next + 1;
            }
            if ok && !alts.is_empty() {
                let mut first_lut = [0u64; 2];
                let mut single_ok = true;
                let single_first = if !prefix.is_empty() {
                    Self::lut_set_ci(&mut first_lut, prefix[0], ci);
                    (!ci).then_some(prefix[0])
                } else {
                    let mut single: Option<u8> = Some(alts[0][0]);
                    for a in &alts {
                        if a.is_empty() {
                            single_ok = false;
                            break;
                        }
                        Self::lut_set_ci(&mut first_lut, a[0], ci);
                        if single != Some(a[0]) {
                            single = None;
                        }
                    }
                    if ci { None } else { single }
                };
                if single_ok {
                    return Some(RegExpAsciiPlan::LiteralAlt {
                        prefix: prefix.into_boxed_slice(),
                        alts: alts.into_boxed_slice(),
                        suffix: suffix.into_boxed_slice(),
                        first_lut,
                        single_first,
                        ci,
                    });
                }
            }
        }

        // 6. Escaped delimited string literal (`/"(?:[^"\\\n]|\\.)*"/`).
        if let Some(plan) = Self::compile_escaped_delim(source, ci, dot_all, unicode) {
            return Some(plan);
        }

        // 7. Deterministic multi-step ASCII sequence (`/[A-Za-z_$][\w$]*/`, `/\d+(?:\.\d+)?/`).
        if let Some(plan) = Self::compile_det_seq(source, ci, multiline, dot_all, unicode) {
            return Some(plan);
        }

        // 8. Pairwise-disjoint top-level alternation (`/[ \t\n]+|\/\/[^\n]*\n/`).
        if allow_alt {
            if let Some(plan) = Self::compile_disjoint_alt(source, ci, multiline, dot_all, unicode)
            {
                return Some(plan);
            }
        }

        None
    }
}

/// Fast necessary-condition ASCII negative prefilter for regexes that cannot use
/// `RegExpAsciiPlan` directly (e.g. patterns with capture groups like
/// `/\\([\da-f]{1,6}\s?|(\s)|.)/gi` or `/[-:]([a-z])/g`, or anchored prefixes
/// like `/^(this content ...)/i`). Returning `false` proves no match exists on
/// the ASCII haystack; returning `true` delegates cleanly to `regress`.
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Debug)]
pub enum RegExpAsciiPrefilter {
    None,
    /// Every match at/after `pos` MUST begin with this exact byte.
    MustContainByte(u8),
    /// Every match at/after `pos` MUST begin with a byte in this 128-bit ASCII LUT.
    MustContainLut([u64; 2]),
    /// Non-multiline `^`: every match MUST start at `pos == 0` with `bytes`.
    MustStartPrefix { bytes: Box<[u8]>, ci: bool },
}

#[cfg(not(feature = "safe-sandbox"))]
impl RegExpAsciiPrefilter {
    #[inline]
    pub fn may_match(&self, hay: &[u8], pos: usize, sticky: bool) -> bool {
        match self {
            RegExpAsciiPrefilter::None => true,
            RegExpAsciiPrefilter::MustContainByte(b) => {
                if pos >= hay.len() {
                    false
                } else if sticky {
                    hay[pos] == *b
                } else {
                    memchr::memchr(*b, &hay[pos..]).is_some()
                }
            }
            RegExpAsciiPrefilter::MustContainLut(lut) => {
                if pos >= hay.len() {
                    false
                } else if sticky {
                    RegExpAsciiPlan::lut_has(*lut, hay[pos])
                } else {
                    hay[pos..].iter().any(|&b| RegExpAsciiPlan::lut_has(*lut, b))
                }
            }
            RegExpAsciiPrefilter::MustStartPrefix { bytes, ci } => {
                pos == 0
                    && hay.len() >= bytes.len()
                    && RegExpAsciiPlan::eq_slice(&hay[..bytes.len()], bytes, *ci)
            }
        }
    }

    pub fn compile(source: &str, flags: &str) -> Self {
        if flags.contains('v') || source.is_empty() {
            return RegExpAsciiPrefilter::None;
        }
        let bytes = source.as_bytes();
        // Top-level alternation means atom 0 is not required across all branches.
        if RegExpAsciiPlan::find_top_level_pipe(bytes).is_some() {
            return RegExpAsciiPrefilter::None;
        }
        let ci = flags.contains('i');
        let multiline = flags.contains('m');
        let dot_all = flags.contains('s');
        let unicode = flags.contains('u');
        // Case A: non-multiline `^` anchored required literal prefix (allowing one
        // non-optional outer `(...)` / `(?:...)` group with no depth-1 `|`).
        if !multiline && bytes[0] == b'^' && bytes.len() > 1 {
            let mut i = 1usize;
            let mut ok = true;
            if bytes[1] == b'(' {
                // Reject lookaround `(?=`, `(?!`, `(?<=`, `(?<!`.
                if bytes.get(2) == Some(&b'?') && bytes.get(3) != Some(&b':') {
                    ok = false;
                } else {
                    let body_start = if bytes.get(1..4) == Some(b"(?:") { 4 } else { 2 };
                    let mut j = body_start;
                    let mut depth = 1u32;
                    let mut in_class = false;
                    let mut has_depth1_pipe = false;
                    while j < bytes.len() && depth > 0 {
                        let b = bytes[j];
                        if b == b'\\' {
                            j += 2;
                            continue;
                        }
                        if in_class {
                            if b == b']' {
                                in_class = false;
                            }
                        } else {
                            match b {
                                b'[' => in_class = true,
                                b'(' => depth += 1,
                                b')' => depth -= 1,
                                b'|' if depth == 1 => has_depth1_pipe = true,
                                _ => {}
                            }
                        }
                        j += 1;
                    }
                    // Group must close cleanly, have no depth-1 `|`, and NOT be optional-quantified.
                    let after_close = bytes.get(j).copied();
                    if depth != 0
                        || has_depth1_pipe
                        || matches!(after_close, Some(b'*' | b'?' | b'{'))
                    {
                        ok = false;
                    } else {
                        i = body_start;
                    }
                }
            }
            if ok {
                if let Some((lit, _)) =
                    RegExpAsciiPlan::parse_literal_run(bytes, i, bytes.len(), unicode)
                {
                    if !lit.is_empty() {
                        return RegExpAsciiPrefilter::MustStartPrefix {
                            bytes: lit.into_boxed_slice(),
                            ci,
                        };
                    }
                }
            }
            return RegExpAsciiPrefilter::None;
        }
        // Case B: unanchored single concatenation — check required first consuming atom.
        if let Some((piece, ni)) =
            RegExpAsciiPlan::parse_single_atom(source, 0, ci, dot_all, unicode)
        {
            if let Some(((min, _), _)) = RegExpAsciiPlan::parse_quant(bytes, ni) {
                if min >= 1 {
                    match piece {
                        AsciiPiece::Byte(b) if !ci || !b.is_ascii_alphabetic() => {
                            return RegExpAsciiPrefilter::MustContainByte(b);
                        }
                        other => {
                            let lut = other.to_lut(ci);
                            if lut != [0, 0] && lut != [!0u64, !0u64] {
                                return RegExpAsciiPrefilter::MustContainLut(lut);
                            }
                        }
                    }
                }
            }
        }
        RegExpAsciiPrefilter::None
    }
}

#[cfg(not(feature = "safe-sandbox"))]
enum AsciiAtom {
    Cp(u32),
    Lut([u64; 2]),
}

#[cfg(not(feature = "safe-sandbox"))]
#[derive(Clone, Copy)]
enum AsciiPiece {
    Byte(u8),
    Class([u64; 2]),
}

#[cfg(not(feature = "safe-sandbox"))]
impl AsciiPiece {
    fn to_lut(self, ci: bool) -> [u64; 2] {
        match self {
            AsciiPiece::Byte(b) => {
                let mut lut = [0u64; 2];
                RegExpAsciiPlan::lut_set_ci(&mut lut, b, ci);
                lut
            }
            AsciiPiece::Class(lut) => lut,
        }
    }
}

/// Cached `StaticKeyPlan` + settled shape + capture-index mapping for a regex
/// with named capture groups (`RegExpCore::groups_plan`). Lets `exec()` build
/// the `.groups` object via `Heap::alloc_finalized` with zero per-match key
/// allocations and monomorphic shape ICs on `m.groups.foo`.
#[derive(Debug)]
pub struct RegExpGroupsPlan {
    pub plan: crate::bytecode::StaticKeyPlan,
    pub shape: u32,
    /// For each unique named group in `plan.keys()` order, the 0-based capture
    /// group indices sharing that name (usually len 1; >1 for ES2025 duplicate
    /// named capture groups).
    pub cap_indices: Box<[Box<[u32]>]>,
}

/// Unified lazily-derived ASCII fast-path dispatch for [`RegExpCore`].
/// Consolidates pure-literal `memmem::Finder`, deterministic 0-capture
/// [`RegExpAsciiPlan`], and negative [`RegExpAsciiPrefilter`] into ONE
/// `OnceLock` lookup per exec/match/replace/split call.
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Debug)]
pub enum RegExpAsciiDispatch {
    PureLiteral(RegExpPureLiteral),
    AsciiPlan(RegExpAsciiPlan),
    Prefilter(RegExpAsciiPrefilter),
    None,
}

#[derive(Debug)]
pub struct RegExpCore {
    pub regex: std::sync::Arc<regress::Regex>,
    pub source: std::sync::Arc<str>,
    pub flags: std::sync::Arc<str>,
    /// Pre-decoded `ITFB_*` flag bits (`g`, `u|v`, `y`, `d`) computed once at
    /// core construction so `exec`/`match`/`split` never rescan `flags.bytes()`.
    pub flag_bits: u8,
    pub ascii_twin: std::sync::OnceLock<Option<std::sync::Arc<regress::Regex>>>,
    /// Unified ASCII fast-path dispatch (pure literal / deterministic ASCII plan /
    /// negative prefilter / none) resolved once per `RegExpCore`.
    #[cfg(not(feature = "safe-sandbox"))]
    pub ascii_dispatch: std::sync::OnceLock<RegExpAsciiDispatch>,
    /// Lazily derived `StaticKeyPlan` + shape for named-capture `.groups` objects.
    pub groups_plan: std::sync::OnceLock<Option<RegExpGroupsPlan>>,
    /// Lazily derived non-unicode ASCII-only classification:
    /// `Some(false)` = unconditionally ASCII-only on well-formed UTF-8;
    /// `Some(true)` = ASCII-only when subject has no non-ASCII ES whitespace / 0xA0;
    /// `None` = may match non-ASCII or empty.
    #[cfg(not(feature = "safe-sandbox"))]
    pub ascii_only_non_unicode: std::sync::OnceLock<Option<bool>>,
}

impl RegExpCore {
    /// A core without its twin.
    pub fn new(
        regex: std::sync::Arc<regress::Regex>,
        source: std::sync::Arc<str>,
        flags: std::sync::Arc<str>,
    ) -> std::sync::Arc<Self> {
        let mut flag_bits = 0u8;
        for b in flags.bytes() {
            match b {
                b'g' => flag_bits |= crate::vm::ITFB_GLOBAL,
                b'u' | b'v' => flag_bits |= crate::vm::ITFB_UNICODE,
                b'y' => flag_bits |= crate::vm::ITFB_STICKY,
                b'd' => flag_bits |= crate::vm::ITFB_INDICES,
                _ => {}
            }
        }
        std::sync::Arc::new(Self {
            regex,
            source,
            flags,
            flag_bits,
            ascii_twin: std::sync::OnceLock::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ascii_dispatch: std::sync::OnceLock::new(),
            groups_plan: std::sync::OnceLock::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ascii_only_non_unicode: std::sync::OnceLock::new(),
        })
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn ascii_dispatch_cached(&self) -> &RegExpAsciiDispatch {
        self.ascii_dispatch.get_or_init(|| {
            if let Some(lit) = self.regex.pure_literal() {
                if !lit.is_empty() {
                    let utf16_len = lit.encode_utf16().count();
                    let finder = Box::new(memchr::memmem::Finder::new(lit.as_bytes()).into_owned());
                    return RegExpAsciiDispatch::PureLiteral(RegExpPureLiteral { finder, utf16_len });
                }
            }
            if self.regex.capture_count() == 0 {
                let plan = RegExpAsciiPlan::compile(&self.source, &self.flags);
                if !matches!(plan, RegExpAsciiPlan::None) {
                    return RegExpAsciiDispatch::AsciiPlan(plan);
                }
            }
            let pf = RegExpAsciiPrefilter::compile(&self.source, &self.flags);
            if !matches!(pf, RegExpAsciiPrefilter::None) {
                return RegExpAsciiDispatch::Prefilter(pf);
            }
            RegExpAsciiDispatch::None
        })
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn ascii_plan_cached(&self) -> Option<&RegExpAsciiPlan> {
        match self.ascii_dispatch_cached() {
            RegExpAsciiDispatch::AsciiPlan(p) => Some(p),
            _ => None,
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn ascii_prefilter_cached(&self) -> &RegExpAsciiPrefilter {
        match self.ascii_dispatch_cached() {
            RegExpAsciiDispatch::Prefilter(pf) => pf,
            _ => &RegExpAsciiPrefilter::None,
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn pure_literal_finder(&self) -> Option<&RegExpPureLiteral> {
        match self.ascii_dispatch_cached() {
            RegExpAsciiDispatch::PureLiteral(lit) => Some(lit),
            _ => None,
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn ascii_only_non_unicode_cached(&self) -> Option<bool> {
        *self
            .ascii_only_non_unicode
            .get_or_init(|| self.regex.ascii_only_non_unicode())
    }

    #[inline]
    pub fn groups_plan_cached(&self) -> Option<&RegExpGroupsPlan> {
        self.groups_plan
            .get_or_init(|| {
                let raw = self.regex.group_names()?;
                let mut names: Vec<String> = Vec::new();
                let mut indices: Vec<Vec<u32>> = Vec::new();
                for (i, name) in raw.iter().enumerate() {
                    if name.is_empty() {
                        continue;
                    }
                    if let Some(pos) = names.iter().position(|n| n.as_str() == name.as_ref()) {
                        indices[pos].push(i as u32);
                    } else {
                        names.push(name.to_string());
                        indices.push(vec![i as u32]);
                    }
                }
                if names.is_empty() {
                    return None;
                }
                let plan = crate::bytecode::StaticKeyPlan::new(names);
                if !plan.runtime_valid() || plan.has_element_key() {
                    return None;
                }
                let data = crate::shape::attr_bits(true, true, true, false);
                let shape = plan
                    .keys()
                    .iter()
                    .fold(crate::shape::EMPTY, |s, k| crate::shape::add(s, k, data));
                let cap_indices: Box<[Box<[u32]>]> = indices
                    .into_iter()
                    .map(Vec::into_boxed_slice)
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                Some(RegExpGroupsPlan {
                    plan,
                    shape,
                    cap_indices,
                })
            })
            .as_ref()
    }
}

/// Payload of `HeapObj::IterHelper`: a lazy Iterator Helper (the result of
/// `Iterator.prototype.{map,filter,take,drop,flatMap,chunks,windows}`).
/// `source` is the underlying iterator; `kind` selects the transform
/// (0=map,1=filter,2=take,3=drop,4=flatMap,8=chunks,9=windows); `arg` is the
/// callback (map/filter/flatMap) or the windows buffer; `n` is the remaining
/// count (take/drop) or the chunk or window size (negative: windows'
/// `allow-partial`); `idx` is the 0-based counter passed to callbacks; `done`
/// marks exhaustion; `inner` is flatMap's current inner iterator (or
/// UNDEFINED).
#[derive(Clone, Debug)]
pub struct IterHelperData {
    pub source: Value,
    pub kind: u8,
    pub arg: Value,
    pub n: i64,
    pub idx: i64,
    pub done: bool,
    pub inner: Value,
    /// The source's `next` method, read ONCE at creation (GetIteratorDirect), so
    /// stepping calls the cached method rather than re-reading `source.next` each
    /// time. `UNDEFINED` when the source needs the generic step path (a generator,
    /// or a multi-source zip/concat helper).
    pub next: Value,
    /// `[[GeneratorState]] == "executing"` brand: set while a `.next()` step is in
    /// flight so that a callback re-entering `.next()`/`.return()` on the same
    /// helper is a TypeError (GeneratorValidate) rather than infinite recursion.
    pub running: bool,
}

/// Payload of `HeapObj::FinalizationRegistry`: the callback and holdings are
/// strong; each cell's target and optional unregister token are weak.
/// `cleanup_queued` prevents a collection during a callback from scheduling
/// the same cells twice.
#[derive(Clone, Debug)]
pub struct FinRegData {
    pub cleanup: Value,
    /// Registrations whose targets have not been cleared.
    pub cells: Vec<FinalizationCell>,
    /// Cleared registrations awaiting callback delivery. Keeping these in
    /// a separate stack makes cleanup linear even when many live cells
    /// remain registered.
    pub cleared: Vec<FinalizationCell>,
    pub cleanup_queued: bool,
}

/// Payload of `HeapObj::Combinator`, boxed out of the enum (see the variant).
#[derive(Clone, Debug)]
pub struct CombinatorData {
    pub kind: CombKind,
    pub results: Vec<Value>,
    pub remaining: u32,
    pub result: u32,
    pub settled: Vec<bool>,
    pub cap_resolve: Value,
    pub cap_reject: Value,
    pub keys: Vec<String>,
}

/// B185: the GC FREE COURIER — a single background thread that performs the
/// DROP of dead heap payloads collected by the sweep, so the allocator's
/// free-side work (which the hardened `mimalloc` secure mode makes
/// deliberately expensive) runs off the mutator's critical path. This is the
/// same division V8 uses (main-thread marking, helper-thread sweeping),
/// scoped to the payload drop only: every index/generation/remset bookkeeping
/// step stays on the mutator, and only variants proven `Send` by
/// construction ship (plain owned data — `Arc` plan handles decrement
/// atomically by design). Anything else drops inline exactly as before.
///
/// One thread per PROCESS (VM-agnostic: batches carry no VM references),
/// spawned lazily on the first batch; a send failure falls back to an inline
/// drop, so the courier can never lose or delay a free unboundedly.
///
/// B210: shipping is SIZE-GATED per item. The B194/B196 recycle pools now
/// intercept the object/array death mass the courier was built for, leaving
/// mostly small-string batches — and for those, a cross-thread free lands on
/// mimalloc-secure's thread-delayed lists that the MUTATOR reclaims in its
/// own allocation path anyway, so shipping them is pure overhead on top of
/// the per-flush fixed costs (batch build, an mpsc node alloc + thread wake):
/// the 21-rep latch matrix priced ship-everything at +6.1% react / +3.9%
/// router / +2.8% stable / +1.8% megamorphic vs fully-off, while the
/// retained rows with BULK payloads still want the off-thread drop
/// (markdown-render +5.7% [+1.9,+10.0] when the courier is disabled
/// outright, at 0.94x parity headroom). So: only payloads whose buffer
/// capacity clears `COURIER_MIN_BYTES` ship; everything smaller drops inline
/// on the mutator, exactly as if the courier were off. `ZIPP_NO_COURIER_GATE=1`
/// restores ship-everything (the B185 behaviour);
/// `ZIPP_NO_GC_COURIER=1` still forces fully-inline drops.
mod gc_courier {
    use std::sync::mpsc;
    use std::sync::OnceLock;

    /// The payloads the courier may drop off-thread. Each variant is plain
    /// owned data; adding one here is a `Send` proof obligation the spawn
    /// below makes the compiler check.
    #[allow(dead_code)] // the fields exist to OWN payloads across the send;
                        // the courier's entire job is dropping them unread.
    pub(super) enum Item {
        Obj(Box<super::ObjMap>),
        Str(super::JsStr),
        Arr(Vec<super::Value>),
        MapKv(Vec<super::Value>, Vec<super::Value>),
        SetV(Vec<super::Value>),
    }

    #[cfg(feature = "meter-only")]
    #[inline(always)]
    const fn enabled() -> bool {
        false
    }

    env_off_switch! {
        #[cfg(not(feature = "meter-only"))]
        fn enabled() = "ZIPP_NO_GC_COURIER"
    }

    /// B210: buffer capacity a payload must clear to be worth an off-thread
    /// free (see the module doc — below it, the mutator reclaims the
    /// thread-delayed free itself and shipping is pure overhead).
    pub(super) const COURIER_MIN_BYTES: usize = 4096;

    /// The per-item shipping floor in effect: `COURIER_MIN_BYTES`, or 0 when
    /// `ZIPP_NO_COURIER_GATE=1` restores B185's ship-everything.
    pub(super) fn min_ship_bytes() -> usize {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static STATE: AtomicUsize = AtomicUsize::new(usize::MAX);
        match STATE.load(Ordering::Relaxed) {
            usize::MAX => {
                let v = if crate::env_var_os("ZIPP_NO_COURIER_GATE").is_some() {
                    0
                } else {
                    COURIER_MIN_BYTES
                };
                STATE.store(v, Ordering::Relaxed);
                v
            }
            v => v,
        }
    }

    fn sender() -> Option<&'static mpsc::Sender<Vec<Item>>> {
        if !enabled() {
            return None;
        }
        static TX: OnceLock<Option<mpsc::Sender<Vec<Item>>>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Vec<Item>>();
            std::thread::Builder::new()
                .name("zipp-gc-courier".into())
                .spawn(move || {
                    while let Ok(batch) = rx.recv() {
                        drop(batch);
                        IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::Release);
                    }
                })
                .ok()
                .map(|_| tx)
        })
        .as_ref()
    }

    /// Ship a sweep's batch; on any failure the batch drops HERE (inline),
    /// which is exactly the pre-courier behavior.
    pub(super) fn ship(batch: Vec<Item>) {
        if let Some(tx) = sender() {
            IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::Release);
            if tx.send(batch).is_err() {
                // The batch came back in the error and has dropped here.
                IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Batches shipped and not yet dropped, over the process. While it is not
    /// zero the allocator still holds memory a sweep has given up, so a
    /// reading of what is outstanding is not yet the level a collection left.
    static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[inline]
    pub(super) fn in_flight() -> bool {
        IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) != 0
    }

    /// Whether batches are worth BUILDING at all (the latch only). The
    /// courier thread itself spawns lazily inside `ship` — B210 measured the
    /// merely-registered idle thread costing ~3.7% on async-promise-chain
    /// (mimalloc-secure's cross-thread bookkeeping scales with registered
    /// threads), so a run that never ships must never spawn it.
    #[cfg(feature = "meter-only")]
    #[inline(always)]
    pub(super) const fn active() -> bool {
        false
    }

    #[cfg(not(feature = "meter-only"))]
    pub(super) fn active() -> bool {
        enabled()
    }
}

/// B212: one const+int concat memo entry (see `Heap::concat_memo`).
#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ConcatMemoEntry {
    pub(crate) left_idx: u32,
    pub(crate) left_ver: u32,
    pub(crate) int: i32,
    pub(crate) res_idx: u32,
    pub(crate) res_ver: u32,
}

/// B253: one weak `frozen-left + pinned-ASCII-suffix` concat memo entry.
/// The pinned RHS needs no version: slots 0..127 are permanent immutable
/// single-byte strings. The left and result retain B212's full ABA defence.
#[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct ConcatSuffixMemoEntry {
    left_idx: u32,
    left_ver: u32,
    right_idx: u32,
    res_idx: u32,
    res_ver: u32,
}

/// A B253 suffix result must leave enough of B212's flat window for every
/// possible following i32. B253 adds exactly one pinned ASCII unit, so the
/// maximum eligible head is derived from the shared B212 threshold and the
/// longest i32 spelling rather than duplicating either number. Longer B212
/// results remain frozen for their own memo but cannot seed the bridge:
/// freezing the bridge result there would replace the next chain link's
/// in-place int append with a rope allocation.
#[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
const CONCAT_SUFFIX_MEMO_MAX_LEFT_UNITS: usize =
    crate::vm::SMALL_CONCAT_FLAT_UNITS - 1 - "-2147483648".len();

#[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
impl ConcatSuffixMemoEntry {
    const EMPTY: ConcatSuffixMemoEntry = ConcatSuffixMemoEntry {
        left_idx: u32::MAX,
        left_ver: 0,
        right_idx: 0,
        res_idx: 0,
        res_ver: 0,
    };
}

#[cfg(not(feature = "safe-sandbox"))]
impl ConcatMemoEntry {
    const EMPTY: ConcatMemoEntry = ConcatMemoEntry {
        left_idx: u32::MAX,
        left_ver: 0,
        int: 0,
        res_idx: 0,
        res_ver: 0,
    };
}

/// B212: the memo's direct-map slot for a (left, int) key.
#[cfg(not(feature = "safe-sandbox"))]
#[inline]
fn concat_memo_slot(li: u32, n: i32) -> usize {
    ((li ^ (n as u32).wrapping_mul(0x9E37_79B1)) as usize) & (CONCAT_MEMO_SLOTS - 1)
}

/// B253: direct-map slot for a (frozen left, pinned one-byte RHS) key.
#[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
#[inline]
fn concat_suffix_memo_slot(li: u32, ri: u32) -> usize {
    ((li ^ ri.wrapping_mul(0x85EB_CA6B)) as usize) & (CONCAT_SUFFIX_MEMO_SLOTS - 1)
}

/// B220: caps on the recycled key-buffer pool.
#[cfg(not(feature = "safe-sandbox"))]
const KEY_POOL_MAX: usize = 16384;
#[cfg(not(feature = "safe-sandbox"))]
const KEY_POOL_MAX_CAP: usize = 64;

env_off_switch! {
    /// B220 latch: `ZIPP_NO_KEY_POOL=1` mallocs a fresh key String per append and
    /// drops dying keys (the pricing comparator).
    #[cfg(not(feature = "safe-sandbox"))]
    fn key_pool_enabled() = "ZIPP_NO_KEY_POOL"
}

env_off_switch! {
    /// B239 latch: `ZIPP_NO_SHELL_REFIT=1` builds a fresh `ObjMap` and assigns it
    /// over the pooled shell, as before.
    #[cfg(not(feature = "safe-sandbox"))]
    fn shell_refit_enabled() = "ZIPP_NO_SHELL_REFIT"
}

env_off_switch! {
    /// B238 latch: `ZIPP_NO_SETTLED_ALLOC=1` makes the finalize path settle its
    /// mirror through `refresh_mirror` again, as before.
    fn settled_alloc_enabled() = "ZIPP_NO_SETTLED_ALLOC"
}

/// B257 latch: `ZIPP_NO_THIN_ALLOC=1` disables the thin literal-allocation
/// paths — the finalize helper's direct window copy and read-range check,
/// the known-variant slot writes for objects/arrays/functions/closures and
/// the plain `MakeFunc` lane. This is a semantic fallback through the general
/// allocation paths, not a byte-identical B256 binary: the shared wrappers
/// and Heap field remain. Use an actual B256 executable to measure net cost.
/// Latched on first use; codegen reads it at emit time and the heap folds it
/// into [`Heap::thin_alloc`] at construction.
#[allow(dead_code)] // the sandbox build folds it away
pub(crate) fn thin_alloc_enabled() -> bool {
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_THIN_ALLOC").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// B257: the construction-time fold behind [`Heap::thin_alloc`] — true only
/// when every relevant allocation-mode latch is at its default. The thin
/// paths can therefore omit those probes, including the static-key telemetry
/// loads via their explicit no-stats constructors; any non-default
/// configuration takes the general, latch-reading code.
#[cfg(not(feature = "safe-sandbox"))]
fn thin_alloc_default() -> bool {
    thin_alloc_enabled()
        && val_slab_enabled()
        && shell_refit_enabled()
        && settled_alloc_enabled()
        && !static_key_stats::enabled()
}

/// The sandbox build has no unsafe fast paths to fold.
#[cfg(feature = "safe-sandbox")]
fn thin_alloc_default() -> bool {
    false
}

env_off_switch! {
    /// B258 latch: `ZIPP_NO_SHELL_CELL=1` makes a pool-bound shell return its
    /// slab cell at death (the B187 form) instead of carrying the cell into the
    /// recycle pool for the next same-class literal to fill in place. Latched on
    /// first use; the heap folds it into [`Heap::shell_cell`] at construction.
    #[cfg(not(feature = "safe-sandbox"))]
    fn shell_cell_enabled() = "ZIPP_NO_SHELL_CELL"
}

/// B258: the construction-time fold behind [`Heap::shell_cell`]. The thin
/// birth path is the only pool consumer that REUSES an attached cell, so the
/// retention is enabled only in the thin configuration; every other
/// configuration keeps the return-at-death form exactly.
#[cfg(not(feature = "safe-sandbox"))]
fn shell_cell_default() -> bool {
    shell_cell_enabled() && thin_alloc_default()
}

/// B212: memo size — 2048 entries x 20B = 40KB, charged in `resident_bytes`.
#[cfg(not(feature = "safe-sandbox"))]
const CONCAT_MEMO_SLOTS: usize = 2048;

/// B253: 256 x 20B = 5KB, allocated only after the first eligible miss.
#[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
const CONCAT_SUFFIX_MEMO_SLOTS: usize = 256;

env_off_switch! {
    /// B212 latch: `ZIPP_NO_CONCAT_MEMO=1` disables the memo (every lookup
    /// misses, every insert is skipped, no string is ever frozen).
    #[cfg(not(feature = "safe-sandbox"))]
    fn concat_memo_enabled() = "ZIPP_NO_CONCAT_MEMO"
}

env_off_switch! {
    /// B253 pricing switch. This leaves B212's const+int memo enabled so the
    /// same binary isolates only the stable-suffix bridge between two int memos.
    /// The JIT emitters consult it too, so disabling the bridge also removes its
    /// next-leaf tag proof from generated code.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    fn concat_suffix_memo_enabled() = "ZIPP_NO_CONCAT_SUFFIX_MEMO"
}

#[cfg(all(feature = "safe-sandbox", feature = "jit", target_arch = "x86_64"))]
#[inline]
pub(crate) fn concat_suffix_memo_enabled() -> bool {
    false
}

/// B210: the per-sweep small-payload mass at or above which the NEXT sweep
/// runs in BULK regime (ship every shippable payload). Calibrated from the
/// oracle: markdown-render's teardown waves carry ~2.5MB of small strings per
/// sweep (shipping pays, +5.7%), while react/router/async steady states run
/// ~100-240KB per sweep (shipping costs, -3.6..-4.7%). 1MB splits the two
/// regimes with an order of magnitude on either side.
const COURIER_BULK_SWEEP_BYTES: usize = 1 << 20;

/// B195: one heap slot's hot mirror record — the settled shape, the callee
/// fid, and the `vals` base — sized and laid out for the JIT's
/// `base + idx*16` addressing. `#[repr(C)]` pins the field offsets the
/// `host_api` asserts check.
#[cfg(feature = "jit")]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HotMirror {
    pub(crate) shape: u32,
    pub(crate) fid: u32,
    pub(crate) vals: u64,
}

#[cfg(feature = "jit")]
impl HotMirror {
    /// The cleared record: unmatchable shape (`DICT`), no callee, null vals.
    pub(crate) const CLEAR: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_NONE,
        vals: 0,
    };

    /// A non-empty string record: `DICT` shape, `FID_MIRROR_STR` sentinel.
    pub(crate) const STR: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_STR,
        vals: 0,
    };

    pub(crate) const MAP: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_MAP,
        vals: 0,
    };

    pub(crate) const SET: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_SET,
        vals: 0,
    };

    pub(crate) const WEAKMAP: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_WEAKMAP,
        vals: 0,
    };

    pub(crate) const WEAKSET: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_WEAKSET,
        vals: 0,
    };

    pub(crate) const REGEXP: HotMirror = HotMirror {
        shape: crate::shape::DICT,
        fid: FID_MIRROR_REGEXP,
        vals: 0,
    };
}

#[cfg(feature = "jit")]
type HotMirrorHint = Option<HotMirror>;
#[cfg(not(feature = "jit"))]
type HotMirrorHint = ();

#[cfg(feature = "jit")]
#[inline(always)]
fn no_hot_mirror() -> HotMirrorHint {
    None
}

/// The hint for an occupant whose hot mirror is CLEAR (see `Heap::alloc`).
#[cfg(feature = "jit")]
#[inline(always)]
fn clear_hot_mirror() -> HotMirrorHint {
    Some(HotMirror::CLEAR)
}

#[cfg(feature = "jit")]
#[inline(always)]
fn str_hot_mirror() -> HotMirrorHint {
    Some(HotMirror::STR)
}

#[cfg(feature = "jit")]
#[inline(always)]
fn kind_hot_mirror(m: HotMirror) -> HotMirrorHint {
    Some(m)
}

#[cfg(not(feature = "jit"))]
#[inline(always)]
fn clear_hot_mirror() -> HotMirrorHint {}

#[cfg(not(feature = "jit"))]
#[inline(always)]
fn str_hot_mirror() -> HotMirrorHint {}

#[cfg(not(feature = "jit"))]
#[inline(always)]
fn no_hot_mirror() -> HotMirrorHint {}

#[cfg(feature = "jit")]
#[inline(always)]
fn object_hot_mirror(map: &ObjMap, shape: u32) -> HotMirrorHint {
    Some(HotMirror {
        shape,
        fid: object_mirror_fid(map),
        vals: map.vals.as_ptr() as u64,
    })
}

/// An object's fid-mirror word: [`FID_MIRROR_CTOR`] for a built-in
/// constructor's map, its class's mark for a class instance
/// (`class_mirror_fid`), else [`FID_MIRROR_NONE`].
#[cfg(feature = "jit")]
#[inline(always)]
fn object_mirror_fid(map: &ObjMap) -> u32 {
    if map.is_ctor || map.is_dict_pinned() {
        FID_MIRROR_CTOR
    } else if let Some(class) = map.class {
        // A heap index is far below 2^31 (`class_mirror_fid`'s bound, which
        // the lane's planner checks), so the mark is the bit alone.
        FID_MIRROR_CLASS | class
    } else {
        FID_MIRROR_NONE
    }
}

#[cfg(not(feature = "jit"))]
#[inline(always)]
fn object_hot_mirror(_map: &ObjMap, _shape: u32) -> HotMirrorHint {}

#[derive(Clone, Debug)]
/// One registration in a `FinalizationRegistry`. `target` and `token` are weak
/// edges; `held` is strong while the registry remains reachable. A cleared
/// target is represented by `undefined` until its cleanup job consumes the
/// record, which lets `unregister` cancel an already-cleared registration.
pub(crate) struct FinalizationCell {
    pub(crate) target: Value,
    pub(crate) held: Value,
    pub(crate) token: Value,
}

/// A `TextEncoder` or `TextDecoder` (`vm/text_codec.rs`). An encoder has no
/// state; a decoder has its encoding, its flags and, while it streams, the
/// bytes of a sequence the next chunk may complete.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextCodec {
    pub decoder: bool,
    /// 0 UTF-8, 1 UTF-16LE, 2 UTF-16BE.
    pub encoding: u8,
    pub fatal: bool,
    pub ignore_bom: bool,
    /// The stream's first code point has gone by (a BOM is only skipped
    /// before it).
    pub bom_seen: bool,
    pub pending_len: u8,
    pub pending: [u8; 4],
}

/// A BigInt beyond i128 as [`HeapObj::BigIntBig`] holds it: in the slot
/// natively (one allocation fewer per value), behind a `Box` in the
/// meter-only (browser) builds, where the inline form grew the module.
/// `NumBig::clone(b)` and `.into()` serve both.
#[cfg(not(feature = "meter-only"))]
pub type BigIntCell = num_bigint::BigInt;
/// See the native definition.
#[cfg(feature = "meter-only")]
pub type BigIntCell = Box<num_bigint::BigInt>;

/// A heap-allocated object.
#[derive(Clone, Debug)]
pub enum HeapObj {
    /// An owned, contiguous JS string (with cached length / ASCII metadata).
    Str(JsStr),
    /// A lazily-concatenated string ("rope" / cons-string, as in V8). `left` and
    /// `right` are heap indices of string-like objects (flat `Str` or nested
    /// `Cons`); `len` is the total character count, so `.length` is O(1) without
    /// materializing. `+` builds one in O(1) instead of copying both operands;
    /// it is flattened to a contiguous `Str` in place on first content access
    /// (indexing, methods, comparison). JS strings are immutable here
    /// (`set_index` no-ops on them), so the structural sharing is sound.
    Cons { left: u32, right: u32, len: usize },
    /// A plain function: index into `Program::functions`. No captured state.
    Func(u32),
    /// A closure: a function id plus captured upvalue cells (indices of `Cell`
    /// heap objects). Captured variables are boxed into cells so mutation is
    /// shared between the closure and its defining scope. `this_val` is the
    /// lexically-captured `this` for an ARROW function (its proto has
    /// `lexical_this`); it is `UNDEFINED` and unused for ordinary closures.
    Closure {
        func: u32,
        upvalues: Upvals,
        this_val: Value,
    },
    /// A boxed mutable variable cell (an upvalue's storage).
    /// B201: payload-free MARKER — the authoritative value lives in the
    /// heap's `cell_vals_mirror` (one write-through store, no enum-layout
    /// dependence, which is what lets Tier-C emit cell reads AND writes
    /// inline). Cells are born only through [`Heap::alloc_cell`].
    Cell,
    /// A sloppy direct eval's DYNAMIC variable environment for a FUNCTION
    /// context: name -> value bindings the eval's var/function declarations
    /// created in the caller activation (spec: the caller's varEnv). Reached
    /// via Frame.eval_scope / the closure_eval_scope stamps.
    EvalScope(std::collections::HashMap<String, Value>),
    /// A bound function (`fn.bind(thisArg, ...boundArgs)`): calling it invokes
    /// `target` with `this` fixed to `this` and `args` prepended to the call args.
    Bound {
        target: Value,
        this: Value,
        args: Vec<Value>,
    },
    /// A ShadowRealm WrappedFunction exotic: a fresh wrapper created each time
    /// a callable crosses the realm boundary. Calling it wraps the arguments,
    /// calls `target` with `this` = undefined, and wraps the result; any abrupt
    /// target completion surfaces as a caller-realm TypeError. `name`/`length`
    /// are the CopyNameAndLength snapshot taken at wrap time.
    Wrapped {
        target: Value,
        name: String,
        length: f64,
    },
    /// A built-in (native) function value, identified by a small id (see the
    /// `native` ids in vm.rs). Callable as a first-class value — this is what backs
    /// `Object.defineProperty`, `Array.isArray`, `Object.prototype.hasOwnProperty`,
    /// `Function.prototype.call`, etc. when accessed as values (not just called).
    Native(u16),
    /// A built-in function that CARRIES STATE: a native id plus the `Value`s it
    /// closes over (`Vm::call_native_closure` receives both).
    ///
    /// `Native` is a bare id, so every stateful builtin this engine has needed so
    /// far became its OWN `HeapObj` variant (`BoundResolver`, `CombinatorResolver`)
    /// — each costing ~18 arms across typeof / IsCallable / ToPrimitive /
    /// Object.prototype.toString / property access / GC trace / three call-dispatch
    /// fast paths. This is the general form: a new stateful builtin now costs one
    /// arm of `call_native_closure` and nothing else. Introduced for the decorator
    /// context's `addInitializer` and `access.{has,get,set}`, which are per-element
    /// closures over the class value, the element name and its kind.
    ///
    /// `name`/`length` are the CreateBuiltinFunction values (the spec names these
    /// closures — "addInitializer", "get", "set", "has"), since a state-carrying
    /// native has no entry in the static `native::static_name_length` table.
    NativeClosure {
        id: u16,
        state: Vec<Value>,
        name: &'static str,
        length: u8,
    },
    /// A dense array.
    Array(Vec<Value>),
    /// A plain object.
    Object(Box<ObjMap>),
    /// A JS Promise. `result` holds the fulfillment value / rejection reason
    /// (undefined while Pending); `reactions` are the subscriptions registered
    /// while Pending (drained as microtasks on settle). `handled` tracks whether
    /// a rejection handler was attached (for optional unhandled-rejection report).
    ///
    /// One list, not two: both handlers of a subscription are registered
    /// together and settlement picks the matching one, so splitting them across
    /// two `Vec`s bought nothing and cost two allocations per `.then`.
    Promise {
        state: PromiseState,
        result: Value,
        reactions: Reactions,
        handled: bool,
    },
    /// A native `resolve`/`reject` function bound to a promise — the pair handed
    /// to a `new Promise(executor)`. Calling it settles `promise`. `pair` is the
    /// CreateResolvingFunctions [[AlreadyResolved]] record id shared by the
    /// resolve+reject of one pair (0 = untracked): the FIRST call through either
    /// function consumes it and every later call is a spec no-op — even while the
    /// promise is still Pending because the first resolve deferred to a thenable
    /// job (see `Vm::resolver_pair_fire`).
    BoundResolver {
        promise: u32,
        is_reject: bool,
        pair: u32,
    },
    /// A `Date`: milliseconds since the Unix epoch (NaN = Invalid Date). The
    /// engine treats all component getters/setters as UTC (a documented
    /// simplification — node uses the host time zone for the non-UTC ones).
    Date(f64),
    /// Shared state for a Promise combinator (`all`/`allSettled`/`race`/`any`).
    /// `results` collects per-input outcomes (sized to the input count);
    /// `remaining` counts inputs still outstanding; `result` is the combinator's
    /// own promise (settled when the combinator's condition is met). `settled`
    /// is the per-index [[AlreadyCalled]] guard: a misbehaving thenable that calls
    /// a resolve/reject element more than once is ignored after the first.
    /// `cap_resolve`/`cap_reject` are the result capability's [[Resolve]]/[[Reject]]
    /// functions: the combinator settles its result THROUGH them (per spec), so a
    /// custom `this`-constructor's executor-provided functions are observably
    /// invoked. On the native path they are `BoundResolver`s bound to `result`, so
    /// calling them is identical to `self.resolve/reject(result, …)`.
    /// BOXED. Eight fields including three `Vec`s made this ~104 bytes, which —
    /// with `ObjMap` — set `HeapObj`'s size for EVERY heap slot. MEASURED: 64
    /// bytes of pure padding on `HeapObj` costs 7.9% across the suite.
    Combinator(Box<CombinatorData>),
    /// A native resolve/reject element for a combinator: performs one combinator
    /// step (`is_reject` selects fulfill vs reject when CALLED directly by a custom
    /// thenable; via the native reaction the kind comes from the reaction list).
    CombinatorResolver {
        combinator: u32,
        index: u32,
        is_reject: bool,
    },
    /// A suspended generator (`function*`), boxed ([`GeneratorData`]): its 72
    /// bytes made every heap slot 80.
    Generator(Box<GeneratorData>),
    /// An `async function*` activation — see [`AsyncGenState`]. Its `.next()`
    /// returns a Promise; the body may both `yield` and `await`.
    AsyncGenerator(Box<AsyncGenState>),
    /// A suspended `async function` activation — like Generator (detached window
    /// resumed at each `await`) but it also owns its `result` Promise's heap index
    /// and PRESERVES `try` handlers across an await (so `try { await p } catch`
    /// works). `handlers` are (catch_target, catch_reg) pairs.
    AsyncState(Box<AsyncStateData>),
    /// A JS `Map`: insertion-ordered (key, value) entries with SameValueZero key
    /// equality. Parallel `keys`/`vals` Vecs (small Maps dominate; linear scan).
    Map { keys: Vec<Value>, vals: Vec<Value> },
    /// A JS `Set`: insertion-ordered unique values (SameValueZero equality).
    Set(Vec<Value>),
    /// A JS `WeakMap`: keys are weak and values are ephemeron edges, marked only
    /// when their corresponding key is otherwise live. There is no iteration or
    /// size (and the distinct type provides the [[WeakMapData]] brand).
    WeakMap { keys: Vec<Value>, vals: Vec<Value> },
    /// A JS `WeakSet`: weakly-held values, with no iteration or size.
    WeakSet(Vec<Value>),
    /// A JS `WeakRef`. `undefined` records a target cleared by GC.
    WeakRef(Value),
    /// A `TextEncoder` or `TextDecoder`.
    TextCodec(TextCodec),
    /// A JS `FinalizationRegistry`, boxed ([`FinRegData`]): its 64 bytes made
    /// every heap slot 80.
    FinalizationRegistry(Box<FinRegData>),
    /// A boxed primitive wrapper (`new String(x)`/`new Number(x)`/`new Boolean(x)`,
    /// or `Object(primitive)`). `kind` 0=String/1=Number/2=Boolean; `value` is the
    /// wrapped primitive ([[PrimitiveValue]]). `typeof` is "object"; valueOf returns
    /// the value; the kind's prototype provides the methods.
    Boxed { kind: u8, value: Value },
    /// A JS `RegExp` ([`RegExpData`]): its shared core and its `lastIndex`,
    /// 16 bytes, in the slot. (Boxed while the core's parts were its own: 64
    /// bytes, which made every heap slot 80.)
    RegExp(RegExpData),
    /// A JS `ArrayBuffer` — a raw byte buffer backing TypedArrays/DataViews.
    /// `detached` is set by transfer (we never detach via GC); `data` is the bytes
    /// ([`AbData`]: per-VM `Local` for ArrayBuffers, `Shared` for SharedArrayBuffers).
    ArrayBuffer { data: AbData, detached: bool },
    /// A JS TypedArray view (`Int8Array`, `Float64Array`, …). `kind` indexes the
    /// element type (see `vm::native::TA_KINDS`); `buffer` is the backing
    /// `ArrayBuffer`'s heap index; `byte_offset`/`length` (in elements) frame the view.
    TypedArray {
        buffer: u32,
        kind: u8,
        byte_offset: usize,
        length: usize,
    },
    /// A JS `DataView` over an ArrayBuffer (`buffer` heap index, byte window).
    /// `pristine_version` is the heap-slot version captured after installing the
    /// default `%DataView.prototype%`. Equality with the live slot version proves
    /// that no own named property or custom prototype has ever been installed;
    /// non-default construction stamps then bumps the live version so it fails
    /// closed. Keep the two `u32`s together so this variant remains 24 bytes.
    DataView {
        buffer: u32,
        pristine_version: u32,
        byte_offset: usize,
        byte_length: usize,
    },
    /// A JS `Proxy`: property/call operations route through `handler`'s traps (or
    /// fall through to `target`). `revoked` cuts it off (every op then throws).
    Proxy {
        target: Value,
        handler: Value,
        revoked: bool,
    },
    /// A `Temporal.*` value. `kind` selects the type (0=Duration, 1=PlainDate,
    /// 2=PlainTime, 3=PlainDateTime, …); `fields` holds its integer slots in a
    /// per-kind layout (Duration: y,mo,w,d,h,mi,s,ms,us,ns; PlainDate: isoY,isoM,isoD).
    Temporal { kind: u8, fields: Vec<i64> },
    /// An `Intl.*` instance. `kind` selects the service (0=NumberFormat,
    /// 1=DateTimeFormat, 2=Collator, 3=PluralRules, 4=ListFormat,
    /// 5=RelativeTimeFormat, 6=Segmenter, 7=Locale, 8=DisplayNames,
    /// 9=DurationFormat). `resolved` is the heap index of an Object holding the
    /// instance's resolved options (insertion-ordered, so resolvedOptions() can
    /// clone it directly); for Locale it also holds the parsed language/region/…
    /// subtags read back by the prototype getters. `typeof` is "object".
    Intl { kind: u8, resolved: u32 },
    /// A JS `BigInt` primitive in the FAST representation: any value that fits
    /// `i128` (virtually all real arithmetic). Compared by VALUE (`1n === 1n`),
    /// not identity; `typeof` is "bigint".
    BigInt(i128),
    /// A JS `BigInt` primitive OUTSIDE i128 range (arbitrary precision via
    /// `num_bigint`). CANONICAL-FORM INVARIANT: a `BigIntBig` NEVER holds an
    /// i128-representable value — `Vm::make_bigint_val`/`BigVal::from_num`
    /// (vm/bigint.rs) demote on construction, so equality/ordering between the
    /// two variants never has to cross-compare (a `BigInt` and a `BigIntBig`
    /// are always unequal). Holds no heap references (GC trace is a no-op).
    BigIntBig(BigIntCell),
    /// A JS `Symbol` primitive. Identity is the heap index (so `===` and use as a
    /// property key dedupe correctly). `desc` is the description (a string Value or
    /// UNDEFINED). `prop_key` is the internal string under which the symbol is
    /// stored as an object property — `"@@iterator"` etc. for the well-known
    /// symbols (matching the engine's existing iterator-key convention) and
    /// `"@@sym:N"` for user symbols. `typeof` is "symbol".
    Symbol { desc: Value, prop_key: String },
    /// A built-in iterator (Array/Map/Set `entries()`/`keys()`/`values()` and the
    /// default `@@iterator`). A snapshot of the values to yield plus a cursor;
    /// `proto` is its prototype heap index (%ArrayIteratorPrototype% etc., distinct
    /// per collection). `.next()` yields `items[index]` then advances. When `live`
    /// is `Some((coll, kind))` it is a LIVE Map/Set iterator that steps the backing
    /// collection `coll` at `index` (skipping tombstoned/HOLE slots) instead of the
    /// `items` snapshot, so a delete/add after the iterator is created is observed
    /// (`kind`: 0 = keys, 1 = values, 2 = entries `[k, v]`).
    Iterator {
        items: Vec<Value>,
        index: usize,
        proto: u32,
        live: Option<(u32, u8)>,
    },
    /// A lazy Iterator Helper, boxed ([`IterHelperData`]): its 56 bytes would
    /// set every heap slot's size once `BigInt`'s 16-byte alignment stops
    /// rounding the enum up to 64.
    IterHelper(Box<IterHelperData>),
    /// A class value (`class C {…}`). Fields live in the boxed [`ClassData`]:
    /// `ctor` is the func id that runs instance field initializers then the user
    /// constructor (or `None`); `methods` maps each instance method name to its
    /// func id. `new C(args)` builds a plain object, links it to its class for
    /// method lookup, and runs the ctor with `this` = the new object.
    Class(Box<ClassData>),
    /// A Python dict's or set's storage (`vm::py_table`), held by the
    /// runtime's dict and set records.
    #[cfg(feature = "python")]
    PyTable(Box<crate::vm::py_table::PyTable>),
    /// A Python instance's attributes in layout mode
    /// (`vm::py_table::layout`): the values of the layout's keys, in order.
    #[cfg(feature = "python")]
    PyAttrs { layout: u32, vals: Vec<Value> },
}

impl HeapObj {
    /// [`HeapObj::resident_payload_bytes`] for an object about to be
    /// allocated, inline for the variants a program allocates by the million
    /// and the call for the rest. Every allocation sized its payload through
    /// that function's forty-arm match, out of line, for a figure that is
    /// zero for most of what is allocated (a rope, a cell, a function, a
    /// resolver, a promise with no reactions yet). Equal to it for every
    /// object; a test holds the two together.
    #[inline(always)]
    fn birth_payload_bytes(&self) -> usize {
        match self {
            HeapObj::Cons { .. }
            | HeapObj::Func(_)
            | HeapObj::Cell
            | HeapObj::Native(_)
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. }
            | HeapObj::Date(_)
            | HeapObj::Boxed { .. }
            | HeapObj::BigInt(_)
            | HeapObj::WeakRef(_)
            | HeapObj::TextCodec(_) => 0,
            HeapObj::Str(s) => s.byte_capacity().saturating_add(s.marks_bytes()),
            HeapObj::Array(items) => vec_capacity_bytes(items),
            HeapObj::Closure { upvalues, .. } => upvalues.heap_capacity_bytes(),
            HeapObj::Promise { reactions, .. } => match reactions {
                Reactions::Many(v) => vec_capacity_bytes(v),
                _ => 0,
            },
            // Every `new C()` and object literal: three capacity reads, not
            // the out-of-line forty-arm match.
            HeapObj::Object(map) => std::mem::size_of::<ObjMap>().saturating_add(map.resident_bytes()),
            _ => self.resident_payload_bytes(),
        }
    }

    /// Heap allocations owned directly by this slot. This deliberately uses
    /// capacities rather than lengths: shrinking a JS aggregate does not give
    /// its reserved address space back to the host allocator.
    fn resident_payload_bytes(&self) -> usize {
        match self {
            HeapObj::Str(s) => s.byte_capacity().saturating_add(s.marks_bytes()),
            HeapObj::Closure { upvalues, .. } => upvalues.heap_capacity_bytes(),
            HeapObj::EvalScope(bindings) => bindings
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, Value)>() * 2)
                .saturating_add(
                    bindings
                        .keys()
                        .fold(0usize, |n, key| n.saturating_add(key.capacity())),
                ),
            HeapObj::Bound { args, .. } => vec_capacity_bytes(args),
            HeapObj::Wrapped { name, .. } => name.capacity(),
            HeapObj::NativeClosure { state, .. } => vec_capacity_bytes(state),
            HeapObj::Array(items) => vec_capacity_bytes(items),
            HeapObj::Object(map) => {
                std::mem::size_of::<ObjMap>().saturating_add(map.resident_bytes())
            }
            HeapObj::Promise { reactions, .. } => match reactions {
                Reactions::Many(v) => vec_capacity_bytes(v),
                _ => 0,
            },
            HeapObj::Combinator(data) => {
                let mut n = std::mem::size_of::<CombinatorData>()
                    .saturating_add(vec_capacity_bytes(&data.results))
                    .saturating_add(vec_capacity_bytes(&data.settled))
                    .saturating_add(string_vec_payload(&data.keys));
                // Keep the fold visibly saturating when fields are extended.
                n = n.saturating_add(0);
                n
            }
            HeapObj::Generator(g) => std::mem::size_of::<GeneratorData>()
                .saturating_add(vec_capacity_bytes(&g.regs))
                .saturating_add(vec_capacity_bytes(&g.handlers)),
            HeapObj::AsyncGenerator(state) => std::mem::size_of::<AsyncGenState>()
                .saturating_add(vec_capacity_bytes(&state.regs))
                .saturating_add(vec_capacity_bytes(&state.handlers))
                .saturating_add(
                    state
                        .queue
                        .capacity()
                        .saturating_mul(std::mem::size_of::<AsyncGenRequest>()),
                ),
            HeapObj::AsyncState(state) => std::mem::size_of::<AsyncStateData>()
                .saturating_add(vec_capacity_bytes(&state.regs))
                .saturating_add(vec_capacity_bytes(&state.handlers)),
            HeapObj::Map { keys, vals } | HeapObj::WeakMap { keys, vals } => {
                vec_capacity_bytes(keys).saturating_add(vec_capacity_bytes(vals))
            }
            HeapObj::Set(values) | HeapObj::WeakSet(values) => vec_capacity_bytes(values),
            HeapObj::FinalizationRegistry(fr) => std::mem::size_of::<FinRegData>()
                .saturating_add(vec_capacity_bytes(&fr.cells))
                .saturating_add(vec_capacity_bytes(&fr.cleared)),
            HeapObj::RegExp(re) => {
                // Compiled programs (including the ASCII twin) are measured
                // through Regex::resident_bytes and Arc-deduplicated by the
                // VM audit. Keep the observable source/flag text charged here.
                re.source.len().saturating_add(re.flags.len())
            }
            HeapObj::ArrayBuffer { data, .. } => data.resident_bytes(),
            HeapObj::Temporal { fields, .. } => vec_capacity_bytes(fields),
            HeapObj::BigIntBig(value) => (value.bits() as usize)
                .div_ceil(8)
                .saturating_add(std::mem::size_of::<num_bigint::BigInt>()),
            HeapObj::Symbol { prop_key, .. } => prop_key.capacity(),
            HeapObj::Iterator { items, .. } => vec_capacity_bytes(items),
            #[cfg(feature = "python")]
            HeapObj::PyTable(t) => t.payload_bytes(),
            #[cfg(feature = "python")]
            HeapObj::PyAttrs { vals, .. } => vec_capacity_bytes(vals),
            HeapObj::Class(class) => {
                let mut n = std::mem::size_of::<ClassData>()
                    .saturating_add(class.name.capacity())
                    .saturating_add(class.source.len())
                    .saturating_add(named_value_vec_payload(&class.methods))
                    .saturating_add(named_value_vec_payload(&class.getters))
                    .saturating_add(named_value_vec_payload(&class.setters))
                    .saturating_add(string_vec_payload(&class.proto_order))
                    .saturating_add(class.statics.resident_bytes())
                    .saturating_add(named_value_vec_payload(&class.static_getters))
                    .saturating_add(named_value_vec_payload(&class.static_setters))
                    .saturating_add(vec_capacity_bytes(&class.computed_field_keys))
                    .saturating_add(vec_capacity_bytes(&class.ctor_upvalues))
                    .saturating_add(vec_capacity_bytes(&class.field_thunk_upvalues));
                if let Some(dec) = &class.dec {
                    n = n
                        .saturating_add(std::mem::size_of::<DecState>())
                        .saturating_add(vec_capacity_bytes(&dec.field_inits))
                        .saturating_add(
                            dec.field_inits
                                .iter()
                                .fold(0usize, |n, v| n.saturating_add(vec_capacity_bytes(v))),
                        )
                        .saturating_add(vec_capacity_bytes(&dec.elem_extra))
                        .saturating_add(
                            dec.elem_extra
                                .iter()
                                .fold(0usize, |n, v| n.saturating_add(vec_capacity_bytes(v))),
                        )
                        .saturating_add(vec_capacity_bytes(&dec.keys))
                        .saturating_add(vec_capacity_bytes(&dec.instance_extra))
                        .saturating_add(vec_capacity_bytes(&dec.static_extra))
                        .saturating_add(vec_capacity_bytes(&dec.class_extra));
                }
                n
            }
            _ => 0,
        }
    }
}

/// Heap index of the interned empty string. The 128 single-ASCII-char strings
/// occupy indices `0..128`; the empty string is `128`.
pub const INTERN_EMPTY: u32 = 128;
/// First/last slots of the immutable two-digit decimal table (`"00".."99"`).
/// These primitive strings are returned by `Pad2Concat` without allocation.
pub const INTERN_PAD2_START: u32 = INTERN_EMPTY + 1;
pub const INTERN_PAD2_COUNT: u32 = 100;
pub const INTERN_PAD2_END: u32 = INTERN_PAD2_START + INTERN_PAD2_COUNT - 1;
/// Permanent pinned slots beyond the single-character strings and the empty
/// string: the pad2 table. GC accounting treats them as OLD from birth rather
/// than as young allocation pressure. (Small BigInts need no table: they are
/// immediates, see value.rs.)
pub const INTERN_PREFIX_EXTRA: u32 = INTERN_PAD2_COUNT;
/// Last immutable engine-interned slot. In-place string builders must accept
/// only indices strictly above this boundary; unlike the single-character
/// prefix, the pad2 table contains multi-character `Str`s.
pub const INTERN_PINNED_END: u32 = INTERN_PAD2_END;

/// Bit positions inside [`HeapHot::jit_slow_flags`], packing the 7 rare JIT
/// slow-path guards into a single byte in the hot mirror cache line.
pub(crate) const JIT_SLOW_GC_REQUESTED: u8 = 1 << 0;
pub(crate) const JIT_SLOW_GC_STRESS: u8 = 1 << 1;
pub(crate) const JIT_SLOW_OBJ_REALM: u8 = 1 << 2;
pub(crate) const JIT_SLOW_EVAL_SCOPE: u8 = 1 << 3;
#[allow(dead_code)]
pub(crate) const JIT_SLOW_REALM_GLOBALS: u8 = 1 << 4;
#[allow(dead_code)]
pub(crate) const JIT_SLOW_TRUTHY_HEAP: u8 = 1 << 5;
#[allow(dead_code)]
pub(crate) const JIT_SLOW_DEFERRED_NS: u8 = 1 << 6;
/// Mask of the 5 call-gate flags (`GC_REQUESTED | GC_STRESS | OBJ_REALM | EVAL_SCOPE | REALM_GLOBALS`),
/// excluding `JIT_SLOW_TRUTHY_HEAP` (set by any non-interned empty string / `0n`) and `JIT_SLOW_DEFERRED_NS`.
#[allow(dead_code)]
pub(crate) const JIT_SLOW_CALL_MASK: u8 = JIT_SLOW_GC_REQUESTED
    | JIT_SLOW_GC_STRESS
    | JIT_SLOW_OBJ_REALM
    | JIT_SLOW_EVAL_SCOPE
    | JIT_SLOW_REALM_GLOBALS;
/// `%String.prototype%` has not been structurally mutated since VM setup and
/// `realm_global_objs` is empty (setup-time `str_proto_slot_ptrs` remain valid).
#[allow(dead_code)]
pub(crate) const STR_PROTO_SETUP_CLEAN: u8 = 1 << 0;
/// `Vm::str_proto_cca_slot_ptr` is non-null, points to the live own data slot
/// for `String.prototype.charCodeAt`, and `realm_global_objs` is empty.
#[allow(dead_code)]
pub(crate) const STR_PROTO_CCA_CLEAN: u8 = 1 << 1;

/// Cache-line-aligned hot JIT mirror bases, bounds, and rare-guard flags
/// (exactly 64 bytes = 1 cache line) so property reads, upvalue loads, array
/// reads, truthy checks, and allocation/call guards share one L1 cache line.
#[repr(C, align(64))]
#[allow(dead_code)]
pub(crate) struct HeapHot {
    pub(crate) hot_mirror_raw: u64,
    pub(crate) upvals_mirror_raw: u64,
    pub(crate) objs_raw: u64,
    pub(crate) arr_mirror_raw: u64,
    pub(crate) cell_vals_mirror_raw: u64,
    pub(crate) versions_raw: u64,
    pub(crate) hot_mirror_len: u32,
    pub(crate) arr_mirror_len: u32,
    pub(crate) htmldda_idx: u32,
    pub(crate) jit_slow_flags: u8,
    pub(crate) has_non_interned_falsy: u8,
    pub(crate) has_typed_array: u8,
    pub(crate) str_proto_flags: u8,
}

const _: () = assert!(core::mem::size_of::<HeapHot>() == 64);

impl HeapHot {
    const fn new() -> Self {
        Self {
            hot_mirror_raw: 0,
            upvals_mirror_raw: 0,
            objs_raw: 0,
            arr_mirror_raw: 0,
            cell_vals_mirror_raw: 0,
            versions_raw: 0,
            hot_mirror_len: 0,
            arr_mirror_len: 0,
            htmldda_idx: u32::MAX,
            jit_slow_flags: 0,
            has_non_interned_falsy: 0,
            has_typed_array: 0,
            str_proto_flags: 0,
        }
    }
}

pub struct Heap {
    /// Cache-line-co-located hot JIT mirror pointers, lengths, and slow flags.
    pub(crate) hot: HeapHot,
    objs: Vec<HeapObj>,
    /// Last reconciled live payload total and its monotonic peak. Per-slot
    /// charges let collection/reuse subtract the correct tracked size without
    /// confusing cumulative allocation churn with resident high-water.
    resident_payload_current: Cell<usize>,
    resident_payload_high_water: Cell<usize>,
    resident_payload_charged: Vec<Cell<usize>>,
    /// Whether the eager per-allocation payload charge runs. OFF for a
    /// trusted, un-instrumented run — the figure has no consumer there and the
    /// per-object sizing walk is a measurable tax on allocation-heavy code.
    /// The first `audit_resident_bytes` call (heap ceilings, `heap_bytes`
    /// reporting) flips it on and simultaneously backfills every live slot's
    /// charge, so reporting and enforcement never disagree once a consumer
    /// exists.
    payload_accounting: Cell<bool>,
    /// Per-object version, parallel to `objs` (one `u32` per heap object). Bumped
    /// whenever an object gains a NEW key (which may reallocate its `vals`). The
    /// JIT inline cache reads this (by heap index) to validate a cached
    /// `vals`-pointer: a matching version proves `vals` hasn't reallocated since
    /// the cache was filled. Allocated in lockstep with `objs` so indices align.
    ///
    /// The top bit ([`VERSION_GUARD`]) marks an object some cache entry
    /// guards as a prototype-chain member (`Heap::guard_version`): every
    /// step of such an object's version also moves [`Heap::chain_epoch`].
    versions: Vec<Cell<u32>>,
    /// Slots at the tables' tail that no allocation has taken yet
    /// (`grow_free_slots`): tombstones in every table, outside `len()`.
    spare: u32,
    /// Moves whenever the version of a [`VERSION_GUARD`]-marked object does
    /// (a key added, removed or redefined, its [[Prototype]] replaced, its
    /// slot freed or reused). A cache entry whose chain objects were all
    /// marked and whose versions matched when it recorded this value needs
    /// no per-object check while the value stands: one compare for a chain
    /// of any depth. Never 0, which entries hold for "not stamped".
    pub(crate) chain_epoch: u32,
    /// Heap index of `%String.prototype%` (or `u32::MAX` before VM setup),
    /// watched by `version_step` to clear `HeapHot::str_proto_flags`.
    str_proto_idx: u32,
    /// One-code-point strings handed out by [`Heap::cp_str`], direct-mapped by
    /// code point: (code point, slot, the slot's version when cached). A slot
    /// freed or reused since has another version, so a stale entry is seen
    /// and replaced; the cache roots nothing. Empty until first used.
    cp_strs: Vec<(u32, u32, u32)>,
    /// B244: one coarse invalidation epoch for emitted dense-Array snapshots.
    ///
    /// A native region may hold an Array's raw `Vec<Value>` base and length in
    /// a stack snapshot. After user code, equality with the region's cached
    /// epoch proves no live Array payload was mutably borrowed, structurally
    /// version-bumped, discarded, or recycled in the interim. Emitted code
    /// separately compares every pin's live binding Value with cached
    /// `obj_bits`; the two proofs together license the raw snapshot. The epoch
    /// deliberately does NOT promise that
    /// `jit_ta_snapshot` would make the same eligibility decision today:
    /// named-only sidecars (freeze/seal/SetRaw) do not affect dense indexed
    /// reads. Indexed overlays and virtual-length changes pass through an
    /// Array mutable borrow and therefore dirty the epoch.
    ///
    /// Saturation is fail-closed: `u64::MAX` is permanently dirty and emitted
    /// code never skips a refresh at that value. The field is absent from
    /// interpreter-only/safe-sandbox builds, where there is no raw Array pin
    /// to validate and no mutation-path tax to pay.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) array_snapshot_epoch: u64,
    /// SHAPE MIRROR, parallel to `objs`: the object's hidden class as of the
    /// last settling event, or [`crate::shape::DICT`] (0). The emitted
    /// shape-way probes (B178) guard on THIS word — `mirror == way.shape`
    /// licenses a direct `vals[slot]` read with no helper call — so its
    /// maintenance discipline is the soundness argument:
    ///
    ///  * `alloc`/`replace` REFRESH it from the live map (a fresh object's
    ///    settled shape; for the append-built literal paths the captured
    ///    shape is EMPTY, which no way can carry — an empty map has no
    ///    property to fill — so the entry is stale-but-unmatchable while the
    ///    literal is under construction).
    ///  * `bump_version` INVALIDATES it to 0 rather than refreshing: every
    ///    reachable-object shape change bumps the version (the documented IC
    ///    contract), and 0 is fail-safe regardless of whether a caller bumps
    ///    before or after mutating — a refresh here would capture the WRONG
    ///    side at a bump-first call site, and a shape-way hit has no second
    ///    guard to catch it.
    ///  * the JIT miss helper REPAIRS it to the live shape when it resolves
    ///    own data on a guardable map (strictly after any mutation settled).
    ///  * `free_slot` clears it; non-`Object` slots hold 0 forever, so a
    ///    string/array receiver can never match a way.
    /// B195: the three per-slot facts above and below live in ONE 16-byte
    /// record (`shape` @+0, `fid` @+4, `vals` @+8) so the guard that reads
    /// shape and then dereferences vals touches one cache line, and every
    /// alloc/free settles or clears them with one line of traffic instead
    /// of three parallel arrays. The JIT addresses it as
    /// `lea r, [base + idx*8]` then `[r + idx*8 (+off)]` — base + idx*16.
    /// The vals half: maintained by exactly the shape-mirror events; a
    /// shape-way hit dereferences it only AFTER the mirror-shape guard
    /// matched, which proves the entry was refreshed after the map's last
    /// version-bumping mutation (key adds are what reallocate `vals`).
    /// The fid half (B189): the slot's FuncProto id when it holds a plain
    /// `Func`/`Closure`, else [`FID_MIRROR_NONE`]. Unlike the shape it needs
    /// no invalidation discipline — a callable's proto id is immutable for
    /// the occupant's lifetime — so `bump_version` leaves it alone and only
    /// the settling refresh and `free_slot` maintain it.
    #[cfg(feature = "jit")]
    hot_mirror: Vec<HotMirror>,
    /// ARROW-`this` MIRROR (B189b), parallel to `objs`: a Closure occupant's
    /// captured `this_val` bits (UNDEFINED bits otherwise). Immutable per
    /// occupant like the fid — settling refresh + `free_slot` clear only.
    #[cfg(feature = "jit")]
    this_mirror: Vec<u64>,
    /// UPVALUE-BASE MIRROR (B189b), parallel to `objs`: a Closure occupant's
    /// `upvalues` base pointer (0 when none). The pointer is fixed at closure
    /// creation and the box never moves while live, so the same settling
    /// discipline as `fid_mirror` keeps it exact; the emitted call lane
    /// installs it as the activation's `upvals_raw`.
    #[cfg(feature = "jit")]
    upvals_mirror: Vec<u64>,
    /// ARRAY MIRROR, parallel to `objs`: a dense Array occupant's element
    /// base and length, `[base, len]`, or `[0, 0]`. Emitted Tier-C element
    /// reads (`a[i]`) bounds-check against it and load `base[i]` with no
    /// helper call, re-checking the hole tag per read. The discipline is the
    /// shape mirror's: every event that can move, resize or reinterpret the
    /// storage CLEARS the entry (the `get_mut` chokepoint, `bump_version`,
    /// `replace` and `free_slot`, the same sites that dirty
    /// `array_snapshot_epoch`), and only `jit_get_index`, having answered a
    /// read from the dense store with no side-table overlay and no mapped
    /// `arguments`, REPAIRS it. An in-place element overwrite moves nothing
    /// and needs no clear.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    arr_mirror: Vec<[u64; 2]>,
    /// CELL-VALUE MIRROR (B189), parallel to `objs`: a live copy of
    /// `HeapObj::Cell` payloads (UNDEFINED bits everywhere else), so the
    /// emitted Tier-C `UpvalGet` reads a captured variable in three loads
    /// instead of a helper round-trip. Soundness rests on every Cell-payload
    /// write flowing through this file's TWO write-through chokepoints
    /// (`cell_set`, and `cell_write_no_barrier` for the mapped-`arguments`
    /// aliasing path), with the settling events (alloc/replace via
    /// `refresh_mirror`) and `free_slot` covering occupancy changes. The mirror carries the
    /// UNINITIALIZED sentinel verbatim — the emitted TDZ check depends on it.
    cell_vals_mirror: Vec<u64>,
    /// One bit per slot holding an ATOM: a string whose text no other atom
    /// has, so two different atoms are never `===` and the compare needs no
    /// bytes (`collections::strict_eq`, `region_poly_eq`). The atoms are the
    /// single-ASCII-character strings and the empty string of the interned
    /// prefix, and each string literal's one shared representation
    /// (`Vm::resolve_const_slot`, which keeps it for the VM's life). Never a
    /// string built at run time, whatever its text. Grown on marking only;
    /// a slot past the end is not an atom. `free_slot` clears a dying
    /// string's bit, though no atom dies outside tests that drop the
    /// literal caches.
    atoms: Vec<u64>,
    /// `atoms`' base and length in words, for the emitted compare.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) atoms_raw: u64,
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) atoms_words: u64,
    #[cfg(feature = "jit")]
    pub(crate) this_mirror_raw: u64,
    /// Cached shape property counts (`0` = uncached, `1..=254` = len + 1,
    /// `255` = `>= 254`) for `holder_is_small` in the write barrier, avoiding
    /// thread-local `RefCell<shape::Table>` borrows on every old-holder store.
    #[cfg(feature = "jit")]
    shape_len_cache: Vec<u8>,
    /// Objects a literal can take without a call, by slab class.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) ready: [ReadyClass; VAL_SLAB_CLASS_COUNT],
    /// Pre-allocated empty `HeapObj::Cell` slots for inline `MakeCell`/`MakeCellTdz`.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) ready_cells: ReadyCells,
    /// Pre-allocated `HeapObj::Closure` slots for inline `MakeClosure`/`MakeArrow`.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) ready_closures: ReadyClosures,
    /// Pre-allocated `HeapObj::Func` slots for inline plain `MakeFunc`.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) ready_funcs: ReadyFuncs,
    /// Pre-allocated dense `HeapObj::Array` slots for inline `NewArray`.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) ready_arrays: ReadyArrays,
    #[cfg(not(feature = "safe-sandbox"))]
    ready_on: bool,
    /// Ready objects the last abandon found untaken: in the young log, but
    /// nothing the program allocated.
    #[cfg(not(feature = "safe-sandbox"))]
    ready_untaken: usize,
    /// Raw base of `gen` (B264): the inline dense-array store lane tests the
    /// holder's generation byte through it -- a YOUNG holder (state bits 0)
    /// needs no barrier in either barrier mode. Refreshed wherever `gen` can
    /// reallocate; 0 while the nursery is off (the lane is then not emitted).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) gen_raw: u64,
    /// Dead payloads collected by the CURRENT sweep, shipped to the courier
    /// thread at `note_gc_done`/`note_minor_done` (see [`gc_courier`]).
    courier_batch: Vec<gc_courier::Item>,
    /// B212: the const+int concat memo — direct-mapped, version-guarded on
    /// both the left string and the cached result (the B207 ABA discipline:
    /// slot recycling bumps the version, so bit-equal indices can never
    /// resurrect a stale entry against a different occupant). Never roots
    /// anything: a collected result's version mismatch is a plain miss.
    #[cfg(not(feature = "safe-sandbox"))]
    concat_memo: Vec<ConcatMemoEntry>,
    /// Raw base of `concat_memo` for the inline `emit_concat_memo_fast` probe
    /// (0 when disabled or when oracle telemetry needs exact hit/miss counts).
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    pub(crate) concat_memo_raw: u64,
    /// B212 oracle telemetry: [hits, misses]. Printed at heap drop.
    #[cfg(not(feature = "safe-sandbox"))]
    concat_memo_stats: [u64; 2],
    /// B253 weak suffix table, allocated only after the first eligible insert.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    concat_suffix_memo: Option<Box<[ConcatSuffixMemoEntry; CONCAT_SUFFIX_MEMO_SLOTS]>>,
    /// Weak hints for repeated short ASCII results. A hit requires the live
    /// string's packed mirror (only published for immutable bytes).
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    packed_ascii_slots: Box<[u32; 1024]>,
    /// B253 oracle telemetry: [hits, misses]. Printed at heap drop.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    concat_suffix_memo_stats: [u64; 2],
    /// B210 oracle telemetry: [flushes, shipped items, shipped bytes,
    /// inline-gated items, inline-gated bytes, max batch len]. Bytes are the
    /// same buffer-capacity charges the size gate reads (an `Obj` charges its
    /// shell). Updated only under the `oracle` flag; printed at heap drop.
    courier_stats: [u64; 6],
    /// B210: sub-`COURIER_MIN_BYTES` shippable payload bytes seen THIS sweep
    /// (whether shipped or dropped inline). Reset at `courier_flush`.
    courier_small_mass: usize,
    /// B210: the sweep regime the last flush chose. A BULK sweep (last
    /// window's small mass at or above `COURIER_BULK_SWEEP_BYTES`) ships
    /// every shippable payload — the markdown-render teardown shape, where
    /// off-thread frees of even tiny buffers pay (+5.7% measured). A small
    /// sweep applies the per-item size gate — the react/router steady state,
    /// where shipping tiny strings costs (-4.7%/-3.6% measured).
    courier_bulk: bool,
    /// The literal value slab (B187 stage 2), one class per capacity bucket.
    #[cfg(not(feature = "safe-sandbox"))]
    val_slab: Box<[ValSlabClass; VAL_SLAB_CLASS_COUNT]>,
    /// B187 stage 3: recycled `Box<ObjMap>` shells. The sweep pushes a dying
    /// object's box here (instead of shipping it to the courier) when its
    /// remaining contents are drop-cheap — Planned keys, all-default attrs,
    /// no index tables, value cell already returned — and `alloc_finalized`
    /// pops one and overwrites it wholesale, removing the allocator
    /// round-trip that is half the literal construction floor (38.6 ->
    /// 19.2ns/obj in `build_floor_micro`). Shells hold NO heap references
    /// (the plan Arc owns only strings; a slab cell a shell carries in under
    /// B258 holds only stale bits nothing reads before the refit overwrites
    /// them), so the pool is never traced. B239:
    /// a popped shell is REFITTED in place, and keeps its plan Arc when the
    /// next literal uses the same plan (the common case at a hot site) —
    /// otherwise the Arc is swapped for the new plan's at the refit.
    /// Shells bucketed by attached `ValSlabClass` (0..`VAL_SLAB_CLASS_COUNT`)
    /// plus `OBJ_POOL_OTHER` for shells without a slab cell: pops hit exact
    /// slab-class matches in O(1) without stripping or reallocating cells.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool: [Vec<Box<ObjMap>>; OBJ_POOL_BUCKETS],
    /// Bounded 100% safe-Rust `Box<ObjMap>` + `Vec<Value>` recycle pool for
    /// `safe-sandbox` (`zipp-wasm`), counted in `resident_table_bytes()` in
    /// O(1) via `safe_pool_bytes` and drained on `request_major()`.
    #[cfg(feature = "safe-sandbox")]
    safe_obj_pool: Vec<Box<ObjMap>>,
    /// Bounded 100% safe-Rust dense-array `Vec<Value>` recycle pool for
    /// `safe-sandbox` (`zipp-wasm`), counted in `resident_table_bytes()` in
    /// O(1) via `safe_pool_bytes` and drained on `request_major()`.
    #[cfg(feature = "safe-sandbox")]
    safe_arr_pool: Vec<Vec<Value>>,
    /// Running O(1) byte total of elements held inside `safe_obj_pool` and
    /// `safe_arr_pool` (excluding the two outer `Vec` headers/capacities).
    #[cfg(feature = "safe-sandbox")]
    safe_pool_bytes: usize,
    /// Pool pops served per bucket since the last collection-done note — the
    /// demand signal `courier_flush`'s trim sizes each bucket by.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_pops: [usize; OBJ_POOL_BUCKETS],
    /// Cumulative pool pops per bucket across a full major-GC cycle so major-GC
    /// trims keep the live working set instead of chopping active pools in half
    /// right before the next document burst.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_pops_major: [usize; OBJ_POOL_BUCKETS],
    /// B196b: recycled dense-array element buffers bucketed by power-of-two
    /// capacity (`ARR_POOL_CAPS`: 4..=128) for O(1) exact-class pop and
    /// pool-backed small-array growth without `mi_theap_realloc`.
    #[cfg(not(feature = "safe-sandbox"))]
    arr_pool: [Vec<Vec<Value>>; ARR_POOL_CLASSES],
    /// Recycled string byte buffers (capacity `32..=BYTE_POOL_MAX_CAP`), split
    /// into power-of-two size classes (`32..=512`): a minor's sweep keeps a
    /// dying string's buffer in the largest bucket its capacity satisfies, and
    /// `take_byte_buf` pops from the bucket matching `cap` so recycled buffers
    /// never realloc. Demand-trimmed per class at each collection-done note;
    /// never traced (plain bytes).
    #[cfg(not(feature = "safe-sandbox"))]
    byte_pool: [Vec<Vec<u8>>; BYTE_POOL_CLASSES],
    /// `take_byte_buf` calls per size class since the last collection-done note.
    #[cfg(not(feature = "safe-sandbox"))]
    byte_pool_asks: [usize; BYTE_POOL_CLASSES],
    /// Whether the last window asked for each size class: only then does the
    /// sweep keep buffers for that class.
    #[cfg(not(feature = "safe-sandbox"))]
    byte_pool_want: [bool; BYTE_POOL_CLASSES],
    /// Recycled closure upvalue-cell buffers for `3..=UPVAL_POOL_MAX_CAP`
    /// closures (`0..=2` live inline inside `HeapObj::Closure`).
    #[cfg(not(feature = "safe-sandbox"))]
    upval_pool: Vec<Vec<u32>>,
    #[cfg(not(feature = "safe-sandbox"))]
    upval_pool_pops: usize,
    /// B220: recycled property-key buffers, the third member of the
    /// B194/B196b pool family. The sweep drains a dying DYNAMIC-keyed
    /// object's key Strings here and the `obj["prefix" + i] = v` append pops
    /// one instead of mallocing a fresh String. Measured worth: an owned
    /// append costs 51.9ns and a pooled one 33.2ns (the bytes are still
    /// copied; only the malloc/free pair is gone). Bounded by
    /// `KEY_POOL_MAX` entries and `KEY_POOL_MAX_CAP` bytes each, so a
    /// pathological key set cannot pin memory.
    #[cfg(not(feature = "safe-sandbox"))]
    key_pool: Vec<String>,
    /// True once `take_key_buf` has been asked for a recycled key string;
    /// avoids draining up to 4,096 dead keys in `free_slot_object` on apps
    /// that never use the dynamic-concat key pool.
    #[cfg(not(feature = "safe-sandbox"))]
    key_pool_used: bool,
    /// B220 oracle telemetry: [served, missed, recycled].
    #[cfg(not(feature = "safe-sandbox"))]
    key_pool_stats: [u64; 3],
    #[cfg(not(feature = "safe-sandbox"))]
    arr_pool_pops: [usize; ARR_POOL_CLASSES],
    /// Serve order: false = LIFO push order (recently-swept shells first,
    /// cache-warm — what a warm server's fast turnover wants; the address
    /// sort measured +2.5% on the router purely by breaking it), true =
    /// address order (packed spans for a workload that STREAMS a retained
    /// set — allocation-survival needs it at -5.6%, and +11.3% without
    /// within-span order). Flipped once the FIRST MAJOR completes: majors
    /// are what deep retention causes, and no-major workloads keep warmth.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_addr_order: bool,
    /// Pool lengths immediately before the current sweep starts appending
    /// deaths. A post-major address sort leaves the whole retained pool
    /// ascending; intervening allocations pop only its tail, so these lengths
    /// delimit the still-sorted prefixes from the new sweep runs.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_refill_start: [usize; OBJ_POOL_BUCKETS],
    #[cfg(not(feature = "safe-sandbox"))]
    arr_pool_refill_start: [usize; ARR_POOL_CLASSES],
    /// Whether the captured prefixes came from an earlier address-ordered
    /// flush. False for the first major; the helper also validates the prefix
    /// itself, so stale bookkeeping can only force the full-sort fallback.
    #[cfg(not(feature = "safe-sandbox"))]
    pool_refill_prefixes_sorted: bool,
    /// True only while a MINOR sweep runs: the recycle arm refills the pool
    /// from young deaths (the literal churn it exists for) and never from a
    /// major's burst — a promotion-heavy workload retires its whole live set
    /// in one major walk, and pooling that mass ballooned and then dribbled
    /// it back out (allocation-survival +4.4% even with decay trimming).
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_refill: bool,
    /// `ZIPP_GCSTATS=1` pool telemetry (pushed, popped, trimmed), printed
    /// when the heap drops. Plain counters — bumped only under the latch.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_stats: [u64; 3],
    /// `ZIPP_GCSTATS=1` only: [object run, object full, array run, array full]
    /// address-sort routes. Updated once per sorted pool, never per object.
    #[cfg(not(feature = "safe-sandbox"))]
    obj_pool_sort_stats: [u64; 4],
    /// B257: one Heap-resident bool standing in for the five allocation-mode
    /// latches in the literal pipeline (`ZIPP_NO_THIN_ALLOC`,
    /// `ZIPP_NO_VAL_SLAB`, `ZIPP_NO_SHELL_REFIT`, `ZIPP_NO_SETTLED_ALLOC`,
    /// `ZIPP_STATIC_KEY_STATS`): true only when every one of them is at its
    /// default, so the thin paths can omit their probes and any other
    /// configuration takes the general paths. Read once at
    /// construction (`thin_alloc_default`).
    thin_alloc: bool,
    /// B258: a pool-bound settled shell KEEPS its slab cell at death and the
    /// thin birth path fills that cell in place when the next literal is of
    /// the same class (`free_slot`'s pool arm; `alloc_finalized_thin`). True
    /// only with `thin_alloc` set and `ZIPP_NO_SHELL_CELL` unset; every pool
    /// exit other than the thin refit strips the cell, so the slab's
    /// containment invariant is unchanged.
    #[cfg(not(feature = "safe-sandbox"))]
    shell_cell: bool,
    /// `ZIPP_GCSTATS=1` only: [cells filled in place, cells returned at a
    /// class mismatch]. Bumped only under `oracle`.
    #[cfg(not(feature = "safe-sandbox"))]
    shell_cell_stats: [u64; 2],
    /// `ZIPP_GCSTATS=1` only: thin-path serve counts — [finalized literals,
    /// object slot reuses, arrays, funcs, closures, plain `MakeFunc` helper
    /// calls]. Bumped only under `oracle`.
    thin_stats: [u64; 6],
    /// Free list of reclaimed slot indices (filled by the mark-sweep GC's sweep,
    /// drained by `alloc`). A reused slot is overwritten and its version bumped so
    /// any stale JIT inline-cache entry misses. Empty until the first collection.
    free: Vec<u32>,
    /// Number of live (allocated, non-free) slots — `objs.len()` minus the free
    /// list and the pinned built-in prefix bookkeeping. Used to decide when to GC.
    live: usize,
    /// `alloc` sets this once the live count passes `gc_threshold`; the interpreter
    /// dispatch loop polls it at a safe point and runs a collection.
    pub(crate) gc_requested: bool,
    /// The embedder's resident-byte ceiling, mirrored from the recorder's
    /// `heap_limit` by [`Heap::set_resident_ceiling`] so the slot table can
    /// refuse to DOUBLE past it. `usize::MAX` (the native default) leaves
    /// `Vec` growth alone. See [`Heap::reserve_slot_growth`].
    resident_ceiling: usize,
    /// The part of the ceiling's figure that is not this heap's: the VM's
    /// side tables and, in a JIT VM, its pinned register file, as the latest
    /// audit found it (`Vm::audit_heap_bytes`). The ceiling is enforced on
    /// that whole figure, so [`Heap::reserve_slot_growth`] weighs a doubling
    /// against it too, not against the heap alone.
    pub(crate) non_heap_resident: Cell<usize>,
    /// Live-count at which the next collection is requested (grown adaptively after
    /// each GC to amortise; never below `GC_MIN_THRESHOLD`).
    gc_threshold: usize,
    /// B6 generational ORACLE (`ZIPP_GCSTATS=1` only; empty and never touched
    /// otherwise). Per-slot birth epoch, parallel to `objs`: a slot is "young"
    /// iff it was allocated since the last collection (`born[idx] == epoch`).
    /// Stats-only bookkeeping — never consulted by the collector's decisions.
    born: Vec<u32>,
    /// Current allocation epoch (bumped once per completed collection).
    epoch: u32,
    /// Allocations in the current epoch (== distinct young slots: the free list
    /// is only refilled at a GC, so no slot is handed out twice per epoch).
    allocs_epoch: u64,
    /// Latched `ZIPP_GCSTATS` presence (read once at construction) — the single
    /// gate on every oracle field above. `false` = the default build's behavior,
    /// bit for bit.
    oracle: bool,
    /// Stage-1 nursery alloc log (docs/archive/NURSERY_DESIGN.md §6, step 2): the slots
    /// allocated since the last collection, in allocation order — what a MINOR
    /// collection sweeps INSTEAD of walking `floor..len`. One `Vec` push per
    /// allocation (~1ns amortized against B104's 23-148ns alloc/free; the
    /// per-collection `clear` keeps capacity, so steady state never
    /// reallocates). Entries are distinct: the free list is refilled only at a
    /// collection, so no slot is handed out twice in one epoch. Never pushed
    /// unless the nursery is latched on.
    young: Vec<u32>,
    /// Latched ABSENCE of `ZIPP_NO_NURSERY` (read once at construction) — the
    /// single gate on the young log, the generation bytes, the write barrier
    /// and the minor/major decision. DEFAULT-ON since W9 (B122): with the
    /// 16k young budget and static pretenure, the one-binary 21-pair retrial
    /// measured net **−0.70% [−0.99, −0.48]** and its 5-row replication
    /// −2.15% [−3.07, −1.35] — regex −6.3/−7.1%, json −4.3/−4.4%, markdown
    /// −1.3/−2.1% both times, against two named sub-2% trades (async
    /// +1.1/+1.2%, map-set +1.8/+1.9%, §14's B113/B115 footing). The two
    /// prior refutations stand as history: stage 1's default was refuted at
    /// B120 (a minor still paid the full mark) and stage 3's at B121 (64k
    /// budget, no pretenure — markdown +6.2%); the budget sweep and the
    /// pretenured builders are what changed the economics. `ZIPP_NURSERY=1`
    /// is accepted as a no-op for compatibility with wave 7-8 scripts.
    /// `ZIPP_NO_NURSERY=1` is the pre-nursery collector exactly: every
    /// collection is a major, and `alloc` never touches `young`/`gen`.
    nursery: bool,
    /// Stage-3 generation byte per slot, parallel to `objs` (EMPTY unless the
    /// nursery is latched — every reader is gated on `self.nursery`). Low two
    /// bits are the state (`GEN_YOUNG`/`GEN_OLD`/`GEN_DIRTY`), `GEN_SCAN` is
    /// the sticky "call-free store target" bit (see [`Heap::register_scan_root`]).
    /// Kept in lockstep by `alloc`; a freed slot is stamped `GEN_OLD` so
    /// `gen == GEN_YOUNG ⇔ the slot is in the young log` is a real invariant.
    gen: Vec<u8>,
    /// Stage-3 remembered set: OLD holders that received a young store since
    /// the last collection (holder-grain — docs/archive/NURSERY_DESIGN.md §1's dirty-object
    /// form; deduped by the `GEN_DIRTY` state so each holder appears once).
    /// A minor re-traces every entry's full edge list; drained and reset to
    /// `GEN_OLD` by [`Heap::remset_reset`] at the end of each minor.
    remset: Vec<u32>,
    /// Stage-3 PERSISTENT trace roots: receivers a JIT cache can store into
    /// with NO barrier (a baked method-inline trivial-setter arm; a SetProp
    /// way's hit runs the barrier itself). Those stores never see one, so their
    /// targets' edges are re-scanned at EVERY minor instead — sound because
    /// the set of such receivers is exactly what the fill sites registered.
    /// Deduped by `GEN_SCAN`; an entry self-expires when its slot is recycled
    /// (`alloc` stamps `GEN_YOUNG`, clearing the bit; the minor prune drops it).
    scan_roots: Vec<u32>,
    /// Post-collection live count recorded by the last MAJOR. A major frees
    /// every unreachable slot, so this is the honest "true live" anchor the
    /// major schedule is measured against (a post-MINOR count includes floated
    /// old garbage, which must not compound the threshold — B120's named fix).
    live_at_major: usize,
    /// Majors completed. The meter's heap poll measures growth from the
    /// level its first walk after the latest major finds (see
    /// `Vm::instrument_heap_poll_inner`), so it needs to see one complete.
    majors_done: u64,
    /// Occupied-slot count that latches the next collection into a MAJOR:
    /// the PRE-NURSERY schedule (`GC_GROWTH * live_at_major`, floored). A
    /// minor that ends with the heap still at or above this point has proven
    /// the growth is NOT young garbage — it is survivors plus floats (old
    /// garbage a young-only sweep can never reclaim) — so the next collection
    /// majors, i.e. floats are reclaimed within one young budget of where
    /// today's collector would have collected anyway. That bounds them
    /// without measuring them (a young-only trace cannot).
    major_at: usize,
    /// Latched by [`Heap::note_minor_done`] when the post-minor occupied
    /// count crossed `major_at`: the next collection runs as a major.
    major_due: bool,
    /// The footprint ([`footprint_bytes`]) at or past which the heap looks at
    /// what grew, and the footprint and allocation sequence it last looked at.
    footprint_gc_at: usize,
    footprint_at_look: usize,
    allocs_at_look: usize,
    /// The level the last major left (or setup, before any), and whether
    /// the level being waited for (`footprint_settling`) is to become it.
    #[cfg(not(feature = "safe-sandbox"))]
    footprint_at_major: usize,
    #[cfg(not(feature = "safe-sandbox"))]
    footprint_settling_major: bool,
    /// Objects every collection so far has swept; with `live` it numbers the
    /// allocations ([`Heap::alloc_seq`]) without a counter on that path.
    swept_total: usize,
    /// The footprint grew a step under a ceiling: the collection this asked
    /// for must be followed by a payload walk before the ceiling is judged,
    /// since growth in place is in no cheap figure.
    #[cfg_attr(not(feature = "instrument"), allow(dead_code))]
    growth_walk_due: bool,
    /// A collection has finished and its level has not been read yet: the
    /// sweep's payloads may still be with the courier. `footprint_gc_at` is
    /// zero meanwhile, so the next allocation or change looks.
    footprint_settling: bool,
    /// Bytes of large payload allocated since the last collection.
    ///
    /// The rest of the schedule counts ALLOCATIONS: a minor is due every
    /// NURSERY_YOUNG_BUDGET of them, a major every `nursery_max_minors`
    /// minors. The memory ceiling an embedder sets is in BYTES, and those two
    /// units come apart as objects get bigger. At 2 KiB an object, 16,384
    /// allocations between minors is 33 MB and the collector keeps pace; at
    /// 4 KiB it is 67 MB, and a 128 MiB budget is spent before a minor is even
    /// due. A Game Boy emulator encoding a 23 KB framebuffer per frame reached
    /// the ceiling in about 1,400 allocations — two orders of magnitude before
    /// the schedule would have looked.
    ///
    /// Only allocations at or above BIG_PAYLOAD_BYTES are counted here, so the
    /// small-object path that the count-based schedule already handles well
    /// pays one size read and nothing else.
    big_bytes_since_gc: usize,
    /// Byte-schedule collections requested since the last major (see
    /// [`Heap::big_payload_due`]).
    big_triggers: u32,
    /// Payload bytes allocated since the last collection, counted only while
    /// no allocator reports blocks (`ALLOCATOR_REPORTS`). Without those
    /// reports the byte schedule never fires and collections ran on slot
    /// counts alone: a first one at `GC_MIN_THRESHOLD` slots, then one a young
    /// budget apart, so objects carrying a kilobyte or two each piled up tens
    /// of megabytes of garbage in an embedded VM between collections (an
    /// array of 200 values per slot reached 90 MB before the first).
    payload_since_gc: usize,
    /// Minor collections since the last major (the scheduling backstop).
    minors_since_major: u32,
    /// Maximum consecutive minor collections before the scheduling backstop
    /// forces a major. `ZIPP_NURSERY_MAX_MINORS=<1..=4096>` overrides the
    /// default once at construction; malformed, zero, and larger values are
    /// ignored. `ZIPP_GC_STRESS` deliberately uses its smaller fixed cap.
    nursery_max_minors: u32,
    /// W9: allocations between minor collections. [`NURSERY_YOUNG_BUDGET`]
    /// unless `ZIPP_NURSERY_YOUNG_BUDGET=<n>` overrides it (latched once at
    /// construction; values below 1024 are ignored as certainly-wrong). Only
    /// read under `self.nursery`, so the default build is bit-identical.
    young_budget: usize,
    /// W9 static-pretenure depth (docs/archive/NURSERY_DESIGN.md §4): while non-zero,
    /// `alloc` stamps new slots OLD-clean and skips the young log — used by
    /// the builtin builders whose output is measured to survive minors
    /// wholesale (JSON.parse's tree, String.prototype.split's parts). A depth,
    /// not a bool: scopes nest. Stays 0 (and the mechanism inert) under
    /// `ZIPP_NO_PRETENURE=1` or when the nursery is dark.
    pretenure: u32,
    /// Latched absence of `ZIPP_NO_PRETENURE` — the escape hatch that keeps
    /// the nursery trial one-binary.
    pretenure_on: bool,
    /// W10: the minor mark vector, retained between minors (all-true at
    /// stash time; one O(young-log) pass re-derives the fresh build — see
    /// [`Heap::take_nonyoung_marks`]). Empty when invalid or taken.
    nonyoung_cache: Vec<bool>,
    /// Whether `nonyoung_cache` may be reused (false after a take, a major's
    /// gen rewrite, `young_reset`, or the `set_nursery` hook).
    nonyoung_cache_valid: bool,
    /// Latched absence of `ZIPP_NO_NONYOUNG_CACHE`.
    nonyoung_cache_on: bool,
    /// W10: whether the young budget is PINNED (an explicit
    /// `ZIPP_NURSERY_YOUNG_BUDGET` or `ZIPP_NO_NURSERY_ADAPT=1`) — the
    /// survival-adaptive controller then never moves it.
    budget_pinned: bool,
    /// The young survival (per mille) of the epoch before the controller's
    /// last doubling, which the next epoch's survival judges; 0 when no
    /// doubling awaits judgement (see `adapt_young_budget`).
    grew_from_survival: u32,
    /// Minors left before the controller may double again, after a doubling
    /// that did not pay.
    grow_hold: u32,
    /// W10 value-grain remembered set (B123): the YOUNG values stored into
    /// OLD-clean holders this epoch, recorded by `write_barrier_val` and
    /// marked DIRECTLY as minor roots — replacing the holder-grain full
    /// edge-list re-trace for every store site that knows its value (on
    /// regex-log-scan that re-trace was 59.3ms/run: 227,698 `jit_set_index`
    /// stores into two retained arrays). Deduped per value by `GEN_VLOG`;
    /// cleared (capacity kept) at every minor and major. The value-BLIND
    /// card form (`write_barrier`) and its callers keep holder-grain
    /// `remset` treatment, as do the `scan_roots`.
    vremset: Vec<u32>,
    /// Latched absence of `ZIPP_NO_VALGRAIN_REMSET`.
    valgrain: bool,
    /// B273: holders with at most this many slots take the HOLDER-grain
    /// barrier even under value-grain recording. A value recorded in
    /// `vremset` is kept alive through the next minor whether or not its
    /// slot was overwritten first — for a fixed-size cache or ring
    /// (`keep[i & 1023] = fresh`) that floated EVERY young object into old
    /// space (4M promotions, 15 majors, 2.3x the run time of the same loop
    /// without the store). Re-tracing a small holder's edges once per minor
    /// is exact and bounded; large holders (the retained-append arrays the
    /// value grain was built for) keep the value record. `ZIPP_VALGRAIN_SMALL_MAX`
    /// overrides the bound; 0 restores pure value grain.
    valgrain_small_max: usize,
}

/// The key list every arguments object's side table starts with
/// (`ObjMap::arguments_side_table`), shared by all of them.
fn arguments_side_plan() -> &'static StaticKeyPlan {
    static PLAN: std::sync::OnceLock<StaticKeyPlan> = std::sync::OnceLock::new();
    PLAN.get_or_init(|| {
        StaticKeyPlan::new(vec![
            "length".to_string(),
            "@@iterator".to_string(),
            "callee".to_string(),
        ])
    })
}

/// Stage-3 generation states (low two bits of a `Heap::gen` byte).
/// `GEN_YOUNG`: allocated since the last collection (in the young log).
const GEN_YOUNG: u8 = 0;
/// B273: see `Heap::valgrain_small_max`.
const VALGRAIN_SMALL_MAX_DEFAULT: usize = 4096;
/// `GEN_OLD`: survived a collection, not in the remembered set.
pub(crate) const GEN_OLD: u8 = 1;
/// `GEN_DIRTY`: old AND in the remembered set (the dedup bit of the barrier).
const GEN_DIRTY: u8 = 2;
/// Mask selecting the state bits out of a `Heap::gen` byte.
pub(crate) const GEN_STATE: u8 = 0b11;
/// `GEN_STATE` for the emitted store lane's `test byte` (a holder whose
/// state bits are zero is YOUNG and needs no barrier).
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(crate) const JIT_GEN_STATE_MASK: u8 = GEN_STATE;
/// Sticky "registered in `Heap::scan_roots`" bit (call-free store target).
const GEN_SCAN: u8 = 0b100;
/// W10: "already recorded in `Heap::vremset` this epoch" — the value-grain
/// remembered set's dedup bit (a young VALUE stored into an old holder is
/// pushed at most once per epoch). Cleared wherever the slot's state is
/// wholesale restamped (`alloc`, `free_slot`, the promote arms).
pub(crate) const GEN_VLOG: u8 = 0b1000;
/// GC leaf bit: set when this slot holds an occupant with ZERO outgoing GC
/// edges (flat `Str`, `Func`, 0-upval non-heap-`this` `Closure`, `Date`,
/// `BigInt`, `Native`, `ArrayBuffer`, `Temporal`, `TextCodec`) and no
/// `closure_home` / `closure_new_target` entry. Cleared on `free_slot`,
/// `replace` to a non-leaf, or `clear_leaf` (when recording a closure side-table
/// edge). Lets the GC mark loop skip pushing/prefetching leaf slots using the
/// 1-byte/slot `gen` array instead of touching `hot_mirror` or `objs`.
const GEN_LEAF: u8 = 0b1_0000;
/// Set on a `HeapObj::Str` slot when `pin_ascii_str_mirror` populates its
/// `this_mirror`/`upvals_mirror` fields so `free_slot` skips touching those
/// cold mirror arrays for unpinned strings. Cleared on `free_slot_tail` and
/// `replace`.
const GEN_STR_PINNED: u8 = 0b10_0000;
/// Set when this heap slot has ever been inserted as a key into any `WeakMap`
/// or `WeakSet`. Cleared automatically when the slot is reclaimed/recycled,
/// and preserved across survivor promotions. Lets `WeakMap`/`WeakSet` lookups
/// return absent in O(1) and lets fresh-key inserts skip probing/updating the
/// hash index until the first lookup or duplicate-key insert.
const GEN_WEAK_KEY: u8 = 0b100_0000;
/// Sticky bit 7: set when `Heap::mark_atom(idx)` sets slot `idx`'s bit in
/// `Heap::atoms`. Lets `free_slot` test `GEN_STR_PINNED | GEN_ATOM` from the
/// already-prefetched `gen[i]` byte instead of touching `self.atoms` on every
/// dying string.
const GEN_ATOM: u8 = 0b1000_0000;

#[inline(always)]
fn is_obj_leaf(obj: &HeapObj) -> bool {
    // True primitives plus fresh `HeapObj::Func` (whose `GEN_LEAF` bit is cleared
    // before any side-table edge is attached in `fn_props`, `prototypes`, `proto_of`,
    // `private_fields`, `closure_eval_scope`, `closure_home`, or `closure_new_target`).
    matches!(
        obj,
        HeapObj::Str(_) | HeapObj::BigInt(_) | HeapObj::BigIntBig(_) | HeapObj::Func(_)
    )
}

/// Smallest live-object count that triggers a collection — below this the heap is
/// trivially small and collecting would be pure overhead.
pub const GC_MIN_THRESHOLD: usize = 1 << 16;

/// Allocations between collections, as a multiple of the live count after the
/// last one. Collecting at `GC_GROWTH * live` means each collection traces `live`
/// objects per `(GC_GROWTH - 1) * live` allocations, so this is directly the
/// amortised tracing cost per allocation.
///
/// Was 2 — one full trace per allocation — which measured as 17-22% of three
/// benches' total wall time (json-large 122ms of 558, markdown-render 141 of 697,
/// regex-log-scan 324 of 1853). Those workloads keep a large live set (a parsed
/// document, 150k retained log lines) and allocate garbage against it, so the
/// same live objects were being retraced continuously.
///
/// 3, not more. Swept 2/3/4/6 by wall time: 3 is -1.4% overall (json-large -8.4%,
/// markdown-render -4.1%) while 4 is only -0.9% and 6 worse still, even though
/// both keep cutting GC time — past 3 the larger slot array costs more in cache
/// misses than the skipped tracing saves. That crossover is the same effect that
/// made disabling GC entirely SLOWER than leaving it on (a 3M-object run grew
/// `objs` to 240MB and went 35ns -> 64ns per `{}`).
///
/// The cost is peak slots: regex-log-scan goes 496k -> 804k (~40MB -> 64MB at 80
/// bytes each). The `objs.len() / 2` floor below is unchanged, so a heap that has
/// already grown still collects on the same schedule it did.
const GC_GROWTH: usize = 3;

/// Stage-3 nursery scheduling (docs/archive/NURSERY_DESIGN.md §2): allocations between
/// MINOR collections. A minor's cost is O(young live + roots + remset), not
/// O(heap), so it can afford to run far more often than a major — this is the
/// slot-recycling cadence §2 argues is the design's locality upside.
///
/// 16k, by measurement — the W9 sweep executed §2's own "swept empirically"
/// instruction and INVERTED its "larger budget spares churn rows" guess:
/// against the previous 64k default (nursery on both sides, six affected
/// rows), 16384 measured **−1.94% [−2.57, −0.34]** (markdown −6.1%,
/// polymorphic −4.2%, json −2.9%, regex −2.6%) while 131072 was +1.31% and
/// 262144 +3.64% — smaller-and-cheaper minors keep the recycled slot window
/// hot, the same cache-locality crossover the GC_GROWTH sweep above found for
/// majors. 8192 overshoots: async +7.6% (its reaction records die young but
/// not THAT young). async/map-set prefer fewer minors at every point — the
/// flip's named trades. `ZIPP_NURSERY_YOUNG_BUDGET=<n>` overrides for
/// sweeps. `GC_MIN_THRESHOLD` still gates the FIRST collection, so startup
/// is unchanged.
///
/// An unreachable OLD object is not freed by a minor — it FLOATS, occupying
/// its slot until a major. With the young-only trace the float mass can no
/// longer be measured exactly (old liveness is unknown at a minor), so the
/// stage-1 float census is replaced by `Heap::major_at`: the occupied count
/// grows through floats toward the PRE-nursery collection threshold, at which
/// point a major runs — i.e. majors happen no later than every collection
/// would have happened without the nursery, and the threshold is computed
/// from the last major's TRUE live count, never from a float-inflated
/// occupied count (B120's float-discount fix: churn rows stop compounding
/// the schedule off garbage they merely failed to sweep).
/// Allocations between minor collections (initial default).
const NURSERY_YOUNG_BUDGET: usize = 1 << 14;
/// Lower floor for the survival-adaptive young budget. Staying at 16k prevents
/// low-survival phases from collapsing to 4k (which caused ~70 minor GCs/doc
/// and premature promotion of medium-lived DOM/selector objects into old gen).
const NURSERY_BUDGET_MIN: usize = 1 << 14;

/// Default backstop: run a major after 256 consecutive minors even if the
/// occupied count never crosses `major_at`, so major-only hygiene (the
/// `brand_private_names` recompute, reclaiming table capacity) is never
/// deferred forever. `ZIPP_NURSERY_MAX_MINORS=<n>` is latched by each Heap so
/// the cadence can be measured rather than compiled in. Only 1..=4096 is
/// accepted: zero would suppress minors entirely, while an unbounded value
/// could defer hygiene for an effectively unlimited allocation span. W10 note:
/// at the adaptive cap (`NURSERY_BUDGET_MAX`) the default defers the hygiene
/// major to at most 256×64k allocations; `major_at` still bounds floats
/// within one (now larger) budget of the pre-nursery schedule.
///
/// 256, not 64: a major traces the whole old heap, and below `major_at` the
/// streak alone decided when one ran. Babel's bundle ran six at 64, each
/// floor-forced; at 256 it runs three: -2.7% on the 96 MB-L3 die and
/// -1.7..-2.7% on the 32 MB one, where a major's trace misses to memory
/// (46 ms of majors on the first were 136 ms there). TypeScript -1.7%,
/// the GC-bound bench rows -1..-5% (large-heap-churn, strings-build-slice,
/// async-promise-chain, map-set-heavy, await-sustained, ephemeral). The
/// cost is floats held longer: Babel's peak slots 384k -> 493k, peak
/// working set 210 -> 245 MB.
/// Payload size at which an allocation is counted against the byte-based
/// collection trigger. Below this the count-based schedule demonstrably keeps
/// up: 2 KiB objects churn through 512 MB without the ceiling being reached.
const BIG_PAYLOAD_BYTES: usize = 4096;

/// Large-payload bytes allowed between collections. Small enough that a
/// 128 MiB budget cannot be spent inside one interval — the failure this
/// exists to prevent — and large enough that a program allocating big buffers
/// steadily is not collecting on every frame.
const BIG_PAYLOAD_GC_AT: usize = 8 * 1024 * 1024;

/// Byte-schedule collections per major while the nursery is on (see
/// `Heap::big_payload_due`): old garbage held in large payloads is
/// reclaimed within this many `BIG_PAYLOAD_GC_AT` steps.
#[cfg(not(feature = "safe-sandbox"))]
const BIG_TRIGGERS_PER_MAJOR: u32 = 4;

/// Net bytes the process's allocator has outstanding, for a binary whose
/// global allocator reports them: every block through [`note_every_block`] (the
/// WebAssembly modules, where there is one thread and the report is an add)
/// or the large ones through [`note_large_block`] (`zipp`, where the report
/// is atomic and an allocation costs twenty instructions). It stays zero,
/// and is read to no effect, in any other.
pub static ALLOCATOR_NET_BYTES: AtomicUsize = AtomicUsize::new(0);

/// The checked profile's footprint trip: the figure at or past which a report
/// that grows [`ALLOCATOR_NET_BYTES`] raises [`FOOTPRINT_TRIPPED`].
///
/// The collector's poll runs at every loop back-edge and frame transition,
/// and it read the figure and the heap's next look and compared them every
/// time: two loads and a compare in the tightest loop there is, 2% of an
/// integer loop in the JavaScript module and 8% in the Python ones. Memory
/// cannot grow without an allocator report, so the report does the compare
/// (one more load beside the add it makes anyway, on a path that is a call
/// into the allocator) and the poll reads one flag. The heap arms the trip
/// with its next look (`Heap::look_at_footprint`). The figure is the
/// process's, as before; with several heaps the trip holds the last look
/// armed, and a heap whose own look is lower sees its growth at the next
/// trip, a step late at most.
#[cfg(feature = "safe-sandbox")]
static FOOTPRINT_TRIP_AT: AtomicUsize = AtomicUsize::new(0);

/// Raised by a growing report at or past [`FOOTPRINT_TRIP_AT`], and by a
/// collection whose level has to be read; cleared by the poll that looks.
#[cfg(feature = "safe-sandbox")]
static FOOTPRINT_TRIPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether the footprint has to be looked at: the poll's one read.
#[cfg(feature = "safe-sandbox")]
#[inline(always)]
pub(crate) fn footprint_tripped() -> bool {
    FOOTPRINT_TRIPPED.load(Ordering::Relaxed)
}

/// The size from which an allocator that reports large blocks reports one.
///
/// Not a page: an object of sixty properties keeps its keys, values and
/// index in blocks of half a kilobyte to a kilobyte and a half, 4 KB in all,
/// and a loop that makes and drops such objects holds megabytes the count
/// schedule cannot see while every block is under 4 KiB. Most allocations
/// (a string, a small object's vectors, a box) are under this and cost the
/// reporter one compare.
pub const LARGE_BLOCK_BYTES: usize = 256;

/// Report one block's size change to [`ALLOCATOR_NET_BYTES`]: an allocation
/// (`old_size` 0), a release (`new_size` 0) or a reallocation. Blocks under
/// [`LARGE_BLOCK_BYTES`] count as nothing on either side, so the total is
/// exact for the blocks that are counted.
#[inline]
pub fn note_large_block(old_size: usize, new_size: usize) {
    let old = if old_size >= LARGE_BLOCK_BYTES { old_size } else { 0 };
    let new = if new_size >= LARGE_BLOCK_BYTES { new_size } else { 0 };
    note_block(old, new);
}

/// Report one block's size change, whatever its size. A binary uses this or
/// [`note_large_block`] for all of its reports, not both.
///
/// What the checked profile's Map keeps for 8,192 numbers is two megabytes,
/// of which 128 KiB is in blocks of 4 KiB or more; counted by its large
/// blocks alone, a loop of dropped Maps held a hundred megabytes before the
/// collector heard of eight.
#[inline]
pub fn note_every_block(old_size: usize, new_size: usize) {
    EVERY_BLOCK_REPORTED.store(true, Ordering::Relaxed);
    note_block(old_size, new_size);
}

/// Whether the process's global allocator reports its blocks at all
/// ([`note_large_block`] / [`note_every_block`]): the `zipp` CLI and the
/// WebAssembly build install such an allocator, which drives the byte schedule
/// (`footprint_bytes`). A library embedder's allocator usually does not, and
/// the heap then schedules on the payload it allocates itself
/// (`Heap::payload_since_gc`).
static ALLOCATOR_REPORTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Payload that grew in place since the heap last looked, counted only
    /// while no allocator reports (`ALLOCATOR_REPORTS`): what an object that
    /// is born empty and then given its properties carries, which the birth
    /// payload never saw. Per thread, as a VM is; the next allocation folds
    /// it into `Heap::payload_since_gc`.
    static GROWN_IN_PLACE: Cell<usize> = const { Cell::new(0) };
}

/// Count `bytes` of payload grown in place (see `GROWN_IN_PLACE`).
#[inline]
fn note_grown_in_place(bytes: usize) {
    if !ALLOCATOR_REPORTS.load(Ordering::Relaxed) {
        GROWN_IN_PLACE.with(|grown| grown.set(grown.get().saturating_add(bytes)));
    }
}

/// Whether the reports cover every block ([`note_every_block`]): then the
/// figure is all the memory there is, and its not having risen means nothing
/// grew.
static EVERY_BLOCK_REPORTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// What the allocator has outstanding, when its reports cover every block.
#[cfg(feature = "instrument")]
#[inline]
pub(crate) fn every_block_footprint() -> Option<usize> {
    EVERY_BLOCK_REPORTED
        .load(Ordering::Relaxed)
        .then(footprint_bytes)
}

#[inline]
fn note_block(old_size: usize, new_size: usize) {
    if !ALLOCATOR_REPORTS.load(Ordering::Relaxed) {
        ALLOCATOR_REPORTS.store(true, Ordering::Relaxed);
    }
    if new_size > old_size {
        let grown = new_size - old_size;
        let now = ALLOCATOR_NET_BYTES.fetch_add(grown, Ordering::Relaxed) + grown;
        #[cfg(feature = "safe-sandbox")]
        if now >= FOOTPRINT_TRIP_AT.load(Ordering::Relaxed) {
            FOOTPRINT_TRIPPED.store(true, Ordering::Relaxed);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        let _ = now;
    } else if old_size > new_size {
        ALLOCATOR_NET_BYTES.fetch_sub(old_size - new_size, Ordering::Relaxed);
    }
}

/// What the allocator has outstanding: what tells the collector about memory
/// that grows IN PLACE. An array is born empty and pushed to a
/// megabyte; an object gathers twenty thousand keys; a Map fills. None of
/// that is an allocation, so neither the count of objects nor the size at
/// birth (`BIG_PAYLOAD_BYTES`) moves, and a loop that built and dropped such
/// things ran no collection at all: 1.2 GB resident natively where Node
/// peaked at 121 MB, and in the WebAssembly modules the heap ceiling ended a
/// script whose live set was a megabyte, or the linear memory ran out first
/// and the instance trapped.
///
/// It has to be what is IN USE. WebAssembly's linear memory size can be read
/// for nothing, but it only grows: after a collection the allocator reuses
/// what was freed, garbage fills that before the memory grows again, and
/// each cycle ends a step higher than the last, up to the ceiling.
#[inline(always)]
pub(crate) fn footprint_bytes() -> usize {
    ALLOCATOR_NET_BYTES.load(Ordering::Relaxed)
}

/// Footprint growth between looks. Under a heap ceiling the step is the byte
/// schedule's own, and growth in few objects asks for a major at each.
///
/// Without a ceiling a step in few objects asks for a MINOR: what such a loop
/// drops is young, a minor frees it and costs what is young. A major costs
/// what the heap holds whatever it frees (at 32 MiB a tokenizer filling its
/// live integer arrays paid one of 2.6 ms for nothing), so one is asked for
/// only from what a minor could not free: when the level a minor leaves,
/// whichever schedule asked for that minor, is `FOOTPRINT_MAJOR_STEP` over
/// the level the last major left, or a quarter of that level if that is
/// more. That is the old generation's growth, live or not, and the quarter
/// keeps a program that holds a gigabyte from a major every step of the way.
#[cfg(feature = "safe-sandbox")]
const FOOTPRINT_STEP: usize = BIG_PAYLOAD_GC_AT;
#[cfg(not(feature = "safe-sandbox"))]
const FOOTPRINT_STEP: usize = 16 * 1024 * 1024;
#[cfg(not(feature = "safe-sandbox"))]
const FOOTPRINT_MAJOR_STEP: usize = 64 * 1024 * 1024;

/// Growth a collection is asked for: at least this many bytes for each
/// object allocated meanwhile. Below it the heap is growing by its objects,
/// which the count schedule already paces (and a major there costs what the
/// heap holds, for nothing: a Map filling with strings is live). Above it the
/// bytes are in few objects, which that schedule cannot see.
const FOOTPRINT_BYTES_PER_ALLOC: usize = 1024;

/// Growth a payload walk is asked for under a ceiling, by the same measure.
/// An object is charged what it holds when it is born, so a heap growing by
/// its objects (a few hundred bytes each, counting every block) needs no
/// walk; what grew in place is in no figure until one runs.
const FOOTPRINT_WALK_BYTES_PER_ALLOC: usize = 256;

const NURSERY_MAX_MINORS_DEFAULT: u32 = 256;
const NURSERY_MAX_MINORS_LIMIT: u32 = 4096;

#[inline]
fn parse_nursery_max_minors(raw: &str) -> Option<u32> {
    raw.parse::<u32>()
        .ok()
        .filter(|&value| (1..=NURSERY_MAX_MINORS_LIMIT).contains(&value))
}

/// W10: the survival-adaptive budget's ceiling (the floor is
/// [`NURSERY_YOUNG_BUDGET`]). The B122 sweep measured 131072 at +1.31%
/// SUITE-wide — but that was as a fixed budget for every row; the controller
/// reaches the ceiling only while young survival stays above ~25%, which on
/// the measured rows happens exactly where fewer minors pay
/// (async-promise-chain's chain-build phases: −3.3% at 64k in B121's trial).
///
/// 64k, not 128k: a nursery that size is roughly 30 MB of slots, mirrors
/// and payloads, more than a 32 MB L3 holds beside everything else, so on
/// that die a high-survival phase at 128k ran its young objects out of
/// cache. Prettier's start-up climbs to the ceiling: at 64k it is -6.2% on
/// the 32 MB-L3 die (unchanged on the 96 MB one), Preact SSR -2.3%,
/// `survival.js` -3.1% (+0.5% on the large die), the other GC rows and
/// the bundles unchanged. 32k cost `survival.js` 2-4%.
const NURSERY_BUDGET_MAX: usize = 1 << 16;

/// Minors the survival-adaptive controller waits, after a doubling that did
/// not cut survival, before it may double again (see
/// `Heap::adapt_young_budget`): a phase change gets another try.
const NURSERY_GROW_HOLD: u32 = 64;

env_off_switch! {
    /// `ZIPP_NO_NURSERY_MARGINAL=1`: the young budget doubles on high survival
    /// whether or not the doubling pays (`Heap::adapt_young_budget`), for A/B.
    fn nursery_marginal_enabled() = "ZIPP_NO_NURSERY_MARGINAL"
}

/// Under `ZIPP_GC_STRESS=1` a collection runs at EVERY safe point; capping the
/// streak at 3 makes stress alternate minor,minor,minor,major so BOTH sweep
/// paths — and their interleavings over the same slots — are densely
/// exercised, instead of stress degenerating into minors alone.
const NURSERY_STRESS_MINORS: u32 = 3;

impl Default for Heap {
    fn default() -> Self {
        Heap::new()
    }
}

impl Heap {
    pub fn new() -> Heap {
        // Pre-intern the 128 single-ASCII-char strings (indices 0..127), the
        // empty string (128), and the fixed `"00".."99"` pad2 table
        // (INTERN_PAD2_START..=INTERN_PAD2_END). These are immutable and
        // ubiquitous; the final table lets Pad2Concat return a primitive
        // String without allocating. The entire prefix is OLD and pinned.
        let mut objs = Vec::with_capacity(256);
        let mut versions = Vec::with_capacity(256);
        for b in 0u8..128 {
            objs.push(HeapObj::Str(JsStr::new((b as char).to_string())));
            versions.push(Cell::new(0));
        }
        objs.push(HeapObj::Str(JsStr::new(String::new())));
        versions.push(Cell::new(0));
        for n in 0u8..100 {
            let bytes = vec![b'0' + n / 10, b'0' + n % 10];
            objs.push(HeapObj::Str(JsStr::from_ascii(bytes)));
            versions.push(Cell::new(0));
        }
        debug_assert_eq!(objs.len(), INTERN_PINNED_END as usize + 1);
        let live = objs.len();
        let resident_payload_charged: Vec<Cell<usize>> = objs
            .iter()
            .map(|obj| Cell::new(obj.resident_payload_bytes()))
            .collect();
        let resident_payload_high_water = resident_payload_charged
            .iter()
            .fold(0usize, |n, bytes| n.saturating_add(bytes.get()));
        let oracle = crate::env_var_os("ZIPP_GCSTATS").is_some();
        let born = if oracle {
            vec![0; objs.len()]
        } else {
            Vec::new()
        };
        // Default-on since W9 (B122) — see the `nursery` field doc. The
        // ZIPP_NURSERY opt-in from waves 7-8 is subsumed (harmless if set).
        let nursery = crate::env_var_os("ZIPP_NO_NURSERY").is_none();
        // The pre-interned prefix is pinned and immutable — OLD from birth.
        let gen = if nursery {
            vec![GEN_OLD; objs.len()]
        } else {
            Vec::new()
        };
        let budget_env = crate::env_var("ZIPP_NURSERY_YOUNG_BUDGET")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&v| v >= 1024);
        let nursery_max_minors = crate::env_var("ZIPP_NURSERY_MAX_MINORS")
            .ok()
            .as_deref()
            .and_then(parse_nursery_max_minors)
            .unwrap_or(NURSERY_MAX_MINORS_DEFAULT);
        // W10: an explicit budget (or the adapt kill switch) PINS it — the
        // survival controller below then never moves it.
        let budget_pinned =
            budget_env.is_some() || crate::env_var_os("ZIPP_NO_NURSERY_ADAPT").is_some();
        let young_budget = budget_env.unwrap_or(NURSERY_YOUNG_BUDGET);
        let pretenure_on = crate::env_var_os("ZIPP_NO_PRETENURE").is_none();
        let nonyoung_cache_on = crate::env_var_os("ZIPP_NO_NONYOUNG_CACHE").is_none();
        let valgrain = crate::env_var_os("ZIPP_NO_VALGRAIN_REMSET").is_none();
        let valgrain_small_max = crate::env_var_os("ZIPP_VALGRAIN_SMALL_MAX")
            .and_then(|v| v.to_str().and_then(|v| v.parse::<usize>().ok()))
            .unwrap_or(VALGRAIN_SMALL_MAX_DEFAULT);
        let mut h = Heap {
            objs,
            resident_payload_current: Cell::new(resident_payload_high_water),
            resident_payload_high_water: Cell::new(resident_payload_high_water),
            resident_payload_charged,
            payload_accounting: Cell::new(false),
            courier_batch: Vec::new(),
            courier_stats: [0; 6],
            #[cfg(not(feature = "safe-sandbox"))]
            concat_memo: vec![ConcatMemoEntry::EMPTY; CONCAT_MEMO_SLOTS],
            #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
            concat_memo_raw: 0,
            #[cfg(not(feature = "safe-sandbox"))]
            concat_memo_stats: [0; 2],
            #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
            concat_suffix_memo: None,
            #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
            packed_ascii_slots: Box::new([INTERN_EMPTY; 1024]),
            #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
            concat_suffix_memo_stats: [0; 2],
            courier_small_mass: 0,
            courier_bulk: false,
            #[cfg(not(feature = "safe-sandbox"))]
            val_slab: Box::new([
                ValSlabClass::with_cap(4),
                ValSlabClass::with_cap(5),
                ValSlabClass::with_cap(6),
                ValSlabClass::with_cap(8),
                ValSlabClass::with_cap(16),
                ValSlabClass::with_cap(24),
                ValSlabClass::with_cap(32),
            ]),
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool: std::array::from_fn(|_| Vec::new()),
            #[cfg(feature = "safe-sandbox")]
            safe_obj_pool: Vec::new(),
            #[cfg(feature = "safe-sandbox")]
            safe_arr_pool: Vec::new(),
            #[cfg(feature = "safe-sandbox")]
            safe_pool_bytes: 0,
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_pops: [0; OBJ_POOL_BUCKETS],
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_pops_major: [0; OBJ_POOL_BUCKETS],
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_addr_order: false,
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_refill_start: [0; OBJ_POOL_BUCKETS],
            #[cfg(not(feature = "safe-sandbox"))]
            arr_pool_refill_start: [0; ARR_POOL_CLASSES],
            #[cfg(not(feature = "safe-sandbox"))]
            pool_refill_prefixes_sorted: false,
            #[cfg(not(feature = "safe-sandbox"))]
            arr_pool: std::array::from_fn(|_| Vec::new()),
            #[cfg(not(feature = "safe-sandbox"))]
            byte_pool: std::array::from_fn(|_| Vec::new()),
            #[cfg(not(feature = "safe-sandbox"))]
            byte_pool_asks: [0; BYTE_POOL_CLASSES],
            #[cfg(not(feature = "safe-sandbox"))]
            byte_pool_want: [false; BYTE_POOL_CLASSES],
            #[cfg(not(feature = "safe-sandbox"))]
            upval_pool: Vec::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            upval_pool_pops: 0,
            #[cfg(not(feature = "safe-sandbox"))]
            key_pool: Vec::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            key_pool_used: false,
            #[cfg(not(feature = "safe-sandbox"))]
            key_pool_stats: [0; 3],
            #[cfg(not(feature = "safe-sandbox"))]
            arr_pool_pops: [0; ARR_POOL_CLASSES],
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_refill: false,
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_stats: [0; 3],
            #[cfg(not(feature = "safe-sandbox"))]
            obj_pool_sort_stats: [0; 4],
            thin_alloc: thin_alloc_default(),
            #[cfg(not(feature = "safe-sandbox"))]
            shell_cell: shell_cell_default(),
            #[cfg(not(feature = "safe-sandbox"))]
            shell_cell_stats: [0; 2],
            thin_stats: [0; 6],
            #[cfg(feature = "jit")]
            hot_mirror: {
                // Pre-interned slots are non-empty ASCII strings except `INTERN_EMPTY`.
                let mut hm = vec![HotMirror::STR; versions.len()];
                hm[INTERN_EMPTY as usize] = HotMirror::CLEAR;
                hm
            },
            cell_vals_mirror: vec![Value::UNDEFINED.bits(); versions.len()],
            atoms: Vec::new(),
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            atoms_raw: 0,
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            atoms_words: 0,
            #[cfg(feature = "jit")]
            this_mirror: {
                #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
                let mut tm = vec![Value::UNDEFINED.bits(); versions.len()];
                #[cfg(target_arch = "x86_64")]
                {
                    for b in 0..128usize {
                        tm[b] = 1;
                    }
                    for n in 0..100usize {
                        tm[INTERN_PAD2_START as usize + n] = 2;
                    }
                }
                tm
            },
            #[cfg(feature = "jit")]
            upvals_mirror: {
                #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
                let mut um = vec![0u64; versions.len()];
                #[cfg(target_arch = "x86_64")]
                {
                    for b in 0..128usize {
                        um[b] = STR_MIRROR_INLINE_BIT | (b as u64);
                    }
                    for n in 0..100usize {
                        let d0 = u64::from(b'0' + (n / 10) as u8);
                        let d1 = u64::from(b'0' + (n % 10) as u8);
                        um[INTERN_PAD2_START as usize + n] =
                            STR_MIRROR_INLINE_BIT | d0 | (d1 << 8);
                    }
                }
                um
            },
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            arr_mirror: vec![[0, 0]; versions.len()],
            hot: HeapHot::new(),
            #[cfg(feature = "jit")]
            this_mirror_raw: 0,
            #[cfg(feature = "jit")]
            shape_len_cache: Vec::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ready: std::array::from_fn(|_| ReadyClass {
                next: 0,
                end: 0,
                start: 0,
                buf: Vec::new(),
                batch: READY_BATCH_MIN,
                taken: 0,
                demand: 0,
                uncounted: false,
            }),
            #[cfg(not(feature = "safe-sandbox"))]
            ready_cells: ReadyCells::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ready_closures: ReadyClosures::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ready_funcs: ReadyFuncs::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ready_arrays: ReadyArrays::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            ready_untaken: 0,
            #[cfg(not(feature = "safe-sandbox"))]
            ready_on: ready_objects_enabled()
                && thin_alloc_default()
                && attrs_elide_enabled()
                && crate::bytecode::plan_borrow_enabled(),
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            gen_raw: 0,
            versions,
            spare: 0,
            chain_epoch: 1,
            str_proto_idx: u32::MAX,
            cp_strs: Vec::new(),
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            array_snapshot_epoch: 0,
            free: Vec::new(),
            live,
            gc_requested: false,
            resident_ceiling: usize::MAX,
            non_heap_resident: Cell::new(0),
            // Keep the historical number of collectable allocations before
            // the first GC: the 100 new pad2 prefix slots are permanent OLD
            // objects, not young allocation pressure.
            gc_threshold: GC_MIN_THRESHOLD + INTERN_PREFIX_EXTRA as usize,
            born,
            epoch: 0,
            allocs_epoch: 0,
            oracle,
            young: Vec::new(),
            nursery,
            gen,
            remset: Vec::new(),
            scan_roots: Vec::new(),
            live_at_major: live,
            majors_done: 0,
            // Same offset as gc_threshold: a first minor's occupied count
            // includes these permanent slots, so preserve the old boundary in
            // terms of collectable survivors rather than total prefix size.
            major_at: GC_MIN_THRESHOLD + INTERN_PREFIX_EXTRA as usize,
            big_bytes_since_gc: 0,
            big_triggers: 0,
            payload_since_gc: 0,
            footprint_gc_at: footprint_bytes().saturating_add(FOOTPRINT_STEP),
            footprint_at_look: footprint_bytes(),
            allocs_at_look: live,
            #[cfg(not(feature = "safe-sandbox"))]
            footprint_at_major: footprint_bytes(),
            #[cfg(not(feature = "safe-sandbox"))]
            footprint_settling_major: false,
            swept_total: 0,
            growth_walk_due: false,
            footprint_settling: false,
            major_due: false,
            minors_since_major: 0,
            nursery_max_minors,
            young_budget,
            budget_pinned,
            grew_from_survival: 0,
            grow_hold: 0,
            pretenure: 0,
            pretenure_on,
            nonyoung_cache: Vec::new(),
            nonyoung_cache_valid: false,
            nonyoung_cache_on,
            vremset: Vec::new(),
            valgrain,
            valgrain_small_max,
        };
        h.align_slot_table_capacities();
        h.recache_mirror_raws();
        // The single-character strings and the empty string are atoms. The
        // pad2 table after them is not: a `"07"` literal is a string of its
        // own with the same text.
        for idx in 0..=INTERN_EMPTY {
            h.mark_atom(idx);
        }
        h
    }

    /// Mark the string at `idx` an atom ([`Heap::atoms`]). The caller
    /// guarantees no other atom has its text.
    pub(crate) fn mark_atom(&mut self, idx: u32) {
        debug_assert!(matches!(self.objs.get(idx as usize), Some(HeapObj::Str(_))));
        let w = (idx >> 6) as usize;
        if self.atoms.len() <= w {
            self.atoms.resize((w + 1).next_power_of_two().max(8), 0);
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            {
                self.atoms_raw = self.atoms.as_ptr() as u64;
                self.atoms_words = self.atoms.len() as u64;
            }
        }
        self.atoms[w] |= 1 << (idx & 63);
        if self.nursery {
            self.gen[idx as usize] |= GEN_ATOM;
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.pin_ascii_str_mirror(idx, false);
            #[cfg(not(feature = "safe-sandbox"))]
            {
                let packed = self.upvals_mirror[idx as usize];
                if (packed & STR_MIRROR_INLINE_BIT) != 0 && idx > INTERN_PINNED_END {
                    let slot = (packed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize;
                    self.packed_ascii_slots[slot] = idx;
                }
            }
        }
    }

    /// Whether the slot `idx` holds an atom ([`Heap::atoms`]).
    #[inline]
    pub(crate) fn is_atom(&self, idx: u32) -> bool {
        self.atoms
            .get((idx >> 6) as usize)
            .is_some_and(|w| (w >> (idx & 63)) & 1 != 0)
    }

    #[inline]
    fn clear_atom(&mut self, idx: u32) {
        if let Some(w) = self.atoms.get_mut((idx >> 6) as usize) {
            let mask = 1u64 << (idx & 63);
            if (*w & mask) != 0 {
                *w &= !mask;
            }
        }
    }

    /// Re-cache the raw bases emitted probes and Tier-C entry code read through
    /// the VM. Called after any growth of the parallel vectors (and at boot).
    #[inline]
    fn recache_mirror_raws(&mut self) {
        #[cfg(feature = "jit")]
        {
            self.hot.hot_mirror_raw = self.hot_mirror.as_ptr() as u64;
            self.this_mirror_raw = self.this_mirror.as_ptr() as u64;
            self.hot.upvals_mirror_raw = self.upvals_mirror.as_ptr() as u64;
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.hot.hot_mirror_len = self.hot_mirror.len() as u32;
            self.hot.arr_mirror_raw = self.arr_mirror.as_ptr() as u64;
            self.hot.arr_mirror_len = self.arr_mirror.len() as u32;
        }
        self.hot.cell_vals_mirror_raw = self.cell_vals_mirror.as_ptr() as u64;
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.hot.versions_raw = self.versions.as_ptr() as u64;
            self.hot.objs_raw = self.objs.as_ptr() as u64;
            self.gen_raw = if self.nursery {
                self.gen.as_ptr() as u64
            } else {
                0
            };
        }
        #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
        {
            self.concat_memo_raw = if concat_memo_enabled() && !self.oracle {
                self.concat_memo.as_ptr() as u64
            } else {
                0
            };
        }
    }

    /// True iff slot `idx` holds a non-empty flat `HeapObj::Str`.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn is_flat_str_mirror(&self, idx: usize) -> bool {
        self.hot_mirror[idx].fid == FID_MIRROR_STR
    }

    /// True iff slot `idx` holds a zero-edge GC leaf (no outgoing heap refs and
    /// no `closure_home`/`closure_new_target` entry). Uses the dense 1-byte/slot
    /// `gen` array when the nursery is active, falling back to `hot_mirror` for
    /// flat strings when `ZIPP_NO_NURSERY=1`.
    #[inline(always)]
    pub(crate) fn is_leaf_slot(&self, idx: usize) -> bool {
        if self.nursery {
            (self.gen[idx] & GEN_LEAF) != 0
        } else {
            #[cfg(feature = "jit")]
            {
                self.hot_mirror[idx].fid == FID_MIRROR_STR
            }
            #[cfg(not(feature = "jit"))]
            {
                false
            }
        }
    }

    /// Clear `GEN_LEAF` when attaching an external GC edge (`closure_home` or
    /// `closure_new_target`) to an otherwise leaf callable slot.
    #[inline(always)]
    pub(crate) fn clear_leaf(&mut self, idx: u32) {
        if self.nursery {
            self.gen[idx as usize] &= !GEN_LEAF;
        }
    }

    /// True iff slot `idx` holds a settled dense `HeapObj::Array` with a live
    /// `arr_mirror` entry (no element overlay, no mapped `arguments`, no
    /// virtual length).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline(always)]
    pub(crate) fn arr_mirror_live(&self, idx: u32) -> bool {
        self.arr_mirror[idx as usize][0] != 0
    }

    /// Read dense present element `i` directly through `arr_mirror` when live
    /// (zero `Heap::objs` deref, zero side-table checks).
    #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn arr_mirror_get_fast(&self, idx: u32, i: usize) -> Option<Value> {
        let [ptr, len] = self.arr_mirror[idx as usize];
        if ptr == 0 || i >= len as usize {
            return None;
        }
        // SAFETY: a live `arr_mirror` entry is `[items.as_ptr(), items.len()]`
        // for a live dense `HeapObj::Array` (cleared by every mutating
        // chokepoint, `bump_version`, `replace`, and `free_slot`).
        let v = unsafe { *(ptr as *const Value).add(i) };
        (!v.is_hole()).then_some(v)
    }

    /// Read length of a settled dense `HeapObj::Array` directly through
    /// `arr_mirror` (excludes mapped `arguments` and virtual-length arrays).
    #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn arr_mirror_len_fast(&self, idx: u32) -> Option<usize> {
        let [ptr, len] = self.arr_mirror[idx as usize];
        (ptr != 0).then_some(len as usize)
    }

    /// Re-cache `gen_raw` after a `gen` growth (`push` / `reserve_exact` may
    /// move the buffer; `recache_mirror_raws` runs BEFORE the push in `alloc`).
    #[inline]
    fn recache_gen_raw(&mut self) {
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.gen_raw = if self.nursery {
                self.gen.as_ptr() as u64
            } else {
                0
            };
        }
    }

    /// The B189b upvalue-base mirror entry for `idx` (0 = none) — the
    /// emitted call lane's activation install reads it helper-side too.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn upvals_mirror_of(&self, idx: u32) -> u64 {
        self.upvals_mirror[idx as usize]
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn this_mirror_of(&self, idx: u32) -> u64 {
        self.this_mirror[idx as usize]
    }

    /// Slot `idx`'s hot mirror record, for the interpreter's mirror-guarded
    /// own-data read (`Vm::ic_get_prop_own_hit`), which relies on exactly
    /// the discipline the field documents for the emitted shape-way probes.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn hot_mirror_of(&self, idx: u32) -> HotMirror {
        self.hot_mirror[idx as usize]
    }

    /// Pin slot `idx`'s mirrors permanently unmatchable. For the receivers
    /// `ic_obj_ok` excludes from every property cache (the global object,
    /// %Array.prototype%, realm globals, module namespaces): their live
    /// semantics are layered OVER the ObjMap, the fill/repair path never
    /// touches them (the exclusion returns before it), and several are
    /// populated after allocation without version bumps — so their mirrors
    /// must never hold a guardable shape. The exclusion becomes an invariant
    /// here instead of an accident of shape non-collision (B178 review).
    #[inline]
    pub fn pin_mirror_dict(&mut self, idx: u32) {
        if let HeapObj::Object(m) = &mut self.objs[idx as usize] {
            m.pin_dict();
        }
        #[cfg(feature = "jit")]
        {
            self.hot_mirror[idx as usize] = HotMirror::CLEAR;
            self.this_mirror[idx as usize] = Value::UNDEFINED.bits();
            self.upvals_mirror[idx as usize] = 0;
        }
        self.cell_vals_mirror[idx as usize] = Value::UNDEFINED.bits();
    }

    /// B201: allocate a captured-variable cell holding `initial` — the only
    /// birth path for cells: the marker takes the slot, the authoritative
    /// payload goes straight to the cell-value mirror.
    pub fn alloc_cell(&mut self, initial: Value) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some(idx) = self.ready_cells_take() {
            self.cell_vals_mirror[idx as usize] = initial.bits();
            return idx;
        }
        self.alloc_cell_new(initial)
    }

    fn alloc_cell_new(&mut self, initial: Value) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                #[cfg(feature = "jit")]
                debug_assert_eq!(
                    self.hot_mirror[idx as usize],
                    HotMirror::CLEAR,
                    "free_slot leaves a recycled slot's mirror cleared"
                );
                self.reuse_slot_begin();
                self.reuse_slot_write(idx, HeapObj::Cell);
                self.reuse_slot_stamp(idx);
                self.cell_vals_mirror[idx as usize] = initial.bits();
                return idx;
            }
        }
        let idx = self.alloc(HeapObj::Cell);
        self.cell_vals_mirror[idx as usize] = initial.bits();
        idx
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn ready_cells_take(&mut self) -> Option<u32> {
        let rc = &mut self.ready_cells;
        if rc.next == rc.end && !self.ready_cells_refill() {
            return None;
        }
        let rc = &mut self.ready_cells;
        // SAFETY: `next` is inside `buf`, below `end` (the refill above left at least one).
        let idx = unsafe { *std::ptr::with_exposed_provenance::<u32>(rc.next) };
        rc.next += std::mem::size_of::<u32>();
        Some(idx)
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn ready_cells_refill(&mut self) -> bool {
        if !self.ready_on || self.oracle || self.pretenure != 0 || self.payload_accounting.get() {
            return false;
        }
        let rc = &mut self.ready_cells;
        let used = rc.buf.len();
        rc.taken += used;
        if std::mem::take(&mut rc.uncounted) {
            self.live += used;
            if self.live >= self.gc_threshold {
                self.set_gc_requested(true);
            }
        }
        let rc = &mut self.ready_cells;
        let want = rc.batch;
        rc.batch = (want * 2).min(READY_BATCH_MAX);
        let mut buf = std::mem::take(&mut rc.buf);
        buf.clear();
        buf.reserve(want);
        for _ in 0..want {
            let idx = self.alloc_cell_new(Value::UNDEFINED);
            buf.push(idx);
        }
        self.ready_cells.buf = buf;
        self.ready_cells.open();
        true
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn ready_closures_take(&mut self) -> Option<u32> {
        let rc = &mut self.ready_closures;
        if rc.next == rc.end && !self.ready_closures_refill() {
            return None;
        }
        let rc = &mut self.ready_closures;
        // SAFETY: `next` is inside `buf`, below `end`.
        let idx = unsafe { *std::ptr::with_exposed_provenance::<u32>(rc.next) };
        rc.next += std::mem::size_of::<u32>();
        Some(idx)
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn ready_closures_refill(&mut self) -> bool {
        if !self.ready_on || self.oracle || self.pretenure != 0 || self.payload_accounting.get() {
            return false;
        }
        let rc = &mut self.ready_closures;
        let used = rc.buf.len();
        rc.taken += used;
        if std::mem::take(&mut rc.uncounted) {
            self.live += used;
            if self.live >= self.gc_threshold {
                self.set_gc_requested(true);
            }
        }
        let rc = &mut self.ready_closures;
        let want = rc.batch;
        rc.batch = (want * 2).min(READY_BATCH_MAX);
        let mut buf = std::mem::take(&mut rc.buf);
        buf.clear();
        buf.reserve(want);
        for _ in 0..want {
            let idx = self.alloc_ready_closure_slot();
            buf.push(idx);
        }
        self.ready_closures.buf = buf;
        self.ready_closures.open();
        true
    }

    /// Allocate a fresh untaken ready closure slot with inline `Upvals::empty()`:
    /// zero heap allocation, `HotMirror::CLEAR`, `this_mirror = UNDEFINED`,
    /// `upvals_mirror = 0`, `GEN_YOUNG` with NO `GEN_LEAF` (so once filled by
    /// JIT, GC always traces its upvalues/`this`).
    #[cfg(not(feature = "safe-sandbox"))]
    fn alloc_ready_closure_slot(&mut self) -> u32 {
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                self.reuse_slot_begin();
                self.reuse_slot_write(
                    idx,
                    HeapObj::Closure {
                        func: 0,
                        upvalues: Upvals::empty(),
                        this_val: Value::UNDEFINED,
                    },
                );
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[idx as usize] = HotMirror::CLEAR;
                    self.this_mirror[idx as usize] = Value::UNDEFINED.bits();
                    self.upvals_mirror[idx as usize] = 0;
                }
                self.reuse_slot_stamp(idx);
                return idx;
            }
        }
        let idx = self.alloc_settled(
            HeapObj::Closure {
                func: 0,
                upvalues: Upvals::empty(),
                this_val: Value::UNDEFINED,
            },
            #[cfg(feature = "jit")]
            Some(HotMirror::CLEAR),
            #[cfg(not(feature = "jit"))]
            no_hot_mirror(),
        );
        if self.nursery {
            self.gen[idx as usize] &= !GEN_LEAF;
        }
        #[cfg(feature = "jit")]
        {
            self.this_mirror[idx as usize] = Value::UNDEFINED.bits();
            self.upvals_mirror[idx as usize] = 0;
        }
        idx
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn ready_funcs_take(&mut self) -> Option<u32> {
        let rf = &mut self.ready_funcs;
        if rf.next == rf.end && !self.ready_funcs_refill() {
            return None;
        }
        let rf = &mut self.ready_funcs;
        // SAFETY: `next` is inside `buf`, below `end`.
        let idx = unsafe { *std::ptr::with_exposed_provenance::<u32>(rf.next) };
        rf.next += std::mem::size_of::<u32>();
        Some(idx)
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn ready_funcs_refill(&mut self) -> bool {
        if !self.ready_on || self.oracle || self.pretenure != 0 || self.payload_accounting.get() {
            return false;
        }
        let rf = &mut self.ready_funcs;
        let used = rf.buf.len();
        rf.taken += used;
        if std::mem::take(&mut rf.uncounted) {
            self.live += used;
            if self.live >= self.gc_threshold {
                self.set_gc_requested(true);
            }
        }
        let rf = &mut self.ready_funcs;
        let want = rf.batch;
        rf.batch = (want * 2).min(READY_BATCH_MAX);
        let mut buf = std::mem::take(&mut rf.buf);
        buf.clear();
        buf.reserve(want);
        for _ in 0..want {
            let idx = self.alloc_ready_func_slot();
            buf.push(idx);
        }
        self.ready_funcs.buf = buf;
        self.ready_funcs.open();
        true
    }

    /// Allocate a fresh untaken ready function slot holding `HeapObj::Func(0)`
    /// with `HotMirror { shape: DICT, fid: 0, vals: 0 }` and `GEN_YOUNG | GEN_LEAF`.
    #[cfg(not(feature = "safe-sandbox"))]
    fn alloc_ready_func_slot(&mut self) -> u32 {
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                self.reuse_slot_begin();
                self.reuse_slot_write(idx, HeapObj::Func(0));
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[idx as usize] = HotMirror {
                        shape: crate::shape::DICT,
                        fid: 0,
                        vals: 0,
                    };
                }
                self.reuse_slot_stamp_with(idx, GEN_LEAF);
                return idx;
            }
        }
        self.alloc_settled(
            HeapObj::Func(0),
            #[cfg(feature = "jit")]
            Some(HotMirror {
                shape: crate::shape::DICT,
                fid: 0,
                vals: 0,
            }),
            #[cfg(not(feature = "jit"))]
            no_hot_mirror(),
        )
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn ready_arrays_take(&mut self) -> Option<u32> {
        // Mirror `reuse_slot_begin` / `alloc_settled`: a loop that takes empty
        // arrays from `ready_arrays` and grows each in place to a megabyte
        // allocates nothing else, so the footprint poll must still observe it
        // rather than waiting for a 256-slot batch refill.
        if footprint_bytes() >= self.footprint_gc_at {
            self.note_footprint_growth();
        }
        let ra = &mut self.ready_arrays;
        if ra.next == ra.end && !self.ready_arrays_refill() {
            return None;
        }
        let ra = &mut self.ready_arrays;
        // SAFETY: `next` is inside `buf`, below `end`.
        let idx = unsafe { *std::ptr::with_exposed_provenance::<u32>(ra.next) };
        ra.next += std::mem::size_of::<u32>();
        Some(idx)
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn ready_arrays_refill(&mut self) -> bool {
        if !self.ready_on || self.oracle || self.pretenure != 0 || self.payload_accounting.get() {
            return false;
        }
        let ra = &mut self.ready_arrays;
        let used = ra.buf.len();
        ra.taken += used;
        if std::mem::take(&mut ra.uncounted) {
            self.live += used;
            if self.live >= self.gc_threshold {
                self.set_gc_requested(true);
            }
        }
        let ra = &mut self.ready_arrays;
        let want = ra.batch;
        ra.batch = (want * 2).min(READY_BATCH_MAX);
        let mut buf = std::mem::take(&mut ra.buf);
        buf.clear();
        buf.reserve(want);
        for _ in 0..want {
            let idx = self.alloc_ready_array_slot();
            buf.push(idx);
        }
        self.ready_arrays.buf = buf;
        self.ready_arrays.open();
        true
    }

    /// Allocate a fresh untaken ready array slot backed by a pooled `Vec<Value>`
    /// of capacity `>= READY_ARRAY_CAP`, `len == 0`, `HotMirror::CLEAR`, and a
    /// settled `arr_mirror[idx] = [ptr, 0]`.
    #[cfg(not(feature = "safe-sandbox"))]
    fn alloc_ready_array_slot(&mut self) -> u32 {
        let items = self.take_arr_buf(READY_ARRAY_CAP);
        debug_assert!(items.capacity() >= READY_ARRAY_CAP && items.is_empty());
        self.alloc_array_settled(items)
    }

    /// Take a ready dense array slot (refilling `ready_arrays` on miss) and copy
    /// `src` (`src.len() <= READY_ARRAY_CAP`) directly into its pre-allocated buffer.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn alloc_array_ready(&mut self, src: &[Value]) -> Option<u32> {
        debug_assert!(src.len() <= READY_ARRAY_CAP);
        let idx = self.ready_arrays_take()?;
        let i = idx as usize;
        let HeapObj::Array(items) = &mut self.objs[i] else {
            unreachable!("ready_arrays slot holds Array");
        };
        debug_assert!(items.is_empty() && items.capacity() >= src.len());
        items.extend_from_slice(src);
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.arr_mirror[i] = [items.as_ptr() as u64, items.len() as u64];
        }
        Some(idx)
    }

    /// Allocate a closure from a slice of resolved cell indices, taking from
    /// `ready_closures` (or allocating an inline `Upvals::Inline` slot) with
    /// zero heap `Vec` allocation whenever `cells.len() <= INLINE_UPVALS_CAP`.
    #[allow(dead_code)]
    pub(crate) fn alloc_closure_from_slice(
        &mut self,
        func: u32,
        cells: &[u32],
        this_val: Value,
    ) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if Upvals::can_inline_cells(cells) {
            if let Some(idx) = self.ready_closures_take() {
                let i = idx as usize;
                let HeapObj::Closure {
                    func: f,
                    upvalues,
                    this_val: tv,
                } = &mut self.objs[i]
                else {
                    unreachable!("ready closure slot must hold a Closure")
                };
                *f = func;
                upvalues.set_inline_slice(cells);
                *tv = this_val;
                #[cfg(feature = "jit")]
                let mirror = encode_upvals_mirror(idx, upvalues);
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i].fid = func;
                    if this_val != Value::UNDEFINED {
                        self.this_mirror[i] = this_val.bits();
                    } else {
                        debug_assert_eq!(self.this_mirror[i], Value::UNDEFINED.bits());
                    }
                    self.upvals_mirror[i] = mirror;
                }
                if self.oracle {
                    self.thin_stats[4] += 1;
                }
                return idx;
            }
        }
        let upvals = if Upvals::can_inline_cells(cells) {
            Upvals::from_slice(cells)
        } else {
            let mut v = self.take_upval_buf(cells.len());
            v.extend_from_slice(cells);
            Upvals::Heap(v)
        };
        self.alloc_closure_settled(func, upvals, this_val)
    }

    /// Allocate a closure storing `1..=3` direct immutable `Value`s inline
    /// (`Upvals::Vals`), taking from `ready_closures` when available with zero
    /// `HeapObj::Cell` or `Vec` allocation.
    #[cfg_attr(feature = "safe-sandbox", inline(never))]
    pub(crate) fn alloc_closure_from_vals(
        &mut self,
        func: u32,
        vals: &[Value],
        this_val: Value,
    ) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some(idx) = self.ready_closures_take() {
            let i = idx as usize;
            let HeapObj::Closure {
                func: f,
                upvalues,
                this_val: tv,
            } = &mut self.objs[i]
            else {
                unreachable!("ready closure slot must hold a Closure")
            };
            *f = func;
            *upvalues = Upvals::from_vals(vals);
            *tv = this_val;
            #[cfg(feature = "jit")]
            let mirror = encode_upvals_mirror(idx, upvalues);
            #[cfg(feature = "jit")]
            {
                self.hot_mirror[i].fid = func;
                if this_val != Value::UNDEFINED {
                    self.this_mirror[i] = this_val.bits();
                } else {
                    debug_assert_eq!(self.this_mirror[i], Value::UNDEFINED.bits());
                }
                self.upvals_mirror[i] = mirror;
            }
            if self.oracle {
                self.thin_stats[4] += 1;
            }
            return idx;
        }
        self.alloc_closure_settled(func, Upvals::from_vals(vals), this_val)
    }

    /// An upvalue-cell buffer for a closure with `> INLINE_UPVALS_CAP` captures,
    /// recycled from `upval_pool` when `cap <= UPVAL_POOL_MAX_CAP`.
    #[inline]
    pub(crate) fn take_upval_buf(&mut self, cap: usize) -> Vec<u32> {
        if cap == 0 {
            return Vec::new();
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if cap <= UPVAL_POOL_MAX_CAP {
            self.upval_pool_pops += 1;
            if let Some(mut v) = self.upval_pool.pop() {
                v.clear();
                if v.capacity() < cap {
                    v.reserve(cap.next_power_of_two().max(4));
                }
                return v;
            }
            return Vec::with_capacity(cap.next_power_of_two().max(4));
        }
        Vec::with_capacity(cap)
    }

    /// B220: hand a freed key buffer back to the pool. DELETES are the pool's
    /// best feed by far: the sweep only supplies keys at object death, but a
    /// `delete obj[k]` frees one immediately and the very next append usually
    /// wants one (measured: sweep-only feed served 16.7% of appends).
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn recycle_key_buf(&mut self, k: String) {
        if self.key_pool_used
            && key_pool_enabled()
            && self.key_pool.len() < KEY_POOL_MAX
            && (1..=KEY_POOL_MAX_CAP).contains(&k.capacity())
        {
            if self.oracle {
                self.key_pool_stats[2] += 1;
            }
            self.key_pool.push(k);
        }
    }

    /// B220: an owned key buffer for `key`, recycled when the pool has one.
    /// Identical in every observable way to `key.to_owned()` — same bytes,
    /// same ownership — it just skips the allocator.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn take_key_buf(&mut self, key: &str) -> String {
        self.key_pool_used = true;
        if key_pool_enabled() && key.len() <= KEY_POOL_MAX_CAP {
            if let Some(mut k) = self.key_pool.pop() {
                if self.oracle {
                    self.key_pool_stats[0] += 1;
                }
                k.clear();
                k.push_str(key);
                return k;
            }
        }
        if self.oracle {
            self.key_pool_stats[1] += 1;
        }
        key.to_owned()
    }

    /// B196b: an element buffer for a small dense array being built —
    /// recycled in O(1) from the matching power-of-two bucket when warm
    /// (cleared here; capacity retained), fresh otherwise.
    #[inline]
    pub fn take_arr_buf(&mut self, cap: usize) -> Vec<Value> {
        if cap == 0 {
            return Vec::new();
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if cap <= ARR_POOL_MAX_CAP {
            let cls = arr_pool_take_class(cap);
            if let Some(mut v) = self.arr_pool[cls].pop() {
                self.arr_pool_pops[cls] += 1;
                v.clear();
                debug_assert!(v.capacity() >= cap);
                return v;
            }
            return Vec::with_capacity(ARR_POOL_CAPS[cls]);
        }
        #[cfg(feature = "safe-sandbox")]
        if cap <= 32 {
            if let Some(mut v) = self.pop_safe_arr() {
                v.clear();
                if v.capacity() < cap {
                    v.reserve(cap.next_power_of_two().max(4));
                }
                return v;
            }
            return Vec::with_capacity(cap.next_power_of_two().max(4));
        }
        Vec::with_capacity(cap)
    }

    /// Build a `Vec<Value>` from `slice`, recycling a pooled array buffer when
    /// `slice` is non-empty and within `ARR_POOL_MAX_CAP`.
    #[inline]
    pub(crate) fn take_arr_from_slice(&mut self, slice: &[Value]) -> Vec<Value> {
        if slice.is_empty() {
            return Vec::new();
        }
        let mut v = self.take_arr_buf(slice.len());
        v.extend_from_slice(slice);
        v
    }

    /// Push a single element onto dense array `idx`, taking a recycled buffer
    /// from `arr_pool` when `items` needs to grow within `ARR_POOL_MAX_CAP`
    /// and returning the old buffer to its bucket, avoiding `mi_theap_realloc`.
    #[inline]
    pub(crate) fn array_push_val(&mut self, idx: u32, v: Value) -> Option<usize> {
        #[cfg(not(feature = "safe-sandbox"))]
        if let HeapObj::Array(items) = &self.objs[idx as usize] {
            let len = items.len();
            let cap = items.capacity();
            if len == cap && cap < ARR_POOL_MAX_CAP {
                let want = if cap == 0 {
                    ARR_POOL_CAPS[0]
                } else {
                    (cap * 2).min(ARR_POOL_MAX_CAP)
                };
                let mut fresh = self.take_arr_buf(want);
                if let HeapObj::Array(items) = self.get_mut(idx) {
                    if !items.is_empty() {
                        fresh.extend_from_slice(items);
                    }
                    fresh.push(v);
                    let new_len = fresh.len();
                    let old = std::mem::replace(items, fresh);
                    let old_cap = old.capacity();
                    if (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&old_cap)
                        && obj_pool_enabled()
                    {
                        self.arr_pool[arr_pool_push_class(old_cap)].push(old);
                    }
                    return Some(new_len);
                }
            }
        }
        #[cfg(feature = "safe-sandbox")]
        if matches!(&self.objs[idx as usize], HeapObj::Array(items) if items.capacity() == 0) {
            let mut fresh = self.take_arr_buf(4);
            fresh.push(v);
            if let HeapObj::Array(items) = self.get_mut(idx) {
                *items = fresh;
                return Some(1);
            }
        }
        match self.get_mut(idx) {
            HeapObj::Array(items) => {
                items.push(v);
                Some(items.len())
            }
            _ => None,
        }
    }

    /// Append `(key, val)` onto a `HeapObj::Map` or `HeapObj::WeakMap` slot,
    /// growing `keys` and `vals` from `arr_pool` when within `ARR_POOL_MAX_CAP`
    /// and returning replaced buffers to `arr_pool`. Returns the pushed index.
    #[inline]
    pub(crate) fn map_push_kv(&mut self, idx: u32, key: Value, val: Value) -> Option<usize> {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let grow = match &self.objs[idx as usize] {
                HeapObj::Map { keys, vals } | HeapObj::WeakMap { keys, vals } => {
                    let k_cap = keys.capacity();
                    let v_cap = vals.capacity();
                    let k_grow = keys.len() == k_cap && k_cap < ARR_POOL_MAX_CAP;
                    let v_grow = vals.len() == v_cap && v_cap < ARR_POOL_MAX_CAP;
                    if k_grow || v_grow {
                        Some((k_grow, k_cap, v_grow, v_cap))
                    } else {
                        None
                    }
                }
                _ => return None,
            };
            if let Some((k_grow, k_cap, v_grow, v_cap)) = grow {
                let new_k = k_grow.then(|| {
                    let want = if k_cap == 0 {
                        ARR_POOL_CAPS[0]
                    } else {
                        (k_cap * 2).min(ARR_POOL_MAX_CAP)
                    };
                    self.take_arr_buf(want)
                });
                let new_v = v_grow.then(|| {
                    let want = if v_cap == 0 {
                        ARR_POOL_CAPS[0]
                    } else {
                        (v_cap * 2).min(ARR_POOL_MAX_CAP)
                    };
                    self.take_arr_buf(want)
                });
                let mut old_k: Option<Vec<Value>> = None;
                let mut old_v: Option<Vec<Value>> = None;
                let pos = match self.get_mut(idx) {
                    HeapObj::Map { keys, vals } | HeapObj::WeakMap { keys, vals } => {
                        let p = keys.len();
                        if let Some(mut fk) = new_k {
                            if !keys.is_empty() {
                                fk.extend_from_slice(keys);
                            }
                            fk.push(key);
                            old_k = Some(std::mem::replace(keys, fk));
                        } else {
                            keys.push(key);
                        }
                        if let Some(mut fv) = new_v {
                            if !vals.is_empty() {
                                fv.extend_from_slice(vals);
                            }
                            fv.push(val);
                            old_v = Some(std::mem::replace(vals, fv));
                        } else {
                            vals.push(val);
                        }
                        p
                    }
                    _ => return None,
                };
                let pool_ok = obj_pool_enabled();
                if let Some(old) = old_k {
                    let oc = old.capacity();
                    if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&oc) {
                        self.arr_pool[arr_pool_push_class(oc)].push(old);
                    }
                }
                if let Some(old) = old_v {
                    let oc = old.capacity();
                    if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&oc) {
                        self.arr_pool[arr_pool_push_class(oc)].push(old);
                    }
                }
                return Some(pos);
            }
        }
        match self.get_mut(idx) {
            HeapObj::Map { keys, vals } | HeapObj::WeakMap { keys, vals } => {
                let p = keys.len();
                keys.push(key);
                vals.push(val);
                Some(p)
            }
            _ => None,
        }
    }

    /// Append `val` onto a `HeapObj::Set` or `HeapObj::WeakSet` slot, growing
    /// from `arr_pool` when within `ARR_POOL_MAX_CAP` and returning the old
    /// buffer to `arr_pool`. Returns the pushed index.
    #[inline]
    pub(crate) fn set_push_val(&mut self, idx: u32, val: Value) -> Option<usize> {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let cap_grow = match &self.objs[idx as usize] {
                HeapObj::Set(items) | HeapObj::WeakSet(items) => {
                    let cap = items.capacity();
                    if items.len() == cap && cap < ARR_POOL_MAX_CAP {
                        Some(cap)
                    } else {
                        None
                    }
                }
                _ => return None,
            };
            if let Some(cap) = cap_grow {
                let want = if cap == 0 {
                    ARR_POOL_CAPS[0]
                } else {
                    (cap * 2).min(ARR_POOL_MAX_CAP)
                };
                let mut fresh = self.take_arr_buf(want);
                let (pos, old) = match self.get_mut(idx) {
                    HeapObj::Set(items) | HeapObj::WeakSet(items) => {
                        let p = items.len();
                        if !items.is_empty() {
                            fresh.extend_from_slice(items);
                        }
                        fresh.push(val);
                        (p, std::mem::replace(items, fresh))
                    }
                    _ => return None,
                };
                let old_cap = old.capacity();
                if (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&old_cap) && obj_pool_enabled() {
                    self.arr_pool[arr_pool_push_class(old_cap)].push(old);
                }
                return Some(pos);
            }
        }
        match self.get_mut(idx) {
            HeapObj::Set(items) | HeapObj::WeakSet(items) => {
                let p = items.len();
                items.push(val);
                Some(p)
            }
            _ => None,
        }
    }

    /// Push a slice of elements onto dense array `idx`, recycling from `arr_pool`
    /// when growth stays within `ARR_POOL_MAX_CAP`.
    #[inline]
    pub(crate) fn array_push_slice(&mut self, idx: u32, vals: &[Value]) -> Option<usize> {
        #[cfg(not(feature = "safe-sandbox"))]
        if !vals.is_empty() {
            if let HeapObj::Array(items) = &self.objs[idx as usize] {
                let len = items.len();
                let cap = items.capacity();
                let need = len.saturating_add(vals.len());
                if need > cap && need <= ARR_POOL_MAX_CAP {
                    let want = if cap == 0 {
                        need.max(ARR_POOL_CAPS[0])
                    } else {
                        need.max((cap * 2).min(ARR_POOL_MAX_CAP))
                    };
                    let mut fresh = self.take_arr_buf(want);
                    if let HeapObj::Array(items) = self.get_mut(idx) {
                        if !items.is_empty() {
                            fresh.extend_from_slice(items);
                        }
                        fresh.extend_from_slice(vals);
                        let n = fresh.len();
                        let old = std::mem::replace(items, fresh);
                        let old_cap = old.capacity();
                        if (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&old_cap)
                            && obj_pool_enabled()
                        {
                            self.arr_pool[arr_pool_push_class(old_cap)].push(old);
                        }
                        return Some(n);
                    }
                }
            }
        }
        match self.get_mut(idx) {
            HeapObj::Array(items) => {
                items.extend_from_slice(vals);
                Some(items.len())
            }
            _ => None,
        }
    }

    /// Extend dense Array `dst` directly from dense Array `src` (`dst != src`)
    /// without allocating a temporary `Vec<Value>`, returning `false` if `src`
    /// contains any hole (caller falls back to prototype-aware spread).
    #[inline]
    pub(crate) fn array_extend_from_array(&mut self, dst: u32, src: u32) -> bool {
        if dst == src {
            return false;
        }
        let (di, si) = (dst as usize, src as usize);
        #[allow(unused_variables)]
        let (need, old_cap, src_len) = match (&self.objs[di], &self.objs[si]) {
            (HeapObj::Array(d), HeapObj::Array(s)) => {
                if Value::any_hole(s) {
                    return false;
                }
                (d.len().saturating_add(s.len()), d.capacity(), s.len())
            }
            _ => return false,
        };
        if src_len == 0 {
            return true;
        }
        if self.nursery && self.gen[di] & GEN_STATE == GEN_OLD {
            self.dirty(dst);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.dirty_array_snapshots();
            self.arr_mirror[di] = [0, 0];
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if need > old_cap && need <= ARR_POOL_MAX_CAP {
            let want = if old_cap == 0 {
                need.max(ARR_POOL_CAPS[0])
            } else {
                need.max((old_cap * 2).min(ARR_POOL_MAX_CAP))
            };
            let mut fresh = self.take_arr_buf(want);
            if let (HeapObj::Array(d), HeapObj::Array(s)) = (&self.objs[di], &self.objs[si]) {
                if !d.is_empty() {
                    fresh.extend_from_slice(d);
                }
                fresh.extend_from_slice(s);
            }
            if let HeapObj::Array(d) = &mut self.objs[di] {
                let old = std::mem::replace(d, fresh);
                let ocap = old.capacity();
                if (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&ocap) && obj_pool_enabled() {
                    self.arr_pool[arr_pool_push_class(ocap)].push(old);
                }
            }
            return true;
        }
        let (d_obj, s_obj) = if di < si {
            let (left, right) = self.objs.split_at_mut(si);
            (&mut left[di], &right[0])
        } else {
            let (left, right) = self.objs.split_at_mut(di);
            (&mut right[0], &left[si])
        };
        if let (HeapObj::Array(d), HeapObj::Array(s)) = (d_obj, s_obj) {
            d.extend_from_slice(s);
            true
        } else {
            false
        }
    }

    /// Extend dense Array `dst` directly from `HeapObj::Set` `src` (skipping
    /// tombstoned holes) without allocating a temporary `Vec<Value>`.
    #[inline]
    pub(crate) fn array_extend_from_set(&mut self, dst: u32, src: u32) -> bool {
        if dst == src {
            return false;
        }
        let (di, si) = (dst as usize, src as usize);
        #[allow(unused_variables)]
        let (d_len, old_cap, s_len) = match (&self.objs[di], &self.objs[si]) {
            (HeapObj::Array(d), HeapObj::Set(s)) => (d.len(), d.capacity(), s.len()),
            _ => return false,
        };
        if s_len == 0 {
            return true;
        }
        if self.nursery && self.gen[di] & GEN_STATE == GEN_OLD {
            self.dirty(dst);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            self.dirty_array_snapshots();
            self.arr_mirror[di] = [0, 0];
        }
        #[allow(unused_variables)]
        let need = d_len.saturating_add(s_len);
        #[cfg(not(feature = "safe-sandbox"))]
        if need > old_cap && need <= ARR_POOL_MAX_CAP {
            let want = if old_cap == 0 {
                need.max(ARR_POOL_CAPS[0])
            } else {
                need.max((old_cap * 2).min(ARR_POOL_MAX_CAP))
            };
            let mut fresh = self.take_arr_buf(want);
            if let (HeapObj::Array(d), HeapObj::Set(s)) = (&self.objs[di], &self.objs[si]) {
                if !d.is_empty() {
                    fresh.extend_from_slice(d);
                }
                for &v in s {
                    if !v.is_hole() {
                        fresh.push(v);
                    }
                }
            }
            if let HeapObj::Array(d) = &mut self.objs[di] {
                let old = std::mem::replace(d, fresh);
                let ocap = old.capacity();
                if (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&ocap) && obj_pool_enabled() {
                    self.arr_pool[arr_pool_push_class(ocap)].push(old);
                }
            }
            return true;
        }
        let (d_obj, s_obj) = if di < si {
            let (left, right) = self.objs.split_at_mut(si);
            (&mut left[di], &right[0])
        } else {
            let (left, right) = self.objs.split_at_mut(di);
            (&mut right[0], &left[si])
        };
        if let (HeapObj::Array(d), HeapObj::Set(s)) = (d_obj, s_obj) {
            d.reserve(s.len());
            for &v in s {
                if !v.is_hole() {
                    d.push(v);
                }
            }
            true
        } else {
            false
        }
    }

    /// Shallow-clone a dense, hole-free `HeapObj::Array` at `src` into a fresh
    /// settled Array slot, using `ready_arrays` or `arr_pool` when it fits.
    #[inline]
    pub(crate) fn clone_dense_array_pooled(&mut self, src: u32) -> Option<u32> {
        let len = match &self.objs[src as usize] {
            HeapObj::Array(items) if !Value::any_hole(items) => items.len(),
            _ => return None,
        };
        #[cfg(not(feature = "safe-sandbox"))]
        if len <= READY_ARRAY_CAP {
            if let Some(dst) = self.ready_arrays_take() {
                let (di, si) = (dst as usize, src as usize);
                if len > 0 {
                    let (d_obj, s_obj) = if di < si {
                        let (left, right) = self.objs.split_at_mut(si);
                        (&mut left[di], &right[0])
                    } else {
                        let (left, right) = self.objs.split_at_mut(di);
                        (&mut right[0], &left[si])
                    };
                    if let (HeapObj::Array(d), HeapObj::Array(s)) = (d_obj, s_obj) {
                        d.extend_from_slice(s);
                        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                        {
                            self.arr_mirror[di] = [d.as_ptr() as u64, d.len() as u64];
                        }
                    }
                }
                return Some(dst);
            }
        }
        let mut buf = self.take_arr_buf(len);
        if let HeapObj::Array(items) = &self.objs[src as usize] {
            buf.extend_from_slice(items);
        }
        Some(self.alloc_array_settled(buf))
    }

    /// Clone a `HeapObj::Set` (skipping tombstoned holes) into a fresh settled
    /// Array slot, reusing `arr_pool` when it fits.
    #[inline]
    pub(crate) fn clone_set_to_array_pooled(&mut self, src: u32) -> Option<u32> {
        let cap = match &self.objs[src as usize] {
            HeapObj::Set(items) => items.len(),
            _ => return None,
        };
        let mut buf = self.take_arr_buf(cap);
        if let HeapObj::Set(items) = &self.objs[src as usize] {
            for &v in items {
                if !v.is_hole() {
                    buf.push(v);
                }
            }
        }
        Some(self.alloc_array_settled(buf))
    }

    /// Fast in-place `{ ...src }` copy into an empty plain target object `dst`,
    /// keeping `dst` on `ValStore::Slab` (zero `Vec::to_vec` malloc when `n` fits
    /// a slab class) and preserving `PropKeys::Planned` and shape.
    /// Returns `true` if handled, `false` to fall back to `spread_copy` / general path.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn spread_copy_into_empty(&mut self, dst: u32, src: u32) -> bool {
        if dst == src || !self.thin_alloc {
            return false;
        }
        let (di, si) = (dst as usize, src as usize);
        let n = match (&self.objs[si], &self.objs[di]) {
            (HeapObj::Object(sm), HeapObj::Object(tm))
                if !sm.is_ctor
                    && matches!(sm.attrs, PropAttrs::AllData { .. })
                    && !sm.has_holes()
                    && !sm.has_element_key
                    && !sm.keys.iter().any(|k| k.starts_with("@@"))
                    && tm.is_empty()
                    && tm.extensible
                    && tm.class.is_none()
                    && !tm.class_proto
                    && !tm.is_ctor =>
            {
                sm.keys.len()
            }
            _ => return false,
        };
        if n == 0 {
            return true;
        }
        let Some(sc) = val_slab_class(n) else {
            return false;
        };
        // Nursery write barrier if `dst` is already OLD.
        if self.nursery && self.gen[di] & GEN_STATE == GEN_OLD {
            if self.valgrain && !self.holder_is_small(dst) {
                let mut tmp = [Value::UNDEFINED; 32];
                debug_assert!(n <= 32);
                if let HeapObj::Object(sm) = &self.objs[si] {
                    tmp[..n].copy_from_slice(&sm.vals_slice()[..n]);
                }
                for &v in &tmp[..n] {
                    if v.is_heap() {
                        self.write_barrier_val(dst, v);
                    }
                }
            } else {
                let any_young = match &self.objs[si] {
                    HeapObj::Object(sm) => sm.vals_slice()[..n]
                        .iter()
                        .any(|v| v.is_heap() && self.gen[v.heap_index() as usize] & GEN_STATE == GEN_YOUNG),
                    _ => false,
                };
                if any_young {
                    self.dirty(dst);
                }
            }
        }
        let owner_addr = std::ptr::from_mut(&mut self.val_slab[sc as usize]).expose_provenance();
        let reuse_base = match &mut self.objs[di] {
            HeapObj::Object(tm) => match &tm.vals {
                ValStore::Slab {
                    base,
                    owner_and_len,
                } if *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK == owner_addr => Some(*base),
                _ => {
                    tm.vals.strip_slab();
                    None
                }
            },
            _ => return false,
        };
        let base = match reuse_base {
            Some(b) => b,
            None => self.val_slab[sc as usize].alloc_cell(val_slab_class_cap(sc)),
        };
        let (d_obj, s_obj) = if di < si {
            let (left, right) = self.objs.split_at_mut(si);
            (&mut left[di], &right[0])
        } else {
            let (left, right) = self.objs.split_at_mut(di);
            (&mut right[0], &left[si])
        };
        let (HeapObj::Object(tm), HeapObj::Object(sm)) = (d_obj, s_obj) else {
            return false;
        };
        // SAFETY: `base` is an exclusive slab cell of capacity >= n; `sm` and `tm` are distinct.
        unsafe {
            copy_vals_by_word(
                sm.vals_slice().as_ptr(),
                std::ptr::with_exposed_provenance_mut::<Value>(base),
                n,
            );
        }
        tm.vals = ValStore::Slab {
            base,
            owner_and_len: owner_addr | n,
        };
        tm.set_keys(sm.keys.clone());
        tm.attrs = PropAttrs::AllData { len: n as u32 };
        tm.shape = sm.shape;
        tm.index = sm.index.clone();
        tm.numeric_index = sm.numeric_index.clone();
        tm.has_element_key = sm.has_element_key;
        tm.extra_flags = sm.extra_flags & OBJ_FLAG_PLANNED_FAILED;
        self.bump_version(dst);
        true
    }

    /// A byte buffer for a new string's bytes — recycled from `byte_pool`
    /// when the matching size class has one (cleared here), fresh otherwise.
    /// Hand it to a `JsStr` constructor; a buffer that ends up unused goes
    /// back through `return_byte_buf`.
    #[inline]
    pub(crate) fn take_byte_buf(&mut self, cap: usize) -> Vec<u8> {
        if cap == 0 {
            return Vec::new();
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if cap <= BYTE_POOL_MAX_CAP {
            let cls = byte_pool_take_class(cap);
            self.byte_pool_asks[cls] += 1;
            if let Some(mut v) = self.byte_pool[cls].pop() {
                v.clear();
                debug_assert!(v.capacity() >= cap);
                return v;
            }
            return Vec::with_capacity(BYTE_POOL_CAPS[cls]);
        }
        Vec::with_capacity(cap)
    }

    /// Pop a pooled byte buffer if one is already warm for `cap`, without
    /// allocating or bumping demand when none is available.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn try_take_byte_buf_pooled(&mut self, cap: usize) -> Vec<u8> {
        if cap > 0 && cap <= BYTE_POOL_MAX_CAP {
            let cls = byte_pool_take_class(cap);
            if let Some(mut v) = self.byte_pool[cls].pop() {
                v.clear();
                debug_assert!(v.capacity() >= cap);
                return v;
            }
        }
        Vec::new()
    }

    /// Give back a buffer `take_byte_buf` handed out that was not used.
    #[cfg_attr(not(feature = "python"), allow(dead_code))]
    #[inline]
    pub(crate) fn return_byte_buf(&mut self, v: Vec<u8>) {
        #[cfg(not(feature = "safe-sandbox"))]
        if (BYTE_POOL_CAPS[0]..=BYTE_POOL_MAX_CAP).contains(&v.capacity()) {
            let cls = byte_pool_push_class(v.capacity());
            self.byte_pool[cls].push(v);
            return;
        }
        drop(v);
    }

    /// Record demand for a byte-pool size class when a caller allocated or used
    /// a pooled buffer via `try_take_byte_buf_pooled` (e.g. a matching RegExp
    /// replace) so subsequent minor sweeps retain buffers for that class.
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    #[inline]
    pub(crate) fn note_byte_buf_demand(&mut self, cap: usize) {
        #[cfg(not(feature = "safe-sandbox"))]
        if (BYTE_POOL_CAPS[0]..=BYTE_POOL_MAX_CAP).contains(&cap) {
            let cls = byte_pool_push_class(cap);
            self.byte_pool_asks[cls] += 1;
        }
        #[cfg(feature = "safe-sandbox")]
        let _ = cap;
    }

    /// B187 stage 2: allocate a FINALIZE-BORN literal with its values in the
    /// slab — one call fusing cell allocation, map construction and the
    /// ordinary slot allocation (whose bookkeeping, mirrors included, stays
    /// authoritative). `ZIPP_NO_VAL_SLAB=1` keeps the historical `Vec` form.
    pub fn alloc_finalized(
        &mut self,
        plan: &crate::bytecode::StaticKeyPlan,
        vals: &[Value],
        shape: u32,
    ) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc {
            // SAFETY: no borrowed handle is minted.
            return unsafe { self.alloc_finalized_thin(plan, vals, shape, false) };
        }
        #[cfg(not(feature = "safe-sandbox"))]
        let store = match val_slab_class(vals.len()) {
            Some(class) if val_slab_enabled() => {
                let cap = val_slab_class_cap(class);
                let owner = &mut self.val_slab[class as usize];
                let owner_addr = std::ptr::from_mut(&mut *owner).expose_provenance();
                debug_assert_eq!(owner_addr & VAL_SLAB_OWNER_LEN_MASK, 0);
                debug_assert!((1..=32).contains(&vals.len()) && vals.len() <= cap);
                let owner_and_len = owner_addr | vals.len();
                let base = owner.alloc_cell(cap);
                // SAFETY: the cell has `cap >= vals.len()` slots inside a
                // live, immovable chunk this heap owns; no other reference
                // aims at it (fresh from the free list or the cursor).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        vals.as_ptr(),
                        std::ptr::with_exposed_provenance_mut::<Value>(base),
                        vals.len(),
                    );
                }
                ValStore::Slab {
                    base,
                    owner_and_len,
                }
            }
            _ => ValStore::Vec(vals.to_vec()),
        };
        #[cfg(feature = "safe-sandbox")]
        let _ = ();

        // B187 stage 3 / B239: serve the box from the recycle pool when the
        // sweep has stocked it and REFIT it in place — same plan, same Arc,
        // no allocator round-trip and no refcount traffic on the hot path.
        #[cfg(not(feature = "safe-sandbox"))]
        let boxed = match self.pop_obj_shell_for_class(None) {
            Some(mut b) => {
                // B258: only the thin path fills an attached slab cell in
                // place; this path returns it first (a no-op for a stripped
                // shell), so neither refit form below can drop a live cell.
                b.vals.strip_slab();
                if shell_refit_enabled() {
                    b.refit_finalized(plan, store, shape);
                } else {
                    *b = ObjMap::finalized_from_store(plan.clone(), store, shape);
                }
                b
            }
            None => Box::new(ObjMap::finalized_from_store(plan.clone(), store, shape)),
        };
        #[cfg(feature = "safe-sandbox")]
        let boxed = match self.pop_safe_obj() {
            Some(mut b) => {
                b.refit_finalized_safe(plan, vals, shape);
                b
            }
            None => Box::new(ObjMap::finalized_from_store(
                plan.clone(),
                ValStore::Vec(vals.to_vec()),
                shape,
            )),
        };
        // B238: the shape came in as an argument and the store pointer is in
        // hand, so the mirror needs no rediscovery.
        self.alloc_object_settled(boxed, shape)
    }

    /// [`Heap::alloc_finalized`] for a literal site's own plan: the object's
    /// keys BORROW the plan (see [`PlanHandle`]), so neither this allocation
    /// nor a later refit of its shell to another site changes a plan's count.
    ///
    /// # Safety
    ///
    /// `plan` must outlive this heap: an entry of an installed `FuncProto`'s
    /// `static_key_plans` (the program, eval arena and leaked programs all
    /// outlive the VM that owns the heap).
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) unsafe fn alloc_finalized_borrowed(
        &mut self,
        plan: &crate::bytecode::StaticKeyPlan,
        vals: &[Value],
        shape: u32,
    ) -> u32 {
        if self.thin_alloc && crate::bytecode::plan_borrow_enabled() {
            // SAFETY: this function's contract.
            return unsafe { self.alloc_finalized_thin(plan, vals, shape, true) };
        }
        self.alloc_finalized(plan, vals, shape)
    }

    /// [`Heap::alloc_finalized`] for a plan that lives as long as the
    /// process (an engine-made object such as an iterator result): borrowed
    /// like a literal site's, with no unsafe contract left to the caller.
    #[inline]
    pub(crate) fn alloc_finalized_static(
        &mut self,
        plan: &'static crate::bytecode::StaticKeyPlan,
        vals: &[Value],
        shape: u32,
    ) -> u32 {
        // SAFETY: a `'static` plan outlives this heap.
        #[cfg(not(feature = "safe-sandbox"))]
        return unsafe { self.alloc_finalized_borrowed(plan, vals, shape) };
        #[cfg(feature = "safe-sandbox")]
        self.alloc_finalized(plan, vals, shape)
    }

    /// B257: the thin twin of [`Heap::alloc_finalized`] — the same slab
    /// cell, pool pop and in-place refit, with the allocation-mode latches
    /// already folded into `thin_alloc` and the occupant installed by
    /// the known-variant slot write instead of the generic 80-byte-enum
    /// move. Reachable only with `thin_alloc` set, which implies the slab,
    /// the shell refit and the settled mirror are all on and the static-key
    /// statistics are off — exactly the configuration whose general-path
    /// behaviour this reproduces.
    ///
    /// # Safety
    ///
    /// With `borrow` set, `plan` must meet [`PlanHandle::borrowed`]'s contract.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    unsafe fn alloc_finalized_thin(
        &mut self,
        plan: &crate::bytecode::StaticKeyPlan,
        vals: &[Value],
        shape: u32,
        borrow: bool,
    ) -> u32 {
        debug_assert!(self.thin_alloc);
        let class = val_slab_class(vals.len());
        if borrow && !plan.has_element_key() && vals.len() < PLANNED_INDEX_THRESHOLD {
            if let Some(ready) = class.and_then(|c| self.ready_take(c as usize)) {
                // SAFETY: the cell has room for this class, and is unaliased
                // (its object is unreachable); `vals` may be the register
                // window, which is not the cell. The plan: this function's
                // contract.
                unsafe {
                    copy_vals_by_word(
                        vals.as_ptr(),
                        std::ptr::with_exposed_provenance_mut::<Value>(ready.vals),
                        vals.len(),
                    );
                    (*std::ptr::with_exposed_provenance_mut::<ObjMap>(ready.map)).ready_fill(plan, vals.len(), shape);
                }
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[ready.idx as usize].shape = shape;
                }
                return ready.idx;
            }
        }
        // B258: the pooled shell is popped FIRST so the slab cell it may
        // still carry (see `free_slot`'s pool arm) can hold THIS literal's
        // values: same class means `cap >= vals.len()`, and the copy below
        // then lands in the cell the shell already owns — no `free_cell` at
        // the death and no `alloc_cell` here. A cell of another class, or
        // one this literal cannot use (no class), goes home at this point
        // instead, which is where the pre-B258 sweep returned it; a shell
        // pooled with a `Vec` store (the latch off, or a spilled shell) has
        // nothing to strip.
        //
        // Safe points: none between the pop and the slot write below. The
        // pop, the class test, the strip and the copy allocate nothing on
        // the heap (a `Box::new` on the pool-miss path is a malloc, not a
        // collection), so neither `shell` nor `reuse_base` can be stale.
        let wanted_owner = class
            .map(|c| std::ptr::from_ref(&self.val_slab[c as usize]).expose_provenance());
        let mut shell = self.pop_obj_shell_for_class(class);
        // The pool is the last sweep's dead shells, long cold by the time a
        // literal pops one. Ask for the shell after next now, and for the
        // value cell of the next one, whose map that request brought in at
        // the previous pop.
        let prefetch_bucket = class.map_or(OBJ_POOL_OTHER, |c| c as usize);
        let pool = &self.obj_pool[prefetch_bucket];
        let pooled = pool.len();
        if pooled >= 2 {
            prefetch_line::<ObjMap>(&*pool[pooled - 2]);
        }
        if let Some(next) = pool.last() {
            if let ValStore::Slab { base, .. } = &next.vals {
                prefetch_line(std::ptr::with_exposed_provenance::<Value>(*base));
            }
        }
        let mut reuse_base = None;
        if let Some(b) = shell.as_deref_mut() {
            let attached = match &b.vals {
                ValStore::Slab {
                    base,
                    owner_and_len,
                } => Some((*base, *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK)),
                ValStore::Vec(_) => None,
            };
            if let Some((base, owner)) = attached {
                if wanted_owner == Some(owner) {
                    reuse_base = Some(base);
                    if self.oracle {
                        self.shell_cell_stats[0] += 1;
                    }
                } else {
                    b.vals.strip_slab();
                    if self.oracle {
                        self.shell_cell_stats[1] += 1;
                    }
                }
            }
        }
        // `None`: the shell keeps its own store, the cell the values went
        // into, with this literal's length set in place.
        let store = match class {
            Some(_) if reuse_base.is_some() => {
                let base = reuse_base.unwrap_or_default();
                // SAFETY: (B258) the cell this same class carved for the
                // pooled shell's previous occupant, `cap >= vals.len()` slots
                // in a live, immovable chunk this heap owns; that occupant's
                // slot holds the sweep's tombstone and its mirror was cleared
                // and version bumped by `free_slot`, so no safe or emitted
                // reference reaches the cell. `vals` may point straight into
                // the VM's register window (the JIT helper passes it through
                // without staging): the window is a root, the collector is
                // non-moving and cannot run between the caller's poll and
                // this copy, and the slab cell is not part of the window.
                unsafe {
                    copy_vals_by_word(
                        vals.as_ptr(),
                        std::ptr::with_exposed_provenance_mut::<Value>(base),
                        vals.len(),
                    );
                }
                if let Some(ValStore::Slab { owner_and_len, .. }) = shell.as_deref_mut().map(|b| &mut b.vals) {
                    *owner_and_len = (*owner_and_len & !VAL_SLAB_OWNER_LEN_MASK) | vals.len();
                }
                None
            }
            Some(class) => {
                let cap = val_slab_class_cap(class);
                let owner = &mut self.val_slab[class as usize];
                let owner_addr = std::ptr::from_mut(&mut *owner).expose_provenance();
                debug_assert_eq!(owner_addr & VAL_SLAB_OWNER_LEN_MASK, 0);
                debug_assert!((1..=32).contains(&vals.len()) && vals.len() <= cap);
                let owner_and_len = owner_addr | vals.len();
                let base = owner.alloc_cell(cap);
                // SAFETY: as in `alloc_finalized` — a cell of `cap >=
                // vals.len()` slots inside a live, immovable chunk this heap
                // owns, aliased by nothing: fresh from this class's free list
                // or cursor. The window's `vals` as above.
                unsafe {
                    copy_vals_by_word(
                        vals.as_ptr(),
                        std::ptr::with_exposed_provenance_mut::<Value>(base),
                        vals.len(),
                    );
                }
                Some(ValStore::Slab {
                    base,
                    owner_and_len,
                })
            }
            None => Some(ValStore::Vec(vals.to_vec())),
        };
        let boxed = match shell {
            Some(mut b) => {
                // SAFETY: this function's contract.
                unsafe { b.refit_finalized_no_stats(plan, store, shape, borrow) };
                b
            }
            // Only a pooled shell supplies a cell to keep.
            None => Box::new(ObjMap::finalized_from_store_no_stats(
                if borrow {
                    // SAFETY: this function's contract.
                    unsafe { PlanHandle::borrowed(plan) }
                } else {
                    PlanHandle::owned(plan.clone())
                },
                store.unwrap_or_else(|| unreachable!("a kept store needs a shell")),
                shape,
            )),
        };
        if self.oracle {
            self.thin_stats[0] += 1;
        }
        self.alloc_object_settled_thin(boxed, shape)
    }

    /// The next ready object of slab class `class`, refilling the buffer when
    /// it is out. `None`: this heap is not using them.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn ready_take(&mut self, class: usize) -> Option<ReadyObj> {
        let r = &mut self.ready[class];
        if r.next == r.end && !self.ready_refill(class) {
            return None;
        }
        let r = &mut self.ready[class];
        // SAFETY: `next` is inside `buf`, below `end` (the refill above left
        // at least one).
        let e = unsafe { *std::ptr::with_exposed_provenance::<ReadyObj>(r.next) };
        r.next += std::mem::size_of::<ReadyObj>();
        Some(e)
    }

    /// Make the next batch of ready objects of `class`. The allocating path
    /// makes each, so its accounting, its collection trigger and its growth
    /// are the ordinary ones; `false` when a heap is in a mode that must see
    /// every value stored (an audit, an oracle) or a young object would not
    /// be young (a pretenure scope), whose inline stores have no barrier.
    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn ready_refill(&mut self, class: usize) -> bool {
        if !self.ready_on || self.oracle || self.pretenure != 0 || self.payload_accounting.get() {
            return false;
        }
        let cap = val_slab_class_cap(class as u8);
        let r = &mut self.ready[class];
        let used = r.buf.len();
        r.taken += used;
        if std::mem::take(&mut r.uncounted) {
            self.live += used;
            if self.live >= self.gc_threshold {
                self.set_gc_requested(true);
            }
        }
        let r = &mut self.ready[class];
        let want = r.batch;
        r.batch = (want * 2).min(READY_BATCH_MAX);
        let mut buf = std::mem::take(&mut r.buf);
        buf.clear();
        buf.reserve(want);
        let empty = empty_key_plan();
        for _ in 0..want {
            let idx = self.alloc_ctor_object_new_with_empty(cap, None, empty);
            let HeapObj::Object(m) = &mut self.objs[idx as usize] else {
                unreachable!("alloc_ctor_object_new made an object")
            };
            buf.push(ReadyObj {
                map: std::ptr::from_mut::<ObjMap>(&mut **m).expose_provenance(),
                vals: m.vals.as_ptr().expose_provenance(),
                idx,
            });
        }
        self.ready[class].buf = buf;
        self.ready[class].open();
        true
    }

    /// Before a minor's sweep: whether it may make ready objects, the
    /// classes' buffers emptied for it if so.
    #[cfg(not(feature = "safe-sandbox"))]
    fn ready_recycle_begin(&mut self) -> bool {
        if !self.ready_on || self.oracle || self.pretenure != 0 || self.payload_accounting.get() {
            return false;
        }
        // A window longer than the young budget would put the next collection
        // past it, where the budget's own controller cannot see survival.
        let budget = self.young_budget;
        for r in &mut self.ready {
            r.demand = r.demand.min(budget);
            r.buf.clear();
            r.buf.reserve(r.demand);
        }
        self.ready_cells.demand = self.ready_cells.demand.min(budget);
        self.ready_cells.buf.clear();
        self.ready_cells.buf.reserve(self.ready_cells.demand);
        self.ready_closures.demand = self.ready_closures.demand.min(budget);
        self.ready_closures.buf.clear();
        self.ready_closures.buf.reserve(self.ready_closures.demand);
        self.ready_funcs.demand = self.ready_funcs.demand.min(budget);
        self.ready_funcs.buf.clear();
        self.ready_funcs.buf.reserve(self.ready_funcs.demand);
        self.ready_arrays.demand = self.ready_arrays.demand.min(budget);
        self.ready_arrays.buf.clear();
        self.ready_arrays.buf.reserve(self.ready_arrays.demand);
        true
    }

    /// After a minor's sweep: open the windows it filled.
    #[cfg(not(feature = "safe-sandbox"))]
    fn ready_recycle_end(&mut self) {
        for r in &mut self.ready {
            r.open();
            r.uncounted = !r.buf.is_empty();
        }
        self.ready_cells.open();
        self.ready_cells.uncounted = !self.ready_cells.buf.is_empty();
        self.ready_closures.open();
        self.ready_closures.uncounted = !self.ready_closures.buf.is_empty();
        self.ready_funcs.open();
        self.ready_funcs.uncounted = !self.ready_funcs.buf.is_empty();
        self.ready_arrays.open();
        self.ready_arrays.uncounted = !self.ready_arrays.buf.is_empty();
    }

    /// Forget the ready objects not taken: a collection is about to run, and
    /// they are garbage like any other (see [`ReadyClass`]).
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn ready_abandon(&mut self) {
        self.ready_untaken = 0;
        for r in &mut self.ready {
            self.ready_untaken += (r.end - r.next) / std::mem::size_of::<ReadyObj>();
            let used = (r.next - r.start) / std::mem::size_of::<ReadyObj>();
            r.demand = (r.taken + used) * 5 / 4;
            r.taken = 0;
            r.start = r.end;
            r.next = r.end;
            r.buf.clear();
            r.uncounted = false;
        }
        let rc = &mut self.ready_cells;
        self.ready_untaken += (rc.end - rc.next) / std::mem::size_of::<u32>();
        let used = (rc.next - rc.start) / std::mem::size_of::<u32>();
        rc.demand = (rc.taken + used) * 5 / 4;
        rc.taken = 0;
        rc.start = rc.end;
        rc.next = rc.end;
        rc.buf.clear();
        rc.uncounted = false;

        let rl = &mut self.ready_closures;
        self.ready_untaken += (rl.end - rl.next) / std::mem::size_of::<u32>();
        let used = (rl.next - rl.start) / std::mem::size_of::<u32>();
        rl.demand = (rl.taken + used) * 5 / 4;
        rl.taken = 0;
        rl.start = rl.end;
        rl.next = rl.end;
        rl.buf.clear();
        rl.uncounted = false;

        let rf = &mut self.ready_funcs;
        self.ready_untaken += (rf.end - rf.next) / std::mem::size_of::<u32>();
        let used = (rf.next - rf.start) / std::mem::size_of::<u32>();
        rf.demand = (rf.taken + used) * 5 / 4;
        rf.taken = 0;
        rf.start = rf.end;
        rf.next = rf.end;
        rf.buf.clear();
        rf.uncounted = false;

        let ra = &mut self.ready_arrays;
        self.ready_untaken += (ra.end - ra.next) / std::mem::size_of::<u32>();
        let used = (ra.next - ra.start) / std::mem::size_of::<u32>();
        ra.demand = (ra.taken + used) * 5 / 4;
        ra.taken = 0;
        ra.start = ra.end;
        ra.next = ra.end;
        ra.buf.clear();
        ra.uncounted = false;
    }

    /// No more ready objects: a second realm exists, whose objects need more
    /// than a shape at birth (`Vm::realm_born`).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn ready_disable(&mut self) {
        self.ready_on = false;
        self.ready_abandon();
    }

    /// A constructor's new instance: an empty object of class `class` (none
    /// for a function's) whose values go in a slab cell of the class for
    /// `hint` properties, what the constructor's last instance ended up
    /// holding, in a recycled shell when the pool has one. Its appends fill
    /// the cell in place (`ValStore::push`), and at its death the shell and
    /// cell go back to the pools a literal's go to. A boxed map and a value
    /// vector of its own were two allocations and two frees per instance,
    /// the second freed on the courier thread (`new P(i)` with two fields at
    /// 1.5 times QuickJS's time). A hint the slab has no class for, or the
    /// slab off, takes the vector.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn alloc_ctor_object(&mut self, hint: usize, class: Option<u32>) -> u32 {
        if let Some(ready) = val_slab_class(hint.max(1)).and_then(|c| self.ready_take(c as usize)) {
            // SAFETY: the map is the box in the ready object's slot, which
            // nothing else refers to.
            let m = unsafe { &mut *std::ptr::with_exposed_provenance_mut::<ObjMap>(ready.map) };
            // Keep `m.keys` as the empty `PropKeys::Planned` from `ready_reset` /
            // `ready_keys` so the first `append_data_planned` updates the handle in
            // place without an `Owned -> Planned` store-forwarding stall, and an
            // empty instance still qualifies for `ready_reset` and `obj_pool`.
            m.class = class;
            #[cfg(feature = "jit")]
            {
                // Ready objects always have `is_ctor == false` and `class_proto == false`,
                // so `object_mirror_fid(m)` is directly `class.map_or(FID_MIRROR_NONE, fid_mirror_class)`.
                if let Some(c) = class {
                    self.hot_mirror[ready.idx as usize].fid = class_mirror_fid(c);
                }
            }
            return ready.idx;
        }
        self.alloc_ctor_object_new(hint, class)
    }

    /// Pop a shell from the exact `ValSlabClass` bucket when `class` is `Some`,
    /// guaranteeing attached-cell reuse in O(1) without scanning or stripping.
    /// Falls back to `OBJ_POOL_OTHER` (non-slab shells), then steals from the
    /// largest non-empty bucket out of line to avoid a `Box<ObjMap>` malloc.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn pop_obj_shell_for_class(&mut self, class: Option<u8>) -> Option<Box<ObjMap>> {
        if let Some(c) = class {
            let b = c as usize;
            if let Some(shell) = self.obj_pool[b].pop() {
                self.obj_pool_pops[b] += 1;
                self.obj_pool_pops_major[b] = self.obj_pool_pops_major[b].saturating_add(1);
                if self.oracle {
                    self.obj_pool_stats[1] += 1;
                }
                return Some(shell);
            }
            if let Some(shell) = self.obj_pool[OBJ_POOL_OTHER].pop() {
                self.obj_pool_pops[OBJ_POOL_OTHER] += 1;
                self.obj_pool_pops_major[OBJ_POOL_OTHER] =
                    self.obj_pool_pops_major[OBJ_POOL_OTHER].saturating_add(1);
                if self.oracle {
                    self.obj_pool_stats[1] += 1;
                }
                return Some(shell);
            }
            return self.pop_obj_shell_steal(b);
        }
        if let Some(shell) = self.obj_pool[OBJ_POOL_OTHER].pop() {
            self.obj_pool_pops[OBJ_POOL_OTHER] += 1;
            self.obj_pool_pops_major[OBJ_POOL_OTHER] =
                self.obj_pool_pops_major[OBJ_POOL_OTHER].saturating_add(1);
            if self.oracle {
                self.obj_pool_stats[1] += 1;
            }
            return Some(shell);
        }
        self.pop_obj_shell_steal(OBJ_POOL_OTHER)
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn pop_obj_shell_steal(&mut self, skip: usize) -> Option<Box<ObjMap>> {
        let mut best_idx = OBJ_POOL_BUCKETS;
        let mut best_len = 0usize;
        for b in 0..VAL_SLAB_CLASS_COUNT {
            if b == skip {
                continue;
            }
            let len = self.obj_pool[b].len();
            if len > best_len {
                best_len = len;
                best_idx = b;
            }
        }
        if best_idx < OBJ_POOL_BUCKETS {
            let shell = self.obj_pool[best_idx].pop()?;
            self.obj_pool_pops[best_idx] += 1;
            self.obj_pool_pops_major[best_idx] =
                self.obj_pool_pops_major[best_idx].saturating_add(1);
            if self.oracle {
                self.obj_pool_stats[1] += 1;
            }
            Some(shell)
        } else {
            None
        }
    }

    /// Pop a pooled shell (if any) and acquire an empty `ValStore::Slab` cell
    /// for slab class `sc`, reusing the shell's attached cell when it matches.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn take_shell_and_empty_slab(&mut self, sc: u8) -> (Option<Box<ObjMap>>, ValStore) {
        let owner_addr = std::ptr::from_mut(&mut self.val_slab[sc as usize]).expose_provenance();
        let mut shell = self.pop_obj_shell_for_class(Some(sc));
        let mut reuse_base = None;
        if let Some(b) = shell.as_deref_mut() {
            if let ValStore::Slab {
                base,
                owner_and_len,
            } = &b.vals
            {
                if *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK == owner_addr {
                    reuse_base = Some(*base);
                    if self.oracle {
                        self.shell_cell_stats[0] += 1;
                    }
                } else {
                    b.vals.strip_slab();
                    if self.oracle {
                        self.shell_cell_stats[1] += 1;
                    }
                }
            }
        }
        let base = match reuse_base {
            Some(base) => base,
            None => self.val_slab[sc as usize].alloc_cell(val_slab_class_cap(sc)),
        };
        let vals = ValStore::Slab {
            base,
            owner_and_len: owner_addr,
        };
        (shell, vals)
    }

    /// [`Heap::alloc_ctor_object`] with no ready object to take.
    #[cfg(not(feature = "safe-sandbox"))]
    fn alloc_ctor_object_new(&mut self, hint: usize, class: Option<u32>) -> u32 {
        self.alloc_ctor_object_new_with_empty(hint, class, empty_key_plan())
    }

    #[cfg(not(feature = "safe-sandbox"))]
    fn alloc_ctor_object_new_with_empty(
        &mut self,
        hint: usize,
        class: Option<u32>,
        empty: &'static StaticKeyPlan,
    ) -> u32 {
        let Some(sc) = val_slab_class(hint).filter(|_| self.thin_alloc) else {
            let mut m = ObjMap::with_value_capacity(hint);
            m.class = class;
            return self.alloc(HeapObj::Object(Box::new(m)));
        };
        let (shell, vals) = self.take_shell_and_empty_slab(sc);
        let boxed = match shell {
            Some(mut b) => {
                b.reset_for_ready(vals, class, empty);
                b
            }
            None => Box::new(ObjMap::new_ready(vals, class, empty)),
        };
        self.alloc_object_settled_thin(boxed, crate::shape::EMPTY)
    }

    /// Upgrade a full `ValStore::Slab` (or empty `ValStore::Vec`) on ordinary
    /// object `oi` to the next larger `ValSlabClass` (`<= 32` slots) before an
    /// `append_data_planned` push, avoiding `mi_malloc` spill to `Vec`, keeping
    /// `OBJ_FLAG_INLINE_ADD` alive, and keeping the shell pool-recyclable.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn ensure_slab_room_for_push(&mut self, oi: u32) {
        if !self.thin_alloc || self.payload_accounting.get() {
            return;
        }
        let next_cls = match &self.objs[oi as usize] {
            HeapObj::Object(m) => match &m.vals {
                ValStore::Slab { owner_and_len, .. } => {
                    let len = *owner_and_len & VAL_SLAB_OWNER_LEN_MASK;
                    // SAFETY: owner points to a live `ValSlabClass` in `self.val_slab`.
                    let cap = unsafe {
                        (*std::ptr::with_exposed_provenance::<ValSlabClass>(
                            *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK,
                        ))
                        .cap
                    };
                    if len < cap {
                        return;
                    }
                    let Some(cls) = val_slab_class((len * 2).min(32)) else {
                        return;
                    };
                    if val_slab_class_cap(cls) <= len {
                        return;
                    }
                    cls
                }
                ValStore::Vec(v) if v.is_empty() && v.capacity() == 0 => 0,
                _ => return,
            },
            _ => return,
        };
        let cap = val_slab_class_cap(next_cls);
        let slab = &mut self.val_slab[next_cls as usize];
        let new_base = slab.alloc_cell(cap);
        let owner_addr = std::ptr::from_mut::<ValSlabClass>(slab).expose_provenance();
        if let HeapObj::Object(m) = &mut self.objs[oi as usize] {
            let old_slice = m.vals.as_slice();
            let len = old_slice.len();
            debug_assert!(len < cap);
            // SAFETY: `new_base` is a fresh slab cell of `cap > len` `Value`s.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    old_slice.as_ptr(),
                    std::ptr::with_exposed_provenance_mut::<Value>(new_base),
                    len,
                );
            }
            let new_store = ValStore::Slab {
                base: new_base,
                owner_and_len: owner_addr | len,
            };
            let old = std::mem::replace(&mut m.vals, new_store);
            if matches!(old, ValStore::Slab { .. }) {
                ValStore::return_slab_cell(old);
            }
            #[cfg(feature = "jit")]
            if self.hot_mirror[oi as usize].vals != 0 {
                self.hot_mirror[oi as usize].vals = new_base as u64;
            }
        }
    }

    /// Allocate a `NewPlannedObject` empty shell backed by `plan`, reusing the
    /// object pool and value slab whenever `thin_alloc` is active so planned
    /// literals that cannot fuse into `FinalizeObject` (e.g. spreads or
    /// computed properties) still avoid per-object `Box`/`Vec` mallocs.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn alloc_planned_object(&mut self, plan: crate::bytecode::StaticKeyPlan) -> u32 {
        let n = plan.len();
        if self.thin_alloc && static_key_plans_enabled() {
            if let Some(sc) = val_slab_class(n) {
                let (shell, vals) = self.take_shell_and_empty_slab(sc);
                let boxed = match shell {
                    Some(mut b) => {
                        *b = ObjMap {
                            keys: PropKeys::planned(plan),
                            vals,
                            ..ObjMap::new()
                        };
                        b
                    }
                    None => Box::new(ObjMap {
                        keys: PropKeys::planned(plan),
                        vals,
                        ..ObjMap::new()
                    }),
                };
                return self.alloc_object_settled_thin(boxed, crate::shape::EMPTY);
            }
        }
        let boxed = match self.pop_obj_shell_for_class(None) {
            Some(mut b) => {
                b.vals.strip_slab();
                *b = ObjMap::with_static_key_plan(plan);
                b
            }
            None => Box::new(ObjMap::with_static_key_plan(plan)),
        };
        self.alloc(HeapObj::Object(boxed))
    }

    /// Clone a plain shaped all-data non-symbol `HeapObj::Object` into a fresh
    /// settled object with identical `PlanHandle`, `shape`, and initial values,
    /// reusing `ready_take` / `obj_pool` + `ValSlab` with zero `mi_malloc`s.
    /// Returns `Some((dst_idx, prop_count))` on success or `None` if `src_idx`
    /// is not a plain shaped all-data object (caller handles `DICT` / exotic).
    #[cfg(not(feature = "safe-sandbox"))]
    #[allow(dead_code)]
    pub(crate) fn clone_plain_shaped_object(&mut self, src_idx: u32) -> Option<(u32, usize)> {
        let HeapObj::Object(src) = self.objs.get(src_idx as usize)? else {
            return None;
        };
        if src.class.is_some()
            || src.is_ctor
            || src.is_raw_json
            || src.class_proto
            || src.has_element_key
            || src.has_holes()
            || src.shape == crate::shape::DICT
        {
            return None;
        }
        let PropAttrs::AllData { len: attr_len } = src.attrs else {
            return None;
        };
        let PropKeys::Planned { all, visible_len } = &src.keys else {
            return None;
        };
        let n = *visible_len;
        if n != attr_len as usize || n != src.vals.len() {
            return None;
        }
        for k in &src.keys.as_ref()[..n] {
            if crate::vm::helpers_numeric::is_hidden_key(k) {
                return None;
            }
        }
        if n == 0 {
            let dst = self.alloc_ctor_object(0, None);
            return Some((dst, 0));
        }
        let shape = src.shape;
        let borrowed = all.is_borrowed();
        // SAFETY: if `borrowed`, `all` is a borrowed `PlanHandle` living in this
        // exact same `Heap`, so copying its non-owning handle into a newly
        // allocated object in this same `Heap` obeys the identical lifetime
        // contract as `src`. Otherwise clone the owned `Arc`.
        let plan_handle = if borrowed {
            unsafe { std::ptr::read(all) }
        } else {
            all.clone()
        };
        let mut stack_vals = [Value::UNDEFINED; 16];
        let mut heap_vals = Vec::new();
        let src_slice = src.vals.as_slice();
        if n <= stack_vals.len() {
            stack_vals[..n].copy_from_slice(src_slice);
        } else {
            heap_vals.extend_from_slice(src_slice);
        }
        let vals: &[Value] = if n <= stack_vals.len() {
            &stack_vals[..n]
        } else {
            &heap_vals[..n]
        };
        let class = val_slab_class(n);
        if self.thin_alloc && borrowed && n < PLANNED_INDEX_THRESHOLD {
            if let Some(ready) = class.and_then(|c| self.ready_take(c as usize)) {
                // SAFETY: `ready.vals` has room for `class` (`>= n`) and is unaliased;
                // `ready.map` is a fresh `ready_reset` `ObjMap` whose `keys` holds a
                // borrowed empty `PlanHandle`.
                unsafe {
                    copy_vals_by_word(
                        vals.as_ptr(),
                        std::ptr::with_exposed_provenance_mut::<Value>(ready.vals),
                        n,
                    );
                    let m = &mut *std::ptr::with_exposed_provenance_mut::<ObjMap>(ready.map);
                    if let PropKeys::Planned { all: dst_all, visible_len: dst_len } = &mut m.keys {
                        if dst_all.is_borrowed() {
                            std::ptr::write(dst_all, plan_handle);
                        } else {
                            *dst_all = plan_handle;
                        }
                        *dst_len = n;
                    }
                    if let ValStore::Slab { owner_and_len, .. } = &mut m.vals {
                        *owner_and_len |= n;
                    }
                    m.attrs = PropAttrs::AllData { len: n as u32 };
                    m.shape = shape;
                }
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[ready.idx as usize].shape = shape;
                }
                return Some((ready.idx, n));
            }
        }
        let (shell, store) = if self.thin_alloc {
            if let Some(sc) = class {
                let (sh, mut st) = self.take_shell_and_empty_slab(sc);
                if let ValStore::Slab {
                    base,
                    owner_and_len,
                } = &mut st
                {
                    // SAFETY: fresh slab cell of capacity `>= n`.
                    unsafe {
                        copy_vals_by_word(
                            vals.as_ptr(),
                            std::ptr::with_exposed_provenance_mut::<Value>(*base),
                            n,
                        );
                    }
                    *owner_and_len |= n;
                }
                (sh, st)
            } else {
                let mut sh = self.pop_obj_shell_for_class(None);
                if let Some(b) = sh.as_deref_mut() {
                    b.vals.strip_slab();
                }
                (sh, ValStore::Vec(vals.to_vec()))
            }
        } else {
            (None, ValStore::Vec(vals.to_vec()))
        };
        let mut m = ObjMap::new();
        m.set_keys(PropKeys::Planned {
            all: plan_handle,
            visible_len: n,
        });
        m.vals = store;
        m.attrs = PropAttrs::AllData { len: n as u32 };
        m.shape = shape;
        if n >= PLANNED_INDEX_THRESHOLD {
            m.index = Some(PropIndex::build(&m.keys));
        }
        m.refresh_inline_add_flag();
        let boxed = match shell {
            Some(mut b) => {
                *b = m;
                b
            }
            None => Box::new(m),
        };
        let dst = self.alloc_object_settled_thin(boxed, shape);
        Some((dst, n))
    }

    #[cfg(feature = "safe-sandbox")]
    #[inline]
    fn safe_obj_entry_bytes(m: &ObjMap) -> usize {
        let vals_bytes = match &m.vals {
            ValStore::Vec(v) => v.capacity() * std::mem::size_of::<Value>(),
        };
        std::mem::size_of::<ObjMap>() + vals_bytes
    }

    #[cfg(feature = "safe-sandbox")]
    #[inline]
    fn pop_safe_obj(&mut self) -> Option<Box<ObjMap>> {
        let b = self.safe_obj_pool.pop()?;
        self.safe_pool_bytes = self
            .safe_pool_bytes
            .saturating_sub(Self::safe_obj_entry_bytes(&b));
        Some(b)
    }

    #[cfg(feature = "safe-sandbox")]
    #[inline]
    fn pop_safe_arr(&mut self) -> Option<Vec<Value>> {
        let v = self.safe_arr_pool.pop()?;
        self.safe_pool_bytes = self
            .safe_pool_bytes
            .saturating_sub(v.capacity() * std::mem::size_of::<Value>());
        Some(v)
    }

    /// [`Heap::alloc_planned_object`] in the checked profile, which has no slab.
    #[cfg(feature = "safe-sandbox")]
    pub(crate) fn alloc_planned_object(&mut self, plan: crate::bytecode::StaticKeyPlan) -> u32 {
        let boxed = match self.pop_safe_obj() {
            Some(mut b) => {
                b.reset_planned_safe(plan);
                b
            }
            None => Box::new(ObjMap::with_static_key_plan(plan)),
        };
        self.alloc(HeapObj::Object(boxed))
    }

    /// [`Heap::alloc_ctor_object`] in the checked profile, which has no slab.
    #[cfg(feature = "safe-sandbox")]
    pub(crate) fn alloc_ctor_object(&mut self, hint: usize, class: Option<u32>) -> u32 {
        let boxed = match self.pop_safe_obj() {
            Some(mut b) => {
                b.reset_empty_safe(hint, class);
                b
            }
            None => {
                let mut m = ObjMap::with_value_capacity(hint);
                m.class = class;
                Box::new(m)
            }
        };
        self.alloc(HeapObj::Object(boxed))
    }

    /// [`Heap::clone_plain_shaped_object`] in the checked profile.
    #[cfg(feature = "safe-sandbox")]
    #[allow(dead_code)]
    pub(crate) fn clone_plain_shaped_object(&mut self, src_idx: u32) -> Option<(u32, usize)> {
        let HeapObj::Object(src) = self.objs.get(src_idx as usize)? else {
            return None;
        };
        if src.class.is_some()
            || src.is_ctor
            || src.is_raw_json
            || src.class_proto
            || src.has_element_key
            || src.has_holes()
            || src.shape == crate::shape::DICT
        {
            return None;
        }
        let PropAttrs::AllData { len: attr_len } = src.attrs else {
            return None;
        };
        let PropKeys::Planned { all, visible_len } = &src.keys else {
            return None;
        };
        let n = *visible_len;
        if n != attr_len as usize || n != src.vals.len() {
            return None;
        }
        for k in &src.keys.as_ref()[..n] {
            if crate::vm::helpers_numeric::is_hidden_key(k) {
                return None;
            }
        }
        if n == 0 {
            let dst = self.alloc_ctor_object(0, None);
            return Some((dst, 0));
        }
        let shape = src.shape;
        let plan_handle = all.clone();
        let vals = src.vals.as_slice().to_vec();
        let mut m = ObjMap::new();
        m.set_keys(PropKeys::Planned {
            all: plan_handle,
            visible_len: n,
        });
        m.vals = ValStore::Vec(vals);
        m.attrs = PropAttrs::AllData { len: n as u32 };
        m.shape = shape;
        if n >= PLANNED_INDEX_THRESHOLD {
            m.index = Some(PropIndex::build(&m.keys));
        }
        let dst = self.alloc(HeapObj::Object(Box::new(m)));
        Some((dst, n))
    }

    /// B257: install a finalized object whose mirror is known, writing the
    /// slot as `HeapObj::Object(boxed)` in place (tag + pointer) instead of
    /// building the 80-byte enum on the stack and moving it through the
    /// out-of-line [`Heap::alloc_settled`]. The slot-reuse path is the whole
    /// point; growth and the accounting-on audit mode keep the one general
    /// body — B238 showed a second inlined copy of the growth path costs
    /// 664KB of code for nothing.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn alloc_object_settled_thin(&mut self, boxed: Box<ObjMap>, shape: u32) -> u32 {
        debug_assert_eq!(
            boxed.shape(),
            shape,
            "settled mirror must carry the map's own shape"
        );
        let hot = object_hot_mirror(&boxed, shape);
        if self.payload_accounting.get() {
            return self.alloc_settled(HeapObj::Object(boxed), hot);
        }
        let Some(idx) = self.pop_free() else {
            return self.alloc_settled(HeapObj::Object(boxed), hot);
        };
        self.reuse_slot_begin();
        self.reuse_slot_write(idx, HeapObj::Object(boxed));
        #[cfg(feature = "jit")]
        if let Some(hot) = hot {
            self.hot_mirror[idx as usize] = hot;
        }
        self.reuse_slot_stamp(idx);
        if self.oracle {
            self.thin_stats[1] += 1;
        }
        idx
    }

    /// B257: the live-count half of a slot reuse — what `alloc_settled` does
    /// before its own `free.pop`.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn reuse_slot_begin(&mut self) {
        self.live += 1;
        if self.live >= self.gc_threshold {
            self.set_gc_requested(true);
        }
        // The next reuse writes the next free slot, its mirror, version, and
        // nursery gen byte — all last touched by the sweep that freed them.
        if let Some(&next) = self.free.last() {
            let n = next as usize;
            prefetch_line(self.objs.as_ptr().wrapping_add(n));
            prefetch_line(self.versions.as_ptr().wrapping_add(n));
            prefetch_line(self.gen.as_ptr().wrapping_add(n));
            #[cfg(feature = "jit")]
            prefetch_line(self.hot_mirror.as_ptr().wrapping_add(n));
        }
        // The same look `alloc_settled` takes: these lanes are how compiled
        // code allocates, and a loop that pushes an array to a megabyte and
        // drops it allocates nothing else.
        if footprint_bytes() >= self.footprint_gc_at {
            self.note_footprint_growth();
        }
    }

    /// B257: install `obj` into a slot just popped from `free` WITHOUT the
    /// occupant's drop-glue dispatch. Sound because the free list has exactly
    /// one producer — the tail of [`Heap::free_slot`] — and by then the slot
    /// holds the `Date(NaN)` tombstone that function installed with
    /// `mem::replace` (payload `f64`: no destructor, nothing to leak), and no
    /// other writer touches a free slot's `objs` entry before an allocation
    /// pops it. `ptr::write` is therefore observably identical to the
    /// assignment `objs[idx] = obj` minus the discriminant read and match.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn reuse_slot_write(&mut self, idx: u32, obj: HeapObj) {
        let slot: &mut HeapObj = &mut self.objs[idx as usize];
        debug_assert!(
            matches!(slot, HeapObj::Date(d) if d.is_nan()),
            "a free-list slot must hold the sweep's tombstone"
        );
        // SAFETY: `slot` is a valid, aligned, exclusively borrowed `HeapObj`;
        // the value it holds is the drop-free tombstone argued above.
        unsafe { std::ptr::write(slot, obj) };
    }

    /// [`Heap::reuse_slot_write`] of `HeapObj::Array(items)`, the vector's
    /// three words written from registers into an empty `Array` installed
    /// first. The enum built on the stack was copied into the slot with
    /// 16-byte loads that straddled the vector's 8-byte stores, which
    /// store-to-load forwarding cannot serve: a stall on every array literal.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn reuse_slot_write_array(&mut self, idx: u32, items: Vec<Value>) {
        let mut items = std::mem::ManuallyDrop::new(items);
        let (ptr, len, cap) = (items.as_mut_ptr(), items.len(), items.capacity());
        self.reuse_slot_write(idx, HeapObj::Array(Vec::new()));
        if let HeapObj::Array(v) = &mut self.objs[idx as usize] {
            // SAFETY: the parts of a vector given up above (`ManuallyDrop`),
            // written over an empty one, which owns nothing to leak.
            unsafe { std::ptr::write(v, Vec::from_raw_parts(ptr, len, cap)) };
        }
    }

    /// B257: the bookkeeping tail of a slot reuse — `alloc_settled`'s version
    /// bump, young-log entry and oracle stamp, unchanged.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn reuse_slot_stamp(&mut self, idx: u32) {
        self.reuse_slot_stamp_with(idx, 0);
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    fn reuse_slot_stamp_with(&mut self, idx: u32, leaf: u8) {
        self.version_reuse(idx);
        if self.nursery {
            if self.pretenure == 0 {
                self.young.push(idx);
                self.gen[idx as usize] = GEN_YOUNG | leaf;
            } else {
                self.gen[idx as usize] = GEN_OLD | leaf;
            }
        }
        if self.oracle {
            self.born[idx as usize] = if self.pretenure == 0 {
                self.epoch
            } else {
                self.epoch.saturating_sub(1)
            };
            self.allocs_epoch += 1;
        }
    }

    /// B257: allocate a dense array with its mirror settled by construction.
    /// An `Array` owns no mirror line — `refresh_mirror`'s arm for it writes
    /// `CLEAR`, which is what `free_slot` already left in a recycled slot —
    /// so the reuse path skips both the occupant re-read and the redundant
    /// mirror store. Growth and every non-default configuration go through
    /// [`Heap::alloc`] unchanged.
    #[allow(dead_code)] // the x86 JIT helpers are the callers
    #[inline(always)]
    pub(crate) fn alloc_array_settled(&mut self, items: Vec<Value>) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                #[cfg(feature = "jit")]
                debug_assert_eq!(
                    self.hot_mirror[idx as usize],
                    HotMirror::CLEAR,
                    "free_slot leaves a recycled slot's mirror cleared"
                );
                #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                let arr_entry = [items.as_ptr() as u64, items.len() as u64];
                self.reuse_slot_begin();
                self.reuse_slot_write_array(idx, items);
                self.reuse_slot_stamp(idx);
                #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                {
                    self.arr_mirror[idx as usize] = arr_entry;
                }
                if self.oracle {
                    self.thin_stats[2] += 1;
                }
                return idx;
            }
        }
        let idx = self.alloc(HeapObj::Array(items));
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        self.repair_arr_mirror(idx);
        idx
    }

    /// Allocate a capture-free function from the recycled `ready_funcs` buffer
    /// when available, falling back to `alloc_func_settled`.
    #[allow(dead_code)] // the x86 JIT helpers are the callers
    pub(crate) fn alloc_func_ready(&mut self, fid: u32) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if let Some(idx) = self.ready_funcs_take() {
            let i = idx as usize;
            if let HeapObj::Func(f) = &mut self.objs[i] {
                *f = fid;
            }
            #[cfg(feature = "jit")]
            {
                self.hot_mirror[i].fid = fid;
            }
            return idx;
        }
        self.alloc_func_settled(fid)
    }

    /// B257: allocate a capture-free function value with its mirror
    /// (`{DICT, fid, 0}`, exactly `refresh_mirror`'s `Func` arm) written
    /// directly instead of re-read from the slot.
    #[allow(dead_code)] // the x86 JIT helpers are the callers
    pub(crate) fn alloc_func_settled(&mut self, fid: u32) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                self.reuse_slot_begin();
                self.reuse_slot_write(idx, HeapObj::Func(fid));
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[idx as usize] = HotMirror {
                        shape: crate::shape::DICT,
                        fid,
                        vals: 0,
                    };
                }
                self.reuse_slot_stamp_with(idx, GEN_LEAF);
                if self.oracle {
                    self.thin_stats[3] += 1;
                }
                return idx;
            }
        }
        self.alloc(HeapObj::Func(fid))
    }

    /// Thin settled allocation of an empty `HeapObj::Map` with `HotMirror::MAP`.
    #[cfg_attr(not(feature = "safe-sandbox"), inline)]
    #[cfg_attr(feature = "safe-sandbox", inline(never))]
    pub(crate) fn alloc_map_settled(&mut self) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                self.reuse_slot_begin();
                self.reuse_slot_write(
                    idx,
                    HeapObj::Map {
                        keys: Vec::new(),
                        vals: Vec::new(),
                    },
                );
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[idx as usize] = HotMirror::MAP;
                }
                self.reuse_slot_stamp_with(idx, 0);
                return idx;
            }
        }
        self.alloc(HeapObj::Map {
            keys: Vec::new(),
            vals: Vec::new(),
        })
    }

    /// Thin settled allocation of an empty `HeapObj::Set` with `HotMirror::SET`.
    #[cfg_attr(not(feature = "safe-sandbox"), inline)]
    #[cfg_attr(feature = "safe-sandbox", inline(never))]
    pub(crate) fn alloc_set_settled(&mut self) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                self.reuse_slot_begin();
                self.reuse_slot_write(idx, HeapObj::Set(Vec::new()));
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[idx as usize] = HotMirror::SET;
                }
                self.reuse_slot_stamp_with(idx, 0);
                return idx;
            }
        }
        self.alloc(HeapObj::Set(Vec::new()))
    }

    /// B257: allocate a closure with its three mirror lines (hot, `this`,
    /// upvalue base) written from the values in hand — the same values
    /// `refresh_mirror`'s `Closure` arm reads back out of the slot.
    #[allow(dead_code)] // the x86 JIT helpers are the callers
    pub(crate) fn alloc_closure_settled(
        &mut self,
        func: u32,
        upvalues: Upvals,
        this_val: Value,
    ) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                #[cfg(feature = "jit")]
                let upvals_raw = encode_upvals_mirror(idx, &upvalues);
                let leaf = 0;
                self.reuse_slot_begin();
                self.reuse_slot_write(
                    idx,
                    HeapObj::Closure {
                        func,
                        upvalues,
                        this_val,
                    },
                );
                #[cfg(feature = "jit")]
                {
                    self.this_mirror[idx as usize] = this_val.bits();
                    self.upvals_mirror[idx as usize] = upvals_raw;
                    self.hot_mirror[idx as usize] = HotMirror {
                        shape: crate::shape::DICT,
                        fid: func,
                        vals: 0,
                    };
                }
                self.reuse_slot_stamp_with(idx, leaf);
                if self.oracle {
                    self.thin_stats[4] += 1;
                }
                return idx;
            }
        }
        self.alloc(HeapObj::Closure {
            func,
            upvalues,
            this_val,
        })
    }

    /// B257: whether the thin literal paths are live (see the field doc).
    #[inline]
    #[allow(dead_code)] // read by the x86 JIT helpers only
    pub(crate) fn thin_alloc(&self) -> bool {
        self.thin_alloc
    }

    /// B257 oracle telemetry: one plain `MakeFunc` helper call served.
    #[inline]
    #[allow(dead_code)] // the x86 JIT helper is the only caller
    pub(crate) fn note_makefunc_plain(&mut self) {
        if self.oracle {
            self.thin_stats[5] += 1;
        }
    }

    /// B238: allocate an object whose hot mirror is ALREADY KNOWN.
    ///
    /// `shape` must be the map's own shape and `boxed.vals` its live store —
    /// i.e. exactly what `refresh_mirror` would have read back out of the
    /// occupant. `fid` is `FID_MIRROR_NONE` because a plain object has no
    /// function identity, which is what `refresh_mirror`'s `Object` arm also
    /// writes. The cold mirrors (cell/this/upvals) are untouched, which is
    /// correct by the same B198 induction `refresh_mirror` relies on: an
    /// object owns none of them, and `free_slot` cleared whatever the previous
    /// occupant owned.
    ///
    /// `ZIPP_NO_SETTLED_ALLOC=1` routes back through `refresh_mirror`, so the
    /// two spellings can be A/B'd on one binary.
    /// Python layout-mode attribute storage (`vm::py_table::layout`), with
    /// its mirror (`LAYOUT_BASE | layout`, the buffer, as `refresh_mirror`
    /// writes it) settled from the values in hand instead of re-read from
    /// the slot just written; a recycled slot is written as B257's thin
    /// paths write one (no drop glue on the tombstone).
    #[cfg(feature = "python")]
    pub(crate) fn alloc_py_attrs(&mut self, layout: u32, vals: Vec<Value>) -> u32 {
        #[cfg(feature = "jit")]
        let hot = Some(HotMirror {
            shape: crate::vm::py_table::layout::LAYOUT_BASE | layout,
            fid: FID_MIRROR_NONE,
            vals: vals.as_ptr() as u64,
        });
        #[cfg(not(feature = "jit"))]
        let hot = no_hot_mirror();
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() {
            if let Some(idx) = self.pop_free() {
                self.reuse_slot_begin();
                self.reuse_slot_write(idx, HeapObj::PyAttrs { layout, vals });
                #[cfg(feature = "jit")]
                if let Some(hot) = hot {
                    self.hot_mirror[idx as usize] = hot;
                }
                self.reuse_slot_stamp(idx);
                return idx;
            }
        }
        self.alloc_settled(HeapObj::PyAttrs { layout, vals }, hot)
    }

    pub fn alloc_object_settled(&mut self, boxed: Box<ObjMap>, shape: u32) -> u32 {
        if !settled_alloc_enabled() {
            return self.alloc(HeapObj::Object(boxed));
        }
        debug_assert_eq!(
            boxed.shape(),
            shape,
            "settled mirror must carry the map's own shape"
        );
        let hot = object_hot_mirror(&boxed, shape);
        self.alloc_settled(HeapObj::Object(boxed), hot)
    }

    /// Refresh slot `idx`'s shape/vals mirrors from the live object — the
    /// settling events: allocation, wholesale replace, and the JIT miss
    /// helper's repair after resolving own data (see the field docs for why
    /// `bump_version` must NOT use this).
    #[cfg(feature = "jit")]
    #[inline]
    pub fn refresh_mirror(&mut self, idx: u32) {
        // One pass over the occupant, and — B198 — the cold mirrors
        // (cell/this/upvals) are written ONLY for the occupant kinds that
        // set them. The invariant, maintained by induction with
        // `free_slot`'s matching kind-conditional clears: a cold mirror
        // field is at its default unless the CURRENT occupant owns it. The
        // plain-object mass (every literal, every instance) thus touches
        // one mirror line here instead of four.
        let hot = match &self.objs[idx as usize] {
            HeapObj::Object(m) => HotMirror {
                shape: m.shape(),
                fid: object_mirror_fid(m),
                vals: m.vals.as_ptr() as u64,
            },
            HeapObj::Func(f) => HotMirror {
                shape: crate::shape::DICT,
                fid: *f,
                vals: 0,
            },
            HeapObj::Closure {
                func,
                this_val,
                upvalues,
                ..
            } => {
                self.this_mirror[idx as usize] = this_val.bits();
                self.upvals_mirror[idx as usize] = encode_upvals_mirror(idx, upvalues);
                HotMirror {
                    shape: crate::shape::DICT,
                    fid: *func,
                    vals: 0,
                }
            }
            // B201: a Cell's mirror is written by `alloc_cell` (the enum
            // carries no payload to copy from).
            HeapObj::Cell => HotMirror::CLEAR,
            HeapObj::Str(s) if s.units() > 0 => HotMirror::STR,
            HeapObj::Map { .. } => HotMirror::MAP,
            HeapObj::Set(_) => HotMirror::SET,
            HeapObj::WeakMap { .. } => HotMirror::WEAKMAP,
            HeapObj::WeakSet(_) => HotMirror::WEAKSET,
            HeapObj::RegExp(_) => HotMirror::REGEXP,
            // Python attribute storage: its layout and values (see the JIT
            // contract in `vm::py_table::layout`).
            #[cfg(feature = "python")]
            HeapObj::PyAttrs { layout, vals } => HotMirror {
                shape: crate::vm::py_table::layout::LAYOUT_BASE | *layout,
                fid: FID_MIRROR_NONE,
                vals: vals.as_ptr() as u64,
            },
            _ => HotMirror::CLEAR,
        };
        self.hot_mirror[idx as usize] = hot;
    }

    /// Builds without the JIT have no native probes that consume the
    /// hot/closure mirrors, so their settling hook compiles away entirely.
    #[cfg(not(feature = "jit"))]
    #[inline(always)]
    pub fn refresh_mirror(&mut self, _idx: u32) {}

    /// The mirror of an object given its class after its allocation
    /// (`ctor_store_new`): the fid word names the class (`FID_MIRROR_CLASS`),
    /// as `refresh_mirror` would write it, without re-reading the slot.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn note_instance_class(&mut self, idx: u32, class: u32) {
        self.hot_mirror[idx as usize].fid = class_mirror_fid(class);
    }


    /// W9: enter a static-pretenure scope (docs/archive/NURSERY_DESIGN.md §4) — until the
    /// matching [`Heap::pretenure_end`], every allocation is stamped OLD-clean
    /// and skipped from the young log. Callers must pair begin/end on every
    /// path OUT of the scope including errors: a leaked depth silently turns
    /// the whole remaining run old-space. The wrong-guess cost is a float
    /// until the next major, never a copy, which is what licenses scoping
    /// whole builders. Inert unless the nursery is latched on (`alloc` only
    /// reads the depth under `self.nursery`).
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn is_pretenuring(&self) -> bool {
        self.pretenure != 0
    }

    #[inline]
    pub fn pretenure_begin(&mut self) {
        if self.pretenure_on {
            self.pretenure += 1;
        }
    }

    /// W9: leave a static-pretenure scope. See [`Heap::pretenure_begin`].
    #[inline]
    pub fn pretenure_end(&mut self) {
        if self.pretenure_on {
            debug_assert!(self.pretenure > 0, "unbalanced pretenure_end");
            self.pretenure = self.pretenure.saturating_sub(1);
        }
    }

    #[inline]
    pub fn alloc(&mut self, obj: HeapObj) -> u32 {
        // Only objects, functions, closures and Python attribute records
        // carry a hot mirror (`refresh_mirror`); for every other occupant the
        // mirror is CLEAR, which is settled here from the value in hand
        // instead of by re-reading the 80-byte slot just written and
        // matching it. Strings, ropes, promises, arrays and cells are most of
        // what a program allocates.
        let hot = match &obj {
            HeapObj::Object(_) | HeapObj::Func(_) | HeapObj::Closure { .. } => no_hot_mirror(),
            #[cfg(feature = "python")]
            HeapObj::PyAttrs { .. } => no_hot_mirror(),
            HeapObj::Str(s) if s.units() > 0 => str_hot_mirror(),
            #[cfg(feature = "jit")]
            HeapObj::Map { .. } => kind_hot_mirror(HotMirror::MAP),
            #[cfg(feature = "jit")]
            HeapObj::Set(_) => kind_hot_mirror(HotMirror::SET),
            #[cfg(feature = "jit")]
            HeapObj::WeakMap { .. } => kind_hot_mirror(HotMirror::WEAKMAP),
            #[cfg(feature = "jit")]
            HeapObj::WeakSet(_) => kind_hot_mirror(HotMirror::WEAKSET),
            #[cfg(feature = "jit")]
            HeapObj::RegExp(_) => kind_hot_mirror(HotMirror::REGEXP),
            HeapObj::Str(_) | HeapObj::Cons { len: 0, .. } | HeapObj::BigInt(0) => {
                self.hot.has_non_interned_falsy = 1;
                self.hot.jit_slow_flags |= JIT_SLOW_TRUTHY_HEAP;
                clear_hot_mirror()
            }
            HeapObj::TypedArray { .. } => {
                self.hot.has_typed_array = 1;
                clear_hot_mirror()
            }
            _ => clear_hot_mirror(),
        };
        self.alloc_settled(obj, hot)
    }

    /// B238/B240: the one allocation body, which settles the occupant's hot
    /// mirror from `hot` when the caller already knows it and by re-reading
    /// the occupant otherwise.
    ///
    /// B238 first expressed this as a `alloc_slot` split with the mirror
    /// written by the caller. That needed `#[inline(always)]` — with two
    /// callers LLVM stopped inlining the split half back into `alloc`, turning
    /// the generic path into a call it never used to make (survival read
    /// +0.73%) — and forcing it grew the binary by 664KB, which is I-cache
    /// pressure charged to every row. Passing the mirror instead keeps one
    /// body and one copy: `alloc` is a wrapper LLVM folds away.
    /// Weigh memory an object will own outside its payload against the
    /// byte-based collection trigger, as `alloc_settled` weighs a large
    /// payload. A compiled RegExp program is the case: the object that owns
    /// one has almost no payload, so the count-based schedule saw 20,000
    /// dropped `/\p{Letter}+/u` objects as 20,000 small allocations while
    /// they held 460 MB, and the embedder's ceiling ended the script before
    /// any collection ran.
    pub(crate) fn note_external_bytes(&mut self, bytes: usize) {
        if bytes >= BIG_PAYLOAD_BYTES {
            self.big_bytes_since_gc = self.big_bytes_since_gc.saturating_add(bytes);
            if self.big_bytes_since_gc >= BIG_PAYLOAD_GC_AT {
                self.big_bytes_since_gc = 0;
                self.big_payload_due();
            }
        }
    }

    /// A collection on the byte schedule: `BIG_PAYLOAD_GC_AT` of large
    /// payloads allocated since the last one. With the nursery on it is a
    /// minor, and every `BIG_TRIGGERS_PER_MAJOR`-th since the last major is a
    /// major. A large buffer is born young (only a static-pretenure scope
    /// stamps an allocation old), so the minor reclaims every one that died
    /// young, which is what a loop of temporary buffers makes: a torch
    /// training step's tensors (young survival 4%) forced a major, a walk of
    /// the whole old heap, every 8 MiB of them. Buffers that were promoted
    /// and then dropped wait for the major at most four steps away, or for
    /// the footprint and ceiling schedules' own majors. The checked profile,
    /// whose heap ceilings the WebAssembly modules enforce, still takes a
    /// major every time.
    fn big_payload_due(&mut self) {
        self.set_gc_requested(true);
        self.big_triggers = self.big_triggers.saturating_add(1);
        #[cfg(not(feature = "safe-sandbox"))]
        let major = !self.nursery || self.big_triggers >= BIG_TRIGGERS_PER_MAJOR;
        #[cfg(feature = "safe-sandbox")]
        let major = true;
        if major {
            self.major_due = true;
        }
    }

    /// Allocations so far, less a constant: what the sweeps took plus what is
    /// occupied now.
    #[inline]
    fn alloc_seq(&self) -> usize {
        self.swept_total.wrapping_add(self.live)
    }

    /// Whether the footprint has passed its next look. The checked profile
    /// asks at every collector poll, which is every loop back-edge and frame
    /// transition: under a heap ceiling the growth has to be judged while it
    /// is a step, and objects that are live and grown in place allocate
    /// nothing, so the allocation path would let them reach the end of a
    /// WebAssembly module's linear memory, which is a trap and not an error.
    #[cfg(feature = "safe-sandbox")]
    #[inline(always)]
    pub(crate) fn footprint_due(&self) -> bool {
        footprint_bytes() >= self.footprint_gc_at
    }

    /// The checked profile's poll found the footprint tripped
    /// (`footprint_tripped`): look, if this heap's own step is due, and arm
    /// the trip again either way. A level still to be read after a
    /// collection keeps it raised, as the zero `footprint_gc_at` it waits
    /// with made every poll look.
    #[cfg(feature = "safe-sandbox")]
    #[cold]
    #[inline(never)]
    pub(crate) fn footprint_poll(&mut self) {
        FOOTPRINT_TRIPPED.store(false, Ordering::Relaxed);
        if self.footprint_due() {
            self.note_footprint_growth();
        }
        if self.footprint_settling {
            FOOTPRINT_TRIPPED.store(true, Ordering::Relaxed);
        } else {
            FOOTPRINT_TRIP_AT.store(self.footprint_gc_at, Ordering::Relaxed);
        }
    }

    /// The footprint passed `footprint_gc_at`: decide what the growth asks
    /// for, and look again a step on.
    #[cold]
    #[inline(never)]
    pub(crate) fn note_footprint_growth(&mut self) {
        let now = footprint_bytes();
        if self.footprint_settling {
            // The level a collection left is what the next step is measured
            // from, and it is only that once the courier has dropped what
            // the sweep handed it.
            if !gc_courier::in_flight() {
                self.footprint_settling = false;
                self.look_at_footprint(now);
                #[cfg(not(feature = "safe-sandbox"))]
                if std::mem::take(&mut self.footprint_settling_major) {
                    self.footprint_at_major = now;
                } else if now.saturating_sub(self.footprint_at_major)
                    >= FOOTPRINT_MAJOR_STEP.max(self.footprint_at_major / 4)
                {
                    // What a minor left: the old generation has grown a
                    // major step, and only a major can say how much of it
                    // is garbage (objects that were promoted and then
                    // dropped, with what they hold).
                    self.set_gc_requested(true);
                    self.major_due = true;
                }
            }
            return;
        }
        let grown = now.saturating_sub(self.footprint_at_look);
        let allocs = self.alloc_seq().wrapping_sub(self.allocs_at_look);
        self.look_at_footprint(now);
        let in_few_objects = grown / FOOTPRINT_BYTES_PER_ALLOC >= allocs;
        // Under a ceiling, growth that is not the objects' own has to be
        // judged on a walk while it is still a step (in WebAssembly, before
        // it is the linear memory), and the poll that walks runs behind a
        // collection. That collection is a minor unless the bytes are in few
        // objects.
        if self.resident_ceiling != usize::MAX
            && grown / FOOTPRINT_WALK_BYTES_PER_ALLOC >= allocs
        {
            self.growth_walk_due = true;
            self.set_gc_requested(true);
        }
        if in_few_objects {
            // A minor without a ceiling (see `FOOTPRINT_STEP`): whether a
            // major follows is decided from the level that minor leaves.
            self.set_gc_requested(true);
            #[cfg(feature = "safe-sandbox")]
            {
                self.major_due = true;
            }
        }
    }

    /// `bytes` the VM has just allocated that are not its objects' (a
    /// deferred function body compiled at its first call,
    /// `vm::engine::lazy_install`): the footprint schedule measures from past
    /// them, as it does for the program compiled before the heap was made.
    /// Counted as growth, the megabytes a large body's compile retains asked
    /// for a minor in the middle of a program's startup, which found every
    /// young object alive, and the nursery's survival control then doubled
    /// its budget to the cap (Babel's bundle: 4% slower on the core without
    /// the larger cache).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn discount_footprint(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.footprint_at_major = self.footprint_at_major.saturating_add(bytes);
        }
        // A settling level is read afresh at the next look, compile included.
        if !self.footprint_settling {
            self.footprint_at_look = self.footprint_at_look.saturating_add(bytes);
            self.footprint_gc_at = self.footprint_gc_at.saturating_add(bytes);
            #[cfg(feature = "safe-sandbox")]
            FOOTPRINT_TRIP_AT.store(self.footprint_gc_at, Ordering::Relaxed);
        }
    }

    #[inline]
    fn look_at_footprint(&mut self, now: usize) {
        self.footprint_at_look = now;
        self.allocs_at_look = self.alloc_seq();
        self.footprint_gc_at = now.saturating_add(FOOTPRINT_STEP);
        #[cfg(feature = "safe-sandbox")]
        FOOTPRINT_TRIP_AT.store(self.footprint_gc_at, Ordering::Relaxed);
    }

    /// Measure footprint growth from the level in force now, read at the next
    /// allocation or change: what setup and the compiler reserved is not
    /// growth a collection could answer. The level is also the one a major
    /// step is measured from.
    pub(crate) fn rebase_footprint(&mut self) {
        self.footprint_settling = true;
        self.footprint_gc_at = 0;
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.footprint_settling_major = true;
        }
        #[cfg(feature = "safe-sandbox")]
        FOOTPRINT_TRIPPED.store(true, Ordering::Relaxed);
    }

    /// The allocator's figure now, to hand back to
    /// [`Heap::exclude_footprint_since`].
    #[cfg(all(feature = "python", not(feature = "safe-sandbox")))]
    pub(crate) fn footprint_mark(&self) -> usize {
        footprint_bytes()
    }

    /// Leave what the figure has grown by since `before` out of the step
    /// being measured and out of the major step: memory that is in the
    /// allocator's figure and that no collection could answer, such as code
    /// compiled at run time.
    #[cfg(all(feature = "python", not(feature = "safe-sandbox")))]
    pub(crate) fn exclude_footprint_since(&mut self, before: usize) {
        let bytes = footprint_bytes().saturating_sub(before);
        self.footprint_at_look = self.footprint_at_look.saturating_add(bytes);
        self.footprint_at_major = self.footprint_at_major.saturating_add(bytes);
        // While a collection's level is awaited the next look starts from
        // the figure as it then stands, which has these bytes in it.
        if !self.footprint_settling {
            self.footprint_gc_at = self.footprint_gc_at.saturating_add(bytes);
        }
    }

    /// Append the flat string at `from` to the flat string at `to`, in place,
    /// borrowing the two slots at once: `false`, with nothing changed, unless
    /// both are flat strings at different slots. `JsStr::push_js` keeps the
    /// cached length and flags right. The caller has checked that `to` may
    /// grow in place (not frozen, not pinned) and by how much.
    ///
    /// The in-place append used to take the accumulator out of its slot, put
    /// an empty string there, append, and put it back: two 80-byte moves and
    /// a drop of the placeholder on every `s += t`, half of what a loop of
    /// appends cost.
    pub(crate) fn append_str_slot(&mut self, to: u32, from: u32) -> bool {
        let (to, from) = (to as usize, from as usize);
        if to == from || to >= self.objs.len() || from >= self.objs.len() {
            return false;
        }
        let (dst, src) = if to < from {
            let (lo, hi) = self.objs.split_at_mut(from);
            (&mut lo[to], &hi[0])
        } else {
            let (lo, hi) = self.objs.split_at_mut(to);
            (&mut hi[0], &lo[from])
        };
        match (dst, src) {
            (HeapObj::Str(js), HeapObj::Str(vs)) => {
                js.push_js(vs);
                true
            }
            _ => false,
        }
    }

    /// Freeze the string at `idx` as one the engine shares by handle (see
    /// `JsStr::freeze_shared`). Anything else there is left alone.
    pub(crate) fn freeze_shared_str(&mut self, idx: u32) {
        if let HeapObj::Str(s) = &mut self.objs[idx as usize] {
            s.freeze_shared();
        }
    }

    /// Pin a non-empty flat `HeapObj::Str` into the unused `this_mirror`
    /// (UTF-16 length) and `upvals_mirror` slots after marking it
    /// `freeze_shared`, so `.length`, `charCodeAt`, `s[i]`, and `===` can run
    /// inline without FFI. Cleared by `free_slot` and `replace`.
    ///
    /// `upvals_mirror[i]` encoding for `FID_MIRROR_STR`:
    /// - `0`: unpinned
    /// - `1`: length-only (`this_mirror[i] == units`, non-ASCII or `> 8`B inline)
    /// - `2..=i64::MAX`: stable heap pointer to `units` flat-ASCII bytes
    /// - bit 63 set (`STR_MIRROR_INLINE_BIT | bytes_le`): `1..=8` flat-ASCII
    ///   bytes packed directly little-endian (all ASCII bytes have bit 7 == 0,
    ///   so bit 63 is free as a tag and never collides with user-space pointers).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn pin_ascii_str_mirror(&mut self, idx: u32, promote_inline: bool) {
        let i = idx as usize;
        if i >= self.objs.len() {
            return;
        }
        let cur = self.upvals_mirror[i];
        // Already pinned as a heap pointer (`> 1`), already packed inline (`< 0`,
        // `STR_MIRROR_INLINE_BIT`), or length-only (`1`) when promotion isn't requested.
        if (cur as i64) > 1 || (cur as i64) < 0 || (!promote_inline && cur != 0) {
            return;
        }
        if let HeapObj::Str(s) = &mut self.objs[i] {
            let n = s.units();
            if n > 0 && n <= i32::MAX as usize {
                // Always pack 1..=8B ASCII strings inline into `upvals_mirror`
                // without promoting SSO bytes to a heap `Vec<u8>` (`mi_malloc`),
                // even when `promote_inline == true` — every JIT string reader
                // (`GetIndex`, `CharCodeAt`, `StrCase`, `StrictEq`) decodes
                // `STR_MIRROR_INLINE_BIT` directly.
                if s.is_ascii() && n <= 8 {
                    s.freeze_shared();
                    self.hot_mirror[i] = HotMirror::STR;
                    self.this_mirror[i] = n as u64;
                    let mut packed = STR_MIRROR_INLINE_BIT;
                    for (k, &b) in s.as_bytes().iter().enumerate() {
                        packed |= u64::from(b) << (k * 8);
                    }
                    self.upvals_mirror[i] = packed;
                    if self.nursery {
                        self.gen[i] |= GEN_STR_PINNED;
                    }
                    return;
                }
                if !promote_inline && (!s.is_ascii() || s.is_inline()) {
                    s.freeze_shared();
                    self.hot_mirror[i] = HotMirror::STR;
                    self.this_mirror[i] = n as u64;
                    self.upvals_mirror[i] = 1;
                    if self.nursery {
                        self.gen[i] |= GEN_STR_PINNED;
                    }
                    return;
                }
                if s.is_ascii() {
                    if s.is_inline() {
                        s.ensure_heap();
                    }
                    s.freeze_shared();
                    let ptr = s.as_bytes().as_ptr() as u64;
                    self.hot_mirror[i] = HotMirror::STR;
                    self.this_mirror[i] = n as u64;
                    self.upvals_mirror[i] = ptr;
                    if self.nursery {
                        self.gen[i] |= GEN_STR_PINNED;
                    }
                }
            }
        }
    }

    /// Flatten a `Cons` rope if needed and pin any flat ASCII string so
    /// `Op::CharCodeStr` (hoisted in loop preheaders) gets a live ASCII pointer
    /// or packed 1..=8B inline word on the very first iteration instead of
    /// calling `jit_char_code_at` per character. Returns `0` for non-ASCII /
    /// non-string values.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn pin_charcode_str_mirror(&mut self, idx: u32) -> u64 {
        let i = idx as usize;
        if i >= self.objs.len() {
            return 0;
        }
        if matches!(self.objs[i], HeapObj::Cons { .. }) {
            self.flatten(idx);
        }
        let promote_inline = match &self.objs[i] {
            HeapObj::Str(s) if s.is_ascii() && s.units() > 8 => true,
            HeapObj::Str(s) if s.is_ascii() && s.units() > 0 => false,
            _ => return 0,
        };
        self.pin_ascii_str_mirror(idx, promote_inline);
        let cur = self.upvals_mirror[i];
        if (cur as i64) > 1 || (cur as i64) < 0 {
            cur
        } else {
            0
        }
    }

    /// The bytes of the flat ASCII string at `idx`, for compiled code to read
    /// through a raw pointer: its address and its length, which for ASCII is
    /// its length in units too. `None` for anything else there.
    ///
    /// The address is always that of a buffer of the string's own. A string
    /// of `STR_INLINE_CAP` bytes or fewer keeps them in its heap slot, and a
    /// pointer to those goes wrong twice over: the slot moves when `objs`
    /// grows, and the bytes are overwritten by a pointer, a length and a
    /// capacity the moment the string is given a buffer
    /// (`pin_ascii_str_mirror`, from `charCodeAt`'s helper). A loop region
    /// that pinned such a string read that pointer's bytes as its characters.
    /// So an inline string gets its buffer here, before its address is taken.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn ascii_str_buffer(&mut self, idx: u32) -> Option<(*const u8, usize)> {
        match self.objs.get_mut(idx as usize)? {
            HeapObj::Str(s) if s.is_ascii() => {
                s.ensure_heap();
                let bytes = s.as_bytes();
                Some((bytes.as_ptr(), bytes.len()))
            }
            _ => None,
        }
    }

    /// Whether footprint growth asked for a payload walk, clearing the ask.
    #[cfg(feature = "instrument")]
    #[inline]
    pub(crate) fn take_growth_walk_due(&mut self) -> bool {
        std::mem::take(&mut self.growth_walk_due)
    }

    fn alloc_settled(&mut self, obj: HeapObj, hot: HotMirrorHint) -> u32 {
        #[cfg(not(feature = "jit"))]
        let _ = hot;
        // A BigInt in the immediate range is never a heap object (value.rs).
        debug_assert!(
            !matches!(&obj, HeapObj::BigInt(n) if crate::value::Value::small_bigint(*n).is_some()),
            "non-canonical heap BigInt"
        );
        // Ask for a collection on BYTES as well as on count. Only large
        // payloads are weighed: `resident_payload_bytes` is a capacity read
        // for the variants that can be big, and the threshold test rejects
        // everything else before the counter is touched, so the small-object
        // path the count-based schedule already serves well is unaffected.
        //
        // Which collection it is, and when a major follows, is
        // `big_payload_due`'s: the count schedule alone reaches a major only
        // after the backstop's streak of minors, which never arrived in time
        // for buffers that were promoted and then dropped.
        let big = obj.birth_payload_bytes();
        debug_assert_eq!(big, obj.resident_payload_bytes());
        // With no allocator reporting, weigh every payload: a minor once a
        // footprint step of it has been allocated since the last collection.
        if !ALLOCATOR_REPORTS.load(Ordering::Relaxed) {
            let grown = GROWN_IN_PLACE.with(|grown| grown.replace(0));
            self.payload_since_gc = self
                .payload_since_gc
                .saturating_add(big)
                .saturating_add(grown);
            if self.payload_since_gc >= FOOTPRINT_STEP {
                self.payload_since_gc = 0;
                self.set_gc_requested(true);
            }
        }
        if big >= BIG_PAYLOAD_BYTES {
            self.big_bytes_since_gc = self.big_bytes_since_gc.saturating_add(big);
            if self.big_bytes_since_gc >= BIG_PAYLOAD_GC_AT {
                self.big_bytes_since_gc = 0;
                self.big_payload_due();
            }
        }
        // Memory that grew in place since the last look (see
        // `footprint_bytes`). The garbage this is for cannot pile up without
        // an allocation between, so the allocation is where it is read: one
        // load and a compare. The checked profile reads it at the collector's
        // poll instead (`Heap::footprint_due`).
        #[cfg(not(feature = "safe-sandbox"))]
        if footprint_bytes() >= self.footprint_gc_at {
            self.note_footprint_growth();
        }
        // Sizing every allocation is only worth paying once something reads
        // the figure; `audit_resident_bytes` turns accounting on and backfills
        // (see `payload_accounting`), so lazily-enabled totals stay exact. The
        // size is the one just read for the byte schedule: a host with a heap
        // ceiling used to size every object it allocated twice.
        let payload = if self.payload_accounting.get() {
            let payload = big;
            let current = self.resident_payload_current.get().saturating_add(payload);
            self.resident_payload_current.set(current);
            self.resident_payload_high_water
                .set(self.resident_payload_high_water.get().max(current));
            payload
        } else {
            0
        };
        self.live += 1;
        if self.live >= self.gc_threshold {
            self.set_gc_requested(true);
        }
        let leaf = if is_obj_leaf(&obj) { GEN_LEAF } else { 0 };
        // Reuse a reclaimed slot when one is available (its version is bumped so a
        // stale inline-cache entry for the old occupant misses).
        if let Some(idx) = self.pop_free() {
            // Over the tombstone, as the thin paths install theirs: the
            // assignment's drop glue was a call and a read of the dead
            // occupant's tag on every general allocation into a reused slot.
            #[cfg(not(feature = "safe-sandbox"))]
            self.reuse_slot_write(idx, obj);
            #[cfg(feature = "safe-sandbox")]
            {
                self.objs[idx as usize] = obj;
            }
            debug_assert_eq!(self.resident_payload_charged[idx as usize].get(), 0);
            // B197: skip the (always-zero) charge-cell write with accounting
            // off — one less line on the slot-reuse alloc path.
            if self.payload_accounting.get() {
                self.resident_payload_charged[idx as usize].set(payload);
            }
            self.version_reuse(idx);
            #[cfg(feature = "jit")]
            match hot {
                Some(h) => self.hot_mirror[idx as usize] = h,
                None => self.refresh_mirror(idx),
            }
            if self.nursery {
                if self.pretenure == 0 {
                    self.young.push(idx);
                    // Clears every bit: a recycled slot sheds the dead occupant's
                    // remset/scan state (the scan_roots prune keys off this).
                    self.gen[idx as usize] = GEN_YOUNG | leaf;
                } else {
                    // W9 static pretenure: OLD-clean, not logged — the minor
                    // never sees it; `gen == GEN_YOUNG ⇔ in the young log`
                    // holds by both halves being false. Clears GEN_SCAN too,
                    // same as the young stamp.
                    self.gen[idx as usize] = GEN_OLD | leaf;
                }
            }
            if self.oracle {
                // A pretenured slot is stamped one epoch back so the oracle's
                // survival tables don't misread it as surviving young.
                self.born[idx as usize] = if self.pretenure == 0 {
                    self.epoch
                } else {
                    self.epoch.saturating_sub(1)
                };
                self.allocs_epoch += 1;
            }
            return idx;
        }
        debug_assert_eq!(self.spare, 0, "growth with spare slots left");
        let idx = self.objs.len() as u32;
        if self.objs.len() == self.objs.capacity() {
            self.reserve_slot_growth();
        }
        self.objs.push(obj);
        self.resident_payload_charged.push(Cell::new(payload));
        self.versions.push(Cell::new(0));
        self.cell_vals_mirror.push(Value::UNDEFINED.bits());
        #[cfg(feature = "jit")]
        {
            self.hot_mirror.push(HotMirror::CLEAR);
            self.this_mirror.push(Value::UNDEFINED.bits());
            self.upvals_mirror.push(0);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        self.arr_mirror.push([0, 0]);
        self.recache_mirror_raws();
        #[cfg(feature = "jit")]
        match hot {
            Some(h) => self.hot_mirror[idx as usize] = h,
            None => self.refresh_mirror(idx),
        }
        if self.nursery {
            if self.pretenure == 0 {
                self.young.push(idx);
                self.gen.push(GEN_YOUNG | leaf);
            } else {
                self.gen.push(GEN_OLD | leaf);
            }
            self.recache_gen_raw();
        }
        if self.oracle {
            self.born.push(if self.pretenure == 0 {
                self.epoch
            } else {
                self.epoch.saturating_sub(1)
            });
            self.allocs_epoch += 1;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc && !self.payload_accounting.get() && slot_batch_enabled() {
            self.grow_free_slots();
        }
        idx
    }

    /// After the tables grew by the slot an allocation took: add the next
    /// [`SLOT_BATCH`]` - 1` slots behind it as free ones, so the allocations
    /// that follow reuse them (the thin lanes: a tombstone overwritten, a
    /// version step, a log entry) where each would have grown the tables
    /// itself, a push onto every per-slot table and the re-caching of their
    /// bases, per object, for as long as the heap grows.
    ///
    /// A slot added here is in every table what a slot a sweep freed is (the
    /// tombstone, a cleared mirror, no charge, `GEN_OLD`), but it is not on
    /// the free list and not in the heap's length: `spare` counts them at
    /// the tables' tail, and `pop_free` hands them out lowest first once the
    /// free list is empty. So objects get the slots, in the order, they would
    /// have got by growing one at a time, and `len()` is still the number of
    /// slots ever handed out: what the collector sizes its marks by, what
    /// setup pins as built-ins (`Vm::set_gc_floor`; a spare slot under that
    /// line would hold a program's object for good), and what a test counts
    /// allocations with. Only within the capacity already reserved: the
    /// growth policy (`reserve_slot_growth`) is not touched.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(never)]
    fn grow_free_slots(&mut self) {
        let n = (SLOT_BATCH - 1).min(self.objs.capacity() - self.objs.len());
        if n == 0 {
            return;
        }
        let start = self.objs.len();
        let len = start + n;
        self.objs.resize_with(len, || HeapObj::Date(f64::NAN));
        self.resident_payload_charged.resize_with(len, || Cell::new(0));
        self.versions.resize_with(len, || Cell::new(0));
        self.cell_vals_mirror.resize(len, Value::UNDEFINED.bits());
        #[cfg(feature = "jit")]
        {
            self.hot_mirror.resize(len, HotMirror::CLEAR);
            self.this_mirror.resize(len, Value::UNDEFINED.bits());
            self.upvals_mirror.resize(len, 0);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        self.arr_mirror.resize(len, [0, 0]);
        self.recache_mirror_raws();
        if self.nursery {
            self.gen.resize(len, GEN_OLD);
            self.recache_gen_raw();
        }
        if self.oracle {
            self.born.resize(len, self.epoch.saturating_sub(1));
        }
        self.spare = n as u32;
    }

    /// A slot an allocation can take without growing the tables: the last
    /// one a sweep freed, else the lowest spare one (`grow_free_slots`).
    #[inline(always)]
    fn pop_free(&mut self) -> Option<u32> {
        match self.free.pop() {
            Some(idx) => Some(idx),
            None => self.pop_spare(),
        }
    }

    /// Out of line: the allocation lanes are inlined where objects are made,
    /// and with this body in each of them a loop of short-lived literals ran
    /// a tenth slower (the lanes' callers stopped inlining them).
    #[cold]
    #[inline(never)]
    fn pop_spare(&mut self) -> Option<u32> {
        if !SLOT_SPARES || self.spare == 0 {
            return None;
        }
        let idx = (self.objs.len() - self.spare as usize) as u32;
        self.spare -= 1;
        Some(idx)
    }

    /// Record the embedder's resident-byte ceiling (`usize::MAX` = none).
    /// Only the instrumented profile has a ceiling to mirror.
    #[cfg(feature = "instrument")]
    pub(crate) fn set_resident_ceiling(&mut self, bytes: usize) {
        self.resident_ceiling = bytes;
        // Under a ceiling the payload figure has a consumer from the first
        // allocation on. Left lazy, the estimate ignored every payload until
        // the first reconciliation walk -- a handful of 48 MiB spread results
        // filled the WebAssembly build's linked memory before any walk ran.
        if bytes != usize::MAX {
            self.payload_accounting.set(true);
            #[cfg(not(target_arch = "wasm32"))]
            self.give_back_slot_reservation();
        }
    }

    /// Shrink the slot tables to the power of two that doubling would have
    /// reached. A ceiling charges them at their capacity, and the uncapped
    /// growth (`reserve_slot_growth`) reserves 131,072 slots at once, which
    /// an embedder that compiles and boots before it sets its limit already
    /// holds: 15 MB of the ceiling gone to address space no slot used. Phases
    /// of 30,000 objects were convicted at 20 and 24 MiB
    /// (tests/heap_ceiling_recovery.rs). Until now the figure charged them at
    /// that same capacity (`charged_slot_bytes`), so arming does not move it.
    #[cfg(all(feature = "instrument", not(target_arch = "wasm32")))]
    fn give_back_slot_reservation(&mut self) {
        let target = self.doubling_slot_capacity();
        if self.objs.capacity() <= target {
            return;
        }
        fn shrink<T>(v: &mut Vec<T>, cap: usize) {
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
        shrink(&mut self.objs, target);
        shrink(&mut self.resident_payload_charged, target);
        shrink(&mut self.versions, target);
        shrink(&mut self.cell_vals_mirror, target);
        #[cfg(feature = "jit")]
        {
            shrink(&mut self.hot_mirror, target);
            shrink(&mut self.this_mirror, target);
            shrink(&mut self.upvals_mirror, target);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        shrink(&mut self.arr_mirror, target);
        shrink(&mut self.gen, target);
        shrink(&mut self.born, target);
        self.align_slot_table_capacities();
        // The tables moved; compiled code reads them through these bases.
        self.recache_mirror_raws();
        self.rebase_footprint();
    }

    /// Give every per-slot table the slot table's capacity, so they reach
    /// their power-of-two boundaries on the SAME push and
    /// [`Heap::reserve_slot_growth`] sees all of them at once. The mirrors are
    /// built with `vec![x; n]` (capacity exactly `n`) while `objs` may start
    /// with headroom, and a table whose boundary comes early doubles on its
    /// own, unguarded -- measured as a 44 MiB jump one round before the slot
    /// table's own boundary.
    fn align_slot_table_capacities(&mut self) {
        let cap = self.objs.capacity();
        fn align<T>(v: &mut Vec<T>, cap: usize) {
            if let Some(more) = cap.checked_sub(v.len()) {
                if v.capacity() < cap {
                    v.reserve_exact(more);
                }
            }
        }
        align(&mut self.resident_payload_charged, cap);
        align(&mut self.versions, cap);
        align(&mut self.cell_vals_mirror, cap);
        #[cfg(feature = "jit")]
        {
            align(&mut self.hot_mirror, cap);
            align(&mut self.this_mirror, cap);
            align(&mut self.upvals_mirror, cap);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        align(&mut self.arr_mirror, cap);
        if self.nursery {
            align(&mut self.gen, cap);
        }
        if self.oracle {
            align(&mut self.born, cap);
        }
    }

    /// What the next growth of the per-slot tables needs IN FLIGHT: a `Vec`
    /// grows by allocating the new block and copying, so for the moment of
    /// the copy the old tables and the new ones coexist. Under a ceiling the
    /// poll adds this to the resident estimate, so a heap whose tables could
    /// not be grown within the ceiling is convicted before it asks -- the
    /// WebAssembly build has no memory past its ceiling to grow into, and a
    /// refused request there is a trap, not an error.
    ///
    /// Charged only when it can matter: the tables are at least an eighth
    /// of the ceiling (and 16 MiB) AND within one gentle step of their
    /// capacity. Charging
    /// it always spent a small embedding's entire headroom on a copy that was
    /// neither large nor imminent -- a 220 KiB regex-attack budget was
    /// convicted by the reserve alone. Zero without a ceiling.
    #[cfg(feature = "instrument")]
    pub(crate) fn slot_table_growth_reserve(&self) -> usize {
        let ceiling = self.resident_ceiling;
        if ceiling == usize::MAX {
            return 0;
        }
        let cap = self.objs.capacity();
        let step = (cap / 16).max(4096);
        // Free slots are reused before the tables grow: a heap whose last
        // collection freed most of its slots is far from a doubling however
        // close `objs.len()` sits to its capacity. Counting only the unused
        // capacity charged a whole copy of the tables to a heap the collector
        // had just emptied, so it could never allocate again (#55).
        let headroom = cap
            .saturating_sub(self.objs.len())
            .saturating_add(self.free.len());
        if headroom > step {
            return 0;
        }
        let mut n = vec_capacity_bytes(&self.objs)
            .saturating_add(vec_capacity_bytes(&self.resident_payload_charged))
            .saturating_add(vec_capacity_bytes(&self.versions))
            .saturating_add(vec_capacity_bytes(&self.cell_vals_mirror));
        #[cfg(feature = "jit")]
        {
            n = n
                .saturating_add(vec_capacity_bytes(&self.hot_mirror))
                .saturating_add(vec_capacity_bytes(&self.this_mirror))
                .saturating_add(vec_capacity_bytes(&self.upvals_mirror));
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            n = n.saturating_add(vec_capacity_bytes(&self.arr_mirror));
        }
        n = n
            .saturating_add(vec_capacity_bytes(&self.gen))
            .saturating_add(vec_capacity_bytes(&self.born));
        // Below 16 MiB of tables a doubling is a few pages of any linked
        // memory that could hold the ceiling; what the reserve guards against
        // starts in the hundreds of megabytes.
        if n < (ceiling / 8).max(16 << 20) {
            return 0;
        }
        n
    }

    /// Bytes every slot costs across the parallel per-slot tables that grow
    /// in lock-step with `objs`.
    fn slot_table_bytes_per_entry(&self) -> usize {
        let mut per = std::mem::size_of::<HeapObj>()
            + std::mem::size_of::<Cell<usize>>()
            + std::mem::size_of::<u32>()
            + std::mem::size_of::<u64>();
        #[cfg(feature = "jit")]
        {
            per += std::mem::size_of::<HotMirror>() + 2 * std::mem::size_of::<u64>();
        }
        if self.nursery {
            per += std::mem::size_of::<u8>();
        }
        if self.oracle {
            per += std::mem::size_of::<u32>();
        }
        per
    }

    /// Called when the slot table is full and about to grow. `Vec::push`
    /// doubles, and every parallel per-slot table doubles at the same
    /// moment, so a heap sitting just under a resident ceiling asks the
    /// allocator for a second copy of everything it holds: at four million
    /// slots that is more than a gigabyte in flight, which is the linked
    /// maximum of the WebAssembly build. The ceiling check runs AFTER an
    /// allocation, so it never saw the request -- the module trapped with
    /// `unreachable` instead of the catchable RangeError the ceiling exists
    /// to produce, and the stranded Engine could not even be disposed.
    ///
    /// When doubling would carry the resident estimate past the ceiling,
    /// reserve a small exact step instead. The tables still grow, the estimate
    /// crosses the ceiling on the next poll, and the guest gets its RangeError
    /// with the module intact. A heap with no ceiling never enters this path.
    ///
    /// The step is taken, and a major asked for, once doubling would bring the
    /// estimate within a quarter of the ceiling. The slots may be full of
    /// garbage the schedule has not reached (it lets the heap double what the
    /// last major found alive): the major frees them for reuse before the
    /// tables are sized for garbage, which they would hold, and be charged
    /// for, for the rest of the run. Doubling to just under the ceiling left a
    /// script thirty thousand objects a phase convicted at 24 MiB with a third
    /// of that alive: 18 MB of the 25.6 its tables, at twice the slots it
    /// needed.
    #[cold]
    #[inline(never)]
    fn reserve_slot_growth(&mut self) {
        let ceiling = self.resident_ceiling;
        if ceiling == usize::MAX {
            // With no ceiling to respect, grow in few large steps. Each
            // doubling of the seven parallel tables copied all of them into
            // fresh memory, and the fresh pages were faulted in again: a
            // server-side render that ends at 100,000 slots copied 13 MB
            // and touched 12 MB more than it keeps (Preact SSR: 9,444 page
            // faults, 6,435 with the tables reserved). The reservation is
            // address space; only the slots in use are ever touched. The
            // WebAssembly build's linear memory is committed as it grows,
            // so it keeps the doubling.
            #[cfg(not(target_arch = "wasm32"))]
            if slot_jump_enabled() {
                let cap = self.objs.capacity();
                let want = if cap < SLOT_TABLE_FIRST_GROWTH {
                    SLOT_TABLE_FIRST_GROWTH
                } else {
                    cap.saturating_mul(4)
                };
                self.objs.reserve_exact(want.saturating_sub(self.objs.len()));
                self.align_slot_table_capacities();
                self.recache_mirror_raws();
                if self.nursery {
                    self.recache_gen_raw();
                }
                // The reservation is not growth a collection could answer.
                self.rebase_footprint();
            }
            return;
        }
        let cap = self.objs.capacity();
        let doubled = cap.max(4).saturating_mul(self.slot_table_bytes_per_entry());
        // Against the figure the ceiling convicts on. The heap alone left a JIT
        // VM's 1.6 MB register file out, so under the same ceiling a JIT VM
        // doubled unguarded where an interpreter-only one asked for its major
        // first, and the two stopped 8,653 steps and 121 KB apart
        // (tests/str_append_index.rs, tiny-heap boundary).
        let resident = self.resident_bytes().saturating_add(self.non_heap_resident.get());
        if resident.saturating_add(doubled) <= ceiling - ceiling / 4 {
            return;
        }
        self.major_due = true;
        self.set_gc_requested(true);
        let step = (cap / 16).max(1024);
        self.objs.reserve_exact(step);
        self.resident_payload_charged.reserve_exact(step);
        self.versions.reserve_exact(step);
        self.cell_vals_mirror.reserve_exact(step);
        #[cfg(feature = "jit")]
        {
            self.hot_mirror.reserve_exact(step);
            self.this_mirror.reserve_exact(step);
            self.upvals_mirror.reserve_exact(step);
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        self.arr_mirror.reserve_exact(step);
        self.recache_mirror_raws();
        if self.nursery {
            self.gen.reserve_exact(step);
            self.recache_gen_raw();
        }
        if self.oracle {
            self.born.reserve_exact(step);
        }
    }

    /// Whether the B6 generational oracle is latched on (`ZIPP_GCSTATS=1`).
    #[inline]
    pub fn oracle_on(&self) -> bool {
        self.oracle
    }

    /// Oracle only: was slot `idx` allocated since the last collection?
    /// Callers must gate on [`Heap::oracle_on`] (`born` is empty otherwise).
    #[inline]
    pub fn oracle_young(&self, idx: u32) -> bool {
        self.born[idx as usize] == self.epoch
    }

    /// Oracle only: allocations in the current epoch (== young slot count).
    #[inline]
    pub fn oracle_allocs(&self) -> u64 {
        self.allocs_epoch
    }

    /// Oracle only: a collection completed — everything surviving is now old.
    #[inline]
    pub fn oracle_next_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.allocs_epoch = 0;
    }

    /// Whether the stage-1 nursery is latched on (`ZIPP_NO_NURSERY` unset).
    #[inline]
    pub fn nursery_on(&self) -> bool {
        self.nursery
    }

    /// Whether a region may emit the inline dense-array store lane (B264): the
    /// nursery is on (so `gen` is materialised and a young holder provably
    /// needs no barrier) and the GC oracle is off (it counts helper stores).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn inline_store_lane_ok(&self) -> bool {
        self.nursery && !self.oracle
    }

    /// Test-only: force the nursery latch (materialising the generation
    /// bytes), so the unit tests below hold in a suite run under
    /// `ZIPP_NO_NURSERY=1` too.
    #[cfg(test)]
    pub(crate) fn set_nursery(&mut self, on: bool) {
        self.nursery = on;
        if on && self.gen.len() != self.objs.len() {
            self.gen = vec![GEN_OLD; self.objs.len()];
            for (idx, g) in self.gen.iter_mut().enumerate() {
                if self.atoms.get(idx >> 6).is_some_and(|w| (w >> (idx & 63)) & 1 != 0) {
                    *g |= GEN_ATOM;
                }
            }
        }
        self.recache_gen_raw();
        self.invalidate_nonyoung_cache();
    }

    /// Whether the collection about to run may be a MINOR (young-only trace,
    /// sweep only the young log, unreachable OLD objects float). A MAJOR runs
    /// instead when: the nursery is off; the previous minor left the heap at
    /// or above `major_at` (growth the young sweep could not reclaim —
    /// survivors and floats); or the backstop streak runs out. Under
    /// `ZIPP_GC_STRESS` the streak cap drops to 3 so a collection at every
    /// safe point exercises both paths densely, not minors alone.
    #[inline]
    pub fn minor_due(&self, stress: bool) -> bool {
        let cap = if stress {
            NURSERY_STRESS_MINORS
        } else {
            self.backstop_minors()
        };
        self.nursery && !self.major_due && self.minors_since_major < cap
    }

    /// The backstop streak: at least `nursery_max_minors`, and for a large
    /// heap as many minors as allocate twice what the last major found live.
    /// A major traces the whole old heap, so a fixed streak made it the cost
    /// of a big program's collections: Babel's standalone bundle ran eleven,
    /// each tracing two million objects to reclaim one percent of them. Floats
    /// stay bounded by `major_at`, which still forces a major on growth. An
    /// explicit `ZIPP_NURSERY_MAX_MINORS` keeps its exact streak.
    #[inline]
    fn backstop_minors(&self) -> u32 {
        if self.nursery_max_minors != NURSERY_MAX_MINORS_DEFAULT {
            return self.nursery_max_minors;
        }
        let amortized = (self.live_at_major / self.young_budget.max(1)).saturating_mul(2);
        (amortized.min(NURSERY_MAX_MINORS_LIMIT as usize) as u32).max(NURSERY_MAX_MINORS_DEFAULT)
    }

    /// The slots allocated since the last collection (the minor sweep set).
    #[inline]
    pub fn young_log(&self) -> &[u32] {
        &self.young
    }

    /// How many of the young log's slots the program really allocated.
    #[inline]
    pub(crate) fn young_allocated(&self) -> usize {
        #[cfg(not(feature = "safe-sandbox"))]
        return self.young.len() - self.ready_untaken;
        #[cfg(feature = "safe-sandbox")]
        self.young.len()
    }

    /// The free list, out of the heap while a sweep's side tables are pruned
    /// against it; [`Self::restore_free`] puts it back.
    pub(crate) fn take_free(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.free)
    }

    pub(crate) fn restore_free(&mut self, free: Vec<u32>) {
        self.free = free;
    }

    /// [`Self::take_free`] for the young log.
    pub(crate) fn take_young(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.young)
    }

    pub(crate) fn restore_young(&mut self, young: Vec<u32>) {
        self.young = young;
    }

    /// Promote everything logged so far and drop the log (called from
    /// `set_gc_floor`: the boot allocations are pinned forever, so they are
    /// OLD from the floor on and the first minor never walks them).
    /// Whether `idx` may have been inserted as a key in any `WeakMap` or
    /// `WeakSet`. Conservatively returns `true` when the nursery `gen` table
    /// is disabled.
    #[inline(always)]
    pub(crate) fn is_weak_key(&self, idx: u32) -> bool {
        !self.nursery || (self.gen[idx as usize] & GEN_WEAK_KEY) != 0
    }

    /// Record that `idx` has been inserted as a key into a `WeakMap` or
    /// `WeakSet`. Cleared automatically on slot reclamation/recycling.
    #[inline(always)]
    pub(crate) fn set_weak_key(&mut self, idx: u32) {
        if self.nursery {
            self.gen[idx as usize] |= GEN_WEAK_KEY;
        }
    }

    pub fn young_reset(&mut self) {
        // The ready objects not yet taken are in the log too. Promoted here,
        // and pinned under the floor, one handed out after it is an OLD
        // object into which a literal stores its young values with no
        // barrier (they are the cell's first contents): no minor then traced
        // them, and a closure such a literal held was swept and its slot
        // reused. None is handed out after this; the next take refills.
        #[cfg(not(feature = "safe-sandbox"))]
        self.ready_abandon();
        for &i in &self.young {
            self.gen[i as usize] = (self.gen[i as usize]
                & (GEN_LEAF | GEN_STR_PINNED | GEN_WEAK_KEY | GEN_ATOM))
                | GEN_OLD;
        }
        self.young.clear();
        self.invalidate_nonyoung_cache();
    }

    /// B196a: scope the recycle-pool refill flag from OUTSIDE (the major
    /// sweep loops live in `vm/gc.rs`). Callers must pair on/off exactly
    /// around a sweep's `free_slot` loop; the sorted trim at the next
    /// collection-done note demand-sizes whatever the sweep stocked.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn obj_pool_refill_scope(&mut self, on: bool) {
        // `major_refill_enabled()` may start a major with `on == false`.
        // Capture that no-append window too; the matching trailing false call
        // may harmlessly refresh it because no pool entry was pushed. For an
        // enabled scope, the true -> false close deliberately preserves the
        // pre-sweep boundary recorded here.
        if on || !self.obj_pool_refill {
            for b in 0..OBJ_POOL_BUCKETS {
                self.obj_pool_refill_start[b] = self.obj_pool[b].len();
            }
            for cls in 0..ARR_POOL_CLASSES {
                self.arr_pool_refill_start[cls] = self.arr_pool[cls].len();
            }
            self.pool_refill_prefixes_sorted = self.obj_pool_addr_order;
        }
        self.obj_pool_refill = on;
    }

    /// MINOR sweep: walk ONLY the young log, freeing the unmarked entries —
    /// `free_slot` exactly as the major does (tombstone + version bump + free
    /// list), so every stale inline cache misses identically. Survivors are
    /// PROMOTED (`GEN_OLD`, keeping a sticky scan bit) — promotion is a
    /// bookkeeping byte, never a copy (docs/archive/NURSERY_DESIGN.md §0). `free_slot`
    /// appends each reclaimed slot to the persistent free list; the caller
    /// records that list's pre-sweep length and uses the appended suffix as its
    /// exact side-table prune set. The young log is then cleared (capacity
    /// kept), so no duplicate per-minor `Vec<u32>` is needed.
    ///
    /// No double-free is possible: a young slot is never already on the free
    /// list here, because the free list is refilled only by sweeps and a
    /// freed slot re-enters the log only when `alloc` hands it out again.
    #[cfg(test)]
    pub fn sweep_young(&mut self, marks: &[bool]) -> usize {
        self.sweep_young_classes(marks).0
    }

    /// Reports `(swept_count, any_class_swept)` so minor GC only invalidates
    /// `class_member_cache` when a `HeapObj::Class` is actually reclaimed.
    /// Out of line from `Vm::gc_minor` so the sweep loop keeps its hot state in
    /// registers instead of spilling across `gc_minor`'s 32KB frame.
    #[inline(never)]
    pub fn sweep_young_classes(&mut self, marks: &[bool]) -> (usize, bool) {
        let mut log = std::mem::take(&mut self.young);
        let mut swept = 0;
        let mut swept_class = false;
        let accounting = self.payload_accounting.get();
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.obj_pool_refill_scope(true);
        }
        // What became a ready object/cell/closure stays in the log, moved to its front.
        #[cfg(not(feature = "safe-sandbox"))]
        let recycle = self.ready_recycle_begin().then(empty_key_plan);
        #[cfg(not(feature = "safe-sandbox"))]
        let empty_borrow = crate::bytecode::plan_borrow_enabled();
        #[cfg(not(feature = "safe-sandbox"))]
        let mut ready_obj_mask: u8 = if recycle.is_some() {
            let mut m = 0u8;
            for c in 0..VAL_SLAB_CLASS_COUNT {
                if self.ready[c].demand > 0 {
                    m |= 1u8 << c;
                }
            }
            m
        } else {
            0
        };
        #[cfg(not(feature = "safe-sandbox"))]
        let mut ready_cell_want: usize = if recycle.is_some() {
            self.ready_cells.demand
        } else {
            0
        };
        #[cfg(not(feature = "safe-sandbox"))]
        let mut ready_clo_want: usize = if recycle.is_some() {
            self.ready_closures.demand
        } else {
            0
        };
        #[cfg(not(feature = "safe-sandbox"))]
        let mut ready_func_want: usize = if recycle.is_some() {
            self.ready_funcs.demand
        } else {
            0
        };
        #[cfg(not(feature = "safe-sandbox"))]
        let mut ready_arr_want: usize = if recycle.is_some() {
            self.ready_arrays.demand
        } else {
            0
        };
        #[cfg(not(feature = "safe-sandbox"))]
        let ready_cap = self.young_budget;
        #[cfg(not(feature = "safe-sandbox"))]
        let mut kept = 0;
        #[cfg(not(feature = "safe-sandbox"))]
        let pool_ok = self.obj_pool_refill && obj_pool_enabled();
        #[cfg(not(feature = "safe-sandbox"))]
        let slab_base = self.val_slab.as_ptr().expose_provenance();
        #[cfg(not(feature = "safe-sandbox"))]
        let nursery = self.nursery;
        #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
        let mut swept_any_array = false;
        self.free.reserve(log.len());
        let n_objs = self.len();
        assert!(marks.len() >= n_objs && self.objs.len() >= n_objs && self.gen.len() >= n_objs);
        // The log is in allocation order, which recycled slots scatter, so
        // each dead entry's slot is a cold line, and an ordinary object's map
        // behind its Box a second one (the two hottest lines of `free_slot`).
        // Ask for the slot, version, gen, and hot_mirror eight entries ahead and,
        // once it has had time to arrive, a dead object's map four ahead.
        const SLOT_AHEAD: usize = 20;
        const MAP_AHEAD: usize = 8;
        let log_len = log.len();
        for j in 0..log_len {
            let idx = log[j];
            if j + SLOT_AHEAD < log_len {
                let a = log[j + SLOT_AHEAD] as usize;
                prefetch_line(marks.as_ptr().wrapping_add(a));
                prefetch_line(self.objs.as_ptr().wrapping_add(a));
                prefetch_line(self.versions.as_ptr().wrapping_add(a));
                prefetch_line(self.gen.as_ptr().wrapping_add(a));
                #[cfg(feature = "jit")]
                prefetch_line(self.hot_mirror.as_ptr().wrapping_add(a));
            }
            if j + MAP_AHEAD < log_len {
                let near = log[j + MAP_AHEAD] as usize;
                #[cfg(not(feature = "safe-sandbox"))]
                let near_dead = {
                    debug_assert!(near < n_objs);
                    // SAFETY: every young-log entry is `< n_objs <= marks.len()`.
                    unsafe { !*marks.get_unchecked(near) }
                };
                #[cfg(feature = "safe-sandbox")]
                let near_dead = !marks[near];
                if near_dead {
                    #[cfg(not(feature = "safe-sandbox"))]
                    let near_obj = unsafe { self.objs.get_unchecked(near) };
                    #[cfg(feature = "safe-sandbox")]
                    let near_obj = &self.objs[near];
                    match near_obj {
                        HeapObj::Object(m) => prefetch_objmap(&**m),
                        #[cfg(feature = "jit")]
                        HeapObj::Closure {
                            upvalues,
                            this_val,
                            ..
                        } => {
                            if *this_val != Value::UNDEFINED {
                                prefetch_line(self.this_mirror.as_ptr().wrapping_add(near));
                            }
                            if ready_clo_want == 0 || !upvalues.is_inline() {
                                prefetch_line(self.upvals_mirror.as_ptr().wrapping_add(near));
                            }
                        }
                        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                        HeapObj::Array(_) => {
                            prefetch_line(self.arr_mirror.as_ptr().wrapping_add(near));
                        }
                        HeapObj::Cell => {
                            prefetch_line(self.cell_vals_mirror.as_ptr().wrapping_add(near));
                        }
                        _ => {}
                    }
                }
            }
            let i = idx as usize;
            #[cfg(not(feature = "safe-sandbox"))]
            let alive = {
                debug_assert!(i < n_objs);
                // SAFETY: every young-log entry is `< n_objs <= marks.len()`.
                unsafe { *marks.get_unchecked(i) }
            };
            #[cfg(feature = "safe-sandbox")]
            let alive = marks[i];
            if !alive {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    if kept >= ready_cap {
                        ready_obj_mask = 0;
                        ready_cell_want = 0;
                        ready_clo_want = 0;
                        ready_func_want = 0;
                        ready_arr_want = 0;
                    }
                    let res = self.sweep_dead_young_slot(
                        idx,
                        accounting,
                        pool_ok,
                        nursery,
                        slab_base,
                        recycle,
                        empty_borrow,
                        &mut ready_obj_mask,
                        &mut ready_cell_want,
                        &mut ready_clo_want,
                        &mut ready_func_want,
                        &mut ready_arr_want,
                        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                        &mut swept_any_array,
                    );
                    if res == 2 {
                        log[kept] = idx;
                        kept += 1;
                    } else if res == 1 {
                        swept_class = true;
                    }
                    swept += 1;
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    if self.free_slot_inner_opts(idx, accounting, false) {
                        swept_class = true;
                    }
                    swept += 1;
                }
            } else {
                // Promote: OLD, keeping only the sticky scan, leaf, weak-key,
                // str-pinned, and atom bits — a stale GEN_VLOG must not survive promotion (W10).
                #[cfg(not(feature = "safe-sandbox"))]
                let g = unsafe { self.gen.get_unchecked_mut(i) };
                #[cfg(feature = "safe-sandbox")]
                let g = &mut self.gen[i];
                *g = (*g & (GEN_SCAN | GEN_LEAF | GEN_STR_PINNED | GEN_WEAK_KEY | GEN_ATOM))
                    | GEN_OLD;
            }
        }
        #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
        if swept_any_array {
            self.dirty_array_snapshots();
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.obj_pool_refill_scope(false);
            if recycle.is_some() {
                self.ready_recycle_end();
            }
            log.truncate(kept);
        }
        #[cfg(feature = "safe-sandbox")]
        log.clear();
        self.young = log;
        (swept, swept_class)
    }

    // ── stage-3 write barrier + remembered set ─────────────────────────────

    /// Holder-grain write barrier (the design doc's dirty-object/card form):
    /// `holder` was just stored into; if it is OLD and clean, remember it —
    /// the next minor re-traces its full edge list. One latched bool + one
    /// byte compare when the store is not the holder's first this epoch.
    /// Used where the stored value is not at hand (batch mutators, reg
    /// re-parks, `Heap::replace`); the value-tested form below is the hot-path
    /// spelling.
    #[inline]
    pub fn write_barrier(&mut self, holder: u32) {
        if self.nursery && self.gen[holder as usize] & GEN_STATE == GEN_OLD {
            self.dirty(holder);
        }
    }

    /// Value-tested write barrier. W10 (B123): VALUE-GRAIN — when `v` is a
    /// young heap value not yet recorded this epoch (`GEN_VLOG` clear, one
    /// masked compare tests young+unrecorded together) and `holder` is
    /// OLD-clean, record the VALUE itself in `vremset`; the minor marks it
    /// directly, and the holder's full edge-list re-trace stops existing for
    /// value-form stores. A `GEN_DIRTY` holder is deliberately SKIPPED — a
    /// card-dirtied holder gets a full re-trace anyway, so recording its
    /// values would be redundant work. The conservative trade: a recorded
    /// value later overwritten before the minor is still kept one epoch (a
    /// float, reclaimed on the unchanged `major_at` schedule); on the
    /// measured rows the added float is zero (the stores are retained
    /// appends). `ZIPP_NO_VALGRAIN_REMSET=1` restores the holder-grain body.
    /// Fast check for whether storing a heap value into `holder` requires
    /// calling [`Self::write_barrier_val`]: false whenever the nursery is off
    /// or `holder` is not in the old generation (matching `write_barrier_val`'s
    /// exact entry guard).
    #[cfg(all(feature = "jit", not(any(feature = "meter-only", feature = "safe-sandbox"))))]
    #[inline(always)]
    pub(crate) fn holder_needs_barrier(&self, holder: u32) -> bool {
        self.nursery && (self.gen[holder as usize] & GEN_STATE == GEN_OLD)
    }

    #[inline]
    pub fn write_barrier_val(&mut self, holder: u32, v: Value) {
        if !self.nursery {
            return;
        }
        if self.valgrain {
            if v.is_heap()
                && self.gen[v.heap_index() as usize] & (GEN_STATE | GEN_VLOG) == GEN_YOUNG
                && self.gen[holder as usize] & GEN_STATE == GEN_OLD
            {
                // B273: a small holder is re-traced instead — one remset
                // entry per holder per epoch (`GEN_DIRTY` holders skip this
                // whole test), and an overwritten young value dies at the
                // minor instead of floating into old space.
                if self.holder_is_small(holder) {
                    self.dirty(holder);
                    return;
                }
                self.gen[v.heap_index() as usize] |= GEN_VLOG;
                self.vremset.push(v.heap_index());
            }
        } else if self.gen[holder as usize] & GEN_STATE == GEN_OLD
            && v.is_heap()
            && self.gen[v.heap_index() as usize] & GEN_STATE == GEN_YOUNG
        {
            self.dirty(holder);
        }
    }

    /// B273: does `holder` have at most `valgrain_small_max` traced slots?
    /// Only the kinds the barrier's stores land in are sized; anything else
    /// keeps the value grain.
    #[inline]
    fn holder_is_small(&mut self, holder: u32) -> bool {
        let max = self.valgrain_small_max;
        if max == 0 {
            return false;
        }
        // A shaped object's slot count is its shape's property count, and its
        // mirror names that shape on the line the store has just read. The
        // slot and the map behind it are two more, and cold for a holder the
        // program has not touched since it was promoted: a store of a fresh
        // object into a field of a long-lived record waited on both. (A
        // Python attribute table's layout id is above every shape.)
        #[cfg(feature = "jit")]
        {
            let sh = self.hot_mirror[holder as usize].shape as usize;
            if sh != crate::shape::DICT as usize && sh < crate::shape::SHAPE_MAX {
                let cached = self.shape_len_cache.get(sh).copied().unwrap_or(0);
                let len = if cached != 0 {
                    (cached - 1) as usize
                } else {
                    let l = crate::shape::len(sh as u32) as usize;
                    if self.shape_len_cache.len() <= sh {
                        self.shape_len_cache.resize(sh + 1, 0);
                    }
                    self.shape_len_cache[sh] = (l.min(254) as u8) + 1;
                    l
                };
                return len <= max;
            }
        }
        match &self.objs[holder as usize] {
            HeapObj::Array(items) => items.len() <= max,
            HeapObj::Object(map) => map.vals.len() <= max,
            HeapObj::Map { keys, .. } => keys.len() <= max,
            HeapObj::Set(items) => items.len() <= max,
            #[cfg(feature = "python")]
            HeapObj::PyTable(t) => t.slots() <= max,
            #[cfg(feature = "python")]
            HeapObj::PyAttrs { vals, .. } => vals.len() <= max,
            _ => false,
        }
    }

    #[inline]
    fn dirty(&mut self, holder: u32) {
        let g = &mut self.gen[holder as usize];
        *g = (*g & !GEN_STATE) | GEN_DIRTY;
        self.remset.push(holder);
    }

    /// Register `holder` as a PERSISTENT minor-trace root: a plan was just
    /// baked that can store into it CALL-FREE, so no barrier will ever see
    /// those stores. Every minor re-scans its edges instead. Sticky until the
    /// slot is recycled (`alloc` clears the bit and the minor prune drops the
    /// entry); bounded by the ≤8-arm method-inline plans. Not for IC ways: a
    /// receiver per fill, kept for the receiver's life, grew without bound.
    #[inline]
    #[cfg(any(test, all(feature = "jit", target_arch = "x86_64")))]
    pub fn register_scan_root(&mut self, holder: u32) {
        if self.nursery && self.gen[holder as usize] & GEN_SCAN == 0 {
            self.gen[holder as usize] |= GEN_SCAN;
            self.scan_roots.push(holder);
        }
    }

    /// Prune recycled slots from `scan_roots` in place and return the lengths
    /// of `remset` and `scan_roots` so `gc_minor` can trace both slices by
    /// index without allocating a temporary `Vec<u32>`.
    #[inline]
    pub fn prepare_dirty_for_trace(&mut self) -> (usize, usize) {
        let gen = &self.gen;
        self.scan_roots.retain(|&i| gen[i as usize] & GEN_SCAN != 0);
        (self.remset.len(), self.scan_roots.len())
    }

    #[inline]
    pub fn remset(&self) -> &[u32] {
        &self.remset
    }

    #[inline]
    pub fn scan_roots(&self) -> &[u32] {
        &self.scan_roots
    }

    #[cfg_attr(not(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox"))), allow(dead_code))]
    #[inline]
    pub fn is_young(&self, idx: u32) -> bool {
        self.nursery && (self.gen[idx as usize] & GEN_STATE == GEN_YOUNG)
    }

    /// The old holders a minor must re-trace: the remembered set (this
    /// epoch's barrier hits) plus the persistent scan roots, pruned of
    /// recycled slots. Returned as a snapshot so the caller can trace while
    /// borrowing the heap.
    #[cfg(test)]
    pub fn dirty_for_trace(&mut self) -> Vec<u32> {
        let gen = &self.gen;
        self.scan_roots.retain(|&i| gen[i as usize] & GEN_SCAN != 0);
        let mut out = Vec::with_capacity(self.remset.len() + self.scan_roots.len());
        out.extend_from_slice(&self.remset);
        // A holder can be in both (dirtied while also registered): tracing an
        // edge list twice is harmless (the second scan pushes nothing new),
        // so no dedup pass is spent here.
        out.extend_from_slice(&self.scan_roots);
        out
    }

    /// End-of-minor: every remembered holder goes back to OLD-clean (its
    /// young referents were just promoted, so its edges are old→old now) and
    /// the set drains. The scan roots persist by design.
    pub fn remset_reset(&mut self) {
        let remset = std::mem::take(&mut self.remset);
        for &h in &remset {
            let g = &mut self.gen[h as usize];
            *g = (*g & !GEN_STATE) | GEN_OLD;
        }
        let mut remset = remset;
        remset.clear();
        self.remset = remset;
    }

    /// W10: the value-grain remembered set — young value indices recorded by
    /// `write_barrier_val` this epoch, for the minor to mark directly.
    #[inline]
    pub fn value_remset(&self) -> &[u32] {
        &self.vremset
    }

    /// The collector's mark loop is about to trace slot `idx`: ask for its
    /// line (`Vm::drain_mark_stack`).
    #[inline(always)]
    pub(crate) fn prefetch_slot(&self, idx: u32) {
        if let Some(o) = self.objs.get(idx as usize) {
            prefetch_line(o);
        }
    }

    /// [`Self::prefetch_slot`]'s second stage, once the slot's line has had
    /// time to arrive: the out-of-line payload the trace reads next, an
    /// object's map (both cache lines) or an array's elements.
    #[inline(always)]
    pub(crate) fn prefetch_payload(&self, idx: u32) {
        match self.objs.get(idx as usize) {
            Some(HeapObj::Object(m)) => prefetch_objmap(&**m),
            Some(HeapObj::Array(items)) => prefetch_line(items.as_ptr()),
            _ => {}
        }
    }

    /// [`Self::prefetch_payload`]'s third stage, once an object's map has had
    /// time to arrive: the out-of-line value slice (`ValSlab` cell or `Vec`)
    /// that `trace_edges` scans immediately after.
    #[inline(always)]
    pub(crate) fn prefetch_objmap_vals(&self, idx: u32) {
        if let Some(HeapObj::Object(m)) = self.objs.get(idx as usize) {
            prefetch_line(m.vals_slice().as_ptr());
        }
    }

    /// A sweep about to free slot `idx`: an ordinary object's map (both cache
    /// lines), which `free_slot_object` / `ready_reset` read to pool or ship it.
    #[inline(always)]
    pub(crate) fn prefetch_dead_map(&self, idx: u32) {
        if let Some(HeapObj::Object(m)) = self.objs.get(idx as usize) {
            prefetch_objmap(&**m);
        }
    }

    /// Record a young `v` stored where no holder's edge list reaches it (an
    /// instance's private field list, which the collector roots rather than
    /// traces through the instance) in `vremset`, whatever the holder's
    /// generation, so the next minor marks it as `write_barrier_val`'s
    /// value-grain records are marked.
    #[inline]
    pub(crate) fn record_young_value(&mut self, v: Value) {
        if self.nursery
            && v.is_heap()
            && self.gen[v.heap_index() as usize] & (GEN_STATE | GEN_VLOG) == GEN_YOUNG
        {
            self.gen[v.heap_index() as usize] |= GEN_VLOG;
            self.vremset.push(v.heap_index());
        }
    }

    /// W10 survival-adaptive young budget (B123): called by `gc_minor` after
    /// each sweep with the just-ended epoch's survivor and log counts,
    /// BEFORE `note_minor_done` reads the budget for the next threshold.
    /// Bang-bang with a 5×-wide dead band: survival above ~25% doubles the
    /// budget (minors are reclaiming little — the async chain-build shape,
    /// which measured −3.3% at a 64k budget while paying +7.6% at 8k), below
    /// ~5% halves it back toward the 16k floor (churn rows: json 0.2%
    /// post-pretenure, regex 3.4%, map-set 0.0% — all measured 16k-optimal).
    /// Monotone negative feedback (survival falls as the budget grows), so a
    /// stationary workload converges to a clamp bound or the dead band.
    /// Skipped when pinned (`ZIPP_NURSERY_YOUNG_BUDGET` /
    /// `ZIPP_NO_NURSERY_ADAPT=1`), on an empty log (an all-pretenured
    /// epoch), and under GC stress (the caller guards — epochs of ~1 alloc
    /// make the ratio noise).
    ///
    /// A doubling must pay: the epoch after one has to cut survival by a
    /// fifth, else the budget halves back and does not double again for
    /// [`NURSERY_GROW_HOLD`] minors. Survivors that outlive any affordable
    /// nursery (a 50,000-entry LRU cache, a tree that keeps every node) are
    /// only made dearer by a larger one: each minor of a 128k nursery cost a
    /// cache run five milliseconds against a quarter of one at 16k, while
    /// survival fell only from 74% to 55%, and the run spent 2.4 times as
    /// long collecting. Where the larger nursery lets objects die first
    /// (54% -> 15% survival on `survival.js`) every doubling pays and the
    /// budget still climbs. `ZIPP_NO_NURSERY_MARGINAL=1` restores the plain
    /// controller.
    pub fn adapt_young_budget(&mut self, survivors: usize, log_len: usize) {
        if self.budget_pinned || log_len == 0 {
            return;
        }
        if !nursery_marginal_enabled() {
            if survivors * 5 > log_len * 2 {
                self.young_budget = (self.young_budget * 2).min(NURSERY_BUDGET_MAX);
            } else if survivors * 20 < log_len {
                self.young_budget = (self.young_budget / 2).max(NURSERY_BUDGET_MIN);
            }
            return;
        }
        let survival = (survivors * 1000 / log_len) as u32;
        if survivors * 5 > log_len * 2 {
            if self.grew_from_survival != 0 && survival * 5 > self.grew_from_survival * 4 {
                self.young_budget = (self.young_budget / 2).max(NURSERY_YOUNG_BUDGET);
                self.grew_from_survival = 0;
                self.grow_hold = NURSERY_GROW_HOLD;
                return;
            }
            if self.grow_hold > 0 {
                self.grow_hold -= 1;
                self.grew_from_survival = 0;
                return;
            }
            if self.young_budget < NURSERY_BUDGET_MAX {
                self.grew_from_survival = survival.max(1);
                self.young_budget = (self.young_budget * 2).min(NURSERY_BUDGET_MAX);
            } else {
                self.grew_from_survival = 0;
            }
        } else {
            self.grew_from_survival = 0;
            if survivors * 20 < log_len {
                self.young_budget = (self.young_budget / 2).max(NURSERY_BUDGET_MIN);
            }
        }
    }

    /// W10: the live young budget (for the GCSTATS report).
    #[inline]
    pub fn young_budget(&self) -> usize {
        self.young_budget
    }

    /// W10: drop the epoch's value records (capacity kept — steady state
    /// never reallocates, the young-log pattern). The recorded values were
    /// just promoted or swept, and a promoted slot's stale `GEN_VLOG` is
    /// stripped by the promote arms; a swept slot's by `free_slot`.
    pub fn vremset_reset(&mut self) {
        self.vremset.clear();
    }

    /// A minor needs `marks[i] == true` for every NON-YOUNG slot (old objects
    /// are boundary nodes presumed live; free tombstones are `GEN_OLD` by
    /// `free_slot`), so the shared root walk and the unchanged `trace_edges`
    /// push — and therefore trace — ONLY young objects.
    pub fn gen_nonyoung_marks(&self) -> Vec<bool> {
        self.gen
            .iter()
            .map(|&g| g & GEN_STATE != GEN_YOUNG)
            .collect()
    }

    /// W10: the minor's mark vector WITHOUT the O(heap) rebuild. Building
    /// `gen_nonyoung_marks` fresh at every minor measured 0.039ns/slot — at
    /// async-promise-chain's 1.37M slots × 463 minors that was 25.4ms/run,
    /// misattributed to "roots" (B123). A minor ends with the vector ALL TRUE
    /// (every young-log slot was either promoted — marked live by the trace —
    /// or freed and restored by `gc_minor`), which is exactly the next
    /// minor's starting point for every slot that is not in the NEW young
    /// log: an old slot stays old between minors, a recycled slot re-enters
    /// the log, a fresh push is either logged (young) or pretenured (old,
    /// covered by the `resize(.., true)`). So the stashed vector plus one
    /// O(young-log) clearing pass reproduces the fresh build. The dangerous
    /// direction — a stale TRUE on a young slot, whose referents the trace
    /// would then skip and sweep alive — is impossible by construction (every
    /// current log entry is cleared unconditionally); a stale FALSE on an old
    /// slot only over-traces. `gc_minor` re-verifies equivalence against the
    /// fresh build under `ZIPP_NURSERY_VERIFY=1`.
    /// `ZIPP_NO_NONYOUNG_CACHE=1` restores the per-minor rebuild.
    pub fn take_nonyoung_marks(&mut self) -> Vec<bool> {
        if !self.nonyoung_cache_on || !self.nonyoung_cache_valid {
            return self.gen_nonyoung_marks();
        }
        let mut m = std::mem::take(&mut self.nonyoung_cache);
        self.nonyoung_cache_valid = false;
        m.resize(self.objs.len(), true);
        for &i in &self.young {
            m[i as usize] = false;
        }
        m
    }

    /// W10: hand the minor's mark vector back for reuse. Called by `gc_minor`
    /// only after the freed-slot restore, when the vector is all-true again.
    pub fn stash_nonyoung_marks(&mut self, m: Vec<bool>) {
        if !self.nonyoung_cache_on {
            return;
        }
        self.nonyoung_cache = m;
        self.nonyoung_cache_valid = true;
    }

    /// W10: drop the cached mark vector — called wherever `gen` is rewritten
    /// outside the minor path (a major's wholesale promote, `young_reset`,
    /// the `set_nursery` test hook). The next minor rebuilds cold, exactly
    /// today's cost, once.
    fn invalidate_nonyoung_cache(&mut self) {
        self.nonyoung_cache_valid = false;
    }

    /// Total slot count (live + free + pinned). Sweeps iterate `0..len`.
    #[inline]
    pub fn len(&self) -> usize {
        if SLOT_SPARES {
            self.objs.len() - self.spare as usize
        } else {
            self.objs.len()
        }
    }

    /// O(1) resident-byte estimate: the slot tables and pools at their capacity
    /// plus the payload of the objects alive now. Initial payloads are charged
    /// at allocation, a sweep takes a freed object's charge back, and
    /// [`Self::audit_resident_bytes`] periodically incorporates capacity growth
    /// in existing objects; per-slot charges keep freed/reused allocation churn
    /// from being mistaken for simultaneously resident memory.
    ///
    /// This is what a heap ceiling is enforced against. It used to carry the
    /// payload's all-time PEAK instead, so once a script had filled the heap to
    /// its ceiling and dropped everything, no later allocation fitted again:
    /// a long-lived embedded VM that hit its limit once could never allocate
    /// again (f2i-com/zipp.org#55). The peak is still reported, through
    /// [`Self::resident_peak_bytes`].
    pub fn resident_bytes(&self) -> usize {
        self.resident_table_bytes()
            .saturating_add(self.resident_payload_current.get())
    }

    /// [`Self::resident_bytes`] with the payload's high-water mark in place of
    /// the live payload: the most the heap has held at once. Monotonic.
    pub fn resident_peak_bytes(&self) -> usize {
        self.resident_table_bytes()
            .saturating_add(self.resident_payload_high_water.get())
    }

    /// Ask for the next collection to be a major one (and for one to run at
    /// the next safe point): what a heap ceiling's conviction waits for, since
    /// only a major reclaims old garbage.
    #[cfg(any(feature = "instrument", test))]
    pub(crate) fn request_major(&mut self) {
        #[cfg(feature = "safe-sandbox")]
        {
            self.safe_obj_pool.clear();
            self.safe_obj_pool.shrink_to_fit();
            self.safe_arr_pool.clear();
            self.safe_arr_pool.shrink_to_fit();
            self.safe_pool_bytes = 0;
        }
        self.major_due = true;
        self.set_gc_requested(true);
    }

    /// Majors completed so far (see the field).
    #[cfg(feature = "instrument")]
    pub(crate) fn majors_done(&self) -> u64 {
        self.majors_done
    }

    /// The slot tables' capacity had they grown by `Vec`'s doubling from the
    /// boot tables: the power of two at or above the slots ever used. (The
    /// WebAssembly build never reserves past it, so it has no use for this.)
    #[cfg(not(target_arch = "wasm32"))]
    fn doubling_slot_capacity(&self) -> usize {
        self.objs.len().next_power_of_two().max(256)
    }

    /// What a per-slot table is charged in the resident figure: its capacity,
    /// except that without a ceiling the uncapped growth's reservation
    /// (`reserve_slot_growth`) is address space no slot has used, so the
    /// table is charged at [`Self::doubling_slot_capacity`]. Arming a ceiling
    /// gives the reservation back to that capacity
    /// (`give_back_slot_reservation`), so the figure a host reads before it
    /// sets its limit is the one the limit is enforced against.
    fn charged_slot_bytes<T>(&self, v: &Vec<T>) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        let cap = if self.resident_ceiling == usize::MAX {
            v.capacity().min(self.doubling_slot_capacity())
        } else {
            v.capacity()
        };
        #[cfg(target_arch = "wasm32")]
        let cap = v.capacity();
        cap.saturating_mul(std::mem::size_of::<T>())
    }

    /// The slot tables and pools at their capacity: every resident byte but
    /// the objects' payloads.
    fn resident_table_bytes(&self) -> usize {
        self.charged_slot_bytes(&self.objs)
            .saturating_add(self.charged_slot_bytes(&self.resident_payload_charged))
            .saturating_add({
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    // B207 (review): the recycle pools are real retained
                    // memory the heap ceiling must see — 112-byte shells
                    // plus the array buffers' element capacity.
                    std::mem::size_of_val(self.val_slab.as_ref())
                        + self
                            .val_slab
                            .iter()
                            .map(|c| c.resident_bytes())
                            .sum::<usize>()
                        + self
                            .obj_pool
                            .iter()
                            .map(|b| b.len() * std::mem::size_of::<ObjMap>() + vec_capacity_bytes(b))
                            .sum::<usize>()
                        + self
                            .arr_pool
                            .iter()
                            .map(|b| {
                                b.iter()
                                    .map(|v| v.capacity() * std::mem::size_of::<Value>())
                                    .sum::<usize>()
                                    + vec_capacity_bytes(b)
                            })
                            .sum::<usize>()
                        + self
                            .upval_pool
                            .iter()
                            .map(|v| v.capacity() * std::mem::size_of::<u32>())
                            .sum::<usize>()
                        + vec_capacity_bytes(&self.upval_pool)
                        + vec_capacity_bytes(&self.ready_cells.buf)
                        + vec_capacity_bytes(&self.ready_closures.buf)
                        + vec_capacity_bytes(&self.ready_funcs.buf)
                        + vec_capacity_bytes(&self.ready_arrays.buf)
                        + self.concat_memo.len() * std::mem::size_of::<ConcatMemoEntry>()
                        + {
                            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                            {
                                std::mem::size_of_val(self.packed_ascii_slots.as_ref())
                                    + self.concat_suffix_memo.as_ref().map_or(0, |memo| {
                                        std::mem::size_of_val(memo.as_ref())
                                    })
                            }
                            #[cfg(not(all(feature = "jit", target_arch = "x86_64")))]
                            {
                                0
                            }
                        }
                        + self.key_pool.iter().map(|k| k.capacity()).sum::<usize>()
                        + vec_capacity_bytes(&self.key_pool)
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    self.safe_pool_bytes
                        + vec_capacity_bytes(&self.safe_obj_pool)
                        + vec_capacity_bytes(&self.safe_arr_pool)
                }
            })
            .saturating_add(self.charged_slot_bytes(&self.versions))
            .saturating_add(self.charged_slot_bytes(&self.cell_vals_mirror))
            .saturating_add({
                #[cfg(feature = "jit")]
                {
                    let arr = {
                        #[cfg(target_arch = "x86_64")]
                        {
                            self.charged_slot_bytes(&self.arr_mirror)
                        }
                        #[cfg(not(target_arch = "x86_64"))]
                        {
                            0
                        }
                    };
                    self.charged_slot_bytes(&self.hot_mirror)
                        + self.charged_slot_bytes(&self.this_mirror)
                        + self.charged_slot_bytes(&self.upvals_mirror)
                        + arr
                }
                #[cfg(not(feature = "jit"))]
                {
                    0
                }
            })
            .saturating_add(vec_capacity_bytes(&self.free))
            .saturating_add(self.charged_slot_bytes(&self.born))
            .saturating_add(vec_capacity_bytes(&self.young))
            .saturating_add(self.charged_slot_bytes(&self.gen))
            .saturating_add(vec_capacity_bytes(&self.remset))
            .saturating_add(vec_capacity_bytes(&self.scan_roots))
            .saturating_add(self.nonyoung_cache.capacity().div_ceil(8))
            .saturating_add(vec_capacity_bytes(&self.vremset))
    }

    /// Reconcile in-place payload growth into the current and peak caches. This
    /// is O(n) in heap slots and is therefore deliberately called much less
    /// often than the abort/step poll; new objects are charged eagerly once a
    /// first audit proves a consumer exists (see `payload_accounting`) — this
    /// full walk doubles as the backfill for allocations made before that.
    pub fn audit_resident_bytes(&self) -> usize {
        self.payload_accounting.set(true);
        debug_assert_eq!(self.objs.len(), self.resident_payload_charged.len());
        let mut payload = 0usize;
        for (obj, charged) in self.objs.iter().zip(&self.resident_payload_charged) {
            let bytes = obj.resident_payload_bytes();
            charged.set(bytes);
            payload = payload.saturating_add(bytes);
        }
        self.resident_payload_current.set(payload);
        self.resident_payload_high_water
            .set(self.resident_payload_high_water.get().max(payload));
        self.resident_bytes()
    }

    /// Whether payload sizing is switched on yet. It is enabled lazily by the
    /// first `audit_resident_bytes`, so until that has happened the O(1)
    /// resident estimate reports no payload at all — a caller that relies on
    /// the cheap figure to convict has to force one walk while this is false.
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn payload_accounting_enabled(&self) -> bool {
        self.payload_accounting.get()
    }

    /// Whether the dispatch loop should run a collection (live count passed the
    /// adaptive threshold). Cleared by `note_gc_done`.
    #[inline]
    pub fn gc_requested(&self) -> bool {
        self.gc_requested
    }

    #[inline]
    pub(crate) fn set_jit_slow_flag(&mut self, bit: u8, on: bool) {
        if on {
            self.hot.jit_slow_flags |= bit;
        } else {
            self.hot.jit_slow_flags &= !bit;
        }
    }

    #[inline]
    fn set_gc_requested(&mut self, on: bool) {
        self.gc_requested = on;
        self.set_jit_slow_flag(JIT_SLOW_GC_REQUESTED, on);
    }

    /// The currently-free slot indices (so the GC can protect them from a
    /// double-free without tracing them).
    #[inline]
    pub fn free_indices(&self) -> &[u32] {
        &self.free
    }

    /// Reclaim slot `idx`: drop its (possibly large) contents to a tiny tombstone
    /// and return the slot to the free list. The caller (GC sweep) guarantees no
    /// live reference remains. Never call on a pinned built-in slot.
    #[inline]
    pub fn free_slot(&mut self, idx: u32) {
        let _ = self.free_slot_inner(idx);
    }

    #[inline(always)]
    fn clear_payload_charge(&mut self, idx: u32) {
        if self.payload_accounting.get() {
            let payload = self.resident_payload_charged[idx as usize].replace(0);
            self.resident_payload_current
                .set(self.resident_payload_current.get().saturating_sub(payload));
        }
    }

    /// Out-of-line cleanup for a dead string that carries either a pinned ASCII
    /// mirror (`GEN_STR_PINNED`) or an atom table bit (`GEN_ATOM`).
    #[cold]
    #[inline(never)]
    fn clear_str_pin_and_atom(&mut self, idx: u32, g: u8) {
        #[cfg(feature = "jit")]
        if (g & GEN_STR_PINNED) != 0 {
            let i = idx as usize;
            self.this_mirror[i] = Value::UNDEFINED.bits();
            self.upvals_mirror[i] = 0;
        }
        if (g & GEN_ATOM) != 0 {
            self.clear_atom(idx);
        }
    }

    /// Single-dispatch dead-young-slot reclamation used by `sweep_young_classes`.
    /// Returns `2` if recycled in-place into a `ready` buffer, `1` if a freed
    /// `HeapObj::Class`, or `0` otherwise.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn sweep_dead_young_slot(
        &mut self,
        idx: u32,
        accounting: bool,
        pool_ok: bool,
        nursery: bool,
        slab_base: usize,
        recycle: Option<&'static StaticKeyPlan>,
        empty_borrow: bool,
        ready_obj_mask: &mut u8,
        ready_cell_want: &mut usize,
        ready_clo_want: &mut usize,
        ready_func_want: &mut usize,
        ready_arr_want: &mut usize,
        #[cfg(all(feature = "jit", target_arch = "x86_64"))] swept_any_array: &mut bool,
    ) -> u8 {
        let i = idx as usize;
        match &mut self.objs[i] {
            HeapObj::Object(m) => {
                if *ready_obj_mask != 0 {
                    if let Some(empty) = recycle {
                        if let ValStore::Slab {
                            base,
                            owner_and_len,
                        } = &m.vals
                        {
                            let base = *base;
                            let owner = *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK;
                            let class = (owner - slab_base) / std::mem::size_of::<ValSlabClass>();
                            if (*ready_obj_mask & (1u8 << class)) != 0
                                && m.ready_reset(empty, empty_borrow)
                            {
                                let map_ptr =
                                    std::ptr::from_mut::<ObjMap>(&mut **m).expose_provenance();
                                let r = &mut self.ready[class];
                                r.buf.push(ReadyObj {
                                    map: map_ptr,
                                    vals: base,
                                    idx,
                                });
                                if r.buf.len() >= r.demand {
                                    *ready_obj_mask &= !(1u8 << class);
                                }
                                #[cfg(feature = "jit")]
                                {
                                    self.hot_mirror[i] = HotMirror {
                                        shape: crate::shape::EMPTY,
                                        fid: FID_MIRROR_NONE,
                                        vals: base as u64,
                                    };
                                }
                                self.version_retire(idx);
                                unsafe {
                                    *self.gen.get_unchecked_mut(i) = GEN_YOUNG;
                                }
                                return 2;
                            }
                        }
                    }
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                #[cfg(feature = "jit")]
                let was_settled = self.hot_mirror[i].shape != crate::shape::DICT;
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                // SAFETY: move `Box<ObjMap>` out by bitwise read and immediately
                // overwrite the slot with a Drop-free tombstone.
                let mut m: Box<ObjMap> = unsafe {
                    let HeapObj::Object(m_ref) = self.objs.get_unchecked(i) else {
                        std::hint::unreachable_unchecked()
                    };
                    let moved = std::ptr::read(m_ref);
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                    moved
                };
                #[cfg(not(feature = "jit"))]
                let was_settled = m.shape() != crate::shape::DICT;
                if pool_ok && was_settled && matches!(m.keys, PropKeys::Planned { .. }) {
                    match &m.vals {
                        ValStore::Slab { owner_and_len, .. } => {
                            let bucket = if self.shell_cell {
                                let owner = *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK;
                                (owner - slab_base) / std::mem::size_of::<ValSlabClass>()
                            } else {
                                m.vals.strip_slab();
                                OBJ_POOL_OTHER
                            };
                            if self.oracle {
                                self.obj_pool_stats[0] += 1;
                            }
                            self.obj_pool[bucket].push(m);
                            self.free_slot_tail_reserved(idx, nursery);
                            return 0;
                        }
                        ValStore::Vec(v) if v.capacity() == 0 => {
                            if self.oracle {
                                self.obj_pool_stats[0] += 1;
                            }
                            self.obj_pool[OBJ_POOL_OTHER].push(m);
                            self.free_slot_tail_reserved(idx, nursery);
                            return 0;
                        }
                        _ => {}
                    }
                }
                self.free_slot_object_unpooled(m);
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Closure {
                func,
                upvalues,
                this_val,
            } => {
                let inline = upvalues.is_inline();
                if *ready_clo_want > 0 && inline {
                    upvalues.clear_inline();
                    *func = 0;
                    if *this_val != Value::UNDEFINED {
                        *this_val = Value::UNDEFINED;
                        #[cfg(feature = "jit")]
                        {
                            self.this_mirror[i] = Value::UNDEFINED.bits();
                        }
                    } else {
                        #[cfg(feature = "jit")]
                        debug_assert_eq!(self.this_mirror[i], Value::UNDEFINED.bits());
                    }
                    // Every popper of `ready_closures` overwrites `hot_mirror[i].fid`
                    // and `upvals_mirror[i]`, and `shape`/`vals` are already `0`;
                    // unpopped ready slots clear both on free/major GC. Skipping
                    // both writes saves 2 random cache-line dirty misses per closure.
                    #[cfg(feature = "jit")]
                    {
                        debug_assert_eq!(self.hot_mirror[i].shape, 0);
                        debug_assert_eq!(self.hot_mirror[i].vals, 0);
                    }
                    self.ready_closures.buf.push(idx);
                    self.version_retire(idx);
                    unsafe {
                        *self.gen.get_unchecked_mut(i) = GEN_YOUNG;
                    }
                    *ready_clo_want -= 1;
                    return 2;
                }
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                    if *this_val != Value::UNDEFINED {
                        self.this_mirror[i] = Value::UNDEFINED.bits();
                    } else {
                        debug_assert_eq!(self.this_mirror[i], Value::UNDEFINED.bits());
                    }
                    self.upvals_mirror[i] = 0;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                if inline {
                    // SAFETY: inline closure has no Drop payload; overwrite with tombstone.
                    unsafe {
                        std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                    }
                } else {
                    let HeapObj::Closure {
                        upvalues: Upvals::Heap(upvalues),
                        ..
                    } = std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
                    else {
                        unreachable!()
                    };
                    if pool_ok && upvalues.capacity() <= UPVAL_POOL_MAX_CAP {
                        self.upval_pool.push(upvalues);
                    } else {
                        drop(upvalues);
                    }
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Array(items) => {
                #[cfg(feature = "jit")]
                debug_assert_eq!(self.hot_mirror[i], HotMirror::CLEAR);
                #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                {
                    *swept_any_array = true;
                }
                if *ready_arr_want > 0 && (READY_ARRAY_CAP..=8).contains(&items.capacity()) {
                    items.clear();
                    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                    {
                        self.arr_mirror[i] = [items.as_ptr() as u64, 0];
                    }
                    self.ready_arrays.buf.push(idx);
                    self.version_retire(idx);
                    unsafe {
                        *self.gen.get_unchecked_mut(i) = GEN_YOUNG;
                    }
                    *ready_arr_want -= 1;
                    return 2;
                }
                #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                {
                    self.arr_mirror[i] = [0, 0];
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                // SAFETY: move `Vec<Value>` out by bitwise read and immediately
                // overwrite the slot with a Drop-free tombstone.
                let v: Vec<Value> = unsafe {
                    let HeapObj::Array(v_ref) = self.objs.get_unchecked(i) else {
                        std::hint::unreachable_unchecked()
                    };
                    let moved = std::ptr::read(v_ref);
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                    moved
                };
                let cap = v.capacity();
                if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&cap) {
                    self.arr_pool[arr_pool_push_class(cap)].push(v);
                } else if cap > 0 {
                    self.drop_or_ship_arr_buf(v);
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Cell => {
                self.cell_vals_mirror[i] = Value::UNDEFINED.bits();
                if *ready_cell_want > 0 {
                    self.ready_cells.buf.push(idx);
                    self.version_retire(idx);
                    unsafe {
                        *self.gen.get_unchecked_mut(i) = GEN_YOUNG;
                    }
                    *ready_cell_want -= 1;
                    return 2;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                // SAFETY: `Cell` is payload-free.
                unsafe {
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Func(fid) => {
                if *ready_func_want > 0 {
                    *fid = 0;
                    #[cfg(feature = "jit")]
                    {
                        debug_assert_eq!(self.hot_mirror[i].shape, crate::shape::DICT);
                        debug_assert_eq!(self.hot_mirror[i].vals, 0);
                    }
                    self.ready_funcs.buf.push(idx);
                    self.version_retire(idx);
                    unsafe {
                        *self.gen.get_unchecked_mut(i) = GEN_YOUNG | GEN_LEAF;
                    }
                    *ready_func_want -= 1;
                    return 2;
                }
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                // SAFETY: `Func` is payload-free.
                unsafe {
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            #[cfg(all(target_pointer_width = "64", target_endian = "little"))]
            HeapObj::Str(js) if js.is_inline() && js.marks.get().is_none() => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if nursery {
                    let g = unsafe { *self.gen.get_unchecked(i) };
                    #[cfg(feature = "jit")]
                    debug_assert_eq!((g & GEN_STR_PINNED) != 0, self.upvals_mirror[i] != 0);
                    debug_assert_eq!((g & GEN_ATOM) != 0, self.is_atom(idx));
                    if (g & (GEN_STR_PINNED | GEN_ATOM)) != 0 {
                        self.clear_str_pin_and_atom(idx, g);
                    }
                } else {
                    #[cfg(feature = "jit")]
                    if self.upvals_mirror[i] != 0 {
                        self.this_mirror[i] = Value::UNDEFINED.bits();
                        self.upvals_mirror[i] = 0;
                    }
                    self.clear_atom(idx);
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                // SAFETY: inline `Str` with `marks.is_none()` has no Drop payload.
                unsafe {
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Str(js)
                if pool_ok
                    && {
                        let cap = js.byte_capacity();
                        (BYTE_POOL_CAPS[0]..=BYTE_POOL_MAX_CAP).contains(&cap) && {
                            let cls = byte_pool_push_class(cap);
                            self.byte_pool_want[cls] || self.byte_pool_asks[cls] != 0
                        }
                    } =>
            {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if nursery {
                    let g = unsafe { *self.gen.get_unchecked(i) };
                    #[cfg(feature = "jit")]
                    debug_assert_eq!((g & GEN_STR_PINNED) != 0, self.upvals_mirror[i] != 0);
                    debug_assert_eq!((g & GEN_ATOM) != 0, self.is_atom(idx));
                    if (g & (GEN_STR_PINNED | GEN_ATOM)) != 0 {
                        self.clear_str_pin_and_atom(idx, g);
                    }
                } else {
                    #[cfg(feature = "jit")]
                    if self.upvals_mirror[i] != 0 {
                        self.this_mirror[i] = Value::UNDEFINED.bits();
                        self.upvals_mirror[i] = 0;
                    }
                    self.clear_atom(idx);
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                // SAFETY: move `JsStr` out by bitwise read and overwrite with tombstone.
                let js: JsStr = unsafe {
                    let HeapObj::Str(js_ref) = self.objs.get_unchecked(i) else {
                        std::hint::unreachable_unchecked()
                    };
                    let moved = std::ptr::read(js_ref);
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                    moved
                };
                let buf = js.into_byte_buf();
                let cls = byte_pool_push_class(buf.capacity());
                self.byte_pool[cls].push(buf);
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Promise {
                reactions: Reactions::None | Reactions::One(_),
                ..
            }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. }
            | HeapObj::Cons { .. }
            | HeapObj::Native(_)
            | HeapObj::Date(_)
            | HeapObj::BigInt(_)
            | HeapObj::Boxed { .. } => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                unsafe {
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Bound { args, .. } if args.capacity() == 0 => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                unsafe {
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            HeapObj::Iterator { items, .. } if items.capacity() == 0 => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                unsafe {
                    std::ptr::write(self.objs.as_mut_ptr().add(i), HeapObj::Date(f64::NAN));
                }
                self.free_slot_tail_reserved(idx, nursery);
                0
            }
            _ => u8::from(self.free_slot_cold(idx, accounting)),
        }
    }

    /// Single-match fast-path reclamation; returns `true` iff the freed slot
    /// held a `HeapObj::Class`. Uncommon variants and large/couriered buffers
    /// branch out of line to [`Self::free_slot_cold`].
    #[inline(always)]
    fn free_slot_inner(&mut self, idx: u32) -> bool {
        let accounting = self.payload_accounting.get();
        #[cfg(not(feature = "safe-sandbox"))]
        let pool_ok = self.obj_pool_refill && obj_pool_enabled();
        #[cfg(feature = "safe-sandbox")]
        let pool_ok = false;
        self.free_slot_inner_opts(idx, accounting, pool_ok)
    }

    #[inline(always)]
    fn free_slot_inner_opts(&mut self, idx: u32, accounting: bool, pool_ok: bool) -> bool {
        #[cfg(feature = "safe-sandbox")]
        let _ = pool_ok;
        let i = idx as usize;
        match &self.objs[i] {
            HeapObj::Cell => {
                // `Cell` is payload-free (`hot_mirror` is already CLEAR); only
                // its value mirror needs resetting before retiring the slot.
                self.cell_vals_mirror[i] = Value::UNDEFINED.bits();
                if accounting {
                    self.clear_payload_charge(idx);
                }
                std::mem::forget(std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN)));
                self.free_slot_tail(idx);
                false
            }
            HeapObj::Closure { upvalues, .. } => {
                let inline = upvalues.is_inline();
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                    self.this_mirror[i] = Value::UNDEFINED.bits();
                    self.upvals_mirror[i] = 0;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                if inline {
                    std::mem::forget(std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN)));
                } else {
                    let HeapObj::Closure {
                        upvalues: Upvals::Heap(upvalues),
                        ..
                    } = std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
                    else {
                        unreachable!()
                    };
                    #[cfg(not(feature = "safe-sandbox"))]
                    {
                        let cap = upvalues.capacity();
                        if pool_ok && cap <= UPVAL_POOL_MAX_CAP {
                            self.upval_pool.push(upvalues);
                        } else {
                            drop(upvalues);
                        }
                    }
                    #[cfg(feature = "safe-sandbox")]
                    drop(upvalues);
                }
                self.free_slot_tail(idx);
                false
            }
            HeapObj::Array(_) => {
                #[cfg(feature = "jit")]
                debug_assert_eq!(self.hot_mirror[i], HotMirror::CLEAR);
                #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                {
                    self.dirty_array_snapshots();
                    self.arr_mirror[i] = [0, 0];
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                let HeapObj::Array(v) =
                    std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
                else {
                    unreachable!()
                };
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    let cap = v.capacity();
                    if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&cap) {
                        self.arr_pool[arr_pool_push_class(cap)].push(v);
                        self.free_slot_tail(idx);
                        return false;
                    }
                    if cap > 0 {
                        self.drop_or_ship_arr_buf(v);
                    }
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    const SAFE_ARR_POOL_MAX: usize = 1024;
                    const SAFE_POOL_MAX_BYTES: usize = 1024 * 1024;
                    let cap = v.capacity();
                    if (1..=32).contains(&cap)
                        && self.safe_arr_pool.len() < SAFE_ARR_POOL_MAX
                        && self.safe_pool_bytes < SAFE_POOL_MAX_BYTES
                    {
                        let mut v = v;
                        v.clear();
                        self.safe_pool_bytes += cap * std::mem::size_of::<Value>();
                        self.safe_arr_pool.push(v);
                    } else {
                        drop(v);
                    }
                }
                self.free_slot_tail(idx);
                false
            }
            #[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
            HeapObj::Str(js) if js.is_inline() && js.marks.get().is_none() => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if self.nursery {
                    let g = self.gen[i];
                    #[cfg(feature = "jit")]
                    debug_assert_eq!((g & GEN_STR_PINNED) != 0, self.upvals_mirror[i] != 0);
                    debug_assert_eq!((g & GEN_ATOM) != 0, self.is_atom(idx));
                    if (g & (GEN_STR_PINNED | GEN_ATOM)) != 0 {
                        self.clear_str_pin_and_atom(idx, g);
                    }
                } else {
                    #[cfg(feature = "jit")]
                    if self.upvals_mirror[i] != 0 {
                        self.this_mirror[i] = Value::UNDEFINED.bits();
                        self.upvals_mirror[i] = 0;
                    }
                    self.clear_atom(idx);
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                std::mem::forget(std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN)));
                self.free_slot_tail(idx);
                false
            }
            #[cfg(not(feature = "safe-sandbox"))]
            HeapObj::Str(js)
                if pool_ok
                    && {
                        let cap = js.byte_capacity();
                        (BYTE_POOL_CAPS[0]..=BYTE_POOL_MAX_CAP).contains(&cap) && {
                            let cls = byte_pool_push_class(cap);
                            self.byte_pool_want[cls] || self.byte_pool_asks[cls] != 0
                        }
                    } =>
            {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if self.nursery {
                    let g = self.gen[i];
                    #[cfg(feature = "jit")]
                    debug_assert_eq!((g & GEN_STR_PINNED) != 0, self.upvals_mirror[i] != 0);
                    debug_assert_eq!((g & GEN_ATOM) != 0, self.is_atom(idx));
                    if (g & (GEN_STR_PINNED | GEN_ATOM)) != 0 {
                        self.clear_str_pin_and_atom(idx, g);
                    }
                } else {
                    #[cfg(feature = "jit")]
                    if self.upvals_mirror[i] != 0 {
                        self.this_mirror[i] = Value::UNDEFINED.bits();
                        self.upvals_mirror[i] = 0;
                    }
                    self.clear_atom(idx);
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                let HeapObj::Str(js) =
                    std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
                else {
                    unreachable!()
                };
                let buf = js.into_byte_buf();
                let cls = byte_pool_push_class(buf.capacity());
                self.byte_pool[cls].push(buf);
                self.free_slot_tail(idx);
                false
            }
            HeapObj::Promise {
                reactions: Reactions::None | Reactions::One(_),
                ..
            }
            | HeapObj::BoundResolver { .. }
            | HeapObj::CombinatorResolver { .. }
            | HeapObj::Func(_)
            | HeapObj::Cons { .. }
            | HeapObj::Native(_)
            | HeapObj::Date(_)
            | HeapObj::BigInt(_)
            | HeapObj::Boxed { .. } => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                std::mem::forget(std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN)));
                self.free_slot_tail(idx);
                false
            }
            HeapObj::Bound { args, .. } if args.capacity() == 0 => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                std::mem::forget(std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN)));
                self.free_slot_tail(idx);
                false
            }
            HeapObj::Iterator { items, .. } if items.capacity() == 0 => {
                #[cfg(feature = "jit")]
                {
                    self.hot_mirror[i] = HotMirror::CLEAR;
                }
                if accounting {
                    self.clear_payload_charge(idx);
                }
                std::mem::forget(std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN)));
                self.free_slot_tail(idx);
                false
            }
            #[cfg(not(feature = "safe-sandbox"))]
            HeapObj::Object(_) => {
                self.free_slot_object(idx, accounting, pool_ok);
                false
            }
            #[cfg(feature = "safe-sandbox")]
            HeapObj::Object(_) => {
                const SAFE_OBJ_POOL_MAX: usize = 8192;
                const SAFE_POOL_MAX_BYTES: usize = 1024 * 1024;
                if accounting {
                    self.clear_payload_charge(idx);
                }
                let HeapObj::Object(mut m) =
                    std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
                else {
                    unreachable!()
                };
                if self.safe_obj_pool.len() < SAFE_OBJ_POOL_MAX
                    && self.safe_pool_bytes < SAFE_POOL_MAX_BYTES
                    && m.index.is_none()
                    && m.numeric_index.is_none()
                    && matches!(m.keys, PropKeys::Planned { .. })
                    && matches!(&m.vals, ValStore::Vec(v) if v.capacity() <= 16)
                {
                    let ValStore::Vec(v) = &mut m.vals;
                    v.clear();
                    self.safe_pool_bytes += Self::safe_obj_entry_bytes(&m);
                    self.safe_obj_pool.push(m);
                } else {
                    drop(m);
                }
                self.free_slot_tail(idx);
                false
            }
            _ => self.free_slot_cold(idx, accounting),
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn drop_or_ship_arr_buf(&mut self, v: Vec<Value>) {
        let cap = v.capacity();
        if gc_courier::active() {
            let min = if self.courier_bulk {
                0
            } else {
                gc_courier::min_ship_bytes()
            };
            let b = cap * std::mem::size_of::<Value>();
            if b >= min {
                if b < gc_courier::COURIER_MIN_BYTES {
                    self.courier_small_mass += b;
                }
                if self.oracle {
                    self.courier_stats[1] += 1;
                    self.courier_stats[2] += b as u64;
                }
                self.courier_batch.push(gc_courier::Item::Arr(v));
            } else {
                self.courier_small_mass += b;
                if self.oracle {
                    self.courier_stats[3] += 1;
                    self.courier_stats[4] += b as u64;
                }
                drop(v);
            }
        } else {
            drop(v);
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[cold]
    #[inline(never)]
    fn free_slot_object_unpooled(&mut self, mut m: Box<ObjMap>) {
        m.vals.strip_slab();
        if self.key_pool_used && key_pool_enabled() && self.key_pool.len() < KEY_POOL_MAX {
            if let PropKeys::Owned(v) = &mut m.keys {
                for k in v.drain(..) {
                    if self.key_pool.len() >= KEY_POOL_MAX {
                        break;
                    }
                    if (1..=KEY_POOL_MAX_CAP).contains(&k.capacity()) {
                        if self.oracle {
                            self.key_pool_stats[2] += 1;
                        }
                        self.key_pool.push(k);
                    }
                }
                m.key_bytes = 0;
            }
        }
        if gc_courier::active() {
            if self.oracle {
                self.courier_stats[1] += 1;
                self.courier_stats[2] += std::mem::size_of::<ObjMap>() as u64;
            }
            self.courier_batch.push(gc_courier::Item::Obj(m));
        } else {
            drop(m);
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(never)]
    fn free_slot_object(&mut self, idx: u32, accounting: bool, pool_ok: bool) {
        let i = idx as usize;
        #[cfg(feature = "jit")]
        let was_settled = self.hot_mirror[i].shape != crate::shape::DICT;
        #[cfg(feature = "jit")]
        {
            self.hot_mirror[i] = HotMirror::CLEAR;
        }
        if accounting {
            self.clear_payload_charge(idx);
        }
        let HeapObj::Object(mut m) =
            std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
        else {
            unreachable!()
        };
        #[cfg(not(feature = "jit"))]
        let was_settled = m.shape() != crate::shape::DICT;
        if pool_ok && was_settled && matches!(m.keys, PropKeys::Planned { .. }) {
            match &m.vals {
                ValStore::Slab { owner_and_len, .. } => {
                    let bucket = if self.shell_cell {
                        let slab = self.val_slab.as_ptr().expose_provenance();
                        let owner = *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK;
                        (owner - slab) / std::mem::size_of::<ValSlabClass>()
                    } else {
                        m.vals.strip_slab();
                        OBJ_POOL_OTHER
                    };
                    if self.oracle {
                        self.obj_pool_stats[0] += 1;
                    }
                    self.obj_pool[bucket].push(m);
                    self.free_slot_tail(idx);
                    return;
                }
                ValStore::Vec(v) if v.capacity() == 0 => {
                    if self.oracle {
                        self.obj_pool_stats[0] += 1;
                    }
                    self.obj_pool[OBJ_POOL_OTHER].push(m);
                    self.free_slot_tail(idx);
                    return;
                }
                _ => {}
            }
        }
        self.free_slot_object_unpooled(m);
        self.free_slot_tail(idx);
    }

    /// Out-of-line reclamation for less common variants (`Map`, `Set`, `RegExp`,
    /// `Class`, large `Str`, `PyAttrs`, `safe-sandbox` objects).
    #[cold]
    #[inline(never)]
    fn free_slot_cold(&mut self, idx: u32, accounting: bool) -> bool {
        let i = idx as usize;
        // Fast path for dead Python layout-mode attribute storage: recycles
        // small value buffers directly into `arr_pool`.
        #[cfg(all(feature = "python", not(feature = "safe-sandbox")))]
        if matches!(&self.objs[i], HeapObj::PyAttrs { .. }) {
            #[cfg(feature = "jit")]
            {
                self.hot_mirror[i] = HotMirror::CLEAR;
            }
            if accounting {
                self.clear_payload_charge(idx);
            }
            let HeapObj::PyAttrs { vals, .. } =
                std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN))
            else {
                unreachable!()
            };
            let cap = vals.capacity();
            if self.obj_pool_refill
                && obj_pool_enabled()
                && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&cap)
            {
                self.arr_pool[arr_pool_push_class(cap)].push(vals);
                self.free_slot_tail(idx);
                return false;
            }
            drop(vals);
            self.free_slot_tail(idx);
            return false;
        }
        #[cfg(feature = "jit")]
        {
            self.hot_mirror[i] = HotMirror::CLEAR;
        }
        if accounting {
            self.clear_payload_charge(idx);
        }
        let dead = std::mem::replace(&mut self.objs[i], HeapObj::Date(f64::NAN));
        #[cfg(not(feature = "safe-sandbox"))]
        let dead = match dead {
            HeapObj::Map { keys, vals } | HeapObj::WeakMap { keys, vals } => {
                let pool_ok = self.obj_pool_refill && obj_pool_enabled();
                let kcap = keys.capacity();
                if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&kcap) {
                    self.arr_pool[arr_pool_push_class(kcap)].push(keys);
                } else if kcap > 0 {
                    self.drop_or_ship_arr_buf(keys);
                }
                let vcap = vals.capacity();
                if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&vcap) {
                    self.arr_pool[arr_pool_push_class(vcap)].push(vals);
                } else if vcap > 0 {
                    self.drop_or_ship_arr_buf(vals);
                }
                self.free_slot_tail(idx);
                return false;
            }
            HeapObj::Set(v) | HeapObj::WeakSet(v) => {
                let pool_ok = self.obj_pool_refill && obj_pool_enabled();
                let cap = v.capacity();
                if pool_ok && (ARR_POOL_CAPS[0]..=ARR_POOL_MAX_CAP).contains(&cap) {
                    self.arr_pool[arr_pool_push_class(cap)].push(v);
                } else if cap > 0 {
                    self.drop_or_ship_arr_buf(v);
                }
                self.free_slot_tail(idx);
                return false;
            }
            other => other,
        };
        let is_class = matches!(&dead, HeapObj::Class(_));
        match &dead {
            HeapObj::Str(_) => {
                if self.nursery {
                    let g = self.gen[i];
                    #[cfg(feature = "jit")]
                    debug_assert_eq!((g & GEN_STR_PINNED) != 0, self.upvals_mirror[i] != 0);
                    debug_assert_eq!((g & GEN_ATOM) != 0, self.is_atom(idx));
                    if (g & (GEN_STR_PINNED | GEN_ATOM)) != 0 {
                        self.clear_str_pin_and_atom(idx, g);
                    }
                } else {
                    self.clear_atom(idx);
                    #[cfg(feature = "jit")]
                    if self.upvals_mirror[i] != 0 {
                        self.this_mirror[i] = Value::UNDEFINED.bits();
                        self.upvals_mirror[i] = 0;
                    }
                }
            }
            _ => {}
        }
        let ship_kind = matches!(
            &dead,
            HeapObj::Object(_)
                | HeapObj::Str(_)
                | HeapObj::Array(_)
                | HeapObj::Map { .. }
                | HeapObj::Set(_)
        );
        if ship_kind && gc_courier::active() {
            let min = if self.courier_bulk {
                0
            } else {
                gc_courier::min_ship_bytes()
            };
            let val8 = std::mem::size_of::<Value>();
            let small = gc_courier::COURIER_MIN_BYTES;
            match dead {
                HeapObj::Object(m) => {
                    if self.oracle {
                        self.courier_stats[1] += 1;
                        self.courier_stats[2] += std::mem::size_of::<ObjMap>() as u64;
                    }
                    self.courier_batch.push(gc_courier::Item::Obj(m))
                }
                HeapObj::Str(js) if js.byte_capacity() > 0 && js.byte_capacity() >= min => {
                    let b = js.byte_capacity();
                    if b < small {
                        self.courier_small_mass += b;
                    }
                    if self.oracle {
                        self.courier_stats[1] += 1;
                        self.courier_stats[2] += b as u64;
                    }
                    self.courier_batch.push(gc_courier::Item::Str(js))
                }
                HeapObj::Array(v) if v.capacity() * val8 >= min => {
                    let b = v.capacity() * val8;
                    if b < small {
                        self.courier_small_mass += b;
                    }
                    if self.oracle {
                        self.courier_stats[1] += 1;
                        self.courier_stats[2] += b as u64;
                    }
                    self.courier_batch.push(gc_courier::Item::Arr(v))
                }
                HeapObj::Map { keys, vals }
                    if (keys.capacity() + vals.capacity()) * val8 >= min =>
                {
                    let b = (keys.capacity() + vals.capacity()) * val8;
                    if b < small {
                        self.courier_small_mass += b;
                    }
                    if self.oracle {
                        self.courier_stats[1] += 1;
                        self.courier_stats[2] += b as u64;
                    }
                    self.courier_batch.push(gc_courier::Item::MapKv(keys, vals))
                }
                HeapObj::Set(v) if v.capacity() * val8 >= min => {
                    let b = v.capacity() * val8;
                    if b < small {
                        self.courier_small_mass += b;
                    }
                    if self.oracle {
                        self.courier_stats[1] += 1;
                        self.courier_stats[2] += b as u64;
                    }
                    self.courier_batch.push(gc_courier::Item::SetV(v))
                }
                HeapObj::Str(js) => {
                    let b = js.byte_capacity();
                    self.courier_small_mass += b;
                    if self.oracle {
                        self.courier_stats[3] += 1;
                        self.courier_stats[4] += b as u64;
                    }
                    drop(js)
                }
                HeapObj::Array(v) => {
                    let b = v.capacity() * val8;
                    self.courier_small_mass += b;
                    if self.oracle {
                        self.courier_stats[3] += 1;
                        self.courier_stats[4] += b as u64;
                    }
                    drop(v)
                }
                HeapObj::Map { keys, vals } => {
                    let b = (keys.capacity() + vals.capacity()) * val8;
                    self.courier_small_mass += b;
                    if self.oracle {
                        self.courier_stats[3] += 1;
                        self.courier_stats[4] += b as u64;
                    }
                    drop((keys, vals))
                }
                HeapObj::Set(v) => {
                    let b = v.capacity() * val8;
                    self.courier_small_mass += b;
                    if self.oracle {
                        self.courier_stats[3] += 1;
                        self.courier_stats[4] += b as u64;
                    }
                    drop(v)
                }
                other => drop(other),
            }
        }
        self.free_slot_tail(idx);
        is_class
    }

    /// The bookkeeping that ends every `free_slot` whose occupant has been
    /// pooled, shipped or dropped: a new version for the slot and its return
    /// to the free list.
    #[inline(always)]
    fn free_slot_tail(&mut self, idx: u32) {
        self.version_retire(idx);
        if self.nursery {
            // Tombstones read OLD: `gen == GEN_YOUNG ⇔ in the young log`
            // stays exact, so a minor's boundary marks cover free slots too.
            self.gen[idx as usize] = GEN_OLD;
        }
        self.free.push(idx);
    }

    /// `free_slot_tail` for `sweep_young_classes`, where `self.free.reserve(log.len())`
    /// has already guaranteed spare capacity for every reclaimed slot in the log.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn free_slot_tail_reserved(&mut self, idx: u32, nursery: bool) {
        self.version_retire(idx);
        if nursery {
            // SAFETY: caller asserted `self.gen.len() >= n_objs > idx`.
            unsafe {
                *self.gen.get_unchecked_mut(idx as usize) = GEN_OLD;
            }
        }
        debug_assert!(self.free.len() < self.free.capacity());
        // SAFETY: `sweep_young_classes` reserved `log.len()` slots up front.
        unsafe {
            let len = self.free.len();
            *self.free.as_mut_ptr().add(len) = idx;
            self.free.set_len(len + 1);
        }
    }

    /// Ship the sweep's collected payloads to the courier (a no-op batch
    /// stays local). Called from the two collection-complete notes so the
    /// batch lifetime is exactly one sweep.
    #[inline]
    #[cfg_attr(feature = "safe-sandbox", allow(unused_variables))]
    fn courier_flush(&mut self, is_major: bool) {
        // B187 stage 3: size each recycle bucket to the just-ended window's
        // demand (doubled, so a ramping workload reaches whole-window reuse
        // within a few sweeps; floored for active buckets while inactive ones
        // decay to 0). The excess rides this same courier batch.
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let address_sort = self.obj_pool_addr_order && obj_pool_sort_enabled();
            let run_sort = address_sort && obj_pool_run_sort_enabled();
            let obj_refill_start = self.obj_pool_refill_start;
            let arr_refill_start = self.arr_pool_refill_start;
            let refill_prefix_sorted = self.pool_refill_prefixes_sorted;
            for b in 0..OBJ_POOL_BUCKETS {
                let pops = self.obj_pool_pops[b];
                self.obj_pool_pops[b] = 0;
                let floor = if pops != 0 { OBJ_POOL_FLOOR / 2 } else { 0 };
                let keep = if is_major {
                    let mpops = self.obj_pool_pops_major[b];
                    self.obj_pool_pops_major[b] = 0;
                    pops.saturating_mul(2)
                        .max(mpops.min(16384))
                        .max(self.obj_pool[b].len() / 2)
                        .max(floor)
                } else {
                    pops.saturating_mul(2)
                        .max(self.obj_pool[b].len().min(16384))
                        .max(floor)
                };
                while self.obj_pool[b].len() > keep {
                    let mut m = self.obj_pool[b].pop().expect("len checked");
                    // B258: the courier never sees a slab cell (the raw-base
                    // single-owner invariant); a shell that carried its cell into
                    // the pool hands it home before shipping.
                    m.vals.strip_slab();
                    if self.oracle {
                        self.obj_pool_stats[2] += 1;
                    }
                    self.courier_batch.push(gc_courier::Item::Obj(m));
                }
                if is_major && address_sort && self.obj_pool[b].len() > 1 {
                    let run = sort_recycle_pool_by_address(
                        &mut self.obj_pool[b],
                        obj_refill_start[b],
                        refill_prefix_sorted,
                        run_sort,
                        |box_m| (&**box_m as *const ObjMap) as usize,
                    );
                    if self.oracle {
                        self.obj_pool_sort_stats[(!run) as usize] += 1;
                    }
                }
            }
            // Each byte-pool size class is trimmed independently by its
            // window's asks; inactive classes decay cleanly toward 0.
            for cls in 0..BYTE_POOL_CLASSES {
                let asks = self.byte_pool_asks[cls];
                let floor = if asks != 0 {
                    (OBJ_POOL_FLOOR / 2) >> cls.min(3)
                } else {
                    0
                };
                let keep = asks
                    .saturating_mul(2)
                    .max(self.byte_pool[cls].len() / 2)
                    .max(floor);
                self.byte_pool_want[cls] = asks != 0;
                self.byte_pool_asks[cls] = 0;
                self.byte_pool[cls].truncate(keep);
            }
            let keep = self
                .upval_pool_pops
                .saturating_mul(2)
                .max(self.upval_pool.len() / 2)
                .max(OBJ_POOL_FLOOR);
            self.upval_pool_pops = 0;
            self.upval_pool.truncate(keep);
            let min = if self.courier_bulk {
                0
            } else {
                gc_courier::min_ship_bytes()
            };
            for cls in 0..ARR_POOL_CLASSES {
                let pops = self.arr_pool_pops[cls];
                self.arr_pool_pops[cls] = 0;
                let floor = if pops != 0 {
                    (OBJ_POOL_FLOOR / 2) >> cls.min(3)
                } else {
                    0
                };
                let minor_cap = 16384 >> cls.min(3);
                let keep = pops
                    .saturating_mul(2)
                    .max(if is_major {
                        self.arr_pool[cls].len() / 2
                    } else {
                        self.arr_pool[cls].len().min(minor_cap)
                    })
                    .max(floor);
                while self.arr_pool[cls].len() > keep {
                    let v = self.arr_pool[cls].pop().expect("len checked");
                    let bytes = v.capacity() * std::mem::size_of::<Value>();
                    if bytes >= min {
                        if self.oracle {
                            self.courier_stats[1] += 1;
                            self.courier_stats[2] += bytes as u64;
                        }
                        self.courier_batch.push(gc_courier::Item::Arr(v));
                    } else if self.oracle {
                        self.courier_stats[3] += 1;
                        self.courier_stats[4] += bytes as u64;
                    }
                }
                if is_major && address_sort && arr_pool_sort_enabled() && self.arr_pool[cls].len() > 1 {
                    let run = sort_recycle_pool_by_address(
                        &mut self.arr_pool[cls],
                        arr_refill_start[cls],
                        refill_prefix_sorted,
                        run_sort,
                        |v| v.as_ptr() as usize,
                    );
                    if self.oracle {
                        self.obj_pool_sort_stats[2 + (!run) as usize] += 1;
                    }
                }
            }
        }
        if !self.courier_batch.is_empty() {
            if self.oracle {
                self.courier_stats[0] += 1;
                self.courier_stats[5] = self.courier_stats[5].max(self.courier_batch.len() as u64);
            }
            gc_courier::ship(std::mem::take(&mut self.courier_batch));
        }
        // B210: pick the NEXT sweep's regime from this window's small-payload
        // mass — bulk teardown waves ship everything, steady states gate.
        // One window's misprediction at a regime edge is the bounded cost.
        self.courier_bulk = self.courier_small_mass >= COURIER_BULK_SWEEP_BYTES;
        self.courier_small_mass = 0;
    }

    /// Record the post-sweep live count and grow the next threshold to ~2x it
    /// (amortising collection cost), clearing the request flag.
    ///
    /// The threshold is also floored at half the TOTAL slot count: a sweep
    /// walks `0..objs.len()` (tombstones included — the slot Vec never
    /// shrinks), so once a burst has grown the heap to N slots, collecting
    /// every `2*live` allocs on a small live set costs O(N) per O(live)
    /// allocations — quadratic for alloc-heavy, low-retention phases (e.g. a
    /// 3M-promise `Promise.all` workload). Requiring ~N/2 allocations between
    /// sweeps keeps the amortized cost O(1) per alloc; the reused slots come
    /// from the free list, so peak memory is unchanged.
    #[inline]
    pub fn note_gc_done(&mut self, live: usize) {
        // A major completed: retention is real — serve the pool in address
        // order from here on (see the `obj_pool_addr_order` field docs).
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.obj_pool_addr_order = true;
        }
        self.courier_flush(true);
        self.swept_total = self.swept_total.wrapping_add(self.live.saturating_sub(live));
        self.live = live;
        self.rebase_footprint();
        // A MAJOR completed: nothing unreachable survived it, so `live` is
        // the TRUE live count — the anchor both schedules grow from. Floats
        // never enter this math (B120's float-discount fix): a minor reports
        // an occupied count, but the major threshold is only ever recomputed
        // here, from a count with zero floated garbage in it.
        self.major_at = (live.saturating_mul(GC_GROWTH))
            .max(GC_MIN_THRESHOLD)
            .max(self.len() / 2);
        self.gc_threshold = if self.nursery {
            // Next collection: a minor, one young budget from now (whether it
            // stays a minor is `note_minor_done`'s post-sweep decision).
            live.saturating_add(self.young_budget)
        } else {
            self.major_at
        };
        self.set_gc_requested(false);
        self.live_at_major = live;
        self.majors_done = self.majors_done.wrapping_add(1);
        self.minors_since_major = 0;
        self.major_due = false;
        self.big_bytes_since_gc = 0;
        self.big_triggers = 0;
        self.payload_since_gc = 0;
        if self.nursery {
            // Every survivor of a major is OLD (and the remembered set is
            // stale — its young referents were just promoted or swept).
            // Keeping only GEN_SCAN also strips any stale GEN_VLOG (W10) —
            // the value-grain dedup bit must not outlive its vremset entry.
            for g in &mut self.gen {
                *g = (*g & (GEN_SCAN | GEN_LEAF | GEN_STR_PINNED | GEN_WEAK_KEY | GEN_ATOM))
                    | GEN_OLD;
            }
            self.remset.clear();
            self.vremset.clear();
        }
        self.young.clear();
        self.invalidate_nonyoung_cache();
    }

    /// [`Heap::note_gc_done`]'s MINOR twin. `live` is the post-sweep OCCUPIED
    /// slot count (reachable + floated). The young-only trace cannot measure
    /// floats, so the major decision is made from what the minor could NOT
    /// reclaim: an occupied count still at/above the pre-nursery collection
    /// point (`major_at`) is survivors + floats, and the next collection
    /// majors. Pure-churn heaps stay below it and run minors indefinitely
    /// (the backstop aside); float/survivor growth reaches a major within
    /// one young budget of where today's collector would have collected.
    #[inline]
    pub fn note_minor_done(&mut self, live: usize) {
        self.payload_since_gc = 0;
        self.courier_flush(false);
        self.swept_total = self.swept_total.wrapping_add(self.live.saturating_sub(live));
        self.live = live;
        // What a minor freed is off the footprint too: the next step is
        // measured from the level it left, once that is read. The major's
        // level is not moved; the level read is compared with it.
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.footprint_settling = true;
            self.footprint_gc_at = 0;
        }
        // Refresh the sweep-amortisation floor: the slot vector may have
        // grown since the last major, and a major sweep walks all of it.
        self.major_at = self.major_at.max(self.len() / 2);
        if live >= self.major_at {
            self.major_due = true;
        }
        self.gc_threshold = live.saturating_add(self.young_budget);
        self.set_gc_requested(false);
        self.minors_since_major += 1;
    }

    /// Invalidate every emitted dense-Array raw snapshot. Saturation is an
    /// intentional one-way transition to the always-refresh state.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn dirty_array_snapshots(&mut self) {
        self.array_snapshot_epoch = self.array_snapshot_epoch.saturating_add(1);
    }

    /// Overwrite the whole object at `idx`, bumping its version.
    ///
    /// A subclass constructor's `super()` allocates a plain object and then
    /// REPLACES it in place with the exotic one the base class produces (a Map, a
    /// Set, a Promise, a cloned Array). That drops the old `ObjMap` and frees its
    /// `vals` buffer, so any cache holding a `vals_ptr` for this slot is left
    /// pointing at freed memory — the version bump is what makes it miss.
    ///
    /// This has been safe in practice because the replaced object is always one
    /// allocated moments earlier inside the same `super()` call, which no cache
    /// has had the chance to see. That is an argument about timing, not an
    /// invariant, and it is not one a shape-keyed guard should have to make.
    #[inline]
    pub fn replace(&mut self, idx: u32, obj: HeapObj) {
        if self.payload_accounting.get() {
            let new_payload = obj.resident_payload_bytes();
            let old_payload = self.resident_payload_charged[idx as usize].replace(new_payload);
            let current = self
                .resident_payload_current
                .get()
                .saturating_sub(old_payload)
                .saturating_add(new_payload);
            self.resident_payload_current.set(current);
            self.resident_payload_high_water
                .set(self.resident_payload_high_water.get().max(current));
        }
        // Nursery barrier (docs/archive/NURSERY_DESIGN.md §1 case 8): the incoming object
        // may hold young references; if the SLOT is old, its whole edge list
        // is re-traced at the next minor (holder-grain — the value set is a
        // full HeapObj, not a single Value).
        self.write_barrier(idx);
        if matches!(
            &obj,
            HeapObj::Str(s) if s.units() == 0
        ) || matches!(&obj, HeapObj::Cons { len: 0, .. } | HeapObj::BigInt(0))
        {
            self.hot.has_non_interned_falsy = 1;
            self.hot.jit_slow_flags |= JIT_SLOW_TRUTHY_HEAP;
        }
        if matches!(&obj, HeapObj::TypedArray { .. }) {
            self.hot.has_typed_array = 1;
        }
        if self.nursery {
            self.gen[idx as usize] &= !(GEN_STR_PINNED | GEN_ATOM);
            if !matches!(&obj, HeapObj::Func(_)) && is_obj_leaf(&obj) {
                self.gen[idx as usize] |= GEN_LEAF;
            } else {
                self.gen[idx as usize] &= !GEN_LEAF;
            }
        }
        #[cfg_attr(feature = "safe-sandbox", allow(unused_variables))]
        let old = std::mem::replace(&mut self.objs[idx as usize], obj);
        // Replacing an Array discards the storage a compiled snapshot may
        // still name. This also covers Array -> Array replacement/ABA.
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        if matches!(&old, HeapObj::Array(_)) {
            self.dirty_array_snapshots();
            self.arr_mirror[idx as usize] = [0, 0];
        }
        // B198: a replace can change occupant KIND, so the old occupant's
        // cold mirrors are cleared here under the same induction free_slot
        // maintains (refresh below writes the new occupant's own fields).
        match &old {
            HeapObj::Cell => {
                self.cell_vals_mirror[idx as usize] = Value::UNDEFINED.bits();
            }
            HeapObj::Str(_) => {
                self.clear_atom(idx);
                #[cfg(feature = "jit")]
                if self.upvals_mirror[idx as usize] != 0 {
                    self.this_mirror[idx as usize] = Value::UNDEFINED.bits();
                    self.upvals_mirror[idx as usize] = 0;
                }
            }
            #[cfg(feature = "jit")]
            HeapObj::Closure { .. } => {
                self.this_mirror[idx as usize] = Value::UNDEFINED.bits();
                self.upvals_mirror[idx as usize] = 0;
            }
            _ => {}
        }
        // The OLD occupant is discarded; a slab-born one hands its cell home
        // first (the strip makes the shell's drop cell-blind).
        #[cfg(not(feature = "safe-sandbox"))]
        if let HeapObj::Object(mut m) = old {
            m.vals.strip_slab();
        }
        self.version_retire(idx);
        self.refresh_mirror(idx);
    }

    /// Bump object `idx`'s version (call after a key-add reallocates its `vals`).
    ///
    /// The counter is `u32`. A false inline-cache hit would require it to wrap
    /// (2^32 key-adds to a SINGLE object); that is ~36 GB of keys on one object
    /// (OOM long before), and the cache is re-filled on every miss, so it is
    /// practically unreachable. A `u64` would remove even the theoretical edge.
    #[inline]
    pub fn bump_version(&mut self, idx: u32) {
        // Array version bumps include descriptor/structural changes that can
        // invalidate a dense raw read even when the Vec itself did not grow.
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        if matches!(self.objs[idx as usize], HeapObj::Array(_)) {
            self.dirty_array_snapshots();
            self.arr_mirror[idx as usize] = [0, 0];
        }
        self.version_step(idx);
        // Invalidate, don't refresh: callers bump on either side of the
        // mutation, and a refresh here would capture the wrong side at a
        // bump-first site — a shape-way hit has no second guard to catch it.
        // The next miss on the object repairs the mirror from the settled map.
        // (`fid_mirror` deliberately survives the bump: a callable's proto id
        // is immutable for the occupant's lifetime, so no bump can stale it.)
        #[cfg(feature = "jit")]
        {
            let hm = &mut self.hot_mirror[idx as usize];
            hm.shape = crate::shape::DICT;
            hm.vals = 0;
            // Clear kind-only tags for Map/Set/WeakMap/WeakSet/RegExp because
            // `bump_version` fires when own properties are added to `arr_props`.
            if hm.fid >= FID_MIRROR_FUNC_MAX && hm.fid < FID_MIRROR_STR {
                hm.fid = FID_MIRROR_NONE;
            }
        }
    }

    /// Record `%String.prototype%`'s heap index so any structural version bump
    /// automatically clears `HeapHot::str_proto_flags`.
    #[inline]
    pub(crate) fn set_str_proto_idx(&mut self, idx: u32) {
        self.str_proto_idx = idx;
    }

    /// One step of slot `idx`'s version for a change to the object in it; a
    /// guarded chain member's also moves `chain_epoch`.
    #[inline(always)]
    pub(crate) fn version_step(&mut self, idx: u32) {
        if idx == self.str_proto_idx {
            self.hot.str_proto_flags = 0;
        }
        let v = self.versions[idx as usize].get();
        self.versions[idx as usize].set(v.wrapping_add(1));
        if CHAIN_STAMPS && v & VERSION_GUARD != 0 {
            self.chain_epoch_step();
        }
    }

    /// One step of slot `idx`'s version when its occupant goes (freed or
    /// replaced): the next occupant starts unguarded.
    #[inline(always)]
    fn version_retire(&mut self, idx: u32) {
        let v = self.versions[idx as usize].get();
        if CHAIN_STAMPS && v & VERSION_GUARD != 0 {
            self.version_retire_guarded(idx, v);
        } else {
            self.versions[idx as usize].set(v.wrapping_add(1));
        }
    }

    /// [`Self::version_retire`] of a guarded chain member, out of line: one
    /// in thousands of the objects a sweep frees is one.
    #[cold]
    #[inline(never)]
    fn version_retire_guarded(&mut self, idx: u32, v: u32) {
        self.versions[idx as usize].set(v.wrapping_add(1) & !VERSION_GUARD);
        self.chain_epoch_step();
    }

    /// One step of the version of a free slot an allocation is taking. The
    /// step that freed it cleared any mark (`version_retire`), and nothing
    /// marks a free slot, so this is the bare increment every allocation
    /// into a reused slot always made.
    #[inline(always)]
    fn version_reuse(&mut self, idx: u32) {
        let v = self.versions[idx as usize].get();
        debug_assert!(!CHAIN_STAMPS || v & VERSION_GUARD == 0, "a free slot carries a chain mark");
        self.versions[idx as usize].set(v.wrapping_add(1));
    }

    #[inline]
    fn chain_epoch_step(&mut self) {
        self.chain_epoch = self.chain_epoch.wrapping_add(1).max(1);
    }

    /// Mark object `idx` as a guarded prototype-chain member and answer its
    /// version as marked: from here every step of that version moves
    /// `chain_epoch`. The mark itself changes the word without moving the
    /// epoch: no entry stamped with the epoch can have recorded the unmarked
    /// word, since stamping requires every chain object marked.
    #[inline]
    pub(crate) fn guard_version(&self, idx: u32) -> u32 {
        if !CHAIN_STAMPS {
            return self.versions[idx as usize].get();
        }
        let v = self.versions[idx as usize].get() | VERSION_GUARD;
        self.versions[idx as usize].set(v);
        v
    }

    /// Base pointer of the parallel version array (for the JIT inline cache). The
    /// array does not reallocate during a native region run (a region never
    /// allocates a heap object), so this stays valid for the run.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn versions_ptr(&self) -> *const u32 {
        self.versions.as_ptr().cast::<u32>()
    }

    /// Current version of object `idx` (for filling an inline-cache entry).
    #[inline]
    pub fn version_of(&self, idx: u32) -> u32 {
        self.versions[idx as usize].get()
    }

    /// The string of the one code point `cp` (at or above 128; a lone
    /// surrogate's own value is a code point here): the cached slot while it
    /// still holds that string, else a fresh one, frozen because every holder
    /// of the handle shares it. Iterating non-ASCII text or slicing it a
    /// character at a time allocated one string per step.
    ///
    /// Out of line: inlined through `str_from_cp`/`str_from_unit` into the
    /// interpreter loops' string arms, its body moved their register
    /// allocation under PGO and halved the lite loop's leaf calls
    /// (call_method 434 -> 811 ms interpreted) while plain builds were equal.
    #[inline(never)]
    pub fn cp_str(&mut self, cp: u32) -> u32 {
        const CACHE: usize = 1024;
        let k = cp as usize & (CACHE - 1);
        if let Some(&(c, idx, version)) = self.cp_strs.get(k) {
            if c == cp
                && self.versions.get(idx as usize).map(Cell::get) == Some(version)
                && matches!(self.objs.get(idx as usize), Some(HeapObj::Str(_)))
            {
                return idx;
            }
        }
        let mut js = JsStr::from_code_point(cp);
        js.freeze_shared();
        let idx = self.alloc(HeapObj::Str(js));
        if self.cp_strs.is_empty() {
            self.cp_strs = vec![(u32::MAX, 0, 0); CACHE];
        }
        self.cp_strs[k] = (cp, idx, self.versions[idx as usize].get());
        idx
    }

    #[inline]
    pub fn get(&self, idx: u32) -> &HeapObj {
        &self.objs[idx as usize]
    }

    /// [`Heap::get`] for the inline cache's receiver lookup, which is on
    /// every cached property read: a size-first build leaves `get` as a call
    /// at its 1,458 sites, and this one is worth its dozen bytes.
    #[inline(always)]
    pub(crate) fn get_for_ic(&self, idx: u32) -> &HeapObj {
        &self.objs[idx as usize]
    }

    #[inline]
    pub fn get_mut(&mut self, idx: u32) -> &mut HeapObj {
        // The mutable borrow is the central write chokepoint. Bump before
        // lending it out: callers can grow/shrink/reorder/overwrite an Array
        // without any further Heap call, and a conservative false positive is
        // only one later refresh. Non-JIT builds compile this branch away.
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        if matches!(self.objs[idx as usize], HeapObj::Array(_)) {
            self.dirty_array_snapshots();
            self.arr_mirror[idx as usize] = [0, 0];
        }
        &mut self.objs[idx as usize]
    }

    /// Safe disjoint borrow of two non-detached `ArrayBuffer` byte slices
    /// (`dst` mutable, `src` immutable) when `dst != src`. Used by the pure-Rust
    /// interpreter TypedArray SAXPY loop accelerator on both native and
    /// `safe-sandbox` WASM without any `unsafe`.
    #[cfg(not(feature = "meter-only"))]
    #[inline]
    pub(crate) fn get_two_bufs_mut(&mut self, dst: u32, src: u32) -> Option<(&mut [u8], &[u8])> {
        if dst == src {
            return None;
        }
        let (d, s) = (dst as usize, src as usize);
        let (d_obj, s_obj) = if d < s {
            let (lo, hi) = self.objs.split_at_mut(s);
            (&mut lo[d], &hi[0])
        } else {
            let (lo, hi) = self.objs.split_at_mut(d);
            (&mut hi[0], &lo[s])
        };
        match (d_obj, s_obj) {
            (
                HeapObj::ArrayBuffer { data: d_data, detached: false },
                HeapObj::ArrayBuffer { data: s_data, detached: false },
            ) => Some((&mut d_data[..], &s_data[..])),
            _ => None,
        }
    }

    /// Clear slot `idx`'s array mirror entry without touching the store: the
    /// Array's JS length is leaving its dense store's (a virtual length), which
    /// an emitted `.length` read from the entry would miss.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn clear_arr_mirror(&mut self, idx: u32) {
        if let Some(e) = self.arr_mirror.get_mut(idx as usize) {
            *e = [0, 0];
        }
    }

    /// Settle slot `idx`'s array mirror from its live dense store (see the
    /// field). The caller has proved the store answers element reads alone:
    /// no side-table overlay, no mapped `arguments`, no virtual length.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn repair_arr_mirror(&mut self, idx: u32) {
        if let HeapObj::Array(items) = &self.objs[idx as usize] {
            self.arr_mirror[idx as usize] = [items.as_ptr() as u64, items.len() as u64];
        }
    }

    /// B256: overwrite ONE present element of a dense Array in place —
    /// `i < len` — WITHOUT advancing `array_snapshot_epoch`.
    ///
    /// The epoch licenses emitted raw `{base, len}` snapshots (B244). An
    /// in-range element overwrite changes neither the Vec's base nor its
    /// length, so every snapshot stays exact; only growth, shrink, reorder,
    /// replacement and slot reuse can move the storage, and those still go
    /// through the bumping `get_mut` chokepoint. A hole-fill below `len` is
    /// equally invisible to a snapshot: raw element reads re-check the hole
    /// tag per access and never trust the snapshot for presence.
    ///
    /// Returns `false` (and writes nothing) when the slot is not a dense
    /// Array or `i` is not in range — the caller then takes the ordinary
    /// bumping path (an append reallocates).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn array_store_in_place(&mut self, idx: u32, i: usize, v: Value) -> bool {
        match &mut self.objs[idx as usize] {
            HeapObj::Array(items) if i < items.len() => {
                items[i] = v;
                true
            }
            _ => false,
        }
    }

    /// [`Heap::array_store_in_place`] for a PRESENT element only (in range and
    /// not a hole), in every build: the overwrite `set_index`'s first path
    /// makes, which neither moves the storage nor changes what is present, so
    /// no array snapshot needs to be invalidated. `false`, with nothing
    /// written, for anything else.
    #[inline]
    pub(crate) fn array_overwrite_present(&mut self, idx: u32, i: usize, v: Value) -> bool {
        match &mut self.objs[idx as usize] {
            HeapObj::Array(items) => match items.get_mut(i) {
                Some(slot) if !slot.is_hole() => {
                    *slot = v;
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Visit every compiled RegExp program held directly by a live heap slot.
    /// Both the authoritative Unicode program and its optional ASCII byte-opt
    /// twin participate. Callers deduplicate the shared `Arc` identities.
    pub(crate) fn visit_regexp_programs(
        &self,
        mut visit: impl FnMut(&std::sync::Arc<regress::Regex>),
    ) {
        for obj in &self.objs {
            if let HeapObj::RegExp(re) = obj {
                visit(&re.regex);
                if let Some(Some(twin)) = re.ascii_twin.get() {
                    visit(twin);
                }
            }
        }
    }

    #[inline]
    pub fn alloc_str(&mut self, s: String) -> u32 {
        // Reuse the interned slot for the empty string and single-ASCII-char
        // strings instead of allocating (see `Heap::new`). Safe because strings
        // are immutable — nothing ever mutates a heap string in place.
        match s.len() {
            0 => return INTERN_EMPTY,
            1 => {
                let b = s.as_bytes()[0];
                if b < 128 {
                    return b as u32;
                }
            }
            _ => {}
        }
        self.alloc_str_settled(JsStr::new(s))
    }

    /// Allocate a string from `&str`, reusing interned slots for empty / 1-byte
    /// ASCII, inline SSO for `<= STR_INLINE_CAP`, and `byte_pool` for `<= BYTE_POOL_MAX_CAP`.
    #[inline]
    pub(crate) fn alloc_str_copy(&mut self, s: &str) -> u32 {
        let b = s.as_bytes();
        match b.len() {
            0 => return INTERN_EMPTY,
            1 if b[0] < 128 => return b[0] as u32,
            _ => {}
        }
        if b.len() <= STR_INLINE_CAP {
            return self.alloc_str_settled(JsStr::from_str_slice(s));
        }
        if b.len() <= BYTE_POOL_MAX_CAP {
            let mut buf = self.take_byte_buf(b.len());
            buf.extend_from_slice(b);
            let js = if s.is_ascii() {
                JsStr::from_ascii(buf)
            } else {
                // `s` is valid UTF-8, so `buf` is guaranteed valid UTF-8.
                JsStr::new(String::from_utf8(buf).unwrap_or_else(|_| s.to_owned()))
            };
            return self.alloc_str_settled(js);
        }
        self.alloc_str_settled(JsStr::new(s.to_owned()))
    }

    /// [`Heap::alloc`] of a string. A small one takes B257's slot-reuse path
    /// (`alloc_array_settled`'s): a `Str` owns no mirror line, so the cleared
    /// mirror `free_slot` left stands, and the slot is written without the
    /// occupant drop glue `alloc`'s assignment runs on the tombstone. A
    /// string past `BIG_PAYLOAD_BYTES`, a heap without allocator reporting
    /// (whose `alloc` weighs every payload) and every non-default
    /// configuration go through `alloc` unchanged.
    #[inline]
    pub(crate) fn alloc_str_settled(&mut self, js: JsStr) -> u32 {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.thin_alloc
            && !self.payload_accounting.get()
            && js.byte_capacity() < BIG_PAYLOAD_BYTES
            && ALLOCATOR_REPORTS.load(Ordering::Relaxed)
        {
            if let Some(idx) = self.pop_free() {
                #[cfg(feature = "jit")]
                debug_assert_eq!(
                    self.hot_mirror[idx as usize],
                    HotMirror::CLEAR,
                    "free_slot leaves a recycled slot's mirror cleared"
                );
                let non_empty = js.units() > 0;
                if !non_empty {
                    self.hot.has_non_interned_falsy = 1;
                    self.hot.jit_slow_flags |= JIT_SLOW_TRUTHY_HEAP;
                }
                self.reuse_slot_begin();
                self.reuse_slot_write(idx, HeapObj::Str(js));
                #[cfg(feature = "jit")]
                if non_empty {
                    self.hot_mirror[idx as usize] = HotMirror::STR;
                }
                self.reuse_slot_stamp_with(idx, GEN_LEAF);
                return idx;
            }
        }
        self.alloc(HeapObj::Str(js))
    }

    /// Allocate a `1..=8`-byte flat-ASCII string (e.g. from `slice`/`substring`)
    /// with its packed `STR_MIRROR_INLINE_BIT | bytes_le` mirror populated at
    /// creation so `===`, `toLowerCase`/`toUpperCase`, and `charCodeAt` hit
    /// inline zero-FFI lanes on the very first use without promoting the inline
    /// SSO buffer onto the Rust heap (`mi_malloc`).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn alloc_str_settled_packed_ascii(&mut self, mut js: JsStr) -> u32 {
        let len = js.units();
        if !js.is_ascii() || !(1..=8).contains(&len) {
            return self.alloc_str_settled(js);
        }
        let mut packed = STR_MIRROR_INLINE_BIT;
        for (k, &b) in js.as_bytes().iter().enumerate() {
            packed |= u64::from(b) << (k * 8);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        let slot = (packed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize;
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let idx = self.packed_ascii_slots[slot];
            let i = idx as usize;
            // The mirrors are cleared on death/replacement. A closure can
            // also encode its captures in upvals_mirror, so check its kind.
            if self.upvals_mirror[i] == packed
                && self.this_mirror[i] == len as u64
                && self.hot_mirror[i].fid == FID_MIRROR_STR
            {
                return idx;
            }
        }
        js.freeze_shared();
        let idx = self.alloc_str_settled(js);
        let i = idx as usize;
        self.this_mirror[i] = len as u64;
        self.upvals_mirror[i] = packed;
        if self.nursery {
            self.gen[i] |= GEN_STR_PINNED;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            self.packed_ascii_slots[slot] = idx;
        }
        idx
    }

    #[cfg(not(all(feature = "jit", target_arch = "x86_64")))]
    #[inline]
    pub(crate) fn alloc_str_settled_packed_ascii(&mut self, js: JsStr) -> u32 {
        self.alloc_str_settled(js)
    }

    /// The live string [`Self::alloc_str_settled_packed_ascii`] would hand
    /// back for these one to eight ASCII bytes, if its table still holds
    /// one: the same answer, without building the `JsStr` to ask with.
    #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
    #[inline(always)]
    pub(crate) fn packed_ascii_hit(&self, bytes: &[u8]) -> Option<u32> {
        let len = bytes.len();
        debug_assert!((1..=8).contains(&len) && bytes.is_ascii());
        let mut packed = STR_MIRROR_INLINE_BIT;
        for (k, &b) in bytes.iter().enumerate() {
            packed |= u64::from(b) << (k * 8);
        }
        let slot = (packed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize;
        let idx = self.packed_ascii_slots[slot];
        let i = idx as usize;
        (self.upvals_mirror[i] == packed
            && self.this_mirror[i] == len as u64
            && self.hot_mirror[i].fid == FID_MIRROR_STR)
            .then_some(idx)
    }

    /// `alloc_str` for an already-built `JsStr` (the WTF-8 creation sites):
    /// same interning of the empty / single-ASCII-char strings.
    pub fn alloc_js(&mut self, js: JsStr) -> u32 {
        let b = js.as_bytes();
        match b.len() {
            0 => return INTERN_EMPTY,
            1 if b[0] < 128 => return b[0] as u32,
            _ => {}
        }
        self.alloc_str_settled(js)
    }

    /// Allocate a rope node over two string-like children (O(1) concatenation).
    /// `len` is the children's combined length in the SAME measure as
    /// `JsStr::units` (UTF-16 code units) — `str_units` of both sides summed,
    /// which stays additive across concatenation.
    #[inline]
    pub fn alloc_cons(&mut self, left: u32, right: u32, len: usize) -> u32 {
        if len == 0 {
            return INTERN_EMPTY;
        }
        self.alloc(HeapObj::Cons { left, right, len })
    }

    /// Concatenate two string-likes into a fresh FLAT string. Used by `+` for
    /// SMALL results (a rope node + the inevitable flatten on first access
    /// costs two allocations and an objs write-back; a small copy is cheaper —
    /// same reasoning as V8's ConsString minimum length). `write_wtf8` appends
    /// leaf-by-leaf through `wtf8_push`, so a surrogate pair joining at the
    /// seam canonicalizes exactly as the rope's flatten would.
    pub fn alloc_concat_flat(&mut self, left: u32, right: u32, units: usize) -> u32 {
        if units == 0 {
            return INTERN_EMPTY;
        }
        // Both children flat and well-formed (the overwhelmingly common case):
        // plain byte concat — no seam canonicalization is possible (a
        // well-formed string cannot end/start mid-surrogate) and the cached
        // metadata composes, so neither scan nor `write_wtf8`'s walk runs.
        if let (HeapObj::Str(l), HeapObj::Str(r)) =
            (&self.objs[left as usize], &self.objs[right as usize])
        {
            if l.wellformed && r.wellformed {
                debug_assert_eq!(l.units() + r.units(), units);
                let total = l.bytes.len() + r.bytes.len();
                if total <= STR_INLINE_CAP {
                    let joined = JsStr::concat_wellformed(l, r, units);
                    return self.alloc_str_settled(joined);
                }
                if total <= BYTE_POOL_MAX_CAP {
                    let buf = self.take_byte_buf(total);
                    let (HeapObj::Str(l), HeapObj::Str(r)) =
                        (&self.objs[left as usize], &self.objs[right as usize])
                    else {
                        unreachable!()
                    };
                    let joined = JsStr::concat_wellformed_in_buf(l, r, units, buf);
                    return self.alloc_str_settled(joined);
                }
                let joined = JsStr::concat_wellformed(l, r, units);
                return self.alloc_str_settled(joined);
            }
        }
        let mut out = Vec::with_capacity(units * 3); // ≤ 3 WTF-8 bytes per UTF-16 unit
        self.write_wtf8(left, &mut out);
        self.write_wtf8(right, &mut out);
        self.alloc(HeapObj::Str(JsStr::from_wtf8(out)))
    }

    /// Single-match fast path for `left + right` when both operands are already
    /// flat well-formed `HeapObj::Str`s within `max_units` (the dominant case in
    /// `jit_concat` / `add_values`). Returns `None` for ropes, non-strings,
    /// lone-surrogate strings, or overflow past `max_units`.
    #[inline]
    pub(crate) fn try_concat_flat_wellformed(
        &mut self,
        left: u32,
        right: u32,
        small_limit: usize,
        max_units: usize,
    ) -> Option<u32> {
        // 1-char + 1-char ASCII bigram fast path (e.g. `compact[i] + compact[i + 1]`):
        // zero-alloc hit for `"00".."99"` and 1024-slot `packed_ascii_slots`
        // deduplication with inline mirror seeding for downstream `charCodeAt`/`length`.
        if left < 128 && right < 128 && max_units >= 2 {
            let b0 = left as u8;
            let b1 = right as u8;
            if b0.is_ascii_digit() && b1.is_ascii_digit() {
                return Some(
                    INTERN_PAD2_START + (b0 - b'0') as u32 * 10 + (b1 - b'0') as u32,
                );
            }
            #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
            {
                let packed = STR_MIRROR_INLINE_BIT | u64::from(b0) | (u64::from(b1) << 8);
                let slot = (packed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize;
                let idx = self.packed_ascii_slots[slot];
                let i = idx as usize;
                if self.upvals_mirror[i] == packed
                    && self.this_mirror[i] == 2
                    && self.hot_mirror[i].fid == FID_MIRROR_STR
                {
                    return Some(idx);
                }
            }
            return Some(
                self.alloc_str_settled_packed_ascii(JsStr::from_ascii_slice(&[b0, b1])),
            );
        }
        let (HeapObj::Str(l), HeapObj::Str(r)) =
            (&self.objs[left as usize], &self.objs[right as usize])
        else {
            return None;
        };
        if !l.wellformed || !r.wellformed {
            return None;
        }
        let llen = l.units();
        let rlen = r.units();
        let units = llen.checked_add(rlen)?;
        if units > max_units {
            return None;
        }
        if units == 0 {
            return Some(INTERN_EMPTY);
        }
        if llen == 0 || rlen == 0 || units <= small_limit {
            let total_bytes = l.bytes.len() + r.bytes.len();
            if total_bytes <= STR_INLINE_CAP {
                let joined = JsStr::concat_wellformed(l, r, units);
                return Some(self.alloc_str_settled(joined));
            }
            if total_bytes <= BYTE_POOL_MAX_CAP {
                let buf = self.take_byte_buf(total_bytes);
                let (HeapObj::Str(l), HeapObj::Str(r)) =
                    (&self.objs[left as usize], &self.objs[right as usize])
                else {
                    unreachable!()
                };
                let joined = JsStr::concat_wellformed_in_buf(l, r, units, buf);
                return Some(self.alloc_str_settled(joined));
            }
            let joined = JsStr::concat_wellformed(l, r, units);
            return Some(self.alloc_str_settled(joined));
        }
        Some(self.alloc_cons(left, right, units))
    }

    /// `left + tail` / `head + right` where the raw side is ASCII bytes (an
    /// int's decimal form): ONE flat allocation, the bytes written straight
    /// into the result buffer — no intermediate heap string for the number.
    /// The heap side must be FLAT (`Str`) — `None` falls back to the general
    /// path. An ASCII seam can never canonicalize (merging needs a surrogate
    /// half on EACH side), so plain byte concat is exact even when the string
    /// side holds lone surrogates.
    pub fn alloc_concat_str_ascii(&mut self, left: u32, tail: &[u8]) -> Option<u32> {
        debug_assert!(tail.is_ascii());
        let total = match &self.objs[left as usize] {
            HeapObj::Str(l) => l.bytes.len() + tail.len(),
            _ => return None,
        };
        if total == 0 {
            return Some(INTERN_EMPTY);
        }
        let js = if total > STR_INLINE_CAP && total <= BYTE_POOL_MAX_CAP {
            let buf = self.take_byte_buf(total);
            let HeapObj::Str(l) = &self.objs[left as usize] else {
                unreachable!()
            };
            l.with_ascii_affixes_in_buf(&[], tail, buf)
        } else {
            let HeapObj::Str(l) = &self.objs[left as usize] else {
                unreachable!()
            };
            l.with_ascii_affixes(&[], tail)
        };
        Some(self.alloc_str_settled(js))
    }

    /// B212: serve a memoized `left + int` result, or None. A hit requires
    /// the exact (left_idx, int) key AND both versions unchanged — the left's
    /// version proves the same occupant as at insert (so a non-string or a
    /// recycled slot can never match), the result's proves the cached string
    /// is still alive and unmoved. JS strings have no observable identity, so
    /// serving a shared index is spec-invisible.
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn concat_memo_get(&mut self, li: u32, n: i32) -> Option<u32> {
        if !concat_memo_enabled() {
            return None;
        }
        let e = self.concat_memo[concat_memo_slot(li, n)];
        if e.left_idx == li
            && e.int == n
            && e.left_ver == self.versions[li as usize].get()
            && e.res_ver == self.versions[e.res_idx as usize].get()
        {
            if self.oracle {
                self.concat_memo_stats[0] += 1;
            }
            return Some(e.res_idx);
        }
        if self.oracle {
            self.concat_memo_stats[1] += 1;
        }
        None
    }

    /// B212: record a freshly allocated `left + int` result and FREEZE it —
    /// from here on the string is aliased by the memo, so every in-place
    /// growth licence refuses it (see `JsStr::frozen`).
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub fn concat_memo_put(&mut self, li: u32, n: i32, res: u32) {
        if !concat_memo_enabled() {
            return;
        }
        match &mut self.objs[res as usize] {
            HeapObj::Str(js) => {
                #[cfg(all(feature = "jit", target_arch = "x86_64"))]
                let suffix_head = js.units() <= CONCAT_SUFFIX_MEMO_MAX_LEFT_UNITS;
                #[cfg(not(all(feature = "jit", target_arch = "x86_64")))]
                let suffix_head = false;
                js.freeze_for_concat_memo(suffix_head);
            }
            _ => return,
        }
        self.concat_memo[concat_memo_slot(li, n)] = ConcatMemoEntry {
            left_idx: li,
            left_ver: self.versions[li as usize].get(),
            int: n,
            res_idx: res,
            res_ver: self.versions[res as usize].get(),
        };
    }

    /// B253: serve a weakly memoized `frozen_left + one_ascii_char` result.
    /// The exact key is checked before either version lookup, so an empty or
    /// collided direct-map entry cannot make its placeholder result observable.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn concat_suffix_memo_get(&mut self, li: u32, ri: u32) -> Option<u32> {
        if !concat_suffix_memo_enabled() || ri >= INTERN_EMPTY {
            return None;
        }
        debug_assert!(
            matches!(self.get(ri), HeapObj::Str(s) if s.as_bytes() == [ri as u8]),
            "pinned ASCII suffix invariant"
        );
        let entry = self
            .concat_suffix_memo
            .as_ref()
            .map(|memo| memo[concat_suffix_memo_slot(li, ri)]);
        let Some(e) = entry else {
            if self.oracle {
                self.concat_suffix_memo_stats[1] += 1;
            }
            return None;
        };
        if e.left_idx == li
            && e.right_idx == ri
            && e.left_ver == self.versions[li as usize].get()
            && e.res_ver == self.versions[e.res_idx as usize].get()
        {
            if self.oracle {
                self.concat_suffix_memo_stats[0] += 1;
            }
            return Some(e.res_idx);
        }
        if self.oracle {
            self.concat_suffix_memo_stats[1] += 1;
        }
        None
    }

    /// B253: freeze and publish a freshly-created flat suffix result. The map
    /// is weak: neither index is traced, and free/reuse invalidates the entry
    /// through the same two-version ABA discipline as B212. The kill switch
    /// returns before both freezing and the lazy 5KB allocation.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn concat_suffix_memo_put(&mut self, li: u32, ri: u32, res: u32) {
        if !concat_suffix_memo_enabled()
            || ri >= INTERN_EMPTY
            || res <= INTERN_PINNED_END
            || res == li
            || !matches!(
                self.objs.get(li as usize),
                Some(HeapObj::Str(s)) if s.frozen() && s.suffix_memo_head()
            )
        {
            return;
        }
        debug_assert!(
            matches!(self.get(ri), HeapObj::Str(s) if s.as_bytes() == [ri as u8]),
            "pinned ASCII suffix invariant"
        );
        match self.objs.get_mut(res as usize) {
            Some(HeapObj::Str(js)) => {
                js.freeze_for_concat_memo(false);
            }
            _ => return,
        }
        let entry = ConcatSuffixMemoEntry {
            left_idx: li,
            left_ver: self.versions[li as usize].get(),
            right_idx: ri,
            res_idx: res,
            res_ver: self.versions[res as usize].get(),
        };
        let memo = self.concat_suffix_memo.get_or_insert_with(|| {
            Box::new([ConcatSuffixMemoEntry::EMPTY; CONCAT_SUFFIX_MEMO_SLOTS])
        });
        memo[concat_suffix_memo_slot(li, ri)] = entry;
    }

    /// Return `(frozen, suffix-head)` for a flat string. The native chain
    /// helper uses both facts from one heap lookup: every memo result refuses
    /// mutation, while only a B212-origin result may key B253's one-link memo.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn str_memo_state(&self, idx: u32) -> (bool, bool) {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            match self.get(idx) {
                HeapObj::Str(s) => (s.frozen(), s.suffix_memo_head()),
                _ => (false, false),
            }
        }
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = idx;
            (false, false)
        }
    }

    /// B212: is the occupant a frozen (memo-served) flat string? The in-place
    /// growth predicates call this; non-strings answer false (their arms
    /// re-match the kind anyway). (Its one caller today is the established JIT
    /// chain helper; B253's specialized sibling reads both memo bits above.)
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[inline]
    pub fn str_frozen(&self, idx: u32) -> bool {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            matches!(self.get(idx), HeapObj::Str(s) if s.frozen())
        }
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = idx;
            false
        }
    }

    /// See `alloc_concat_str_ascii` — the mirrored `head + right` order.
    pub fn alloc_concat_ascii_str(&mut self, head: &[u8], right: u32) -> Option<u32> {
        debug_assert!(head.is_ascii());
        let total = match &self.objs[right as usize] {
            HeapObj::Str(r) => head.len() + r.bytes.len(),
            _ => return None,
        };
        if total == 0 {
            return Some(INTERN_EMPTY);
        }
        let js = if total > STR_INLINE_CAP && total <= BYTE_POOL_MAX_CAP {
            let buf = self.take_byte_buf(total);
            let HeapObj::Str(r) = &self.objs[right as usize] else {
                unreachable!()
            };
            r.with_ascii_affixes_in_buf(head, &[], buf)
        } else {
            let HeapObj::Str(r) = &self.objs[right as usize] else {
                unreachable!()
            };
            r.with_ascii_affixes(head, &[])
        };
        Some(self.alloc_str_settled(js))
    }

    /// Is this heap object a string — flat `Str` or rope `Cons`?
    #[inline]
    pub fn is_str_like(&self, idx: u32) -> bool {
        matches!(self.get(idx), HeapObj::Str(_) | HeapObj::Cons { .. })
    }

    /// UTF-16 code-unit length of a string-like object (the JS `.length`) —
    /// O(1): a rope stores it; a flat `JsStr` caches it (computed once in
    /// `JsStr::new`). `None` if not a string.
    pub fn str_units(&self, idx: u32) -> Option<usize> {
        match self.get(idx) {
            HeapObj::Str(s) => Some(s.units()),
            HeapObj::Cons { len, .. } => Some(*len),
            _ => None,
        }
    }

    /// `Some(true)` if the string-like object is empty (O(1)); `None` if not a
    /// string. Reads the cached/stored length rather than scanning the bytes.
    #[inline]
    pub fn str_is_empty(&self, idx: u32) -> Option<bool> {
        match self.get(idx) {
            HeapObj::Str(s) => Some(s.units() == 0),
            HeapObj::Cons { len, .. } => Some(*len == 0),
            _ => None,
        }
    }

    /// Append the full WTF-8 content of a (possibly rope) string to `out`,
    /// canonicalizing each segment seam (a high surrogate ending one segment
    /// merges with a low surrogate opening the next — `wtf8_push`).
    /// Iterative, not recursive: a `s += x` loop builds a left-leaning rope that
    /// can be thousands of nodes deep, which would overflow the stack.
    pub fn write_wtf8(&self, idx: u32, out: &mut Vec<u8>) {
        // Explicit stack; push the right child then the left so the left is
        // popped (appended) first — preserving left-to-right concatenation.
        let mut stack = vec![idx];
        while let Some(n) = stack.pop() {
            match self.get(n) {
                HeapObj::Str(s) => wtf8_push(out, s.as_bytes()),
                HeapObj::Cons { left, right, .. } => {
                    stack.push(*right);
                    stack.push(*left);
                }
                _ => {}
            }
        }
    }

    /// Borrow a string-like as `&str` without allocating when it is already
    /// flat AND well-formed (the common case); materialize a rope / a
    /// lone-surrogate string into an owned `String` otherwise — LOSSY for lone
    /// surrogates (each reads as U+FFFD, byte-length preserving, so positions
    /// stay exchangeable with the exact bytes). Exact consumers use
    /// `str_wtf8_cow`. `None` if `idx` isn't a string.
    pub fn str_cow(&self, idx: u32) -> Option<Cow<'_, str>> {
        match self.get(idx) {
            HeapObj::Str(s) => Some(s.as_str_lossy()),
            HeapObj::Cons { len, .. } => {
                let mut out = Vec::with_capacity(*len);
                self.write_wtf8(idx, &mut out);
                Some(Cow::Owned(wtf8_into_lossy_string(out)))
            }
            _ => None,
        }
    }

    /// The EXACT (WTF-8) byte content of a string-like: borrowed when flat,
    /// materialized (with seam canonicalization) for a rope. `None` if not a
    /// string.
    pub fn str_wtf8_cow(&self, idx: u32) -> Option<Cow<'_, [u8]>> {
        match self.get(idx) {
            HeapObj::Str(s) => Some(Cow::Borrowed(s.as_bytes())),
            HeapObj::Cons { len, .. } => {
                let mut out = Vec::with_capacity(*len);
                self.write_wtf8(idx, &mut out);
                Some(Cow::Owned(out))
            }
            _ => None,
        }
    }

    /// Whether the string-like object at `idx` is a FLAT string whose bytes
    /// are all ASCII — the `JsStr::ascii` flag recorded at construction, no
    /// scan. A rope (or a non-string) answers `false`, meaning "unknown",
    /// never a wrong `true`. The JSON serializer routes an ASCII value onto
    /// its `&str` quoter with it (see `json_quote_wtf8_into_hint`).
    pub fn str_is_ascii(&self, idx: u32) -> bool {
        matches!(self.get(idx), HeapObj::Str(s) if s.is_ascii())
    }

    /// Whether every flat leaf under a string-like object is well-formed —
    /// from the cached `JsStr` flags only, no flattening or byte scan. All
    /// leaves well-formed ⇒ the concatenation holds no surrogate bytes at
    /// all ⇒ well-formed. (The converse may not hold — a surrogate pair
    /// joining at a rope seam canonicalizes away on flatten — so a `false`
    /// here is only a conservative "may hold lone surrogates".)
    fn str_leaves_wellformed(&self, idx: u32) -> bool {
        match self.get(idx) {
            HeapObj::Str(s) => s.is_wellformed(),
            HeapObj::Cons { left, right, .. } => {
                self.str_leaves_wellformed(*left) && self.str_leaves_wellformed(*right)
            }
            _ => true,
        }
    }

    /// EXACT WTF-8 bytes of a string-like object, but ONLY when it is NOT
    /// well-formed (holds lone surrogates) — `None` for a well-formed string
    /// or a non-string. Rejection reads cached flags (O(1) flat, O(leaves)
    /// rope) — no flattening or byte scan on the well-formed path. The side
    /// channel for paths whose lossy `String` view would decay surrogates to
    /// U+FFFD (eval source capture, RegExp pattern/source exactness).
    pub fn str_exact_if_not_wellformed(&self, idx: u32) -> Option<Vec<u8>> {
        if !self.is_str_like(idx) || self.str_leaves_wellformed(idx) {
            return None;
        }
        // Flatten and re-check: a rope seam can canonicalize a high+low pair
        // into an astral scalar, leaving the WHOLE string well-formed even
        // though a leaf was not.
        let b = self.str_wtf8_cow(idx)?;
        (!wtf8_is_wellformed(&b)).then(|| b.into_owned())
    }

    /// Content equality of two string-like objects. Fast (no allocation) when
    /// both are already flat — the common case for a hot `a === b` comparison.
    /// Byte equality IS content equality: the WTF-8 buffers are canonical
    /// (`write_wtf8`/`wtf8_push` merge cross-segment surrogate pairs), so two
    /// equal unit sequences always have identical bytes.
    pub fn str_eq(&self, a: u32, b: u32) -> bool {
        if a == b {
            return true;
        }
        match (self.get(a), self.get(b)) {
            (HeapObj::Str(x), HeapObj::Str(y)) => x.as_bytes() == y.as_bytes(),
            (HeapObj::Str(flat), HeapObj::Cons { len, .. })
            | (HeapObj::Cons { len, .. }, HeapObj::Str(flat)) => {
                if flat.units() != *len {
                    return false;
                }
                let cons = if matches!(self.get(a), HeapObj::Cons { .. }) { a } else { b };
                if flat.is_ascii() {
                    // An all-ASCII target of the same UTF-16 length matches the
                    // rope iff every leaf is ASCII and matches sequentially.
                    let target = flat.as_bytes();
                    let mut off = 0usize;
                    let mut stack = [0u32; 32];
                    let mut sp = 1usize;
                    stack[0] = cons;
                    let mut spill: Vec<u32> = Vec::new();
                    while sp > 0 || !spill.is_empty() {
                        let n = if let Some(v) = spill.pop() {
                            v
                        } else {
                            sp -= 1;
                            stack[sp]
                        };
                        match self.get(n) {
                            HeapObj::Str(s) => {
                                let sb = s.as_bytes();
                                if !s.is_ascii()
                                    || off + sb.len() > target.len()
                                    || &target[off..off + sb.len()] != sb
                                {
                                    return false;
                                }
                                off += sb.len();
                            }
                            HeapObj::Cons { left, right, .. } => {
                                if sp + 2 <= stack.len() && spill.is_empty() {
                                    stack[sp] = *right;
                                    stack[sp + 1] = *left;
                                    sp += 2;
                                } else {
                                    spill.push(*right);
                                    spill.push(*left);
                                }
                            }
                            _ => return false,
                        }
                    }
                    return off == target.len();
                }
                let mut sc = Vec::new();
                self.write_wtf8(cons, &mut sc);
                sc.as_slice() == flat.as_bytes()
            }
            (HeapObj::Cons { len: la, .. }, HeapObj::Cons { len: lb, .. }) => {
                if la != lb {
                    return false;
                }
                let (mut sa, mut sb) = (Vec::new(), Vec::new());
                self.write_wtf8(a, &mut sa);
                self.write_wtf8(b, &mut sb);
                sa == sb
            }
            _ => {
                let (mut sa, mut sb) = (Vec::new(), Vec::new());
                self.write_wtf8(a, &mut sa);
                self.write_wtf8(b, &mut sb);
                sa == sb
            }
        }
    }

    /// Flatten the rope at `idx` into a contiguous `Str` in place. No-op if it is
    /// already flat (or not a string). The already-flat fast path is a single tag
    /// check, so this is cheap to call unconditionally before content access.
    #[inline]
    pub fn flatten(&mut self, idx: u32) {
        if matches!(self.objs[idx as usize], HeapObj::Cons { .. }) {
            self.flatten_cold(idx);
        }
    }

    #[cold]
    fn flatten_cold(&mut self, idx: u32) {
        let len = match &self.objs[idx as usize] {
            HeapObj::Cons { len, .. } => *len,
            _ => return,
        };
        let mut out = Vec::with_capacity(len);
        self.write_wtf8(idx, &mut out);
        self.objs[idx as usize] = HeapObj::Str(JsStr::from_wtf8(out));
        #[cfg(feature = "jit")]
        {
            self.hot_mirror[idx as usize] = if len > 0 {
                HotMirror::STR
            } else {
                HotMirror::CLEAR
            };
        }
    }

    /// Resolve a callable (plain function or closure) to its function id and
    /// optional upvalue storage. Returns `None` for non-callables.
    #[inline]
    pub(crate) fn as_callable(&self, idx: u32) -> Option<(u32, Option<&Upvals>)> {
        match self.get(idx) {
            HeapObj::Func(id) => Some((*id, None)),
            HeapObj::Closure { func, upvalues, .. } => Some((*func, Some(upvalues))),
            _ => None,
        }
    }

    #[inline]
    pub fn cell_get(&self, idx: u32) -> Value {
        // B201: a BLIND mirror read — the B198 kind-conditional invariant
        // guarantees a non-Cell occupant leaves this field at UNDEFINED
        // bits, so the old kind-match here was a redundant second cache
        // line (it re-read the objs slot). One load, exact semantics.
        Value::from_bits(self.cell_vals_mirror[idx as usize])
    }

    /// B201: the raw authoritative cell bits (the GC tracer's read — the
    /// mirror IS the storage).
    #[inline]
    pub(crate) fn cell_mirror_bits(&self, idx: u32) -> u64 {
        self.cell_vals_mirror[idx as usize]
    }

    #[inline]
    pub fn cell_set(&mut self, idx: u32, v: Value) {
        // Nursery barrier + B6 oracle: a captured-variable write is edge
        // source 3 of docs/archive/NURSERY_DESIGN.md §1 (CellSet/CellSetChecked/UpvalSet
        // all land here — the JIT's `jit_cell_set`/`jit_upval_set` too).
        self.write_barrier_val(idx, v);
        if self.oracle
            && v.is_heap()
            && !self.oracle_young(idx)
            && self.oracle_young(v.heap_index())
        {
            gcoracle::hit(gcoracle::CELL_SET);
        }
        if matches!(self.get(idx), HeapObj::Cell) {
            // B201: the mirror IS the payload. Writes happen HERE and in
            // `cell_write_no_barrier` (mapped-arguments aliasing, which
            // carries its own barrier) — the single store both the emitted
            // `UpvalGet` and the emitted cell writes address.
            self.cell_vals_mirror[idx as usize] = v.bits();
        }
    }

    /// [`Heap::cell_set`] for a slot known to hold a cell: one a closure's
    /// upvalue list names (an `UpvalSet`), which only ever holds cells the
    /// closure keeps alive. Skips the occupant check, a read of the cell's
    /// heap slot on every captured-variable write.
    #[inline]
    pub(crate) fn upval_cell_set(&mut self, idx: u32, v: Value) {
        debug_assert!(matches!(self.get(idx), HeapObj::Cell));
        // Only a heap value can make an old-to-young edge: a number's store
        // is the mirror's alone (the barrier stayed a call where inlined).
        if v.is_heap() {
            self.write_barrier_val(idx, v);
            if self.oracle && !self.oracle_young(idx) && self.oracle_young(v.heap_index()) {
                gcoracle::hit(gcoracle::CELL_SET);
            }
        }
        self.cell_vals_mirror[idx as usize] = v.bits();
    }

    /// Cell-payload write for a caller that has ALREADY performed the nursery
    /// barrier (the mapped-`arguments` aliasing path in `values.rs` — the only
    /// Cell write besides [`Heap::cell_set`]). Returns whether `idx` held a
    /// cell. Keeping it here keeps the B189 cell-value mirror's write-through
    /// invariant in one file.
    #[inline]
    pub(crate) fn cell_write_no_barrier(&mut self, idx: u32, v: Value) -> bool {
        if matches!(self.get(idx), HeapObj::Cell) {
            self.cell_vals_mirror[idx as usize] = v.bits();
            true
        } else {
            false
        }
    }
}

/// B6 generational-ORACLE store counters (`ZIPP_GCSTATS=1` only): how many
/// stores at each helper chokepoint of docs/archive/NURSERY_DESIGN.md §1 would have been an
/// old→young edge — i.e. would have entered a remembered set had the nursery
/// existed. The tax NUMERATOR of the design study's kill rule; zero behavior.
pub(crate) mod gcoracle {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) const SET_PROP: usize = 0;
    pub(crate) const SET_INDEX: usize = 1;
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) const JIT_SET_PROP: usize = 2;
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) const JIT_SET_INDEX: usize = 3;
    pub(crate) const CELL_SET: usize = 4;
    pub(crate) const PROMISE_SETTLE: usize = 5;
    pub(crate) const PROMISE_REACT: usize = 6;
    pub(crate) const DEFINE_PROP: usize = 7;
    pub(crate) const COLL_INSERT: usize = 8;
    pub(crate) const CLOSURE_HOME: usize = 9;
    pub(crate) const CLOSURE_NEW_TARGET: usize = 10;
    pub(crate) const CLASS_MEMBER: usize = 11;

    const NAMES: [&str; 12] = [
        "set_prop",
        "set_index",
        "jit_set_prop",
        "jit_set_index",
        "cell_set",
        "promise_settle",
        "promise_react",
        "define_prop",
        "coll_insert",
        "closure_home",
        "closure_new_target",
        "class_member",
    ];
    static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

    #[inline]
    pub(crate) fn hit(site: usize) {
        COUNTS[site].fetch_add(1, Ordering::Relaxed);
    }

    /// `(site name, would-be old→young store count)` per chokepoint.
    pub fn dump() -> Vec<(&'static str, u64)> {
        NAMES
            .iter()
            .zip(&COUNTS)
            .map(|(&n, c)| (n, c.load(Ordering::Relaxed)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The atoms (`Heap::atoms`): the single characters and the empty string
    /// from birth, not the two-digit table (a `"07"` literal has that text
    /// too), a marked string, and no string once its slot is freed.
    #[test]
    fn atoms_cover_the_prefix_and_marked_strings_only() {
        let mut h = Heap::new();
        assert!(h.is_atom(b'a' as u32) && h.is_atom(INTERN_EMPTY));
        assert!(!h.is_atom(INTERN_PAD2_START) && !h.is_atom(INTERN_PINNED_END));
        let s = h.alloc_str("literal".to_string());
        let t = h.alloc_str("built".to_string());
        assert!(!h.is_atom(s) && !h.is_atom(t));
        h.mark_atom(s);
        assert!(h.is_atom(s) && !h.is_atom(t));
        h.free_slot(s);
        assert!(!h.is_atom(s), "a freed slot's next string is no atom");
        assert!(!h.is_atom(u32::MAX), "a slot past the bitmap is no atom");
    }

    /// `ObjMap::arguments_side_table` must leave exactly the map the three
    /// `define`s it replaces built: every field, both callee forms.
    #[test]
    fn arguments_side_table_matches_three_defines() {
        let hidden = PropAttr {
            writable: true,
            enumerable: false,
            configurable: true,
            accessor: false,
            setter: Value::UNDEFINED,
        };
        let poison = PropAttr {
            writable: false,
            enumerable: false,
            configurable: false,
            accessor: true,
            setter: Value::int(7),
        };
        for callee_attr in [hidden, poison] {
            let (len, iter, callee) = (Value::int(3), Value::int(5), Value::int(7));
            let mut by_define = ObjMap::new_side_table();
            by_define.define("length", len, hidden);
            by_define.define("@@iterator", iter, hidden);
            by_define.define("callee", callee, callee_attr);
            let built = ObjMap::arguments_side_table(len, iter, callee, callee_attr);
            assert_eq!(format!("{built:?}"), format!("{by_define:?}"));
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn recycle_pool_run_sort_joins_only_proven_address_runs() {
        for (label, mut values, split) in [
            ("ascending suffix", vec![1usize, 3, 5, 6, 8, 10], 3),
            ("descending suffix", vec![1, 3, 5, 10, 8, 6], 3),
            ("suffix before prefix", vec![7, 9, 11, 5, 3, 1], 3),
            ("empty prefix", vec![9, 7, 5, 3, 1], 0),
            ("empty suffix", vec![1, 3, 5, 7, 9], 5),
        ] {
            assert!(
                sort_recycle_pool_by_address(&mut values, split, true, true, |v| *v),
                "{label} should use the linear run proof"
            );
            assert!(
                values.windows(2).all(|pair| pair[0] <= pair[1]),
                "{label} did not finish in exact ascending order: {values:?}"
            );
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn recycle_pool_run_sort_falls_back_on_every_uncertain_shape() {
        for (label, mut values, split, prefix_sorted, run_enabled) in [
            (
                "irregular suffix",
                vec![1usize, 3, 5, 9, 7, 8],
                3,
                true,
                true,
            ),
            ("overlapping runs", vec![1, 5, 9, 3, 7, 11], 3, true, true),
            ("stale prefix", vec![3, 1, 5, 7], 2, true, true),
            ("first major", vec![1, 3, 5, 7], 2, false, true),
            ("trim uncertainty", vec![1, 3, 5], 4, true, true),
            ("kill switch", vec![1, 3, 5, 9, 7], 3, true, false),
        ] {
            assert!(
                !sort_recycle_pool_by_address(
                    &mut values,
                    split,
                    prefix_sorted,
                    run_enabled,
                    |v| *v,
                ),
                "{label} unexpectedly bypassed the full sort"
            );
            assert!(
                values.windows(2).all(|pair| pair[0] <= pair[1]),
                "{label} fallback did not finish in exact ascending order: {values:?}"
            );
        }
    }

    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    #[test]
    fn array_snapshot_epoch_covers_mutation_discard_reuse_and_saturates() {
        let mut h = Heap::new();
        let a = h.alloc(HeapObj::Array(vec![Value::int(1)]));
        assert_eq!(
            h.array_snapshot_epoch, 0,
            "fresh Arrays need no invalidation"
        );
        assert!(matches!(h.get(a), HeapObj::Array(_)));
        assert_eq!(h.array_snapshot_epoch, 0, "immutable reads stay clean");

        let HeapObj::Array(items) = h.get_mut(a) else {
            unreachable!()
        };
        items.push(Value::int(2));
        assert_eq!(
            h.array_snapshot_epoch, 1,
            "mutable Array borrow dirties once"
        );

        h.bump_version(a);
        assert_eq!(h.array_snapshot_epoch, 2, "Array structural bump dirties");
        let s = h.alloc(HeapObj::Str(JsStr::new("x".into())));
        let _ = h.get_mut(s);
        h.bump_version(s);
        assert_eq!(h.array_snapshot_epoch, 2, "non-Arrays do not false-dirty");

        h.replace(a, HeapObj::Array(vec![Value::int(3)]));
        assert_eq!(
            h.array_snapshot_epoch, 3,
            "Array-to-Array replacement dirties"
        );
        h.replace(a, HeapObj::Str(JsStr::new("gone".into())));
        assert_eq!(h.array_snapshot_epoch, 4, "discarding an Array dirties");
        h.replace(a, HeapObj::Array(vec![Value::int(4)]));
        assert_eq!(
            h.array_snapshot_epoch, 4,
            "installing a fresh Array over a non-Array needs no extra bump"
        );

        h.free_slot(a);
        assert_eq!(
            h.array_snapshot_epoch, 5,
            "collection closes the ABA window"
        );
        let before_reuse = h.array_snapshot_epoch;
        let reused = h.alloc(HeapObj::Array(vec![Value::int(5)]));
        assert_eq!(reused, a, "the test must exercise heap-index reuse");
        assert_eq!(h.array_snapshot_epoch, before_reuse);

        h.array_snapshot_epoch = u64::MAX - 1;
        let _ = h.get_mut(reused);
        assert_eq!(h.array_snapshot_epoch, u64::MAX);
        let _ = h.get_mut(reused);
        h.bump_version(reused);
        h.free_slot(reused);
        assert_eq!(
            h.array_snapshot_epoch,
            u64::MAX,
            "MAX is a permanent fail-closed dirty state"
        );
    }

    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    #[test]
    fn repeated_packed_ascii_results_verify_contents_and_recycled_slots() {
        let mut heap = Heap::new();
        let string = |heap: &mut Heap, bytes: &[u8]| {
            heap.alloc_str_settled_packed_ascii(JsStr::from_ascii_slice(bytes))
        };
        let first = string(&mut heap, b"tag");
        assert_eq!(string(&mut heap, b"tag"), first);

        // Padding the packed word with zeroes produces the same hash.
        let padded = string(&mut heap, b"tag\0");
        assert_ne!(padded, first);
        assert!(matches!(heap.get(padded), HeapObj::Str(s) if s.as_bytes() == b"tag\0"));
        assert_eq!(string(&mut heap, b"tag\0"), padded);

        // A recycled slot holding identical bytes may be a mutable accumulator.
        heap.free_slot(padded);
        let mutable = heap.alloc_js(JsStr::from_ascii_slice(b"tag\0"));
        assert_eq!(mutable, padded);
        let fresh = string(&mut heap, b"tag\0");
        assert_ne!(fresh, mutable);
        assert!(matches!(heap.get(fresh), HeapObj::Str(s) if s.frozen()));
    }

    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit", target_arch = "x86_64"))]
    #[test]
    fn concat_suffix_memo_is_lazy_exact_weak_and_bounded_to_b212_heads() {
        let suffix_allocated = |heap: &Heap| heap.concat_suffix_memo.is_some();
        let mut excluded = Heap::new();
        let excluded_left = excluded.alloc(HeapObj::Str(JsStr::new("item 0".into())));
        let HeapObj::Str(left) = excluded.get_mut(excluded_left) else {
            unreachable!()
        };
        left.freeze_for_concat_memo(true);
        let ordinary = excluded.alloc(HeapObj::Str(JsStr::new("ordinary".into())));

        // Empty/pad2 RHS values are not permanent one-byte ASCII suffixes.
        excluded.concat_suffix_memo_put(excluded_left, INTERN_EMPTY, ordinary);
        excluded.concat_suffix_memo_put(excluded_left, INTERN_PAD2_START, ordinary);
        assert!(!suffix_allocated(&excluded));
        assert!(!matches!(excluded.get(ordinary), HeapObj::Str(s) if s.frozen()));

        // A rope result is never published or frozen, even for an exact key.
        let colon = b':' as u32;
        let rope = excluded.alloc_cons(excluded_left, colon, 7);
        excluded.concat_suffix_memo_put(excluded_left, colon, rope);
        assert!(!suffix_allocated(&excluded));

        let mut heap = Heap::new();
        let seed = heap.alloc(HeapObj::Str(JsStr::new("item ".into())));
        let head = heap
            .alloc_concat_str_ascii(seed, b"7")
            .expect("flat B212 head");
        heap.concat_memo_put(seed, 7, head);
        assert_eq!(heap.str_memo_state(head), (true, true));
        assert!(!suffix_allocated(&heap), "table must stay lazy");
        assert_eq!(heap.concat_suffix_memo_get(head, colon), None);

        let result = heap.alloc_concat_flat(head, colon, 7);
        heap.concat_suffix_memo_put(head, colon, result);
        assert!(suffix_allocated(&heap));
        assert_eq!(heap.str_memo_state(result), (true, false));
        assert_eq!(heap.concat_suffix_memo_get(head, colon), Some(result));
        assert_eq!(heap.concat_suffix_memo_get(head, b'/' as u32), None);

        // Preserve the next link's in-place path at B212's flat/rope
        // boundary. A 244-unit B212 head may bridge one suffix (245), leaving
        // room for every i32 decimal (11). A 245-unit head is still frozen by
        // B212 itself, but cannot acquire suffix provenance or freeze its
        // 246-unit bridge result.
        let boundary_seed = heap.alloc(HeapObj::Str(JsStr::new("x".repeat(243))));
        let boundary_head = heap
            .alloc_concat_str_ascii(boundary_seed, b"7")
            .expect("244-unit B212 head");
        heap.concat_memo_put(boundary_seed, 7, boundary_head);
        assert_eq!(heap.str_memo_state(boundary_head), (true, true));
        let boundary_result = heap.alloc_concat_flat(boundary_head, colon, 245);
        heap.concat_suffix_memo_put(boundary_head, colon, boundary_result);
        assert_eq!(heap.str_memo_state(boundary_result), (true, false));
        assert_eq!(
            heap.concat_suffix_memo_get(boundary_head, colon),
            Some(boundary_result)
        );

        let over_seed = heap.alloc(HeapObj::Str(JsStr::new("x".repeat(244))));
        let over_head = heap
            .alloc_concat_str_ascii(over_seed, b"7")
            .expect("245-unit B212 head");
        heap.concat_memo_put(over_seed, 7, over_head);
        assert_eq!(heap.str_memo_state(over_head), (true, false));
        let over_result = heap.alloc_concat_flat(over_head, colon, 246);
        heap.concat_suffix_memo_put(over_head, colon, over_result);
        assert_eq!(heap.str_memo_state(over_result), (false, false));
        assert_eq!(heap.concat_suffix_memo_get(over_head, colon), None);

        // B253 results stay frozen for alias safety but cannot recursively
        // become suffix heads and widen cold multi-character chains.
        let transitive = heap.alloc_concat_flat(result, b'/' as u32, 8);
        heap.concat_suffix_memo_put(result, b'/' as u32, transitive);
        assert_eq!(heap.str_memo_state(transitive), (false, false));
        assert_eq!(heap.concat_suffix_memo_get(result, b'/' as u32), None);

        // A direct-map collision must evict, never alias, an exact key. Find
        // one deterministically from live frozen heads rather than depending
        // on today's heap prefix length.
        let original_slot = concat_suffix_memo_slot(head, colon);
        let (collision_left, collision_right) = (0..=CONCAT_SUFFIX_MEMO_SLOTS)
            .find_map(|n| {
                let candidate = heap.alloc(HeapObj::Str(JsStr::new(format!("collision {n}"))));
                let HeapObj::Str(s) = heap.get_mut(candidate) else {
                    unreachable!()
                };
                s.freeze_for_concat_memo(true);
                (0..INTERN_EMPTY)
                    .find(|&ri| concat_suffix_memo_slot(candidate, ri) == original_slot)
                    .map(|ri| (candidate, ri))
            })
            .expect("256 left residues must expose a direct-map collision");
        let collision_units = heap.str_units(collision_left).unwrap() + 1;
        let collision_result =
            heap.alloc_concat_flat(collision_left, collision_right, collision_units);
        heap.concat_suffix_memo_put(collision_left, collision_right, collision_result);
        assert_eq!(heap.concat_suffix_memo_get(head, colon), None);
        assert_eq!(
            heap.concat_suffix_memo_get(collision_left, collision_right),
            Some(collision_result)
        );
        heap.concat_suffix_memo_put(head, colon, result);
        assert_eq!(heap.concat_suffix_memo_get(head, colon), Some(result));

        // The table is weak. Death/reuse of the result and then of the left
        // occupant independently invalidate the same-index cache entry.
        heap.free_slot(result);
        assert_eq!(heap.concat_suffix_memo_get(head, colon), None);
        let replacement = heap.alloc(HeapObj::Str(JsStr::new("replacement".into())));
        assert_eq!(replacement, result, "test must cover result-slot ABA");
        assert_eq!(heap.concat_suffix_memo_get(head, colon), None);

        let result2 = heap.alloc_concat_flat(head, colon, 7);
        heap.concat_suffix_memo_put(head, colon, result2);
        assert_eq!(heap.concat_suffix_memo_get(head, colon), Some(result2));
        heap.free_slot(head);
        assert_eq!(heap.concat_suffix_memo_get(head, colon), None);
        let left_replacement = heap.alloc(HeapObj::Str(JsStr::new("other head".into())));
        assert_eq!(left_replacement, head, "test must cover left-slot ABA");
        assert_eq!(heap.concat_suffix_memo_get(head, colon), None);
    }

    #[test]
    fn a_string_is_viewed_as_text_exactly_when_it_is_well_formed() {
        let high = JsStr::from_code_point(0xD83D);
        let low = JsStr::from_code_point(0xDE00);
        assert!(!high.is_wellformed());
        assert_eq!(high.as_str_lossy(), "\u{FFFD}");

        // Text, then a lone surrogate, then its other half: the seam merges
        // into one scalar and the whole string is text again.
        let mut s = JsStr::new("a\u{e9}".into());
        assert_eq!(s.as_str_wf(), "a\u{e9}");
        s.push_wtf8(high.as_bytes());
        assert!(!s.is_wellformed());
        assert_eq!(s.as_str_lossy(), "a\u{e9}\u{FFFD}");
        assert_eq!(s.units(), 3);
        s.push_wtf8(low.as_bytes());
        assert!(s.is_wellformed());
        assert_eq!(s.as_str_wf(), "a\u{e9}\u{1F600}");
        assert_eq!(s.units(), 4);
        s.push_ascii(b'!');
        s.push_wtf8("\u{4e2d}".as_bytes());
        s.push_str("z");
        assert_eq!(s.as_str_wf(), "a\u{e9}\u{1F600}!\u{4e2d}z");
        assert_eq!(s.as_bytes(), "a\u{e9}\u{1F600}!\u{4e2d}z".as_bytes());
        assert_eq!(s.units(), 7);
        assert!(!s.is_ascii());

        // Slices: of ASCII, of text on scalar boundaries, and through a pair.
        let ascii = JsStr::from_ascii(b"hello world".to_vec());
        let part = ascii.slice_units(6, 99);
        assert_eq!(part.as_str_wf(), "world");
        assert!(part.is_ascii() && part.is_wellformed());
        assert_eq!(part.units(), 5);
        assert_eq!(ascii.slice_units(5, 2).as_str_wf(), "");
        assert_eq!(s.slice_units(1, 2).as_str_wf(), "\u{e9}");
        let half = s.slice_units(2, 3);
        assert!(!half.is_wellformed());
        assert_eq!(half.as_bytes(), high.as_bytes());

        // The concatenations that compose metadata instead of scanning.
        let joined = JsStr::concat_wellformed(&ascii, &part, 16);
        assert_eq!(joined.as_str_wf(), "hello worldworld");
        assert!(joined.is_ascii());
        let framed = half.with_ascii_affixes(b"<", b">");
        assert!(!framed.is_wellformed());
        assert_eq!(framed.as_str_lossy(), "<\u{FFFD}>");
        assert_eq!(framed.units(), 3);
        let numbered = s.with_ascii_affixes(b"", b"42");
        assert_eq!(numbered.as_str_wf(), "a\u{e9}\u{1F600}!\u{4e2d}z42");
        assert_eq!(numbered.units(), 9);
        assert_eq!(numbered.clone().as_str_wf(), numbered.as_str_wf());

        // Appending a whole string: text onto text, and through a seam.
        let mut built = JsStr::empty();
        assert_eq!(built.as_str_wf(), "");
        built.push_js(&ascii);
        built.push_js(&s);
        assert_eq!(built.as_str_wf(), "hello worlda\u{e9}\u{1F600}!\u{4e2d}z");
        assert_eq!(built.units(), 18);
        assert!(!built.is_ascii() && built.is_wellformed());
        built.push_js(&high);
        assert!(!built.is_wellformed());
        // ASCII onto a lone surrogate leaves it lone, and a long run of ASCII
        // takes the checked append rather than the byte-by-byte one.
        built.push_wtf8(b"0123456789abcdefghijklmnopqrstuvwxyz");
        assert!(!built.is_wellformed());
        assert_eq!(built.units(), 55);
        built.push_js(&low);
        assert!(!built.is_wellformed());
        let mut pair = JsStr::from_ascii(b"0123456789abcdefghijklmnopqrstuvwxyz".to_vec());
        pair.push_wtf8(b"0123456789abcdefghijklmnopqrstuvwxyz");
        pair.push_js(&high);
        pair.push_js(&low);
        assert!(pair.is_wellformed());
        assert_eq!(pair.units(), 74);
        assert!(pair.as_str_wf().ends_with("yz\u{1F600}"));

        // Bytes that only claim to be text are never viewed as text.
        #[cfg(feature = "safe-sandbox")]
        {
            let mut bytes = StrBytes::from_utf8(vec![b'a', 0xFF]);
            assert!(!bytes.is_text_or(true));
            assert!(!bytes.settle(true));
            assert_eq!(&*bytes, &[b'a', 0xFF]);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn static_key_plan_keeps_hot_layout_sizes_exact() {
        assert_eq!(std::mem::size_of::<StaticKeyPlan>(), 8);
        // `safe-sandbox` keeps a string's bytes behind a tag (see `StrBytes`).
        // On a 64-bit host that is one word more; on wasm32, the target that
        // profile ships for, the tag fits the padding and the size is 32
        // either way. The seek marks are one pointer more, which HeapObj's
        // largest variants already cover.
        #[cfg(not(feature = "safe-sandbox"))]
        assert_eq!(std::mem::size_of::<JsStr>(), 48);
        #[cfg(feature = "safe-sandbox")]
        assert_eq!(std::mem::size_of::<JsStr>(), 56);
        assert_eq!(std::mem::size_of::<PropKeys>(), 24);
        assert_eq!(std::mem::size_of::<ValStore>(), 24);
        assert_eq!(std::mem::size_of::<ObjMap>(), 112);
        assert_eq!(std::mem::size_of::<HeapObj>(), 64);
    }

    #[cfg(not(feature = "safe-sandbox"))]
    fn slab_fixture() -> (StaticKeyPlan, [Value; 4], u32) {
        let plan = StaticKeyPlan::new(vec!["a".into(), "b".into(), "c".into(), "d".into()]);
        let vals = [Value::int(1), Value::int(2), Value::int(3), Value::int(4)];
        let data = crate::shape::attr_bits(true, true, true, false);
        let shape = plan.keys().iter().fold(crate::shape::EMPTY, |shape, key| {
            crate::shape::add(shape, key, data)
        });
        (plan, vals, shape)
    }

    /// B257: the thin paths reuse a swept slot in place — tombstone
    /// overwritten without drop glue, mirrors settled from the values in
    /// hand — and agree with `refresh_mirror` on every mirror line.
    #[cfg(all(
        not(feature = "safe-sandbox"),
        feature = "jit"
    ))]
    #[test]
    fn thin_paths_reuse_swept_slots_with_settled_mirrors() {
        let (plan, vals, shape) = slab_fixture();
        let mut heap = Heap::new();
        if !heap.thin_alloc() {
            // Latched off for this process (`ZIPP_NO_THIN_ALLOC` or a
            // sibling latch); the general paths are covered elsewhere.
            return;
        }
        let first = heap.alloc_finalized(&plan, &vals, shape);
        let arr = heap.alloc_array_settled(vec![Value::int(7)]);
        let func = heap.alloc_func_settled(3);
        let clo = heap.alloc_closure_settled(4, Upvals::from_slice(&[first]), Value::int(9));
        for idx in [first, arr, func, clo] {
            heap.free_slot(idx);
        }
        assert!(matches!(heap.get(clo), HeapObj::Date(d) if d.is_nan()));
        assert_eq!(heap.hot_mirror[clo as usize], HotMirror::CLEAR);
        assert_eq!(heap.this_mirror[clo as usize], Value::UNDEFINED.bits());
        // LIFO: the reuse order is the reverse of the free order.
        let clo2 = heap.alloc_closure_settled(5, Upvals::empty(), Value::int(1));
        assert_eq!(clo2, clo);
        assert_eq!(
            heap.hot_mirror[clo2 as usize],
            HotMirror {
                shape: crate::shape::DICT,
                fid: 5,
                vals: 0
            }
        );
        assert_eq!(heap.this_mirror[clo2 as usize], Value::int(1).bits());
        assert_eq!(heap.upvals_mirror[clo2 as usize], 0);
        let func2 = heap.alloc_func_settled(6);
        assert_eq!(func2, func);
        assert_eq!(
            heap.hot_mirror[func2 as usize],
            HotMirror {
                shape: crate::shape::DICT,
                fid: 6,
                vals: 0
            }
        );
        let arr2 = heap.alloc_array_settled(vec![Value::int(1), Value::int(2)]);
        assert_eq!(arr2, arr);
        assert_eq!(heap.hot_mirror[arr2 as usize], HotMirror::CLEAR);
        let obj2 = heap.alloc_finalized(&plan, &vals, shape);
        assert_eq!(obj2, first);
        let HeapObj::Object(m) = heap.get(obj2) else {
            panic!("reused slot is not an object")
        };
        assert_eq!(
            heap.hot_mirror[obj2 as usize],
            HotMirror {
                shape: m.shape(),
                fid: FID_MIRROR_NONE,
                vals: m.vals.as_ptr() as u64
            }
        );
        assert_eq!(m.vals.as_slice(), &vals);
        // Born by growth at version 0, +1 at the sweep, +1 at the reuse.
        assert_eq!(heap.versions[obj2 as usize].get(), 2);
        // Every settled mirror equals what a re-read of the occupant yields.
        for idx in [obj2, arr2, func2, clo2] {
            let before = (
                heap.hot_mirror[idx as usize],
                heap.this_mirror[idx as usize],
                heap.upvals_mirror[idx as usize],
            );
            heap.refresh_mirror(idx);
            let after = (
                heap.hot_mirror[idx as usize],
                heap.this_mirror[idx as usize],
                heap.upvals_mirror[idx as usize],
            );
            assert_eq!(before, after, "slot {idx}");
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    fn object_slab_identity(heap: &Heap, idx: u32) -> (usize, usize) {
        let HeapObj::Object(map) = heap.get(idx) else {
            panic!("fixture slot is not an object")
        };
        let ValStore::Slab {
            base,
            owner_and_len,
        } = &map.vals
        else {
            panic!("finalized fixture did not use the slab")
        };
        (*base, *owner_and_len & !VAL_SLAB_OWNER_LEN_MASK)
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn slab_spills_return_once_to_the_exact_moved_heap_owner() {
        let (plan, vals, shape) = slab_fixture();
        let mut heaps = vec![Heap::new(), Heap::new()];
        let left_idx = heaps[0].alloc_finalized(&plan, &vals, shape);
        let right_idx = heaps[1].alloc_finalized(&plan, &vals, shape);
        let (left_base, left_owner) = object_slab_identity(&heaps[0], left_idx);
        let (right_base, right_owner) = object_slab_identity(&heaps[1], right_idx);
        assert_ne!(left_base, right_base);
        assert_ne!(
            left_owner, right_owner,
            "each Heap must own a distinct class"
        );

        // Move both Heaps after cells have captured their owner. The boxed
        // classes must remain stable while the outer Heap addresses change.
        heaps.swap(0, 1);
        assert_eq!(
            object_slab_identity(&heaps[1], left_idx),
            (left_base, left_owner)
        );
        assert_eq!(
            object_slab_identity(&heaps[0], right_idx),
            (right_base, right_owner)
        );
        assert_eq!(
            std::ptr::from_ref(&heaps[1].val_slab[0]).expose_provenance(),
            left_owner
        );
        assert_eq!(
            std::ptr::from_ref(&heaps[0].val_slab[0]).expose_provenance(),
            right_owner
        );

        // PUSH spills left and returns only left's cell. A second structural
        // transition is now Vec -> Vec and must not return it twice.
        let HeapObj::Object(left) = heaps[1].get_mut(left_idx) else {
            unreachable!()
        };
        assert!(left.set("extra", Value::int(5)));
        assert!(left.remove("b"));
        heaps[1].bump_version(left_idx);
        assert_eq!(heaps[1].val_slab[0].free, vec![left_base]);
        assert!(heaps[0].val_slab[0].free.is_empty());

        // The owning heap can immediately reuse that exact cell while the
        // spilled object remains live; REMOVE then returns it once again.
        let left_reuse = heaps[1].alloc_finalized(&plan, &vals, shape);
        assert_eq!(object_slab_identity(&heaps[1], left_reuse).0, left_base);
        assert!(heaps[1].val_slab[0].free.is_empty());
        let HeapObj::Object(left2) = heaps[1].get_mut(left_reuse) else {
            unreachable!()
        };
        assert_eq!(left2.remove_at(2), "c");
        left2.push_data("after-remove".into(), Value::int(6));
        heaps[1].bump_version(left_reuse);
        assert_eq!(heaps[1].val_slab[0].free, vec![left_base]);

        // Dropping/replacing already-spilled maps cannot enqueue the cell a
        // second time. The still-slab-backed right map returns only to right.
        heaps[1].replace(left_idx, HeapObj::Date(0.0));
        heaps[1].replace(left_reuse, HeapObj::Date(0.0));
        assert_eq!(heaps[1].val_slab[0].free, vec![left_base]);
        heaps[0].replace(right_idx, HeapObj::Date(0.0));
        assert_eq!(heaps[0].val_slab[0].free, vec![right_base]);
        assert_eq!(heaps[1].val_slab[0].free, vec![left_base]);

        let right_reuse = heaps[0].alloc_finalized(&plan, &vals, shape);
        assert_eq!(object_slab_identity(&heaps[0], right_reuse).0, right_base);
        heaps[0].replace(right_reuse, HeapObj::Date(0.0));
        assert_eq!(heaps[0].val_slab[0].free, vec![right_base]);
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn slab_capacity_classes_keep_five_and_six_field_cells_exact() {
        let expected = [
            (0, None),
            (1, Some((0, 4))),
            (4, Some((0, 4))),
            (5, Some((1, 5))),
            (6, Some((2, 6))),
            (7, Some((3, 8))),
            (8, Some((3, 8))),
            (9, Some((4, 16))),
            (16, Some((4, 16))),
            (17, Some((5, 24))),
            (24, Some((5, 24))),
            (25, Some((6, 32))),
            (32, Some((6, 32))),
            (33, None),
        ];
        for (count, want) in expected {
            let got = val_slab_class(count).map(|class| (class, val_slab_class_cap(class)));
            assert_eq!(got, want, "wrong value-slab class for {count} fields");
        }
        assert_eq!(Heap::new().val_slab.len(), VAL_SLAB_CLASS_COUNT);
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn exact_five_slot_slab_class_avoids_an_extra_chunk_at_the_boundary() {
        // 700 retained five-field cells fit in one five-slot chunk (3,500
        // Values), while even the six-slot class needs two chunks. This pins
        // the incremental resident-byte saving without involving allocator
        // metadata or the process working-set sampler.
        const CELLS: usize = 700;
        let class = val_slab_class(5).expect("five fields use the slab");
        let cap = val_slab_class_cap(class);
        assert_eq!(cap, 5);

        let mut compact = ValSlabClass::new();
        for _ in 0..CELLS {
            compact.alloc_cell(cap);
        }
        let mut former = ValSlabClass::new();
        for _ in 0..CELLS {
            former.alloc_cell(6);
        }

        assert_eq!(compact.chunks.len(), 1);
        assert_eq!(compact.cursor, CELLS * 5);
        assert_eq!(former.chunks.len(), 2);
        assert!(
            former.resident_bytes() - compact.resident_bytes()
                >= VAL_SLAB_CHUNK * std::mem::size_of::<Value>(),
            "the five-slot class must save at least one complete slab chunk"
        );
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn exact_five_slot_slab_class_bounds_sparse_mixed_arity_overhead() {
        // Separating five- and six-field cells can cost one extra chunk when
        // both classes are sparsely occupied. It cannot cost two: a five-slot
        // chunk holds at least as many cells as a six-slot chunk, and splitting
        // one ceiling into two adds at most one. Pin the concrete worst case,
        // including Vec capacity and the one extra fixed class record.
        let mut shared = ValSlabClass::new();
        shared.alloc_cell(6); // one five-field object in the former class
        shared.alloc_cell(6); // one six-field object in the former class

        let mut exact_five = ValSlabClass::new();
        exact_five.alloc_cell(5);
        let mut exact_six = ValSlabClass::new();
        exact_six.alloc_cell(6);

        assert_eq!(shared.chunks.len(), 1);
        assert_eq!(exact_five.chunks.len() + exact_six.chunks.len(), 2);
        let chunk_bytes = VAL_SLAB_CHUNK * std::mem::size_of::<Value>();
        let extra_resident = exact_five
            .resident_bytes()
            .saturating_add(exact_six.resident_bytes())
            .saturating_sub(shared.resident_bytes());
        let fixed_class_bytes = std::mem::size_of::<ValSlabClass>();
        assert!(extra_resident >= chunk_bytes);
        assert!(extra_resident <= chunk_bytes + fixed_class_bytes);
        assert!(fixed_class_bytes <= 64);
        eprintln!(
            "mixed 5/6 sparse overhead: {extra_resident} resident bytes + \
             {fixed_class_bytes} fixed bytes"
        );
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn slab_owner_tag_roundtrips_every_length_and_capacity_class() {
        let mut heap = Heap::new();
        let data = crate::shape::attr_bits(true, true, true, false);
        for len in 1..=32 {
            let plan = StaticKeyPlan::new((0..len).map(|i| format!("k{i}")).collect());
            let vals: Vec<Value> = (0..len).map(|i| Value::int(i as i32)).collect();
            let shape = plan.keys().iter().fold(crate::shape::EMPTY, |shape, key| {
                crate::shape::add(shape, key, data)
            });
            let class = val_slab_class(len).expect("covered length") as usize;
            let idx = heap.alloc_finalized(&plan, &vals, shape);
            let (base, owner) = object_slab_identity(&heap, idx);
            let HeapObj::Object(map) = heap.get(idx) else {
                unreachable!()
            };
            let ValStore::Slab { owner_and_len, .. } = &map.vals else {
                unreachable!()
            };
            assert_eq!(map.vals_len(), len);
            assert_eq!(owner_and_len & VAL_SLAB_OWNER_LEN_MASK, len);
            assert_eq!(
                owner,
                std::ptr::from_ref(&heap.val_slab[class]).expose_provenance()
            );

            let HeapObj::Object(map) = heap.get_mut(idx) else {
                unreachable!()
            };
            // An append fills the cell's free slots in place
            // (`ValStore::push`) and spills to the vector form once the cell
            // is full, which hands the cell back.
            for extra in len..val_slab_class_cap(class as u8) {
                map.push_data(format!("fill{extra}"), Value::int(extra as i32));
                assert!(matches!(map.vals, ValStore::Slab { .. }), "a cell with room fills in place");
            }
            map.push_data("spill".into(), Value::int(99));
            assert!(!matches!(map.vals, ValStore::Slab { .. }), "a full cell spills");
            heap.bump_version(idx);
            assert_eq!(heap.val_slab[class].free, vec![base]);
            heap.replace(idx, HeapObj::Date(0.0));
            heap.free_slot(idx);
            assert_eq!(heap.val_slab[class].free, vec![base]);
        }
        for (class, slab) in heap.val_slab.iter().enumerate() {
            assert_eq!(slab.chunks.len(), 1);
            assert_eq!(slab.cursor, val_slab_class_cap(class as u8));
            assert_eq!(slab.free.len(), 1);
        }
    }

    /// `delete_at` leaves holes every reader skips and `compact` drops them:
    /// a dictionary churned by sets, hole-leaving deletes, shifting removes
    /// and compactions, checked after every step against an ordered model.
    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn dictionary_holes_track_an_ordered_model() {
        let mut m = ObjMap::new();
        let mut model: Vec<(String, i32)> = Vec::new();
        let mut seed = 0x9E37_79B9u32;
        let mut rnd = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut saw_holes = false;
        for step in 0..6000i32 {
            let k = rnd(160);
            let key = match k % 11 {
                0 => (k * 7).to_string(),
                1 if k == 1 => "length".to_string(),
                _ => format!("k{k}"),
            };
            match rnd(20) {
                0..=8 => {
                    m.set(&key, Value::int(step));
                    match model.iter_mut().find(|(mk, _)| *mk == key) {
                        Some(e) => e.1 = step,
                        None => model.push((key.clone(), step)),
                    }
                }
                9..=16 => {
                    assert_eq!(m.delete_key(&key), model.iter().any(|(mk, _)| *mk == key));
                    model.retain(|(mk, _)| *mk != key);
                }
                17 | 18 => {
                    assert_eq!(m.remove(&key), model.iter().any(|(mk, _)| *mk == key));
                    model.retain(|(mk, _)| *mk != key);
                }
                _ => m.compact(),
            }
            saw_holes |= m.has_holes();
            assert_eq!(m.live_len(), model.len(), "step {step}");
            assert_eq!(m.slots().len(), model.len());
            let seen: Vec<(String, i32)> = m.iter().map(|(k, v, _)| (k.to_owned(), v.as_int())).collect();
            assert_eq!(seen, model, "step {step}");
            assert!(m.keys_iter().eq(model.iter().map(|(k, _)| k)));
            assert_eq!(m.attrs_iter().count(), model.len());
            for (i, (mk, mv)) in model.iter().enumerate() {
                let slot = m.pos(mk).expect("a model key is present");
                assert!(!m.is_hole(slot));
                assert_eq!(m.key_get(slot), Some(mk.as_str()));
                assert_eq!(m.val_at(slot), Value::int(*mv));
                if let Some(n) = canonical_array_index_key(mk) {
                    assert_eq!(m.element_pos(n as usize), Some(slot), "step {step} key {i}");
                }
            }
            for probe in [format!("k{}", rnd(160)), (rnd(160) * 7).to_string()] {
                let present = model.iter().any(|(mk, _)| *mk == probe);
                assert_eq!(m.pos(&probe).is_some(), present);
                if let Some(n) = canonical_array_index_key(&probe) {
                    assert_eq!(m.element_pos(n as usize).is_some(), present);
                }
            }
            for s in 0..m.slot_len() {
                assert_eq!(m.key_get(s).is_none(), m.is_hole(s));
            }
            assert_eq!(
                m.has_element_key(),
                model.iter().any(|(mk, _)| key_names_element(mk)),
                "step {step}"
            );
            if step % 997 == 0 {
                let c = m.clone();
                assert!(c.iter().map(|(k, v, _)| (k.to_owned(), v.as_int())).eq(model.iter().cloned()));
            }
        }
        assert!(saw_holes, "the churn never left a hole");
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn structural_churn_reuses_one_chunk_and_resident_bytes_plateau() {
        let (plan, vals, shape) = slab_fixture();
        let mut heap = Heap::new();
        let baseline = heap.audit_resident_bytes();

        // Sixteen whole slab chunks' worth of would-be leaked cells. Replacing
        // before free keeps the test's courier/object-pool side effects out of
        // the resident-byte signal; both push and remove spill paths run.
        for i in 0..(VAL_SLAB_CHUNK * 4) {
            let idx = heap.alloc_finalized(&plan, &vals, shape);
            let HeapObj::Object(map) = heap.get_mut(idx) else {
                unreachable!()
            };
            if i & 1 == 0 {
                map.push_data("extra".into(), Value::int(i as i32));
            } else {
                assert_eq!(map.remove_at(1), "b");
            }
            heap.bump_version(idx);
            heap.replace(idx, HeapObj::Date(0.0));
            heap.free_slot(idx);
        }

        let class = &heap.val_slab[0];
        assert_eq!(class.chunks.len(), 1, "spilled cells must be reused");
        assert_eq!(class.cursor, val_slab_class_cap(0));
        assert_eq!(class.free.len(), 1);
        let resident_growth = heap.audit_resident_bytes().saturating_sub(baseline);
        assert!(
            resident_growth < 4 * VAL_SLAB_CHUNK * std::mem::size_of::<Value>(),
            "structural churn retained {resident_growth} bytes instead of plateauing"
        );
    }

    #[test]
    fn planned_keys_advance_clone_and_materialize_independently() {
        let plan = StaticKeyPlan::new(vec!["a".into(), "1".into(), "tail".into()]);
        let mut original = ObjMap::with_static_key_plan_mode(plan, true);
        assert!(original.keys.is_planned());
        assert!(original.keys.is_empty());

        original.push_static_data("a", Value::int(1));
        let mut clone = original.clone();
        clone.push_static_data("1", Value::int(2));
        assert_eq!(original.keys.as_ref(), &["a".to_string()]);
        assert_eq!(clone.keys.as_ref(), &["a".to_string(), "1".to_string()]);
        assert_eq!(clone.element_pos(1), Some(1));
        assert!(clone.has_element_key());
        clone.verify_shape().expect("planned prefix shape");

        // A mismatch must not publish the unbuilt `tail`; it materializes only
        // the visible prefix and performs the ordinary append.
        clone.push_static_data("other", Value::int(3));
        assert!(!clone.keys.is_planned());
        assert_eq!(
            clone.keys.as_ref(),
            &["a".to_string(), "1".to_string(), "other".to_string()]
        );
        assert_eq!(clone.pos("tail"), None);
        clone.verify_shape().expect("materialized mismatch shape");

        // Structural deletion also materializes, preserves order/indexes, and
        // leaves the independently-cloned original prefix untouched.
        assert!(clone.remove("1"));
        assert_eq!(clone.keys.as_ref(), &["a".to_string(), "other".to_string()]);
        assert_eq!(original.keys.as_ref(), &["a".to_string()]);
        assert!(original.keys.is_planned());
    }

    #[test]
    fn static_key_plan_off_seam_is_the_owned_capacity_path() {
        let plan = StaticKeyPlan::new(vec!["a".into(), "b".into()]);
        let mut map = ObjMap::with_static_key_plan_mode(plan, false);
        assert!(!map.keys.is_planned());
        assert!(!map.planned_next_static_key("a"));
        map.push_static_data("a", Value::int(1));
        map.push_static_data("b", Value::int(2));
        assert_eq!(map.keys.as_ref(), &["a".to_string(), "b".to_string()]);
        map.verify_shape().expect("owned comparator shape");
    }

    #[test]
    fn planned_next_probe_is_pure_and_fails_closed_on_mutation_or_drift() {
        let plan = StaticKeyPlan::new(vec!["a".into(), "b".into()]);
        let mut map = ObjMap::with_static_key_plan_mode(plan.clone(), true);
        assert!(map.planned_next_static_key("a"));
        assert!(!map.planned_next_static_key("b"));
        assert!(
            map.keys.is_empty(),
            "the absence proof must not advance the plan"
        );

        map.push_static_data("a", Value::int(1));
        assert!(map.planned_next_static_key("b"));
        assert!(!map.planned_next_static_key("a"));

        // Even a non-structural overwrite routes later appends through the
        // defensive path once a planned object has been mutated.
        assert!(!map.set("a", Value::int(9)));
        assert!(!map.planned_next_static_key("b"));

        let mut vals_drift = ObjMap::with_static_key_plan_mode(plan.clone(), true);
        vals_drift.vals.push(Value::UNDEFINED);
        assert!(!vals_drift.planned_next_static_key("a"));

        let mut attrs_drift = ObjMap::with_static_key_plan_mode(plan, true);
        attrs_drift.push_attr(PropAttr::data());
        assert!(!attrs_drift.planned_next_static_key("a"));

        let invalid = StaticKeyPlan::new(vec!["a".into(), "a".into()]);
        let invalid = ObjMap::with_static_key_plan_mode(invalid, true);
        assert!(!invalid.planned_next_static_key("a"));
    }

    #[test]
    fn malformed_planned_appends_never_create_duplicate_slots() {
        let plan = StaticKeyPlan::new(vec!["a".into(), "b".into()]);
        let mut duplicate = ObjMap::with_static_key_plan_mode(plan.clone(), true);
        assert!(duplicate.planned_next_static_key("a"));
        duplicate.push_static_data("a", Value::int(1));
        assert!(!duplicate.planned_next_static_key("a"));
        assert!(duplicate.planned_next_static_key("b"));
        duplicate.push_static_data("a", Value::int(9));
        assert!(!duplicate.planned_next_static_key("b"));
        duplicate.push_static_data("b", Value::int(2));
        assert_eq!(duplicate.keys.as_ref(), &["a".to_string(), "b".to_string()]);
        assert_eq!(duplicate.vals_slice(), &[Value::int(9), Value::int(2)]);
        duplicate.verify_shape().expect("duplicate-safe shape");

        let mut reordered = ObjMap::with_static_key_plan_mode(plan, true);
        assert!(!reordered.planned_next_static_key("b"));
        reordered.push_static_data("b", Value::int(2));
        assert!(!reordered.planned_next_static_key("a"));
        reordered.push_static_data("a", Value::int(1));
        reordered.push_static_data("b", Value::int(7));
        assert_eq!(reordered.keys.as_ref(), &["b".to_string(), "a".to_string()]);
        assert_eq!(reordered.vals_slice(), &[Value::int(7), Value::int(1)]);
        reordered.verify_shape().expect("reorder-safe shape");
    }

    #[test]
    fn duplicate_and_oversize_plan_metadata_is_cached_invalid() {
        assert!(!StaticKeyPlan::new(vec!["a".into(), "a".into()]).runtime_valid());
        assert!(!StaticKeyPlan::new(vec!["x".into(); 257]).runtime_valid());
        assert!(StaticKeyPlan::new(vec!["a".into(), "b".into()]).runtime_valid());
    }

    // ── W19 M1: PropIndex layout differential ──
    //
    // The split (`tags`/`slots`) and interleaved (`Vec<(tag, slot)>`) layouts
    // must be observationally identical. A desync between the two parallel
    // arrays is a HIT ON THE WRONG SLOT — a silent wrong answer, not a crash —
    // so the assertion that matters is that both layouts agree on `find` for
    // every key after every structural change, not merely that neither panics.
    //
    // `with_capacity_kind` is the seam: the shipped constructor reads a
    // process-wide latch, so only this seam can drive both representations in
    // one process.

    /// xorshift64* — deterministic, no dev-dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Both layouts, driven through the same random add/remove sequence, must
    /// answer every lookup identically and stay structurally sound throughout.
    #[test]
    fn propindex_split_matches_interleaved() {
        for seed in 1u64..40 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut keys: Vec<String> = Vec::new();
            let mut inter = PropIndex::with_capacity_kind(32, false);
            let mut split = PropIndex::with_capacity_kind(32, true);
            let mut next_id = 0u32;

            for step in 0..600 {
                // Bias toward growth early so the table crosses several grow()
                // boundaries, then toward deletion so the backward-shift
                // deletion and the renumber sweep both run hot.
                let add = keys.is_empty() || (step < 200 && rng.below(4) != 0) || rng.below(2) == 0;
                if add {
                    // Key spellings that collide in the low tag bits, share
                    // prefixes, and vary in length.
                    let k = match rng.below(4) {
                        0 => format!("prop_{next_id}"),
                        1 => format!("k{}", next_id % 97),
                        2 => format!("{}", next_id),
                        _ => format!("aVeryLongPropertyName_{next_id}"),
                    };
                    next_id += 1;
                    if keys.iter().any(|e| *e == k) {
                        continue;
                    }
                    keys.push(k);
                    let slot = (keys.len() - 1) as u32;
                    assert!(inter.insert(&keys[slot as usize], slot));
                    assert!(split.insert(&keys[slot as usize], slot));
                } else {
                    let i = rng.below(keys.len());
                    let k = keys.remove(i);
                    let tag = prop_tag(&k);
                    inter.remove_slot(tag, i as u32, true);
                    split.remove_slot(tag, i as u32, true);
                }

                assert_eq!(
                    inter.len(),
                    keys.len(),
                    "seed {seed} step {step}: inter len"
                );
                assert_eq!(
                    split.len(),
                    keys.len(),
                    "seed {seed} step {step}: split len"
                );
                assert_eq!(
                    inter.cap(),
                    split.cap(),
                    "seed {seed} step {step}: capacity diverged"
                );
                inter.verify(&keys);
                split.verify(&keys);
                for (want, k) in keys.iter().enumerate() {
                    assert_eq!(inter.find(&keys, k), Some(want));
                    assert_eq!(split.find(&keys, k), Some(want));
                }
                for miss in ["", "nope", "prop_999999", "0", "__proto__"] {
                    assert_eq!(
                        inter.find(&keys, miss),
                        split.find(&keys, miss),
                        "seed {seed} step {step}: layouts disagree on absent key {miss:?}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "safe-sandbox")]
    #[test]
    fn safe_propindex_tree_ignores_precomputed_legacy_bucket_collisions() {
        // This 10k-key family shares the low eight bits of the former public
        // FNV/splitmix tag. Targeting all fourteen bits of its final 16k-bucket
        // table is the same offline operation at a higher trial count and made
        // construction quadratic. Exact-key B-tree ordering has no bucket for
        // either family to target.
        const COUNT: usize = 10_000;
        const MASK: u32 = 255;
        let mut keys = Vec::with_capacity(COUNT);
        let mut candidate = 0u64;
        while keys.len() < COUNT {
            let key = format!("attacker_{candidate:x}");
            if prop_tag(&key) & MASK == 0 {
                keys.push(key);
            }
            candidate += 1;
        }

        let index = PropIndex::build(&keys);
        assert!(matches!(&*index, PropIndex::HashTree { .. }));
        for (slot, key) in keys.iter().enumerate() {
            assert_eq!(index.find(&keys, key), Some(slot));
        }

        // ObjMap::clone clones the index verbatim and keeps all exact mappings.
        let cloned = index.clone();
        for (slot, key) in keys.iter().enumerate() {
            assert_eq!(cloned.find(&keys, key), Some(slot));
        }
    }

    /// Two keys sharing a seeded hash cannot be made without the seed, so
    /// this plants one: `prop_0`'s entry under `prop_1`'s hash.
    #[cfg(feature = "safe-sandbox")]
    #[test]
    fn safe_propindex_hash_tree_falls_back_to_strings_on_a_shared_hash() {
        let keys: Vec<String> = (0..20).map(|i| format!("prop_{i}")).collect();
        let mut planted = PropIndex::HashTree {
            entries: BTreeMap::new(),
        };
        if let PropIndex::HashTree { entries } = &mut planted {
            entries.insert(seeded_bytes_hash(keys[1].as_bytes()), 0);
        }
        // A hit on another key's entry is confirmed against the key itself.
        assert_eq!(planted.find(&keys, &keys[1]), None);
        // An insert that would share a hash reports it rather than record it.
        assert!(!planted.insert(&keys[1], 1));
        let rebuilt = PropIndex::collided(&keys);
        assert!(matches!(&*rebuilt, PropIndex::Tree { .. }));
        rebuilt.verify(&keys);

        // And the ordinary path never collides on honest keys.
        let built = PropIndex::build(&keys);
        assert!(matches!(&*built, PropIndex::HashTree { .. }));
        built.verify(&keys);
    }

    /// `remove_at` is `remove` with the slot pre-resolved (W19 M2 uses it to
    /// skip a second `pos()`). The two must leave byte-identical maps.
    #[test]
    fn objmap_remove_at_matches_remove() {
        for n in [3usize, 11, 12, 30, 60, 200] {
            for victim in [0usize, 1, n / 2, n - 1] {
                let mut a = ObjMap::new();
                let mut b = ObjMap::new();
                for i in 0..n {
                    a.set(&format!("prop_{i}"), Value::int(i as i32));
                    b.set(&format!("prop_{i}"), Value::int(i as i32));
                }
                let key = format!("prop_{victim}");
                let i = b.pos(&key).unwrap();
                assert!(a.remove(&key));
                b.remove_at(i);
                assert_eq!(a.keys, b.keys, "n={n} victim={victim}: keys diverged");
                assert_eq!(
                    a.vals_slice(),
                    b.vals_slice(),
                    "n={n} victim={victim}: vals diverged"
                );
                assert_map_consistent(&a);
                assert_map_consistent(&b);
                for j in 0..n {
                    let k = format!("prop_{j}");
                    assert_eq!(a.pos(&k), b.pos(&k), "n={n} victim={victim} key {k}");
                }
            }
        }
    }

    #[test]
    fn numeric_side_index_tracks_canonical_keys_and_shifted_slots() {
        assert_eq!(canonical_array_index_key("0"), Some(0));
        assert_eq!(canonical_array_index_key("4294967294"), Some(u32::MAX - 1));
        for named in ["", "00", "01", "-1", "1.0", "4294967295", "99999999999"] {
            assert_eq!(canonical_array_index_key(named), None, "{named:?}");
        }

        let mut m = ObjMap::new_side_table();
        m.set("named", Value::int(1));
        m.set("07", Value::int(2)); // named property, not index 7
        m.set("7", Value::int(3));
        m.set("123456", Value::int(4));
        assert_eq!(m.element_pos(7), m.pos("7"));
        assert_eq!(m.element_pos(123456), m.pos("123456"));
        assert_eq!(m.element_pos(8), None);

        // Removing a slot before both numeric entries shifts their authoritative
        // vector positions. Overwriting/descriptor changes leave positions fixed.
        assert!(m.remove("named"));
        assert_eq!(m.element_pos(7), m.pos("7"));
        assert_eq!(m.element_pos(123456), m.pos("123456"));
        m.set("7", Value::int(30));
        m.define("123456", Value::int(40), PropAttr::data());
        assert_eq!(m.vals[m.element_pos(7).unwrap()], Value::int(30));
        assert_eq!(m.vals[m.element_pos(123456).unwrap()], Value::int(40));
        assert!(m.remove("7"));
        assert_eq!(m.element_pos(7), None);
        assert_eq!(m.element_pos(123456), m.pos("123456"));
    }

    /// The SSE2 unit count against the per-byte formula, on buffers mixing
    /// ASCII, two- and three-byte scalars, astral pairs and lone surrogates,
    /// at lengths on and off its 16-byte blocks and 127-block batches.
    #[test]
    fn wtf8_units_counts_like_the_per_byte_formula() {
        let mut bytes = Vec::new();
        let mut x = 7u32;
        while bytes.len() < 40_000 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let cp = match (x >> 24) % 6 {
                0 | 1 => (x >> 8) % 0x80,
                2 => 0x80 + (x >> 8) % 0x780,
                3 => 0x800 + (x >> 8) % 0xD000,
                4 => 0x10000 + (x >> 8) % 0xF_0000,
                _ => 0xD800 + (x >> 8) % 0x800,
            };
            push_cp_raw(&mut bytes, cp);
        }
        let want = |b: &[u8]| -> usize {
            b.iter()
                .map(|&x| ((x & 0xC0) != 0x80) as usize + (x >= 0xF0) as usize)
                .sum()
        };
        for len in (0..64).chain([127 * 16 - 1, 127 * 16, 127 * 16 + 1, 254 * 16 + 7, 40_000]) {
            let b = &bytes[..len.min(bytes.len())];
            assert_eq!(wtf8_units(b), want(b), "len {len}");
            assert_eq!(wtf8_units(&b[b.len().min(3)..]), want(&b[b.len().min(3)..]), "offset len {len}");
        }
        assert_eq!(wtf8_units(&[0xFF; 5000]), 10_000);
    }

    /// Random positions in a long non-ASCII string with astral pairs, which
    /// make the seek marks, against a plain walk of its code points: the
    /// unit there and the byte bounds of its scalar. Again after an append
    /// (the marks stay and cover the old part only) and after a surrogate
    /// seam merge (which drops them).
    #[test]
    fn seek_marks_answer_random_positions_like_a_walk() {
        fn check(js: &JsStr, salt: u32) {
            let bytes = js.as_bytes();
            let mut want: Vec<(u16, (usize, usize))> = Vec::new();
            let mut bi = 0;
            while bi < bytes.len() {
                let (cp, blen) = wtf8_decode(bytes, bi);
                if cp > 0xFFFF {
                    let v = cp - 0x10000;
                    want.push(((0xD800 + (v >> 10)) as u16, (bi, bi)));
                    want.push(((0xDC00 + (v & 0x3FF)) as u16, (bi, bi + blen)));
                } else {
                    want.push((cp as u16, (bi, bi)));
                }
                bi += blen;
            }
            assert_eq!(want.len(), js.units());
            let mut x = 12345u32 ^ salt;
            for _ in 0..4000 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let i = (x >> 8) as usize % want.len();
                assert_eq!(js.unit_at(i), Some(want[i].0), "unit {i}");
                assert_eq!(js.unit_byte_bounds(i), want[i].1, "bounds {i}");
            }
            assert_eq!(js.unit_byte_bounds(want.len()), (bytes.len(), bytes.len()));
        }
        let mut s = String::new();
        for i in 0..12_000u32 {
            s.push(match i % 7 {
                0 => '\u{1F600}',
                1 | 2 => '\u{E9}',
                3 => '\u{65E5}',
                _ => char::from(b'a' + (i % 26) as u8),
            });
        }
        let mut js = JsStr::new(s);
        check(&js, 1);
        assert!(js.marks.get().is_some(), "random access far from every anchor made the marks");
        js.push_str("tail \u{FC} \u{1F600} and more text past the marks");
        assert!(js.marks.get().is_some(), "a well-formed append keeps them");
        check(&js, 2);
        js.push_wtf8(&[0xED, 0xA0, 0xBD]);
        assert!(js.marks.get().is_none(), "a lone-surrogate append drops them");
        js.push_wtf8(&[0xED, 0xB8, 0x80]);
        assert!(js.as_bytes().ends_with("\u{1F600}".as_bytes()), "the halves merged");
        check(&js, 3);
    }

    /// The SSE2 sweep and its scalar tail against the plain predicate, over
    /// lengths that are and are not multiples of its 8-entry chunk, with free
    /// buckets (`PROP_EMPTY`) mixed in.
    #[test]
    fn renumber_above_decrements_exactly_the_occupied_slots_above() {
        for len in [0usize, 1, 7, 8, 9, 31, 32, 33, 4096] {
            let mut slots: Vec<u32> = (0..len as u32)
                .map(|i| if i % 5 == 3 { PROP_EMPTY } else { (i * 7919) % 5000 })
                .collect();
            for pivot in [0u32, 1, 2500, 4999, 5000] {
                let want: Vec<u32> = slots
                    .iter()
                    .map(|&v| if v != PROP_EMPTY && v > pivot { v - 1 } else { v })
                    .collect();
                renumber_above(&mut slots, pivot);
                assert_eq!(slots, want, "len {len} pivot {pivot}");
            }
        }
    }

    /// NumIndex against a reference map through growth, replacement and
    /// backward-shift removal, on keys that share their low bits.
    #[test]
    fn num_index_matches_a_reference_map() {
        let mut ix = NumIndex::new();
        let mut want = std::collections::HashMap::new();
        let keys: Vec<u32> = (0..3000u32)
            .map(|i| if i % 3 == 0 { i * 1024 } else { i.wrapping_mul(2_654_435_761) >> 1 })
            .collect();
        for (slot, &k) in keys.iter().enumerate() {
            ix.insert(k, slot as u32);
            want.insert(k, slot as u32);
        }
        ix.insert(keys[10], 99_999);
        want.insert(keys[10], 99_999);
        for &k in keys.iter().step_by(4) {
            ix.remove(k);
            want.remove(&k);
        }
        ix.remove(7); // absent
        assert_eq!(ix.len, want.len());
        for &k in &keys {
            assert_eq!(ix.get(k), want.get(&k).copied(), "key {k}");
        }
        assert_eq!(ix.get(u32::MAX - 1), None);
    }

    /// A dictionary with integer-like keys stays consistent through deletes
    /// of both kinds of key in a scattered order: every survivor is found at
    /// its position by name and by index.
    #[test]
    fn deletes_from_a_mixed_dictionary_keep_both_indexes() {
        let mut m = ObjMap::new();
        let keys: Vec<String> = (0..2100u32)
            .map(|i| if i % 7 < 2 { (100_000 + i * 13).to_string() } else { format!("key_{i}") })
            .collect();
        for (i, k) in keys.iter().enumerate() {
            m.set(k, Value::int(i as i32));
        }
        let mut live = vec![true; keys.len()];
        for step in (0..keys.len()).step_by(2) {
            let i = (step * 1031) % keys.len();
            assert!(m.remove(&keys[i]));
            live[i] = false;
        }
        for (i, k) in keys.iter().enumerate() {
            let pos = m.pos(k);
            assert_eq!(pos.is_some(), live[i], "{k}");
            if let Some(p) = pos {
                assert_eq!(m.vals[p], Value::int(i as i32), "{k}");
                assert_eq!(&m.keys[p], k);
            }
            if let Some(n) = canonical_array_index_key(k) {
                assert_eq!(m.element_pos(n as usize), pos, "{k}");
            }
        }
    }

    /// The renumber sweep after a delete must leave EVERY surviving key
    /// addressable at its new slot, at each capacity the row's objects pass
    /// through (the index is built at 12 keys and grows at 3/4 load: 32 -> 64 at
    /// 24 -> 128 at 48). Deleting front-first maximises the shift distance.
    #[test]
    fn objmap_delete_rebuild_cycle_keeps_every_key_addressable() {
        for n in [12usize, 24, 48, 60, 130, 400] {
            let mut m = ObjMap::new();
            for i in 0..n {
                m.set(&format!("prop_{i}"), Value::int(i as i32));
            }
            // Delete every other key front-first, then re-add them.
            for i in (0..n).step_by(2) {
                assert!(
                    m.remove(&format!("prop_{i}")),
                    "n={n}: prop_{i} not removed"
                );
                assert_map_consistent(&m);
            }
            for i in (0..n).step_by(2) {
                m.set(&format!("prop_{i}"), Value::int((i * 2) as i32));
            }
            assert_map_consistent(&m);
            assert_eq!(m.keys.len(), n, "n={n}: key count after rebuild");
            for i in 0..n {
                let want = if i % 2 == 0 { (i * 2) as i32 } else { i as i32 };
                assert_eq!(
                    m.get(&format!("prop_{i}")),
                    Some(Value::int(want)),
                    "n={n}: prop_{i} wrong after delete/rebuild"
                );
            }
        }
    }

    /// Every key the map claims to hold must be found by `pos()` at the slot
    /// that actually stores it, and absent keys must miss — checked through
    /// whatever lookup mode (index or linear) the map is currently in.
    fn assert_map_consistent(m: &ObjMap) {
        for (i, k) in m.keys.iter().enumerate() {
            assert_eq!(m.pos(k), Some(i), "key {k:?} not found at its slot");
        }
        assert_eq!(m.pos("missing-key-never-inserted"), None);
        assert_shape_agrees(m);
        assert_element_key_bit_agrees(m);
    }

    /// `has_element_key` is a cached summary of `keys`, and every dense-array
    /// fast path trusts it to be exact in the FALSE direction — a stale `false`
    /// licenses an in-place `items[i]` read/write past a defineProperty'd index
    /// override. Recompute it from scratch and compare.
    fn assert_element_key_bit_agrees(m: &ObjMap) {
        assert_eq!(
            m.has_element_key,
            m.keys.iter().any(|k| key_names_element(k)),
            "has_element_key disagrees with the key vector {:?}",
            m.keys
        );
    }

    /// THE invariant the whole hidden-class landing rests on: when a map claims
    /// a shape, that shape's key -> slot mapping must be exactly the map's own.
    ///
    /// This is what makes a shape-keyed cache guard sound. A guard matches on the
    /// shape id alone and then reads the slot it recorded at fill time, so a
    /// shape that disagreed with its object by even one position would read the
    /// wrong property and return a plausible wrong answer — the failure mode this
    /// engine has been bitten by twice.
    fn assert_shape_agrees(m: &ObjMap) {
        if !m.shape_guardable() {
            return; // dictionary mode promises nothing, and is never guarded on
        }
        assert_eq!(
            crate::shape::len(m.shape()) as usize,
            m.keys.len(),
            "shape length disagrees with the key vector"
        );
        for (i, k) in m.keys.iter().enumerate() {
            assert_eq!(
                crate::shape::slot_of(m.shape(), k),
                Some(i as u32),
                "shape puts {k:?} at a different slot than the map does"
            );
        }
    }

    /// `verify_shape` must catch the thing `assert_shape_agrees` cannot see.
    ///
    /// That helper checks key -> slot agreement, which is what a shape-keyed
    /// guard needs to read the RIGHT slot. It says nothing about descriptor
    /// bits — and those are part of a shape's identity, deliberately, because
    /// two objects whose `x` differs in enumerability do not have interchangeable
    /// layouts for a descriptor read. A raw `attrs[i] = a` therefore leaves an
    /// object claiming a shape that lies about it while every key still lands in
    /// the right place.
    ///
    /// That write existed: `eval_prog.rs` did it on `globalThis` while hoisting a
    /// redeclared `var`. It was harmless only because `ic_obj_ok` bans
    /// `global_this` from every cache — an accident of exclusion, not an
    /// invariant, and not one a native shape guard could rely on.
    #[test]
    fn a_raw_attribute_write_is_caught_by_verify_shape() {
        let mut m = ObjMap::new();
        m.set("a", Value::num(1.0));
        m.set("b", Value::num(2.0));
        assert!(m.shape_guardable());
        assert!(m.verify_shape().is_ok());

        // Every key is still at its own slot, so the key/slot check passes...
        m.attr_mut(1).enumerable = false;
        assert_shape_agrees(&m);
        // ...and the shape is now lying about slot 1's descriptor.
        let why = m
            .verify_shape()
            .expect_err("a changed attr bit must be caught");
        assert!(why.contains("attr bits"), "unexpected reason: {why}");
        assert!(why.contains("slot 1"), "reason should name the slot: {why}");
    }

    /// The same change through `set_attr_at` is sound: it drops the object to
    /// DICT, which is the honest answer — "this layout is no longer describable
    /// by a sequence of appends" — and `shape_guardable()` then refuses it.
    #[test]
    fn set_attr_at_drops_to_dict_instead_of_lying() {
        let mut m = ObjMap::new();
        m.set("a", Value::num(1.0));
        m.set("b", Value::num(2.0));
        let before = m.shape();

        let mut a = m.attr_at(1);
        a.enumerable = false;
        m.set_attr_at(1, a);

        assert_ne!(m.shape(), before);
        assert!(!m.shape_guardable(), "a descriptor change must leave DICT");
        assert!(
            m.verify_shape().is_ok(),
            "DICT claims nothing, so it cannot lie"
        );
    }

    /// A descriptor change that changes NOTHING must not cost the shape: writing
    /// back identical bits keeps the object guardable.
    #[test]
    fn rewriting_identical_attributes_keeps_the_shape() {
        let mut m = ObjMap::new();
        m.set("a", Value::num(1.0));
        let before = m.shape();
        let a = m.attr_at(0);
        m.set_attr_at(0, a);
        assert_eq!(m.shape(), before);
        assert!(m.shape_guardable());
        assert!(m.verify_shape().is_ok());
    }

    /// A value store is shape-NEUTRAL by definition — same keys, same descriptor
    /// bits, no reallocation. This is why the other 19 raw in-slot writes in the
    /// tree are not a hazard and were left alone.
    #[test]
    fn a_value_store_does_not_touch_the_shape() {
        let mut m = ObjMap::new();
        m.set("a", Value::num(1.0));
        m.set("b", Value::num(2.0));
        let before = m.shape();
        m.set_val_at(0, Value::num(99.0));
        assert_eq!(m.shape(), before);
        assert!(m.verify_shape().is_ok());
        assert_eq!(m.val_at(0).as_f64(), 99.0);
    }

    /// `seal` and `freeze` change every property's descriptor at once, so they
    /// must leave a shape that claims the NEW bits, never the old ones: the
    /// shape of an object defined with those bits from the start. A map that
    /// was DICT, or is past the rebuild bound, stays DICT.
    #[test]
    fn seal_and_freeze_leave_a_shape_that_cannot_lie() {
        for op in [0u8, 1] {
            let mut m = ObjMap::new();
            m.set("a", Value::num(1.0));
            m.set("b", Value::num(2.0));
            let open = m.shape();
            if op == 0 {
                m.seal();
            } else {
                m.freeze();
            }
            assert!(m.shape_guardable());
            assert_ne!(m.shape(), open);
            assert!(m.verify_shape().is_ok());
            let attr = PropAttr {
                writable: op == 0,
                enumerable: true,
                configurable: false,
                accessor: false,
                setter: Value::UNDEFINED,
            };
            let mut direct = ObjMap::new();
            direct.define("a", Value::num(1.0), attr);
            direct.define("b", Value::num(2.0), attr);
            assert_eq!(m.shape(), direct.shape());

            let mut churned = ObjMap::new();
            churned.set("a", Value::num(1.0));
            churned.set("b", Value::num(2.0));
            churned.remove("a");
            let mut big = ObjMap::new();
            for i in 0..SHAPE_REBUILD_MAX + 1 {
                big.set(&format!("k{i}"), Value::num(i as f64));
            }
            for map in [&mut churned, &mut big] {
                if op == 0 {
                    map.seal();
                } else {
                    map.freeze();
                }
                assert!(!map.shape_guardable());
            }
        }
    }

    #[test]
    fn objects_built_the_same_way_share_a_shape() {
        // The premise: a guard on the shape of one of these matches all of them.
        let mk = || {
            let mut m = ObjMap::new();
            m.set("alpha", Value::num(1.0));
            m.set("beta", Value::num(2.0));
            m.set("gamma", Value::num(3.0));
            m
        };
        let (a, b) = (mk(), mk());
        assert!(a.shape_guardable());
        assert_eq!(a.shape(), b.shape());
        assert_map_consistent(&a);

        // Different ORDER is a different layout, so it must not share.
        let mut c = ObjMap::new();
        c.set("beta", Value::num(2.0));
        c.set("alpha", Value::num(1.0));
        assert_ne!(a.shape(), c.shape());
    }

    #[test]
    fn layout_changing_operations_drop_to_dictionary() {
        // Each of these makes the object's layout undescribable as a sequence of
        // appends, and each must therefore stop being guardable — a stale guard
        // here is a wrong-value read, not a slow one.
        let base = || {
            let mut m = ObjMap::new();
            m.set("a", Value::num(1.0));
            m.set("b", Value::num(2.0));
            m
        };

        let mut deleted = base();
        deleted.remove("a");
        assert!(!deleted.shape_guardable(), "delete shifts later slots");

        // Seal and freeze rewrite every attr: they leave the shape of the new
        // bits (see `seal_and_freeze_leave_a_shape_that_cannot_lie`), never
        // the old one.
        let mut resealed = base();
        resealed.seal();
        assert_ne!(resealed.shape(), base().shape(), "seal rewrites every attr");
        assert!(resealed.verify_shape().is_ok());

        let mut frozen = base();
        frozen.freeze();
        assert_ne!(frozen.shape(), base().shape(), "freeze rewrites every attr");
        assert!(frozen.verify_shape().is_ok());

        let mut redefined = base();
        redefined.define(
            "a",
            Value::num(9.0),
            PropAttr {
                writable: false,
                enumerable: true,
                configurable: true,
                accessor: false,
                setter: Value::UNDEFINED,
            },
        );
        assert!(!redefined.shape_guardable(), "attrs changed mid-sequence");

        // But re-stating the SAME attributes is not a layout change, and a plain
        // value overwrite certainly is not.
        let mut same = base();
        let sh = same.shape();
        same.define("a", Value::num(9.0), PropAttr::data());
        assert_eq!(same.shape(), sh, "identical attrs must not cost the shape");
        same.set("a", Value::num(10.0));
        assert_eq!(same.shape(), sh, "a value overwrite is not a layout change");
        assert_map_consistent(&same);
    }

    #[test]
    fn shape_survives_the_index_threshold_and_a_clone() {
        // Crossing PROP_INDEX_THRESHOLD changes the LOOKUP mode, not the layout.
        let mut m = ObjMap::new();
        for i in 0..(PROP_INDEX_THRESHOLD + 8) {
            m.set(&format!("k{i}"), Value::num(i as f64));
        }
        assert_map_consistent(&m);
        let c = m.clone();
        assert_eq!(
            c.shape(),
            m.shape(),
            "a clone has identical keys at identical slots"
        );
        assert_map_consistent(&c);
    }

    #[test]
    fn prop_index_survives_removals_in_every_order() {
        // 200 keys force a dense, collision-bearing table; three removal
        // orders exercise backward-shift across fresh holes (front-to-back),
        // shrinking tails (back-to-front), and scattered chains (stride).
        let n = 200usize;
        for order in 0..3 {
            let mut m = ObjMap::new();
            for i in 0..n {
                m.set(&format!("key_{i}"), Value::num(i as f64));
            }
            assert_map_consistent(&m);
            let victims: Vec<usize> = match order {
                0 => (0..n).collect(),
                1 => (0..n).rev().collect(),
                _ => (0..n).map(|i| (i * 7) % n).collect(),
            };
            for (removed, v) in victims.iter().enumerate() {
                assert!(m.remove(&format!("key_{v}")));
                assert!(!m.remove(&format!("key_{v}")), "double remove succeeded");
                assert_map_consistent(&m);
                assert_eq!(m.keys.len(), n - removed - 1);
            }
        }
    }

    #[test]
    fn prop_index_remove_then_readd_keeps_lookups_exact() {
        // The dictionary-churn shape: build past the threshold, delete every
        // other key, re-add them, and verify values land where pos() says.
        let mut m = ObjMap::new();
        for i in 0..60 {
            m.set(&format!("prop_{i}"), Value::num(i as f64));
        }
        for i in (0..60).step_by(2) {
            assert!(m.remove(&format!("prop_{i}")));
        }
        assert_map_consistent(&m);
        for i in (0..60).step_by(2) {
            m.set(&format!("prop_{i}"), Value::num((i * 100) as f64));
        }
        assert_map_consistent(&m);
        for i in 0..60 {
            let want = if i % 2 == 0 {
                (i * 100) as f64
            } else {
                i as f64
            };
            let got = m.get(&format!("prop_{i}")).expect("key vanished");
            assert_eq!(got.as_f64(), want, "prop_{i} wrong value");
        }
    }

    #[test]
    fn prop_index_drops_at_half_threshold_and_rebuilds() {
        let mut m = ObjMap::new();
        for i in 0..PROP_INDEX_THRESHOLD {
            m.set(&format!("k{i}"), Value::num(i as f64));
        }
        // Shrink through the hysteresis band down to empty; lookups must stay
        // exact across the index-drop boundary (THRESHOLD/2) and below.
        for i in (0..PROP_INDEX_THRESHOLD).rev() {
            assert!(m.remove(&format!("k{i}")));
            assert_map_consistent(&m);
        }
        assert_eq!(m.keys.len(), 0);
        // And grow straight back through the build boundary.
        for i in 0..PROP_INDEX_THRESHOLD + 4 {
            m.set(&format!("k{i}"), Value::num(i as f64));
            assert_map_consistent(&m);
        }
    }

    /// The stage-1 minor sweep's free invariants, pinned at the unit level:
    /// only UNMARKED YOUNG slots are freed; each freed slot's version is
    /// bumped (a stale inline cache for the dead occupant must miss on
    /// reuse); freed slots land on the free list and `alloc` hands them back
    /// out — re-entering the (cleared, capacity-kept) young log.
    #[test]
    fn a_minor_sweep_frees_unmarked_young_bumps_versions_and_recycles() {
        let mut h = Heap::new();
        h.set_nursery(true); // hold even in a suite run under ZIPP_NO_NURSERY=1
        let a = h.alloc(HeapObj::Str(JsStr::new("aa".into())));
        let b = h.alloc(HeapObj::Str(JsStr::new("bb".into())));
        let c = h.alloc(HeapObj::Str(JsStr::new("cc".into())));
        assert_eq!(h.young_log(), &[a, b, c]);
        let (va, vb, vc) = (h.version_of(a), h.version_of(b), h.version_of(c));

        // Mark everything except `b` (the pinned interned prefix included,
        // exactly as the collector's root pass would).
        let mut marks = vec![true; h.len()];
        marks[b as usize] = false;
        let free_before = h.free_indices().len();
        let swept = h.sweep_young(&marks);
        let freed = &h.free_indices()[free_before..];
        assert_eq!(
            (swept, freed),
            (1, &[b][..]),
            "only the unmarked young slot"
        );
        assert_eq!(h.free_indices(), &[b], "the freed slot is on the free list");
        assert_eq!(
            h.version_of(b),
            vb.wrapping_add(1),
            "free must bump the version"
        );
        assert_eq!(h.version_of(a), va, "a marked slot's version is untouched");
        assert_eq!(h.version_of(c), vc, "a marked slot's version is untouched");
        assert!(h.young_log().is_empty(), "survivors age out of the log");

        // Reuse: the recycled slot comes back from the free list, bumps the
        // version AGAIN, and is young in the new epoch.
        let d = h.alloc(HeapObj::Str(JsStr::new("dd".into())));
        assert_eq!(d, b, "the minor's freed slot is reused first");
        assert_eq!(h.version_of(d), vb.wrapping_add(2));
        assert_eq!(h.young_log(), &[d]);
        assert!(h.free_indices().is_empty());
    }

    /// The collector derives a minor's prune set from the free-list suffix
    /// appended by `sweep_young`. Pin both halves of that contract: an older
    /// free prefix is stable, while mixed live/dead young slots append exactly
    /// the dead slots in young-log order. Until the caller restores them, the
    /// same slots are exactly the false entries in the minor mark vector.
    #[test]
    fn a_minor_sweep_appends_an_exact_ordered_free_suffix() {
        let mut h = Heap::new();
        h.set_nursery(true);

        // Age one slot out of the young log, then make it an existing free-list
        // entry after constructing the next epoch. No allocation occurs after
        // this point, matching `gc_minor`'s capture-to-prune window.
        let prefix = h.alloc(HeapObj::Str(JsStr::new("prefix".into())));
        let promote = vec![true; h.len()];
        h.sweep_young(&promote);
        let live_a = h.alloc(HeapObj::Str(JsStr::new("live-a".into())));
        let dead_a = h.alloc(HeapObj::Str(JsStr::new("dead-a".into())));
        let live_b = h.alloc(HeapObj::Str(JsStr::new("live-b".into())));
        let dead_b = h.alloc(HeapObj::Str(JsStr::new("dead-b".into())));
        assert_eq!(h.young_log(), &[live_a, dead_a, live_b, dead_b]);
        h.free_slot(prefix);
        assert_eq!(h.free_indices(), &[prefix]);

        let mut marks = vec![true; h.len()];
        marks[dead_a as usize] = false;
        marks[dead_b as usize] = false;
        let free_before = h.free_indices().len();
        let swept = h.sweep_young(&marks);

        assert_eq!(swept, 2);
        assert_eq!(&h.free_indices()[..free_before], &[prefix]);
        assert_eq!(
            &h.free_indices()[free_before..],
            &[dead_a, dead_b],
            "the new suffix is exactly the dead young set, in sweep order"
        );
        let false_slots: Vec<u32> = marks
            .iter()
            .enumerate()
            .filter_map(|(i, &marked)| (!marked).then_some(i as u32))
            .collect();
        assert_eq!(false_slots, h.free_indices()[free_before..]);

        // This is the cache-restoration step `gc_minor` performs only after
        // every side table has consumed the false bits.
        for &i in &h.free_indices()[free_before..] {
            marks[i as usize] = true;
        }
        assert!(marks.iter().all(|&marked| marked));
    }

    /// The stage-3 barrier state machine, pinned at the unit level: only an
    /// OLD-CLEAN holder with a YOUNG heap value enters the remembered set;
    /// the DIRTY state dedups repeat stores; a minor's `remset_reset` returns
    /// holders to clean so the next epoch's first store re-remembers them.
    #[test]
    fn a_write_barrier_remembers_old_holders_of_young_values_exactly_once() {
        // W10 (B123): the value-tested form is VALUE-GRAIN — it records the
        // young VALUE (vremset, GEN_VLOG-deduped) and leaves the holder
        // clean; the value-BLIND card form still dirties the holder.
        let mut h = Heap::new();
        h.set_nursery(true); // hold even in a suite run under ZIPP_NO_NURSERY=1
        let holder = h.alloc_cell(Value::UNDEFINED);
        // Promote: survive a "collection" (everything marked).
        let marks = vec![true; h.len()];
        let free_before = h.free_indices().len();
        h.sweep_young(&marks);
        assert!(h.free_indices()[free_before..].is_empty());

        let young = h.alloc(HeapObj::Str(JsStr::new("yy".into())));
        // young holder / young value: no record either way.
        h.write_barrier_val(young, Value::heap(young));
        assert_eq!(h.value_remset(), &[] as &[u32]);
        assert_eq!(h.dirty_for_trace(), Vec::<u32>::new());
        // old holder / non-heap value: nothing.
        h.write_barrier_val(holder, Value::int(7));
        assert_eq!(h.value_remset(), &[] as &[u32]);
        // old holder / OLD value (the interned prefix is old): nothing.
        h.write_barrier_val(holder, Value::heap(INTERN_EMPTY));
        assert_eq!(h.value_remset(), &[] as &[u32]);
        // old holder / young value: the VALUE is recorded — exactly once
        // across repeats (GEN_VLOG dedup), and the holder stays CLEAN.
        h.write_barrier_val(holder, Value::heap(young));
        h.write_barrier_val(holder, Value::heap(young));
        assert_eq!(h.value_remset(), &[young]);
        assert_eq!(h.dirty_for_trace(), Vec::<u32>::new());
        // The card form still dirties the holder (holder-grain).
        h.write_barrier(holder);
        assert_eq!(h.dirty_for_trace(), vec![holder]);
        // A DIRTY holder's further value stores are skipped (its full
        // re-trace covers them) — no new value records for a fresh young.
        let young1b = h.alloc(HeapObj::Str(JsStr::new("y2".into())));
        h.write_barrier_val(holder, Value::heap(young1b));
        assert_eq!(h.value_remset(), &[young]);

        // End of minor: both sets reset; the next epoch records afresh.
        let marks = vec![true; h.len()];
        h.sweep_young(&marks);
        h.remset_reset();
        h.vremset_reset();
        assert_eq!(h.dirty_for_trace(), Vec::<u32>::new());
        assert_eq!(h.value_remset(), &[] as &[u32]);
        let young2 = h.alloc(HeapObj::Str(JsStr::new("zz".into())));
        h.write_barrier_val(holder, Value::heap(young2));
        assert_eq!(h.value_remset(), &[young2]);

        // Stale-VLOG-after-major regression: run the major-side reset (gen
        // wholesale rewrite must strip GEN_VLOG), then a NEW young occupant
        // of the same slot must be recordable again.
        h.note_gc_done(h.len());
        assert_eq!(h.value_remset(), &[] as &[u32]);
        let young3 = h.alloc(HeapObj::Str(JsStr::new("ww".into())));
        h.write_barrier_val(holder, Value::heap(young3));
        assert_eq!(h.value_remset(), &[young3]);
    }

    /// Persistent scan roots (call-free JIT store targets): registered once,
    /// surviving `remset_reset`, deduped against the remembered set only by
    /// harmless double-tracing, and self-expiring when the slot is recycled.
    #[test]
    fn a_scan_root_persists_across_minors_and_expires_with_its_slot() {
        let mut h = Heap::new();
        h.set_nursery(true);
        let holder = h.alloc_cell(Value::UNDEFINED);
        h.register_scan_root(holder);
        h.register_scan_root(holder); // sticky bit dedups
        assert_eq!(h.dirty_for_trace(), vec![holder]);
        h.remset_reset();
        assert_eq!(h.dirty_for_trace(), vec![holder], "scan roots persist");

        // Free the slot (as a sweep would) and let alloc recycle it: the
        // recycled occupant must NOT inherit the registration.
        h.free_slot(holder);
        let reused = h.alloc(HeapObj::Str(JsStr::new("rr".into())));
        assert_eq!(reused, holder, "the freed slot is reused first");
        assert_eq!(
            h.dirty_for_trace(),
            Vec::<u32>::new(),
            "registration expired"
        );
    }

    /// The stage-3 schedule: a minor that leaves the heap at/above the
    /// pre-nursery collection point (`major_at`) latches the next collection
    /// into a major; one that reclaims below it keeps minoring.
    #[test]
    fn a_minor_that_cannot_shrink_the_heap_latches_a_major() {
        let mut h = Heap::new();
        h.set_nursery(true);
        assert!(h.minor_due(false), "fresh heap: minors first");
        // Post-minor occupancy below major_at: keep minoring.
        h.note_minor_done(1000);
        assert!(h.minor_due(false));
        // Post-minor occupancy at/above major_at (the historical collectable
        // boundary plus the permanent pad2 prefix — no major has run yet):
        // the young sweep failed to shrink the heap, so the next collection
        // must be a major.
        h.note_minor_done(GC_MIN_THRESHOLD + INTERN_PREFIX_EXTRA as usize);
        assert!(!h.minor_due(false));
        // The major resets the anchor from its TRUE live count.
        h.note_gc_done(2000);
        assert!(h.minor_due(false));
    }

    #[test]
    fn nursery_max_minors_override_accepts_only_bounded_positive_decimals() {
        assert_eq!(parse_nursery_max_minors("1"), Some(1));
        assert_eq!(parse_nursery_max_minors("64"), Some(64));
        assert_eq!(
            parse_nursery_max_minors(&NURSERY_MAX_MINORS_LIMIT.to_string()),
            Some(NURSERY_MAX_MINORS_LIMIT)
        );
        for invalid in [
            "",
            "0",
            "-1",
            "1.5",
            " 64 ",
            "not-a-number",
            "4097",
            "4294967295",
            "4294967296",
        ] {
            assert_eq!(
                parse_nursery_max_minors(invalid),
                None,
                "unexpectedly accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn nursery_backstop_uses_its_latched_cap_and_stress_stays_denser() {
        let mut h = Heap::new();
        h.set_nursery(true);
        h.nursery_max_minors = 2;
        assert!(h.minor_due(false));
        h.note_minor_done(0);
        assert!(h.minor_due(false));
        h.note_minor_done(0);
        assert!(
            !h.minor_due(false),
            "the configured backstop must force a major"
        );

        h.note_gc_done(0);
        h.nursery_max_minors = NURSERY_MAX_MINORS_LIMIT;
        for _ in 0..NURSERY_STRESS_MINORS {
            assert!(h.minor_due(true));
            h.note_minor_done(0);
        }
        assert!(
            !h.minor_due(true),
            "GC stress must retain its fixed three-minor cadence"
        );
    }

    #[test]
    fn default_backstop_streak_scales_with_the_heap_a_major_found() {
        let mut h = Heap::new();
        h.set_nursery(true);
        h.nursery_max_minors = NURSERY_MAX_MINORS_DEFAULT;
        h.young_budget = 16_384;
        h.live_at_major = 100_000;
        assert_eq!(h.backstop_minors(), NURSERY_MAX_MINORS_DEFAULT, "a small heap keeps the default");
        h.live_at_major = 4_000_000;
        assert_eq!(h.backstop_minors(), 488, "twice the live heap, in young budgets");
        h.live_at_major = usize::MAX / 2;
        assert_eq!(h.backstop_minors(), NURSERY_MAX_MINORS_LIMIT);
        h.nursery_max_minors = 2;
        assert_eq!(h.backstop_minors(), 2, "an explicit streak is kept exactly");
    }

    #[test]
    fn payload_peak_tracks_resident_reuse_not_cumulative_churn() {
        let mut h = Heap::new();
        // A first audit models the real consumer (ceilings/`heap_bytes`)
        // switching eager accounting on; before it, charges are deferred.
        h.audit_resident_bytes();
        let baseline = h.resident_payload_current.get();
        let first = h.alloc(HeapObj::Str(JsStr::new("x".repeat(1024))));
        let charge = h.resident_payload_charged[first as usize].get();
        assert!(charge > 0, "eager charging must be on after an audit");
        assert_eq!(h.resident_payload_current.get(), baseline + charge);
        let first_peak = h.resident_payload_high_water.get();

        h.free_slot(first);
        assert_eq!(h.resident_payload_current.get(), baseline);
        let reused = h.alloc(HeapObj::Str(JsStr::new("y".repeat(1024))));
        assert_eq!(reused, first);
        assert_eq!(h.resident_payload_current.get(), baseline + charge);
        assert_eq!(
            h.resident_payload_high_water.get(),
            first_peak,
            "reusing an equal-size slot must not double-charge lifetime churn"
        );

        h.audit_resident_bytes();
        assert_eq!(h.resident_payload_current.get(), baseline + charge);
    }

    #[test]
    fn cell_payload_survives_free_closure_reuse_and_reallocation() {
        let mut h = Heap::new();
        let cell = h.alloc_cell(Value::int(41));
        assert_eq!(h.cell_get(cell), Value::int(41));

        h.cell_set(cell, Value::int(42));
        assert_eq!(h.cell_get(cell), Value::int(42));
        h.free_slot(cell);
        assert_eq!(
            h.cell_mirror_bits(cell),
            Value::UNDEFINED.bits(),
            "reclaiming a Cell must clear its authoritative payload"
        );

        let closure = h.alloc(HeapObj::Closure {
            func: 0,
            upvalues: Upvals::empty(),
            this_val: Value::int(7),
        });
        assert_eq!(closure, cell, "the free-list slot should be reused");
        assert!(matches!(h.get(closure), HeapObj::Closure { .. }));
        assert_eq!(
            h.cell_mirror_bits(closure),
            Value::UNDEFINED.bits(),
            "a Closure occupant must not inherit a dead Cell payload"
        );

        h.free_slot(closure);
        #[cfg(not(feature = "safe-sandbox"))]
        h.ready_abandon();
        let cell_again = h.alloc_cell(Value::int(99));
        assert_eq!(cell_again, cell);
        assert_eq!(h.cell_get(cell_again), Value::int(99));
    }

    #[cfg(feature = "jit")]
    #[test]
    fn shape_mirror_settles_at_alloc_invalidates_at_bump_repairs_on_demand() {
        let mut h = Heap::new();
        let mut m = ObjMap::new();
        m.push_data("a".to_string(), Value::num(1.0));
        m.push_data("b".to_string(), Value::num(2.0));
        let sh = m.shape();
        assert!(m.shape_guardable());
        let idx = h.alloc(HeapObj::Object(Box::new(m)));
        // Alloc is a settling event: mirror == live shape, vals base captured.
        assert_eq!(h.hot_mirror[idx as usize].shape, sh);
        assert_ne!(h.hot_mirror[idx as usize].vals, 0);

        // A version bump (every reachable-object shape change) INVALIDATES —
        // order-independence is the point, so no refresh here.
        h.bump_version(idx);
        assert_eq!(h.hot_mirror[idx as usize].shape, crate::shape::DICT);
        assert_eq!(h.hot_mirror[idx as usize].vals, 0);

        // The miss helper's repair re-settles from the live map.
        h.refresh_mirror(idx);
        assert_eq!(h.hot_mirror[idx as usize].shape, sh);
        assert_ne!(h.hot_mirror[idx as usize].vals, 0);

        // Reclaim clears; a recycled slot re-settles from the NEW occupant.
        h.free_slot(idx);
        assert_eq!(h.hot_mirror[idx as usize].shape, crate::shape::DICT);
        assert_eq!(h.hot_mirror[idx as usize].vals, 0);
        let again = h.alloc(HeapObj::Str(JsStr::new("s".into())));
        assert_eq!(again, idx, "free list must hand the slot back");
        assert_eq!(
            h.hot_mirror[idx as usize].shape,
            crate::shape::DICT,
            "a non-Object occupant must never be matchable by a shape way"
        );
    }

    #[test]
    fn all_default_attrs_store_nothing() {
        let mut m = ObjMap::new();
        for k in ["a", "b", "c", "d"] {
            m.push_data(k.to_string(), Value::num(1.0));
        }
        assert!(
            !m.may_deviate_attrs(),
            "default-data pushes must keep the elided representation"
        );
        assert_eq!(m.attrs_len(), 4);
        assert!(m.attr_at(3).writable && !m.attr_at(3).accessor);
        // A deviating write materializes; the stored column then reports real bytes.
        let elided = m.resident_bytes();
        m.attr_mut(2).enumerable = false;
        assert!(m.may_deviate_attrs());
        assert!(
            m.resident_bytes() > elided,
            "materialized column must be charged"
        );
        assert!(!m.attr_at(2).enumerable && m.attr_at(3).enumerable);
    }

    #[test]
    fn payload_accounting_defers_until_first_audit_then_backfills_exactly() {
        let mut h = Heap::new();
        assert!(!h.payload_accounting.get(), "trusted runs skip the charge");
        let idx = h.alloc(HeapObj::Str(JsStr::new("x".repeat(4096))));
        assert_eq!(
            h.resident_payload_charged[idx as usize].get(),
            0,
            "no consumer yet — the sizing walk must not run"
        );
        // First audit (a ceiling or `heap_bytes` read) backfills every live
        // slot, so the lazily-started total matches eager-from-birth exactly.
        h.audit_resident_bytes();
        assert!(h.payload_accounting.get());
        let charged = h.resident_payload_charged[idx as usize].get();
        assert!(charged >= 4096);
        let current = h.resident_payload_current.get();
        let again = h.alloc(HeapObj::Str(JsStr::new("y".repeat(2048))));
        assert_eq!(
            h.resident_payload_current.get(),
            current + h.resident_payload_charged[again as usize].get(),
            "post-audit allocations are charged eagerly again"
        );
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        #[cfg(not(feature = "safe-sandbox"))]
        if self.oracle {
            let [pushed, popped, trimmed] = self.obj_pool_stats;
            let obj_resident: usize = self.obj_pool.iter().map(Vec::len).sum();
            eprintln!(
                "[objpool] pushed={pushed} popped={popped} trimmed={trimmed} resident={obj_resident}"
            );
            let [obj_run, obj_full, arr_run, arr_full] = self.obj_pool_sort_stats;
            eprintln!(
                "[poolsort] obj_run={obj_run} obj_full={obj_full} arr_run={arr_run} arr_full={arr_full}"
            );
            let [fl, si, sb, gi, gb, mb] = self.courier_stats;
            eprintln!(
                "[courier] flushes={fl} shipped={si} ({sb}B) inline-gated={gi} ({gb}B) max-batch={mb}"
            );
            let [h, m] = self.concat_memo_stats;
            eprintln!("[concatmemo] hits={h} misses={m}");
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            {
                let [sh, sm] = self.concat_suffix_memo_stats;
                eprintln!("[concatsuffixmemo] hits={sh} misses={sm}");
            }
            let [ks, km, kr] = self.key_pool_stats;
            eprintln!(
                "[keypool] served={ks} missed={km} recycled={kr} resident={}",
                self.key_pool.len()
            );
            let [reused, mismatched] = self.shell_cell_stats;
            eprintln!(
                "[shellcell] on={} reused={reused} mismatched={mismatched}",
                self.shell_cell
            );
        }
        if self.oracle {
            let [fin, obj, arr, func, clo, mf] = self.thin_stats;
            eprintln!(
                "[thinalloc] on={} finalized={fin} obj_reuse={obj} array={arr} func={func} closure={clo} makefunc_plain={mf}",
                self.thin_alloc
            );
        }
    }
}

/// B187 stage-3 scouting: decompose the object-construction floor into its
/// allocator / init / value-store shares, inside this module so the private
/// `ValStore`/`ValSlabClass` internals are reachable. Called only by the
/// ignored `build_floor_micro` test through `bench_support`; hidden from docs.
/// B219 follow-up: decompose the DYNAMIC-key append (`obj["prefix" + i] = v`)
/// so the remaining terms are priced before any of them is optimised. Each
/// variant builds `objs` maps of `keys_per` properties, so the per-append cost
/// is the reported total over `objs * keys_per`.
#[doc(hidden)]
#[cfg(not(feature = "safe-sandbox"))]
pub fn bench_append_decompose(objs: u32, keys_per: u32) -> Vec<String> {
    use std::time::Instant;
    let names: Vec<String> = (0..keys_per).map(|i| format!("prop_{i}")).collect();
    let total = (objs as u64) * (keys_per as u64);
    let mut lines = Vec::new();
    let mut keep = 0usize;

    // (a) TODAY: a fresh owned String per append, through push_data_tagged.
    let t = Instant::now();
    for _ in 0..objs {
        let mut m = ObjMap::new();
        for nm in &names {
            let tag = prop_tag(nm);
            m.push_data_tagged(nm.clone(), Value::int(1), tag);
        }
        keep = keep.wrapping_add(m.keys.len());
    }
    let owned = t.elapsed();
    lines.push(format!(
        "append owned-String:      {:?} = {:.1}ns/append",
        owned,
        owned.as_nanos() as f64 / total as f64
    ));

    // (b) the same appends with the key String RECYCLED from a pool — the
    // upper bound on what a sweep-fed key pool could win (it still copies the
    // bytes; only the malloc/free pair is gone).
    let mut pool: Vec<String> = Vec::new();
    let t = Instant::now();
    for _ in 0..objs {
        let mut m = ObjMap::new();
        for nm in &names {
            let mut k = pool.pop().unwrap_or_default();
            k.clear();
            k.push_str(nm);
            let tag = prop_tag(&k);
            m.push_data_tagged(k, Value::int(1), tag);
        }
        keep = keep.wrapping_add(m.keys.len());
        // recycle this object's keys the way a sweep-fed pool would
        if let PropKeys::Owned(v) = &mut m.keys {
            for k in v.drain(..) {
                if pool.len() < 4096 {
                    pool.push(k);
                }
            }
            m.key_bytes = 0;
        }
    }
    let pooled = t.elapsed();
    lines.push(format!(
        "append pooled-String:     {:?} = {:.1}ns/append  (delta {:+.1}ns)",
        pooled,
        pooled.as_nanos() as f64 / total as f64,
        (pooled.as_nanos() as f64 - owned.as_nanos() as f64) / total as f64
    ));

    // (c) NO key String at all: the planned path's `advance_if_next` append,
    // the upper bound on site-learned plan adoption.
    let plan = crate::bytecode::StaticKeyPlan::new(names.clone());
    let t = Instant::now();
    for _ in 0..objs {
        let mut m = ObjMap::new();
        m.set_keys(PropKeys::planned(plan.clone()));
        for nm in &names {
            m.push_static_data(nm, Value::int(1));
        }
        keep = keep.wrapping_add(m.keys.len());
    }
    let planned = t.elapsed();
    lines.push(format!(
        "append planned (no alloc):{:?} = {:.1}ns/append  (delta {:+.1}ns)",
        planned,
        planned.as_nanos() as f64 / total as f64,
        (planned.as_nanos() as f64 - owned.as_nanos() as f64) / total as f64
    ));
    lines.push(format!("(keep {keep})"));
    lines
}

#[doc(hidden)]
#[cfg(not(feature = "safe-sandbox"))]
pub fn bench_floor_decompose(
    plan: &crate::bytecode::StaticKeyPlan,
    vals: &[u64],
    n: u32,
) -> Vec<String> {
    use std::time::Instant;
    let data = crate::shape::attr_bits(true, true, true, false);
    let mut shape = crate::shape::EMPTY;
    for key in plan.keys() {
        shape = crate::shape::add(shape, key, data);
    }
    let mut lines = Vec::new();
    lines.push(format!(
        "sizeof: ObjMap={} HeapObj={} ValStore={} PropKeys={}",
        std::mem::size_of::<ObjMap>(),
        std::mem::size_of::<HeapObj>(),
        std::mem::size_of::<ValStore>(),
        std::mem::size_of::<PropKeys>(),
    ));
    let per = |dt: std::time::Duration| dt.as_nanos() as f64 / n as f64;

    // (c) allocator pair alone: malloc + 112B default-init + free.
    let t = Instant::now();
    let mut keep = 0usize;
    for _ in 0..n {
        let b = Box::new(ObjMap::new());
        keep = keep.wrapping_add((&*b as *const ObjMap as usize) & 7);
    }
    lines.push(format!(
        "box-pair(empty): {:.1}ns/obj (k{})",
        per(t.elapsed()),
        keep & 1
    ));

    // (b2) fresh box + slab store: today's engine construction minus the
    // heap-slot/mirror tail.
    let class = val_slab_class(vals.len()).expect("slab class");
    let cap = val_slab_class_cap(class);
    let mut slab = ValSlabClass::new();
    let owner_addr = std::ptr::from_mut(&mut slab).expose_provenance();
    debug_assert_eq!(owner_addr & VAL_SLAB_OWNER_LEN_MASK, 0);
    let owner_and_len = owner_addr | vals.len();
    let t = Instant::now();
    let mut keep = 0usize;
    for i in 0..n {
        let base = slab.alloc_cell(cap);
        unsafe {
            let p = std::ptr::with_exposed_provenance_mut::<Value>(base);
            for (j, &bits) in vals.iter().enumerate() {
                *p.add(j) = Value::num((bits ^ (i as u64 ^ j as u64)) as f64);
            }
        }
        let store = ValStore::Slab {
            base,
            owner_and_len,
        };
        let m = Box::new(ObjMap::finalized_from_store(plan.clone(), store, shape));
        keep = keep.wrapping_add(m.live_len());
        if let ValStore::Slab { base, .. } = &m.vals {
            slab.free_cell(*base);
        }
    }
    lines.push(format!(
        "fresh-box+slab: {:.1}ns/obj (k{})",
        per(t.elapsed()),
        keep & 1
    ));

    // (d) pooled box + fresh Vec store: the box malloc/free pair removed.
    let mut b = Box::new(ObjMap::new());
    let t = Instant::now();
    let mut keep = 0usize;
    for i in 0..n {
        let mut v: Vec<Value> = Vec::with_capacity(vals.len());
        for (j, &bits) in vals.iter().enumerate() {
            v.push(Value::num((bits ^ (i as u64 ^ j as u64)) as f64));
        }
        *b = ObjMap::finalized_from_store(plan.clone(), ValStore::Vec(v), shape);
        keep = keep.wrapping_add(b.live_len());
    }
    lines.push(format!(
        "pooled-box+vec: {:.1}ns/obj (k{})",
        per(t.elapsed()),
        keep & 1
    ));

    // (e) pooled box + slab store: the compact-construction candidate floor.
    let mut slab = ValSlabClass::new();
    let owner_addr = std::ptr::from_mut(&mut slab).expose_provenance();
    debug_assert_eq!(owner_addr & VAL_SLAB_OWNER_LEN_MASK, 0);
    let owner_and_len = owner_addr | vals.len();
    let mut b = Box::new(ObjMap::new());
    let t = Instant::now();
    let mut keep = 0usize;
    for i in 0..n {
        let base = slab.alloc_cell(cap);
        unsafe {
            let p = std::ptr::with_exposed_provenance_mut::<Value>(base);
            for (j, &bits) in vals.iter().enumerate() {
                *p.add(j) = Value::num((bits ^ (i as u64 ^ j as u64)) as f64);
            }
        }
        let store = ValStore::Slab {
            base,
            owner_and_len,
        };
        let prev = if let ValStore::Slab { base, .. } = &b.vals {
            Some(*base)
        } else {
            None
        };
        *b = ObjMap::finalized_from_store(plan.clone(), store, shape);
        if let Some(pb) = prev {
            slab.free_cell(pb);
        }
        keep = keep.wrapping_add(b.live_len());
    }
    lines.push(format!(
        "pooled-box+slab: {:.1}ns/obj (k{})",
        per(t.elapsed()),
        keep & 1
    ));

    // (f) the ENGINE path on a real heap: alloc_finalized + free_slot per
    // iteration (steady-state slot reuse, mirrors, young log, pool), minus
    // GC (freed by hand each iteration, so no collection ever triggers).
    let mut h = Heap::new();
    let t = Instant::now();
    let mut keep = 0usize;
    for i in 0..n {
        let mut buf = [Value::UNDEFINED; 4];
        for (j, &bits) in vals.iter().enumerate() {
            buf[j] = Value::num((bits ^ (i as u64 ^ j as u64)) as f64);
        }
        let idx = h.alloc_finalized(plan, &buf[..vals.len()], shape);
        keep = keep.wrapping_add(idx as usize & 7);
        h.free_slot(idx);
    }
    lines.push(format!(
        "engine alloc+free: {:.1}ns/obj (k{})",
        per(t.elapsed()),
        keep & 1
    ));

    // (g) the same engine round-trip with the recycle pool serving (the
    // refill flag forced, as inside a minor sweep) — the pooled steady state
    // the B194 sweep discipline produces on churn workloads.
    let mut h = Heap::new();
    h.obj_pool_refill = true;
    let t = Instant::now();
    let mut keep = 0usize;
    for i in 0..n {
        let mut buf = [Value::UNDEFINED; 4];
        for (j, &bits) in vals.iter().enumerate() {
            buf[j] = Value::num((bits ^ (i as u64 ^ j as u64)) as f64);
        }
        let idx = h.alloc_finalized(plan, &buf[..vals.len()], shape);
        keep = keep.wrapping_add(idx as usize & 7);
        h.free_slot(idx);
    }
    lines.push(format!(
        "engine pooled alloc+free: {:.1}ns/obj (k{})",
        per(t.elapsed()),
        keep & 1
    ));
    lines
}

#[cfg(test)]
mod key_eq_tests {
    use super::key_eq;

    #[test]
    fn agrees_with_string_equality_at_every_length_and_position() {
        let base: String = ('a'..='z').chain('A'..='Z').collect();
        for n in 0..=40usize {
            let a = &base[..n];
            assert!(key_eq(a, a), "{a:?}");
            assert!(key_eq(a, &a.to_string()), "{a:?} and its copy");
            if n < 40 {
                assert!(!key_eq(a, &base[..n + 1]), "{a:?} and one longer");
            }
            // One differing byte, at each position in turn.
            for at in 0..n {
                let mut other = a.as_bytes().to_vec();
                other[at] = b'#';
                let other = String::from_utf8(other).unwrap();
                assert!(!key_eq(a, &other), "{a:?} vs {other:?}");
                assert_eq!(key_eq(a, &other), a == other);
            }
        }
        assert!(key_eq("caf\u{e9}", "caf\u{e9}"));
        assert!(!key_eq("caf\u{e9}", "caf\u{e8}"));
    }
}

#[cfg(test)]
mod seeded_bytes_hash_tests {
    use super::{prop_tag, seeded_bytes_hash};
    use std::collections::HashSet;

    #[test]
    fn every_byte_and_the_length_reach_the_hash() {
        let base: Vec<u8> = (0u8..40).map(|i| b'a' + i % 26).collect();
        for n in 0..=40usize {
            let key = &base[..n];
            let h = seeded_bytes_hash(key);
            assert_eq!(h, seeded_bytes_hash(&key.to_vec()), "length {n}: not a function of the bytes");
            // One byte changed, at each position in turn, in each of its bits.
            for at in 0..n {
                for bit in 0..8 {
                    let mut other = key.to_vec();
                    other[at] ^= 1 << bit;
                    assert_ne!(h, seeded_bytes_hash(&other), "length {n}, byte {at}, bit {bit}");
                }
            }
            // A key and the key one byte longer, whatever that byte is.
            for extra in [0u8, b'a', 0xff] {
                let mut longer = key.to_vec();
                longer.push(extra);
                assert_ne!(h, seeded_bytes_hash(&longer), "length {n} and one more ({extra})");
            }
        }
    }

    #[test]
    fn a_top_bit_in_one_word_is_not_cancelled_by_the_next() {
        // Under a step that only multiplies, these pairs collide for every seed.
        for len in [16usize, 24, 32] {
            let a = vec![b'q'; len];
            let mut b = a.clone();
            b[7] ^= 0x80;
            b[15] ^= 0x80;
            assert_ne!(seeded_bytes_hash(&a), seeded_bytes_hash(&b), "length {len}");
        }
    }

    #[test]
    fn short_keys_spread_over_a_table() {
        // 20,000 identifier-like keys into 32,768 buckets: a fair hash leaves
        // about 46% of the keys sharing a bucket, and none deep.
        let keys: Vec<String> = (0..20_000).map(|i| format!("key{i}")).collect();
        let mut buckets = vec![0u32; 32_768];
        let mut tags = HashSet::new();
        for k in &keys {
            let tag = prop_tag(k);
            tags.insert(tag);
            buckets[(tag & 32_767) as usize] += 1;
        }
        assert!(tags.len() > 19_990, "{} distinct tags of 20,000", tags.len());
        let deepest = buckets.iter().copied().max().unwrap();
        assert!(deepest <= 8, "a bucket holds {deepest} keys");
        let used = buckets.iter().filter(|&&n| n > 0).count();
        assert!(used > 14_000, "{used} buckets used");
    }
}

#[cfg(test)]
mod birth_payload_tests {
    use super::*;

    #[test]
    fn the_inline_birth_size_is_the_payload_size() {
        let mut objs = vec![
            HeapObj::Cons { left: 1, right: 2, len: 3 },
            HeapObj::Func(7),
            HeapObj::Cell,
            HeapObj::Native(3),
            HeapObj::Date(1.5),
            HeapObj::Boxed { kind: 1, value: Value::int(4) },
            HeapObj::BigInt(1 << 90),
            HeapObj::WeakRef(Value::UNDEFINED),
            HeapObj::Str(JsStr::from_wtf8(b"a string of some length".to_vec())),
            HeapObj::Array(Vec::new()),
            HeapObj::Array(Vec::with_capacity(9)),
            HeapObj::Array(vec![Value::int(1); 700]),
            HeapObj::Set(Vec::with_capacity(5)),
            HeapObj::Map { keys: Vec::with_capacity(3), vals: Vec::with_capacity(4) },
            HeapObj::Object(Box::new(ObjMap::new())),
            HeapObj::Temporal { kind: 1, fields: vec![1, 2, 3] },
            HeapObj::Symbol { desc: Value::UNDEFINED, prop_key: String::from("@@sym") },
        ];
        let mut o = ObjMap::new();
        o.set("a", Value::int(1));
        o.set("bb", Value::int(2));
        objs.push(HeapObj::Object(Box::new(o)));
        for (i, obj) in objs.iter().enumerate() {
            assert_eq!(obj.birth_payload_bytes(), obj.resident_payload_bytes(), "object {i}");
        }
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[test]
    fn regexp_ascii_plan_matches_regress_across_edge_cases() {
        let cases: &[(&str, &str, bool)] = &[
            // (pattern, flags, expect_plan_some)
            (r"\s+", "g", true),
            (r"\s+", "", true),
            (r"\s+", "y", true),
            (r"\S+", "g", true),
            (r"\d+", "g", true),
            (r"\w+", "g", true),
            (r"\n{2,}", "g", true),
            (r"[a-z]{2,4}", "gi", true),
            (r"[^a-z]+", "g", true),
            (r"^\s+", "", true),
            (r"^\s+", "y", true),
            (r"\s+$", "", true),
            (r"\s+$", "y", true),
            (r"^\s+|\s+$", "g", true),
            (r"^www\.", "i", true),
            (r"\n$", "", true),
            (r"<[^>]+>", "g", true),
            (r"<[^>]*>", "g", true),
            (r",w_\d+", "g", true),
            (r",c_\w+", "gi", true),
            (r"&(?:nbsp|amp|lt|gt|quot|#39);", "g", true),
            (r"foo|foobar|bar", "g", true),
            (r"foobar|foo|bar", "gi", true),
            (r"hello", "i", true),
            (r"<[a-z]+>", "g", true),
            (r"k", "ui", true),
            // Wave 5 plans:
            (r"\r?\n|\r", "gy", true),
            (r"\r?\n|\r", "g", true),
            (r"\r\n|\n|\r", "g", true),
            (r"^[^#\\]?(?:\\(?:[\da-f]{1,6}\s?|.)|[\w\u00B0-\uFFFF-])+", "", true),
            (r"^\s*$", "i", true),
            (r"^[\n\r\t\u200C\u200D\uFEFF ]*$", "", true),
            (r"^h[1-6]$", "", true),
            (r"^h[1-6]$", "i", true),
            (r"[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]|[\p{L}\p{N}]+", "gu", true),
            (r"[\p{L}\p{N}]+", "gu", true),
            ("[,、，،]", "g", true),
            (r#"[?!.,:;·・…"'“”‘’()[\]{}<>|/\\—–-]"#, "g", true),
            (r"[-[\]{}()*+?.,\\^$|#\s]", "g", true),
            // Must decline (return RegExpAsciiPlan::None):
            (r"^\s+", "m", false),
            (r"\s+$", "m", false),
            (r"^\s+|\s+$", "gm", false),
            (r"(<[^>]+>)", "g", false),
            (r"\s+?", "g", false),
            (r"\s*", "g", false),
            (r"a|", "g", false),
            (r"a", "v", false),
            (r"<[a-z>]+>", "g", false), // suffix '>' overlaps class
            (r"[\u017f]", "ui", false), // long-s folds to ASCII 's'/'S'
            (r"[\u212a]", "ui", false), // Kelvin folds to ASCII 'k'/'K'
        ];
        let haystacks: &[&str] = &[
            "",
            "   ",
            "  hello   world\t\n\r\n  ",
            "WWW.Example.COM",
            "a\n\nb\n\n\nc\n\r\n\r",
            "<div>hello <b>world</b> <> !</div>",
            "img,w_123,c_fill,w_456,c_auto",
            "a&nbsp;b&amp;c&lt;d&gt;e&quot;f&#39;g&unknown;",
            "foobar foo FOO BAR FoObAr",
            "ab abc abcd abcde 12345",
            "k K kk",
            "h1",
            "H6",
            "h7",
            "h12",
            "#abc",
            "#",
            "a",
            "!a",
            "\na",
            "\\a",
            "!\\a",
            "a\\b",
            "ab\\c",
            "a!",
            "!!",
            "a#b",
            "#\\a",
            "!#\\a",
            "div-name_1.cls",
            "foo,bar:baz-qux",
        ];
        for &(pat, flags, expect_some) in cases {
            let re = regress::Regex::with_flags(pat, flags).expect("valid regex");
            let plan = RegExpAsciiPlan::compile(pat, flags);
            assert_eq!(
                !matches!(plan, RegExpAsciiPlan::None),
                expect_some,
                "plan presence mismatch for /{pat}/{flags}: got {plan:?}"
            );
            if !expect_some {
                continue;
            }
            let sticky = flags.contains('y');
            for &hay in haystacks {
                for pos in 0..=hay.len() {
                    let expected = re.find_from(hay, pos).next().and_then(|m| {
                        if sticky && m.start() != pos {
                            None
                        } else {
                            Some((m.start(), m.end()))
                        }
                    });
                    match plan.find_next_checked(hay.as_bytes(), pos, sticky) {
                        AsciiPlanMatch::Found(st, en) => assert_eq!(
                            Some((st, en)),
                            expected,
                            "Found mismatch for /{pat}/{flags} on {hay:?} at pos={pos}: plan={plan:?}"
                        ),
                        AsciiPlanMatch::Miss => assert_eq!(
                            None, expected,
                            "Miss mismatch for /{pat}/{flags} on {hay:?} at pos={pos}: plan={plan:?}"
                        ),
                        AsciiPlanMatch::Fallback => {}
                    }
                }
            }
        }

        // Prefilter soundness: MUST NEVER return `false` when `regress` finds a match,
        // and MUST compile non-None prefilters for key hot patterns.
        let prefilter_cases: &[(&str, &str, bool)] = &[
            (r"\\([\da-f]{1,6}\s?|(\s)|.)", "gi", true),
            (r"[-:]([a-z])", "g", true),
            (r"^(this content\s+is\s+protected)", "i", true),
            (r"^(?:foo\bbar)", "i", true),
            (r"^abc?", "", true),
            (r"^(a|b)", "i", false),
            (r"^(foo)?bar", "i", false),
            (r"a*b", "g", false),
            (r"(?<=x)a", "g", false),
            (r"\ba", "g", false),
            (r"a|b", "g", false),
            (r"[\u017f]+", "ui", false),
        ];
        let pf_hays: &[&str] = &[
            "",
            "ab",
            "abc",
            "a",
            "b",
            "bar",
            "foobar",
            "foo bar",
            "This Content is protected!",
            "plain text without escapes",
            r"has \20 escape",
            "background-color",
            "xml:lang",
            "simple",
            "xa",
            "s S k K",
        ];
        for &(pat, flags, expect_non_none) in prefilter_cases {
            let re = regress::Regex::with_flags(pat, flags).expect("valid regex");
            let pf = RegExpAsciiPrefilter::compile(pat, flags);
            assert_eq!(
                !matches!(pf, RegExpAsciiPrefilter::None),
                expect_non_none,
                "prefilter presence mismatch for /{pat}/{flags}: got {pf:?}"
            );
            for sticky in [false, true] {
                for &hay in pf_hays {
                    for pos in 0..=hay.len() {
                        let matched = re
                            .find_from(hay, pos)
                            .next()
                            .is_some_and(|m| !sticky || m.start() == pos);
                        if matched {
                            assert!(
                                pf.may_match(hay.as_bytes(), pos, sticky),
                                "FALSE NEGATIVE in prefilter {pf:?} for /{pat}/{flags} on {hay:?} pos={pos} sticky={sticky}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// The heap's part of the storage census (`vm::census`): the object table's
/// capacity, the payload estimate now and at its high-water mark, and how
/// many table entries hold each kind of object (a variant's `Debug` name,
/// read without formatting its contents).
#[cfg(feature = "census")]
impl Heap {
    pub(crate) fn census(&self) -> (usize, usize, usize, Vec<(String, usize)>) {
        struct Head(String);
        impl std::fmt::Write for Head {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                for c in s.chars() {
                    if !(c.is_alphanumeric() || c == '_') {
                        return Err(std::fmt::Error);
                    }
                    self.0.push(c);
                }
                Ok(())
            }
        }
        let mut kinds: Vec<(std::mem::Discriminant<HeapObj>, String, usize)> = Vec::new();
        for obj in &self.objs {
            let d = std::mem::discriminant(obj);
            match kinds.iter_mut().find(|k| k.0 == d) {
                Some(k) => k.2 += 1,
                None => {
                    let mut head = Head(String::new());
                    let _ = std::fmt::write(&mut head, format_args!("{obj:?}"));
                    kinds.push((d, head.0, 1));
                }
            }
        }
        crate::cold_sort::sort_by(&mut kinds, |a, b| b.2.cmp(&a.2));
        (
            self.objs.capacity(),
            self.resident_payload_current.get(),
            self.resident_payload_high_water.get(),
            kinds.into_iter().map(|(_, name, n)| (name, n)).collect(),
        )
    }
}
