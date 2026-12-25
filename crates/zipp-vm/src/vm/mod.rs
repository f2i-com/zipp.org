//! Explicit-frame register virtual machine.
//!
//! The defining choice: **JS recursion does not use the native Rust stack**.
//! Every activation is a frame in `frames: Vec<Frame>` over one flat register
//! file `regs: Vec<Value>`. A call pushes a frame and continues the same
//! dispatch loop; a return pops it. Consequences:
//!
//! * Deep recursion is bounded by a counter, not by the OS stack — it throws a
//!   catchable `RangeError` instead of segfaulting (a real bug in the old
//!   engine's JIT path).
//! * There is exactly one hot loop to optimise, and registers are explicit —
//!   the shape a register-allocating JIT consumes directly. Keeping unboxed
//!   `i32` live across a call boundary (where V8 wins and the old engine lost)
//!   becomes a property of *this* loop's frame model rather than something
//!   bolted on.
//!
//! Arithmetic has typed-`i32` fast paths inline; anything else falls to the
//! generic `f64` path. v1 is an interpreter — it will be slower than the old
//! JIT'd engine and than V8; the point is a clean substrate that a JIT can
//! later make faster.

#![allow(unused_imports)]
// Lite shares internal types and Date's ISO helpers with the full engine.
// Unreachable Intl/Temporal helpers are intentionally discarded by LTO.
#![cfg_attr(feature = "wasm-lite", allow(dead_code))]
use crate::bytecode::{FusedCodeExt, Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

/// Slots of `Vm::instanceof_memo`, indexed by the function's heap slot.
pub(crate) const INSTANCEOF_MEMO_SLOTS: usize = 256;

/// One slot of `Vm::instanceof_memo`: the ordinary function at heap slot
/// `idx` passed `instanceof_fast`'s right-hand side checks when its version
/// was `ver` and `Vm::fn_props_gen` was `gen`, and its `prototype` object was
/// `proto`.
#[derive(Clone, Copy)]
pub(crate) struct InstanceofMemo {
    pub(crate) idx: u32,
    pub(crate) ver: u32,
    pub(crate) gen: u32,
    pub(crate) proto: Value,
}

impl InstanceofMemo {
    pub(crate) const EMPTY: InstanceofMemo = InstanceofMemo {
        idx: u32::MAX,
        ver: 0,
        gen: 0,
        proto: Value::UNDEFINED,
    };
}

/// Slots of `Vm::instanceof_pair_memo`, direct-mapped by `(v_key, c_idx)`.
#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
pub(crate) const INSTANCEOF_PAIR_SLOTS: usize = 4096;

/// Cached `(v_proto_or_class, ctor) -> bool` answer for `instanceof_fast`,
/// valid while every guarded prototype hop / constructor / class chain
/// (`Heap::chain_epoch`, `Vm::fn_props_gen`, `Vm::class_proto_epoch`) is
/// unchanged.
#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct InstanceofPairMemo {
    pub(crate) v_key: u32,
    pub(crate) ci: u32,
    pub(crate) chain_epoch: u32,
    pub(crate) fn_props_gen: u32,
    pub(crate) class_proto_epoch: u32,
    pub(crate) result: bool,
    pub(crate) _pad: [u8; 11],
}

#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
impl InstanceofPairMemo {
    pub(crate) const EMPTY: InstanceofPairMemo = InstanceofPairMemo {
        v_key: u32::MAX,
        ci: u32::MAX,
        chain_epoch: 0,
        fn_props_gen: 0,
        class_proto_epoch: 0,
        result: false,
        _pad: [0; 11],
    };
}

/// Whether writing/defining/deleting property `key` on a function can affect
/// `instanceof` (`prototype` or `Symbol.hasInstance` / `@@hasInstance`), which
/// is the only state guarded by `Vm::fn_props_gen`.
#[inline(always)]
pub(crate) fn fn_prop_affects_instanceof(key: &str) -> bool {
    matches!(key, "prototype" | "@@hasInstance")
}

/// Slots of `Vm::es5_proto_memo`, direct-mapped by `(first_proto, key_id)`.
#[cfg(jit_native)]
pub(crate) const ES5_PROTO_MEMO_SLOTS: usize = 4096;

/// Cached ES5 prototype-chain lookup result (`vals_ptr` + `slot`, or
/// `slot == u32::MAX` for proved absence) keyed by `(first_proto, key_id)`
/// (canonical VM-wide property name ID) and guarded in O(1) by `Heap::chain_epoch`.
/// `getter` nonzero: the slot is an accessor's, and holds its getter (a
/// plain function when recorded), which the reader calls with the receiver.
/// `#[repr(C)]`, 32 bytes (power of two) for direct x86-64 JIT probing.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Es5ProtoMemo {
    pub(crate) first_proto: u32,
    pub(crate) key_id: u32,
    pub(crate) chain_epoch: u32,
    pub(crate) slot: u32,
    pub(crate) vals_ptr: u64,
    pub(crate) getter: u64,
}

#[cfg(jit_native)]
impl Es5ProtoMemo {
    pub(crate) const EMPTY: Es5ProtoMemo = Es5ProtoMemo {
        first_proto: u32::MAX,
        key_id: 0,
        chain_epoch: 0,
        slot: u32::MAX,
        vals_ptr: 0,
        getter: 0,
    };
}

/// Slots of `Vm::dict_prop_memo`, direct-mapped by `(idx, key_id)`.
#[cfg(jit_native)]
pub(crate) const DICT_PROP_MEMO_SLOTS: usize = 4096;

/// Compact slots of `Vm::dict_prop_memo` (1024 × 32B = 32 KB, L1D-friendly).
#[cfg(jit_native)]
pub(crate) const DICT_PROP_MEMO_SLOTS_COMPACT: usize = 1024;

/// Buckets of `Vm::coll_lookup_memo` (2-way set-associative, 2 × 32B = 64B cache
/// line per bucket) keyed by `(coll_idx, op, key_a, key_b)` and guarded by
/// `Heap::version_of(coll_idx)`.
#[cfg(jit_native)]
pub(crate) const COLL_LOOKUP_MEMO_BUCKETS: usize = 2048;

/// Total slots of `Vm::coll_lookup_memo` (`COLL_LOOKUP_MEMO_BUCKETS * 2`).
#[cfg(jit_native)]
pub(crate) const COLL_LOOKUP_MEMO_SLOTS: usize = COLL_LOOKUP_MEMO_BUCKETS * 2;

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_CLASS_MEMO_COMPACT=1`: restore the legacy 256 KB `class_prop_memo`
    /// (4096 buckets) instead of the L2-friendly 64 KB size (1024 buckets, Step 53D).
    fn class_memo_compact_enabled() = "ZIPP_NO_CLASS_MEMO_COMPACT"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_COLL_LOOKUP_MEMO=1`: bypass `<stub:coll_lookup>` and its
    /// version-guarded Map/Set lookup memo, calling `jit_coll_lookup_direct`
    /// directly (same-binary A/B).
    fn coll_lookup_memo_enabled() = "ZIPP_NO_COLL_LOOKUP_MEMO"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_ARR_STR_HAS=1`: `"length" in a` and `"0" in a` on an array
    /// take the general walk in compiled code.
    fn arr_str_has_enabled() = "ZIPP_NO_ARR_STR_HAS"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_NATIVE_QUICK=1`: compiled code calls a builtin with a given
    /// receiver or list through the general helper (`engine/native_quick.rs`).
    fn native_quick_enabled() = "ZIPP_NO_NATIVE_QUICK"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_FN_ABSENT_MEMO=1`: bypass the zero-FFI absent `Func`/`Closure`
    /// property probe in `<stub:mega_prop>` (same-binary A/B).
    fn fn_absent_memo_enabled() = "ZIPP_NO_FN_ABSENT_MEMO"
}

env_off_switch! {
    /// `ZIPP_NO_EMPTY_SHAPE_ABSENT=1`: exclude `shape::EMPTY` (`{}`) from
    /// `keyed_slot_memo`, `shape_prop_memo`, and `SHAPE_PAIR_ABSENT_SLOT`
    /// absent-property caches (same-binary A/B).
    fn empty_shape_absent_enabled() = "ZIPP_NO_EMPTY_SHAPE_ABSENT"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_MEGA_PASS_KEY_ID=1`: do not pass `key_id` from `<stub:mega_prop>`
    /// / `<stub:mega_set>` into `jit_get_prop_miss` / `jit_set_prop_miss`
    /// (same-binary A/B).
    fn mega_pass_key_id_enabled() = "ZIPP_NO_MEGA_PASS_KEY_ID"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_MEGA_MEMO_COMPACT=1`: restore the legacy 256 KB `shape_prop_memo`
    /// (8192 buckets) and 128 KB `dict_prop_memo` (4096 slots) instead of the
    /// L1D-friendly 64 KB / 32 KB sizes (same-binary A/B).
    fn mega_memo_compact_enabled() = "ZIPP_NO_MEGA_MEMO_COMPACT"
}

#[cfg(not(feature = "meter-only"))]
env_off_switch! {
    /// `ZIPP_NO_ARRAY_JOIN_FAST=1`: bypass single-pass `array_join_dense_fast`
    /// in `array_read_fast` (same-binary A/B).
    fn array_join_fast_enabled() = "ZIPP_NO_ARRAY_JOIN_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_BUILTIN_ITER_ARR_FAST=1`: bypass the `arr_mirror_live` +
    /// direct-mapped `array_subproto_iter_memo` fast path in `builtin_iter_fast`
    /// (same-binary A/B).
    fn builtin_iter_arr_fast_enabled() = "ZIPP_NO_BUILTIN_ITER_ARR_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_MEGA_SET_FN_GUARD=1`: skip the `VERSION_FN_PROPS` guard in
    /// `<stub:mega_set>` `check_fn_dict` and the hot-mirror-first guard in
    /// `jit_set_prop_miss` (same-binary A/B).
    fn mega_set_fn_guard_enabled() = "ZIPP_NO_MEGA_SET_FN_GUARD"
}

env_off_switch! {
    /// `ZIPP_NO_CROSS_BUILTIN_FAST=1`: disable the zero-FFI `String`/`Number`/`Boolean`
    /// identity fast path in `<stub:cross3_dyn>` and the read-only `IC_MISS_LIMIT`
    /// guard in `ic_note_uncached_callee` (same-binary A/B).
    #[cfg(jit_native)]
    fn cross_builtin_fast_enabled() = "ZIPP_NO_CROSS_BUILTIN_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_REGEX_REPLACE_FAST=1` disables direct JIT no-match probes
    /// and pure-D3 callable replacements. The VM still scans for matches.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn regex_replace_fast_enabled() = "ZIPP_NO_REGEX_REPLACE_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_GEMV_WIDE_AVX=1`: fall back to the 8-row AVX GEMV kernel in
    /// `jit_ta_gemv_f32` instead of the 32/16-row pre-widened kernel (same-binary A/B).
    #[cfg(jit_native)]
    fn gemv_wide_avx_enabled() = "ZIPP_NO_GEMV_WIDE_AVX"
}

env_off_switch! {
    /// `ZIPP_NO_GEMV_AVX512=1`: fall back to the 256-bit AVX wide GEMV kernel in
    /// `jit_ta_gemv_f32` on AVX-512F CPUs (same-binary A/B, Step 46G).
    #[cfg(jit_native)]
    fn gemv_avx512_enabled() = "ZIPP_NO_GEMV_AVX512"
}

env_off_switch! {
    /// `ZIPP_NO_SAXPY_AVX=1`: fall back to the legacy SSE2 typed-array SAXPY loop
    /// prefix in `emit_ta_saxpy_loop_prefix` (same-binary A/B).
    #[cfg(jit_native)]
    fn saxpy_avx_enabled() = "ZIPP_NO_SAXPY_AVX"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CONST_PROP_FUNC=1`: disallow watching homogeneous function-table
    /// / adapter objects (`Func`/`Closure`/`Native` slots, `fn_slots >= 3`) in
    /// `build_const_prop_plan` for `GuardConstObj` devirtualization (same-binary A/B).
    #[cfg(jit_native)]
    fn opt_const_prop_func_enabled() = "ZIPP_NO_OPT_CONST_PROP_FUNC"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_PURE_FACTORY_MEMO=1`: disable Tier-O memoization of
    /// non-escaping call-only 1-arg pure closure-factory calls (same-binary A/B).
    #[cfg(jit_native)]
    fn opt_pure_factory_memo_enabled() = "ZIPP_NO_OPT_PURE_FACTORY_MEMO"
}

env_off_switch! {
    /// `ZIPP_NO_STR_SLICE_MATCH_FUSE=1`: disable Tier O single-use
    /// `str.slice(start).match(re)` span/bool fusion (same-binary A/B).
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn str_slice_match_fuse_enabled() = "ZIPP_NO_STR_SLICE_MATCH_FUSE"
}

env_off_switch! {
    /// `ZIPP_NO_REPLACE_DOUBLE_SCAN=1`: disable passing the initial fast match from
    /// `jit_str_replace_direct_reg` into `regex_replace_ascii` and skipping unused
    /// match/capture allocations in `try_regex_replace_ascii_d3_pure` (same-binary A/B).
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn replace_double_scan_enabled() = "ZIPP_NO_REPLACE_DOUBLE_SCAN"
}

env_off_switch! {
    /// `ZIPP_NO_ARRAY_CB_FAST_PATH=1`: disable `ArraySpeciesWitness`, the
    /// hot-mirror `is_callable` fast path, and the D3 completion early return in
    /// `array_each` (same-binary A/B).
    fn array_cb_fast_path_enabled() = "ZIPP_NO_ARRAY_CB_FAST_PATH"
}

env_off_switch! {
    /// `ZIPP_NO_GC_TRACE_SIDE_BLOOM=1`: disable the 1-bit-per-16-slot L1D coarse
    /// presence bitmaps on flat `SlotTable`s (`private_fields`,
    /// `regexp_result_props`) and `ProtoTable` (`proto_of`), kind-filtering of
    /// side-table probes in `Vm::trace_edges`, and redundant `arr_props.has`
    /// elimination in `jit_str_replace_direct_reg` (same-binary A/B).
    fn gc_trace_side_bloom_enabled() = "ZIPP_NO_GC_TRACE_SIDE_BLOOM"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `new F(...)` of a plain function in the optimizing tier runs in
    /// `<stub:new_class>` as a class's does (`CTOR_CHAIN_PLAIN`). Off, each
    /// one is a `jit_new_ic` call.
    fn new_plain_stub_enabled() = "ZIPP_NO_NEW_PLAIN_STUB"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `o[k]` with a string key that `keyed_slot_memo` has no answer for goes
    /// by the key's id (`Vm::keyed_id_memo`) to the memos that serve `o.k`:
    /// class methods, inherited data and proved absence through a prototype
    /// chain. Off, each one is a walk in `jit_get_index`.
    fn keyed_by_id_enabled() = "ZIPP_NO_KEYED_BY_ID"
}

/// Slots of `Vm::keyed_id_memo`, direct-mapped by the string's heap index.
#[cfg(jit_native)]
pub(crate) const KEYED_ID_MEMO_SLOTS: usize = 1024;

/// Property names a computed read may add to `Vm::prop_key_map`. Names past
/// it are not entered: a program that computes keys without end reads them by
/// the walk, and the map stays bounded.
#[cfg(jit_native)]
pub(crate) const KEYED_ID_MAX_NAMES: usize = 1 << 14;

/// The property key id of the string in heap slot `key`, while the slot's
/// version is `ver` (the string is frozen, so the version proves its bytes).
/// `id == 0`: seen once, no id yet. `declined` counts the lookups in a row
/// that the memos could not take (an accessor, an exotic link).
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct KeyedIdMemo {
    pub(crate) key: u32,
    pub(crate) ver: u32,
    pub(crate) id: u32,
    pub(crate) declined: u32,
}

env_off_switch! {
    /// `ZIPP_NO_CLASS_REPROTO_LATCH=1`: disable the monotonic
    /// `JIT_SLOW_CLASS_REPROTO` latch that skips `proto_of` probes on class
    /// instances while no class instance has received an explicit prototype
    /// (same-binary A/B).
    fn class_reproto_latch_enabled() = "ZIPP_NO_CLASS_REPROTO_LATCH"
}

env_off_switch! {
    /// `ZIPP_NO_SLOT_PAGE_BLOOM=1`: disable the inline 64-bit 16-slot-bucket
    /// presence bitmap inside paged `SlotTable::Page` headers (same-binary A/B).
    fn slot_page_bloom_enabled() = "ZIPP_NO_SLOT_PAGE_BLOOM"
}

env_off_switch! {
    /// `ZIPP_NO_FN_PROP_SIDE_GUARD=1`: disable the `fn_custom_proto` latch,
    /// `arr_props.has_bloom`, and `VERSION_FN_PROPS` short-circuit in
    /// `Vm::set_fn_prop_plain_fast_fid` (same-binary A/B).
    fn fn_prop_side_guard_enabled() = "ZIPP_NO_FN_PROP_SIDE_GUARD"
}

env_off_switch! {
    /// `ZIPP_NO_FLATTEN_BYTE_POOL=1`: disable `take_byte_buf` pooling in
    /// `Heap::flatten_cold` and the inline 64-entry traversal stack in
    /// `Heap::write_wtf8` (same-binary A/B).
    fn flatten_byte_pool_enabled() = "ZIPP_NO_FLATTEN_BYTE_POOL"
}

env_off_switch! {
    /// `ZIPP_NO_KEYED_HAS_SKIP_NON_OBJ=1`: disable the `mir.vals == 0`
    /// non-`Object` guard before probing `keyed_slot_memo` in `keyed_memo_has`
    /// (same-binary A/B).
    #[cfg_attr(not(all(feature = "jit", not(feature = "safe-sandbox"))), allow(dead_code))]
    fn keyed_has_skip_non_obj_enabled() = "ZIPP_NO_KEYED_HAS_SKIP_NON_OBJ"
}

env_off_switch! {
    /// `ZIPP_NO_ZERO_ALLOC_INTRINSIC_HAS=1`: bypass zero-allocation
    /// `callable_intrinsic_value` ("name") and borrowed-key `has_property`
    /// exotic/class/TypedArray arms (same-binary A/B).
    fn zero_alloc_intrinsic_has_enabled() = "ZIPP_NO_ZERO_ALLOC_INTRINSIC_HAS"
}

env_off_switch! {
    /// `ZIPP_NO_SPREAD_ARR_POOL=1`: clone dense arrays via raw `Vec::clone`
    /// instead of `Heap::take_arr_buf` in `spread_array_elements` (same-binary A/B).
    fn spread_arr_pool_enabled() = "ZIPP_NO_SPREAD_ARR_POOL"
}

env_off_switch! {
    /// `ZIPP_NO_ARRAY_SUBCLASS_SUPER_FAST=1`: bypass the direct `Array` subclass
    /// `super()` fast path in `super_parent_direct` and `ObjMap` recycling in
    /// `Heap::replace` (same-binary A/B).
    fn array_subclass_super_fast_enabled() = "ZIPP_NO_ARRAY_SUBCLASS_SUPER_FAST"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_D3_GETTER_WARM=1`: disable Tier O getter tier-up accounting in
    /// off-frame `jit_prop_slow_impl` getter fast paths and transient D3 deopt
    /// on pure-D3 `ClassGetter` cache fills in `jit_inline_mega_get_prop`
    /// (same-binary A/B).
    fn d3_getter_warm_enabled() = "ZIPP_NO_D3_GETTER_WARM"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_JIT_NEW_REGEXP_CTOR=1`: route `new RegExp(...)` via
    /// `jit_region_new_impl` through generic `Vm::construct` instead of the
    /// direct `new_regexp_value` fast path (same-binary A/B).
    fn jit_new_regexp_ctor_enabled() = "ZIPP_NO_JIT_NEW_REGEXP_CTOR"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_WEAKMAP_GET_MEMO=1`: disable `op = 3` `WeakMap.prototype.get`
    /// routing through the 2-way inline `coll_lookup_memo` stub (same-binary A/B).
    fn weakmap_get_memo_enabled() = "ZIPP_NO_WEAKMAP_GET_MEMO"
}

env_off_switch! {
    /// `ZIPP_NO_ARRAY_ARM_PLAIN_FAST=1`: disable `array_arm_method` plain-proto
    /// dispatch, `arr_mirror_live` `array_cb_lane` fast check, and 1-element
    /// `ready_arrays` D3 `Array.prototype.map` lane (same-binary A/B).
    fn array_arm_plain_fast_enabled() = "ZIPP_NO_ARRAY_ARM_PLAIN_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_SPREAD_ARRAY_FAST=1`: disable direct dense-Array spread in
    /// `array_append_op`, non-closing `array_iter_witness` recording, and
    /// `array_ctor` identity fast check in `Array.from` (same-binary A/B).
    fn spread_array_fast_enabled() = "ZIPP_NO_SPREAD_ARRAY_FAST"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_SPLIT_SINGLE_READY=1`: allocate 1-element no-match `split`
    /// results via `take_arr_buf` + `alloc_array_settled` instead of
    /// `alloc_array_single_thin` (same-binary A/B).
    fn split_single_ready_enabled() = "ZIPP_NO_SPLIT_SINGLE_READY"
}

#[cfg(not(feature = "safe-sandbox"))]
env_off_switch! {
    /// `ZIPP_NO_SIDE_TABLE_PLANNED_ARR=1`: allocate brand-new single-key
    /// `arr_props` side tables with unpooled `ObjMap::new_side_table()` instead
    /// of slab-backed planned 1-key maps (same-binary A/B).
    fn side_table_planned_arr_enabled() = "ZIPP_NO_SIDE_TABLE_PLANNED_ARR"
}

env_off_switch! {
    /// `ZIPP_NO_DEFINE_FN_NAME_FAST=1`: disable the fresh `Func`/`Closure`
    /// `name`/`length` fast path, `target == 2` intrinsic-value skip, and
    /// `version == 0` `obj_proto_desc_clean` cache hit in `Object.defineProperty`
    /// (same-binary A/B).
    fn define_fn_name_fast_enabled() = "ZIPP_NO_DEFINE_FN_NAME_FAST"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_OPT_ITER_DIRECT=1`: an iterator's `next` gets no entry that
    /// makes no result object (`Jit::iter_table`).
    fn opt_iter_direct_enabled() = "ZIPP_NO_OPT_ITER_DIRECT"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_OPT_RX_LIT_ELIDE=1`: disable Tier O single-use inline regex
    /// literal elision for `str.replace`/`str.match`/`str.matchAll`/`str.split`
    /// (same-binary A/B).
    fn opt_rx_lit_elide_enabled() = "ZIPP_NO_OPT_RX_LIT_ELIDE"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_OPT_SPLIT_DIRECT=1`: disable Tier O zero-`write_state` direct
    /// register-arg fast lane for `str.split(sep[, limit])` (same-binary A/B).
    fn opt_split_direct_enabled() = "ZIPP_NO_OPT_SPLIT_DIRECT"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// Keep the full result array for split calls using only count and tail.
    fn split_summary_enabled() = "ZIPP_NO_SPLIT_SUMMARY"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_OPT_RANGE_FOLD=1`: disable Tier O unsigned integer range-check
    /// folding (`Op::InRangeI`) and multi-range bounding-box guards
    /// (same-binary A/B).
    fn opt_range_fold_enabled() = "ZIPP_NO_OPT_RANGE_FOLD"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_OPT_STRCASE_PACKED_SWAR=1`: disable inline 2..=8B flat ASCII
    /// SWAR case-flip + `packed_ascii_slots` lookup in `Op::StrCase`
    /// (same-binary A/B).
    fn opt_strcase_packed_swar_enabled() = "ZIPP_NO_OPT_STRCASE_PACKED_SWAR"
}

#[cfg(all(not(feature = "safe-sandbox"), target_pointer_width = "64", target_endian = "little"))]
env_off_switch! {
    /// `ZIPP_NO_CONCAT_INLINE_HOT=1`: route `alloc_concat_inline_settled`
    /// through its out-of-line copy instead of inlining the hot recycled-slot
    /// fill into `try_concat_flat_wellformed` (same-binary A/B).
    fn concat_inline_hot_enabled() = "ZIPP_NO_CONCAT_INLINE_HOT"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_OPT_BITMASK_FOLD=1`: disable Tier O 64-bit integer equality
    /// bitmask folding (`Op::InBitmaskI`) across `CmpI` and `StrictEqBits`
    /// chains (same-binary A/B).
    fn opt_bitmask_fold_enabled() = "ZIPP_NO_OPT_BITMASK_FOLD"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_OPT_PARTIAL_INLINE_SETPROP=1`: disable partial inlining of
    /// callee hot return blocks ending in a terminal same-shape writable
    /// `SetProp` (and callee pure string `AddStrPure`, same-binary A/B).
    fn opt_partial_inline_setprop_enabled() = "ZIPP_NO_OPT_PARTIAL_INLINE_SETPROP"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_COLL_MEMO_STR_LONG=1`: disable `Vm::coll_lookup_memo` caching
    /// of `>8B` / non-ASCII flat `HeapObj::Str` keys keyed by frozen slot
    /// handle and version (same-binary A/B).
    fn coll_memo_str_long_enabled() = "ZIPP_NO_COLL_MEMO_STR_LONG"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_OPT_D3_MUT_TAIL_JMP=1`: disable zero-frame tail jumps
    /// (`jmp r11`) at unmutated commit-tail call sites in `d3-mut` Tier O
    /// bodies (same-binary A/B).
    fn opt_d3_mut_tail_jmp_enabled() = "ZIPP_NO_OPT_D3_MUT_TAIL_JMP"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_OPT_D3_REGEXP_REPLACE_NOMATCH=1`: disable Tier O D3 admission
    /// of pure zero-GC no-match `str.replace(re, repl)` via transient deopt
    /// (same-binary A/B).
    fn opt_d3_regexp_replace_nomatch_enabled() = "ZIPP_NO_OPT_D3_REGEXP_REPLACE_NOMATCH"
}

env_off_switch! {
    /// `ZIPP_NO_PROTO_BLOOM_GUARD=1`: disable the coarse L1D `ProtoTable::bloom`
    /// pre-check before touching `proto_of.vals` in hot property/keyed paths and
    /// `<stub:mega_prop>` absent checks (same-binary A/B).
    fn proto_bloom_guard_enabled() = "ZIPP_NO_PROTO_BLOOM_GUARD"
}

env_off_switch! {
    /// `ZIPP_NO_SLOT_TABLE_FRESH_STORE=1`: disable unconditional store-only
    /// `SlotTable::set_pos_fresh` in `insert_fresh` and fused
    /// `mark_side_props_and_step` (same-binary A/B).
    fn slot_table_fresh_store_enabled() = "ZIPP_NO_SLOT_TABLE_FRESH_STORE"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_CROSS3_DYN_FAST_FILL=1`: disable `<stub:cross3_dyn>` D3 direct
    /// `ecx` forwarding, Tier-O zero-mask shift bypass, and shared-stub
    /// sparse/SIMD `CROSS_DYN_WIDE_ZERO` window filling (same-binary A/B).
    fn cross3_dyn_fast_fill_enabled() = "ZIPP_NO_CROSS3_DYN_FAST_FILL"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_OPT_FAST_MONO_DEOPT=1`: disable evicting round-0 single-site
    /// Tier O chronic deopters at 16 deopts instead of `DEOPT_LIMIT` (64)
    /// (same-binary A/B).
    fn opt_fast_mono_deopt_enabled() = "ZIPP_NO_OPT_FAST_MONO_DEOPT"
}

env_off_switch! {
    /// `ZIPP_NO_FLATTEN_WTF8_FAST=1`: disable the 512-slot inline stack, ASCII
    /// leaf fast copy, and zero-rescan `JsStr::from_ascii` rope flattening in
    /// `Heap::write_wtf8` / `flatten_cold` (same-binary A/B).
    fn flatten_wtf8_fast_enabled() = "ZIPP_NO_FLATTEN_WTF8_FAST"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_PLAIN_ADD_DATA_KEYS=1`: skip the `shape::data_keys()` budget
    /// scope on `jit_set_index` plain dynamic-key plan creation (same-binary A/B).
    fn plain_add_data_keys_enabled() = "ZIPP_NO_PLAIN_ADD_DATA_KEYS"
}

#[cfg(jit_native)]
env_off_switch! {
    /// `ZIPP_NO_COLL_MEMO_SIZE_CAP=1`: populate `Vm::coll_lookup_memo` even for
    /// oversized `Map`/`Set` instances (> 8192 slots) (same-binary A/B).
    fn coll_memo_size_cap_enabled() = "ZIPP_NO_COLL_MEMO_SIZE_CAP"
}

env_off_switch! {
    /// `ZIPP_NO_CONCAT_CHAIN_SMALL_FLAT=1`: revert single-code-point scoping
    /// in `try_concat_flat_wellformed` and fresh flat builder seeding for small
    /// `Cons` heads in `jit_concat_chain_fast` (same-binary A/B).
    fn concat_chain_small_flat_enabled() = "ZIPP_NO_CONCAT_CHAIN_SMALL_FLAT"
}

/// Direct-mapped entry for hidden main-realm `HeapObj::RegExp` vehicles used
/// by Tier O single-use inline regex literal elision (`Vm::regexp_lit_cache`).
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
#[derive(Clone, Copy, Default)]
pub(crate) struct RegExpLitCacheSlot {
    pub(crate) func_id: u32,
    pub(crate) pat: u32,
    pub(crate) flg: u32,
    /// `0` = empty, `u32::MAX` = uncacheable (lone-surrogate exact source),
    /// otherwise a GC-rooted hidden main-realm `HeapObj::RegExp` index.
    pub(crate) vehicle: u32,
}

env_off_switch! {
    /// `ZIPP_NO_FLAT_KEY_SYM_BORROW=1`: stop borrowing `HeapObj::Symbol`
    /// `prop_key` in `Vm::flat_key_str` (falls back to `key_of` clone,
    /// same-binary A/B).
    fn flat_key_sym_borrow_enabled() = "ZIPP_NO_FLAT_KEY_SYM_BORROW"
}

env_off_switch! {
    /// `ZIPP_NO_SLICE_REPLACE_INPLACE=1`: disable `packed_ascii_hit` and
    /// `alloc_ascii_piece_settled` in `slice_str_units` /
    /// `known_ascii_slice_value` and pure-slice empty prefix/suffix deletion in
    /// `regex_replace_ascii_inner` (same-binary A/B).
    fn slice_replace_inplace_enabled() = "ZIPP_NO_SLICE_REPLACE_INPLACE"
}

env_off_switch! {
    /// `ZIPP_NO_RX_LIT_TEST_VEHICLE=1`: compiled `/re/.test(s)` looks its
    /// literal up by key at the probe and again at the call, as before
    /// `regexp_lit_test_direct`.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn rx_lit_test_vehicle_enabled() = "ZIPP_NO_RX_LIT_TEST_VEHICLE"
}

env_off_switch! {
    /// `ZIPP_NO_SIDE_PROP_PLAIN=1`: a named property stored on an Array, a
    /// Map or a Set takes `set_prop`'s whole walk (same-binary A/B).
    fn side_prop_plain_enabled() = "ZIPP_NO_SIDE_PROP_PLAIN"
}

#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
env_off_switch! {
    /// `ZIPP_NO_RX_ASCII_STRETCH=1`: search a non-ASCII subject as UTF-16
    /// throughout, never the ASCII stretch a search starts in by itself
    /// (same-binary A/B).
    fn rx_ascii_stretch_enabled() = "ZIPP_NO_RX_ASCII_STRETCH"
}

/// Cached `Map.get` / `Map.has` / `Set.has` answer for packed 1..=8B ASCII
/// string keys (`key_a = upvals_mirror[kidx]` with bit 63 = `STR_MIRROR_INLINE_BIT`,
/// `key_b = this_mirror[kidx]` = length 1..=8) or `TAG_INT_HI` i32 keys
/// (`key_a = key_bits` with bit 63 = 0, `key_b = 0`), guarded by
/// `Heap::version_of(coll_idx)`. `#[repr(C)]`, 32 bytes for x86-64 JIT probing.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CollLookupMemo {
    /// `(coll_idx << 2) | op` (`op`: 0=Map.get, 1=Map.has, 2=Set.has); `u32::MAX` = empty.
    pub(crate) coll_op: u32,
    pub(crate) coll_ver: u32,
    pub(crate) key_a: u64,
    pub(crate) key_b: u64,
    pub(crate) ans: u64,
}

#[cfg(jit_native)]
impl CollLookupMemo {
    pub(crate) const EMPTY: CollLookupMemo = CollLookupMemo {
        coll_op: u32::MAX,
        coll_ver: 0,
        key_a: 0,
        key_b: 0,
        ans: 0,
    };
}

/// Cached own DATA property slot for dictionary-mode (`shape::DICT`) objects
/// (`NodePath`, `Scope`, `Parser`, `Printer`, `File`, `opts`), guarded by
/// `Heap::version_of(idx)`. `writable == 1` iff own writable data slot.
/// `#[repr(C)]`, 32 bytes for direct x86-64 probing.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DictPropMemo {
    pub(crate) idx: u32,
    pub(crate) key_id: u32,
    pub(crate) ver: u32,
    pub(crate) slot: u32,
    pub(crate) vals_ptr: u64,
    pub(crate) writable: u64,
}

#[cfg(jit_native)]
impl DictPropMemo {
    pub(crate) const EMPTY: DictPropMemo = DictPropMemo {
        idx: u32::MAX,
        key_id: 0,
        ver: 0,
        slot: u32::MAX,
        vals_ptr: 0,
        writable: 0,
    };
}

/// Buckets of `Vm::shape_prop_memo` (2-way set associative by `(shape, key_id)`).
/// Each bucket holds 2 consecutive 16B `ShapePropMemo` ways (32 bytes total).
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_MEMO_BUCKETS: usize = 8192;

/// Compact buckets of `Vm::shape_prop_memo` (2048 × 2 × 16B = 64 KB).
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_MEMO_BUCKETS_COMPACT: usize = 2048;

/// Total slots of `Vm::shape_prop_memo` (`SHAPE_PROP_MEMO_BUCKETS * 2`).
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_MEMO_SLOTS: usize = SHAPE_PROP_MEMO_BUCKETS * 2;

/// Total compact slots of `Vm::shape_prop_memo` (`SHAPE_PROP_MEMO_BUCKETS_COMPACT * 2`).
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_MEMO_SLOTS_COMPACT: usize = SHAPE_PROP_MEMO_BUCKETS_COMPACT * 2;

/// Sentinel `ShapePropMemo::slot` for a proved-absent key on a default/null
/// prototype plain object (`FID_MIRROR_NONE`).
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_ABSENT: u32 = 0x8000_0000;

/// Sentinel `ShapePropMemo::slot` when `shape` lacks the key and `es5_proto_memo`
/// should be probed next on `proto_of[idx]`.
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_ES5_PROTO: u32 = 0x8000_0001;

/// Sentinel `ShapePropMemo::slot` when `shape` lacks the key on a class instance
/// and `class_prop_memo` should be probed next by `(class_id, key_id)`.
#[cfg(jit_native)]
pub(crate) const SHAPE_PROP_CLASS_MISS: u32 = 0x8000_0002;

/// One way of `Vm::class_set_memo`, for an instance of this shape (so: these
/// own keys, `key_id`'s not among them) and this class, while the class has
/// this version and the class prototypes this epoch.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ClassSetMemo {
    /// The first two words of the receiver's `HotMirror`, compared as one.
    pub shape: u32,
    pub mirror_fid: u32,
    pub key_id: u32,
    pub class_ver: u32,
    pub epoch: u32,
    pub _pad: u32,
    /// The setter the store calls, 0 for a store only the general path makes
    /// (no setter, a native one, an arrow).
    pub setter: u64,
}
#[cfg(jit_native)]
const _: () = assert!(core::mem::size_of::<ClassSetMemo>() == 32);

/// Ways of `Vm::class_set_memo`.
#[cfg(jit_native)]
pub(crate) const CLASS_SET_MEMO_SLOTS: usize = 512;

/// Buckets of `Vm::class_prop_memo` (2-way set-associative, 2 × 32B = 64B cache line
/// per bucket) keyed by `(class_id, key_id)`.
#[cfg(jit_native)]
pub(crate) const CLASS_PROP_MEMO_BUCKETS: usize = 4096;

/// Compact buckets of `Vm::class_prop_memo` (1024 × 2 × 32B = 64 KB, L2-resident).
#[cfg(jit_native)]
pub(crate) const CLASS_PROP_MEMO_BUCKETS_COMPACT: usize = 1024;

/// Total slots of `Vm::class_prop_memo` (`CLASS_PROP_MEMO_BUCKETS * 2`).
#[cfg(jit_native)]
pub(crate) const CLASS_PROP_MEMO_SLOTS: usize = CLASS_PROP_MEMO_BUCKETS * 2;

/// Total compact slots of `Vm::class_prop_memo` (`CLASS_PROP_MEMO_BUCKETS_COMPACT * 2`).
#[cfg(jit_native)]
pub(crate) const CLASS_PROP_MEMO_SLOTS_COMPACT: usize = CLASS_PROP_MEMO_BUCKETS_COMPACT * 2;

/// Cached class-chain method or proved-absent lookup result (`value_bits`)
/// keyed by `(class_id, key_id)`, guarded by `version_of(class_id)`,
/// `Vm::class_proto_epoch`, and (when `check_chain != 0`) `Heap::chain_epoch`.
/// `#[repr(C)]`, 32 bytes for direct x86-64 JIT probing.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ClassPropMemo {
    pub(crate) class_id: u32,
    pub(crate) key_id: u32,
    pub(crate) class_ver: u32,
    pub(crate) chain_epoch: u32,
    pub(crate) class_epoch: u32,
    pub(crate) check_chain: u32,
    pub(crate) value_bits: u64,
}

#[cfg(jit_native)]
impl ClassPropMemo {
    pub(crate) const EMPTY: ClassPropMemo = ClassPropMemo {
        class_id: u32::MAX,
        key_id: 0,
        class_ver: 0,
        chain_epoch: 0,
        class_epoch: 0,
        check_chain: 0,
        value_bits: 0,
    };
}

/// Direct-mapped megamorphic `(shape, key_id) -> (slot, writable)` cache probed
/// inline from x86-64 `mega_get_prop_stub` / `mega_set_prop_stub`. Shared across
/// all functions in the VM via canonical property key IDs. `#[repr(C)]`, 16 bytes.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ShapePropMemo {
    pub(crate) shape: u32,
    pub(crate) key_id: u32,
    pub(crate) slot: u32,
    pub(crate) writable: u32,
}

#[cfg(jit_native)]
impl ShapePropMemo {
    pub(crate) const EMPTY: ShapePropMemo = ShapePropMemo {
        shape: 0,
        key_id: 0,
        slot: u32::MAX,
        writable: 0,
    };
}

/// Active state for a frame-free derived-class constructor activation
/// (`Vm::call_derived_ctor_windowed` and `<stub:super_ctor>`). Kept in the
/// fixed `#[repr(C)]` `Vm::derived_ctor_stack` (64 bytes/slot so `idx << 6`
/// addresses a slot in one shift) and rooted by `mark_roots` so `SuperCtor`,
/// `SuperCtorFetch`, `frame_new_target`, and `super_ctor_complete` run without
/// pushing a `Frame`, and a mid-body bail can materialize the exact `Frame`.
#[cfg(jit_native)]
#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct DerivedCtorState {
    pub(crate) frame_depth: usize,
    pub(crate) tierc_stack_len: usize,
    pub(crate) new_target: Value,
    pub(crate) home_class: Value,
    pub(crate) this_obj: Value,
    pub(crate) super_this_override: Value,
    pub(crate) callee_idx: u32,
    pub(crate) super_done: u8,
    pub(crate) this_tdz_skipped: u8,
    pub(crate) has_private_names: u8,
    pub(crate) has_field_thunk: u8,
    pub(crate) _pad: u64,
}

#[cfg(jit_native)]
impl DerivedCtorState {
    const EMPTY: Self = Self {
        frame_depth: 0,
        tierc_stack_len: 0,
        new_target: Value::UNDEFINED,
        home_class: Value::UNDEFINED,
        this_obj: Value::UNDEFINED,
        super_this_override: Value::UNDEFINED,
        callee_idx: 0,
        super_done: 0,
        this_tdz_skipped: 0,
        has_private_names: 0,
        has_field_thunk: 0,
        _pad: 0,
    };
}

/// Capacity of [`DerivedCtorStack`]. Deeper `extends` hierarchies fall back to
/// frame-backed `setup_call` cleanly.
#[cfg(jit_native)]
pub(crate) const DERIVED_CTOR_STACK_MAX: usize = 64;

/// Fixed heap-allocated stack of frame-free derived constructor activations so
/// `<stub:super_ctor>` can inspect/push/pop `DerivedCtorState` directly from
/// native x86-64 code via `Vm::derived_ctor_stack_raw` without inflating `Vm`.
#[cfg(jit_native)]
#[repr(C)]
pub(crate) struct DerivedCtorStack {
    pub(crate) depth: u32,
    pub(crate) _pad: u32,
    pub(crate) slots: [DerivedCtorState; DERIVED_CTOR_STACK_MAX],
}

#[cfg(jit_native)]
impl DerivedCtorStack {
    pub(crate) const EMPTY: Self = Self {
        depth: 0,
        _pad: 0,
        slots: [DerivedCtorState::EMPTY; DERIVED_CTOR_STACK_MAX],
    };

    pub(crate) fn new_boxed() -> Box<Self> {
        Box::new(Self::EMPTY)
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.depth as usize
    }

    #[inline(always)]
    pub(crate) fn as_slice(&self) -> &[DerivedCtorState] {
        &self.slots[..self.depth as usize]
    }

    #[inline(always)]
    pub(crate) fn last(&self) -> Option<&DerivedCtorState> {
        let d = self.depth as usize;
        (d > 0).then(|| &self.slots[d - 1])
    }

    #[inline(always)]
    pub(crate) fn last_mut(&mut self) -> Option<&mut DerivedCtorState> {
        let d = self.depth as usize;
        if d > 0 {
            Some(&mut self.slots[d - 1])
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn push(&mut self, state: DerivedCtorState) -> bool {
        let d = self.depth as usize;
        if d >= DERIVED_CTOR_STACK_MAX {
            return false;
        }
        self.slots[d] = state;
        self.depth = (d + 1) as u32;
        true
    }

    #[inline(always)]
    pub(crate) fn pop(&mut self) -> Option<DerivedCtorState> {
        let d = self.depth as usize;
        if d == 0 {
            return None;
        }
        self.depth = (d - 1) as u32;
        Some(self.slots[d - 1])
    }
}

/// Call-frame stack with an explicit `#[repr(C)]` mirrored length so native
/// stubs (`<stub:new_class>`) can read `frames.len()` without relying on
/// `Vec`'s private field layout.
#[repr(C)]
pub(crate) struct FrameStack {
    pub(crate) len: usize,
    inner: Vec<Frame>,
}

impl FrameStack {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            len: 0,
            inner: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, frame: Frame) {
        #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
        push_frame(&mut self.inner, frame);
        #[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
        self.inner.push(frame);
        self.len = self.inner.len();
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<Frame> {
        let out = self.inner.pop();
        self.len = self.inner.len();
        out
    }

    #[inline]
    pub(crate) fn truncate(&mut self, n: usize) {
        self.inner.truncate(n);
        self.len = self.inner.len();
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn reserve(&mut self, additional: usize) {
        self.inner.reserve(additional);
    }
}

impl std::ops::Deref for FrameStack {
    type Target = [Frame];
    #[inline]
    fn deref(&self) -> &[Frame] {
        &self.inner
    }
}

impl std::ops::DerefMut for FrameStack {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Frame] {
        &mut self.inner
    }
}

impl<'a> IntoIterator for &'a FrameStack {
    type Item = &'a Frame;
    type IntoIter = std::slice::Iter<'a, Frame>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.inner.iter()
    }
}

impl<'a> IntoIterator for &'a mut FrameStack {
    type Item = &'a mut Frame;
    type IntoIter = std::slice::IterMut<'a, Frame>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.inner.iter_mut()
    }
}

/// Cached `%Function.prototype%` slot indices and pristine native `Value` bits
/// for `.call`, `.apply`, and `.bind`, guarded by `version_of(fn_proto)`.
#[cfg(jit_native)]
#[derive(Clone, Copy)]
pub(crate) struct CiPristine {
    pub(crate) ver: u32,
    pub(crate) call_slot: u32,
    pub(crate) apply_slot: u32,
    pub(crate) bind_slot: u32,
    pub(crate) call_bits: u64,
    pub(crate) apply_bits: u64,
    pub(crate) bind_bits: u64,
}

#[cfg(jit_native)]
impl CiPristine {
    pub(crate) const EMPTY: CiPristine = CiPristine {
        ver: u32::MAX,
        call_slot: u32::MAX,
        apply_slot: u32::MAX,
        bind_slot: u32::MAX,
        call_bits: 0,
        apply_bits: 0,
        bind_bits: 0,
    };
}

/// Direct-mapped slot count of [`Vm::ta_read_cache`] (power of two).
/// 128 slots (4 KiB, L1d-resident) avoids collisions when neural-net / DSP
/// loops alternate across 20–40+ TypedArrays (`Float32Array`, `Uint16Array`,
/// `Int32Array`, etc.), stored out-of-line behind a `Box` so `Vm` stays compact.
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
pub(crate) const TA_READ_CACHE_LEN: usize = 128;

#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
#[inline(always)]
pub(crate) fn ta_read_cache_slot(ta_idx: u32) -> usize {
    ((ta_idx ^ (ta_idx >> 7)) as usize) & (TA_READ_CACHE_LEN - 1)
}

/// One slot of [`Vm::ta_read_cache`]: a fixed-length, non-resizable, non-shared
/// `TypedArray`'s pre-offset data pointer and element length, valid while
/// `epoch == vm.ab_detach_epoch`. Sized to 32 bytes (power of two) with fixed
/// `#[repr(C)]` layout probed directly by JIT stubs and region prologues.
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct TaReadSlot {
    pub(crate) ptr: *mut u8,
    pub(crate) len: usize,
    pub(crate) ta_idx: u32,
    pub(crate) epoch: u32,
    pub(crate) kind: u8,
    pub(crate) writable: bool,
}

#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
impl TaReadSlot {
    pub(crate) const EMPTY: TaReadSlot = TaReadSlot {
        ptr: std::ptr::null_mut(),
        len: 0,
        ta_idx: u32::MAX,
        epoch: 0,
        kind: 0,
        writable: false,
    };

    /// Read element `i` (`i < self.len`) from a validated non-resizable,
    /// non-shared, non-detached TypedArray slot.
    ///
    /// # Safety
    /// `self.epoch == vm.ab_detach_epoch` and `i < self.len`.
    #[inline(always)]
    pub(crate) unsafe fn read_in_bounds(self, i: usize) -> Value {
        let p = self.ptr as *const u8;
        match self.kind {
            7 => {
                let raw = unsafe { (p as *const u32).add(i).read_unaligned().to_le() };
                if raw == 0 {
                    Value::int(0)
                } else {
                    Value::num(f32::from_bits(raw) as f64)
                }
            }
            4 => Value::int(unsafe {
                (p as *const u16).add(i).read_unaligned().to_le()
            } as i32),
            1 | 2 => Value::int(unsafe { *p.add(i) } as i32),
            5 => Value::int(unsafe {
                (p as *const i32).add(i).read_unaligned().to_le()
            }),
            6 => {
                let u = unsafe { (p as *const u32).add(i).read_unaligned().to_le() };
                if u <= i32::MAX as u32 {
                    Value::int(u as i32)
                } else {
                    Value::num(u as f64)
                }
            }
            8 => Value::num(unsafe {
                f64::from_bits((p as *const u64).add(i).read_unaligned().to_le())
            }),
            0 => Value::int(unsafe { *p.add(i) as i8 } as i32),
            _ => Value::int(unsafe {
                (p as *const i16).add(i).read_unaligned().to_le()
            } as i32),
        }
    }

    /// Write element `i` (`i < self.len`) into a validated writable,
    /// fixed-length, non-resizable, non-shared, non-detached TypedArray slot.
    /// Returns `false` (no-op) for doubles written to integer kinds so the
    /// general path handles `ToInt32`/`ToUint8Clamp` edge cases.
    ///
    /// # Safety
    /// `self.epoch == vm.ab_detach_epoch`, `self.writable`, and `i < self.len`.
    #[inline(always)]
    pub(crate) unsafe fn write_in_bounds_fast(self, i: usize, v: Value) -> bool {
        let p = self.ptr;
        match self.kind {
            5 | 6 if v.is_int() => {
                unsafe { (p as *mut u32).add(i).write_unaligned((v.as_int() as u32).to_le()) };
                true
            }
            8 if v.is_number() => {
                let f = if v.is_int() { v.as_int() as f64 } else { v.as_f64() };
                unsafe { (p as *mut u64).add(i).write_unaligned(f.to_bits().to_le()) };
                true
            }
            7 if v.is_number() => {
                let f = if v.is_int() { v.as_int() as f32 } else { v.as_f64() as f32 };
                unsafe { (p as *mut u32).add(i).write_unaligned(f.to_bits().to_le()) };
                true
            }
            0 | 1 if v.is_int() => {
                unsafe { *p.add(i) = v.as_int() as u8 };
                true
            }
            2 if v.is_int() => {
                unsafe { *p.add(i) = v.as_int().clamp(0, 255) as u8 };
                true
            }
            3 | 4 if v.is_int() => {
                unsafe { (p as *mut u16).add(i).write_unaligned((v.as_int() as u16).to_le()) };
                true
            }
            _ => false,
        }
    }
}

/// Slots of [`Vm::dv_windows`] (a power of two).
#[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
pub(crate) const DV_WINDOWS: usize = 4;

/// A DataView's bytes for compiled code (`Op::DvBase`, `Op::DvLen`): the view
/// `bits` is pristine (its version is `ver`: no own property, the prototype it
/// was made with), its length fixed, and its buffer neither resizable, shared
/// nor immutable. Holds while `epoch == vm.ab_detach_epoch`, which every
/// collection and every buffer detach or resize moves.
#[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DvWindow {
    pub(crate) bits: u64,
    pub(crate) ptr: *mut u8,
    pub(crate) len: usize,
    pub(crate) ver: u32,
    pub(crate) epoch: u32,
}

#[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
impl DvWindow {
    pub(crate) const EMPTY: DvWindow =
        DvWindow { bits: 0, ptr: std::ptr::null_mut(), len: 0, ver: 0, epoch: 0 };
}

/// One cached fixed-length non-resizable non-shared DataView window, valid
/// while `epoch == vm.ab_detach_epoch` and `vm.dv_tracking.is_empty()`.
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
#[derive(Clone, Copy)]
pub(crate) struct DvCacheSlot {
    pub(crate) ptr: *mut u8,
    pub(crate) byte_len: usize,
    pub(crate) view_idx: u32,
    pub(crate) epoch: u32,
    pub(crate) pristine_ver: u32,
    pub(crate) writable: bool,
}

#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
impl DvCacheSlot {
    pub(crate) const EMPTY: DvCacheSlot = DvCacheSlot {
        ptr: std::ptr::null_mut(),
        byte_len: 0,
        view_idx: u32::MAX,
        epoch: 0,
        pristine_ver: u32::MAX,
        writable: false,
    };

    /// Read a numeric DataView getter (`slot` in `0..=7`: i8, u8, i16, u16,
    /// i32, u32, f32, f64) at `pos`, returning `None` if out of bounds.
    ///
    /// # Safety
    /// `self.epoch == vm.ab_detach_epoch` and `vm.dv_tracking.is_empty()`.
    #[inline(always)]
    pub(crate) unsafe fn read_fast(self, slot: usize, pos: usize, little: bool) -> Option<Value> {
        let p = self.ptr as *const u8;
        match slot {
            7 => {
                if self.byte_len < 8 || pos > self.byte_len - 8 {
                    return None;
                }
                let raw = unsafe { (p.add(pos) as *const u64).read_unaligned() };
                let bits = if little { u64::from_le(raw) } else { u64::from_be(raw) };
                Some(Value::num(f64::from_bits(bits)))
            }
            6 => {
                if self.byte_len < 4 || pos > self.byte_len - 4 {
                    return None;
                }
                let raw = unsafe { (p.add(pos) as *const u32).read_unaligned() };
                let bits = if little { u32::from_le(raw) } else { u32::from_be(raw) };
                Some(Value::num(f32::from_bits(bits) as f64))
            }
            4 => {
                if self.byte_len < 4 || pos > self.byte_len - 4 {
                    return None;
                }
                let raw = unsafe { (p.add(pos) as *const u32).read_unaligned() };
                let u = if little { u32::from_le(raw) } else { u32::from_be(raw) };
                Some(Value::int(u as i32))
            }
            5 => {
                if self.byte_len < 4 || pos > self.byte_len - 4 {
                    return None;
                }
                let raw = unsafe { (p.add(pos) as *const u32).read_unaligned() };
                let u = if little { u32::from_le(raw) } else { u32::from_be(raw) };
                // All u32 values are exactly representable. Select the integer
                // tag or the double directly for data with unpredictable high bits.
                let int = Value::int(u as i32).bits();
                let double = (u as f64).to_bits();
                let high = ((u as i32) >> 31) as u64;
                Some(Value::from_bits((int & !high) | (double & high)))
            }
            2 => {
                if self.byte_len < 2 || pos > self.byte_len - 2 {
                    return None;
                }
                let raw = unsafe { (p.add(pos) as *const u16).read_unaligned() };
                let u = if little { u16::from_le(raw) } else { u16::from_be(raw) };
                Some(Value::int(u as i16 as i32))
            }
            3 => {
                if self.byte_len < 2 || pos > self.byte_len - 2 {
                    return None;
                }
                let raw = unsafe { (p.add(pos) as *const u16).read_unaligned() };
                let u = if little { u16::from_le(raw) } else { u16::from_be(raw) };
                Some(Value::int(u as i32))
            }
            0 => {
                if pos >= self.byte_len {
                    return None;
                }
                Some(Value::int(unsafe { *p.add(pos) } as i8 as i32))
            }
            1 => {
                if pos >= self.byte_len {
                    return None;
                }
                Some(Value::int(unsafe { *p.add(pos) } as i32))
            }
            _ => None,
        }
    }

    /// Write a numeric DataView setter (`slot` in `10..=17`) at `pos`.
    /// Returns `false` (no-op) when OOB, non-writable, or value needs coercion.
    ///
    /// # Safety
    /// `self.epoch == vm.ab_detach_epoch`, `self.writable`, and `vm.dv_tracking.is_empty()`.
    #[inline(always)]
    pub(crate) unsafe fn write_fast(self, slot: usize, pos: usize, little: bool, v: Value) -> bool {
        if !self.writable {
            return false;
        }
        let p = self.ptr;
        match slot {
            17 if v.is_number() => {
                if self.byte_len < 8 || pos > self.byte_len - 8 {
                    return false;
                }
                let f = if v.is_int() { v.as_int() as f64 } else { v.as_f64() };
                let raw = if little { f.to_bits().to_le() } else { f.to_bits().to_be() };
                unsafe { (p.add(pos) as *mut u64).write_unaligned(raw) };
                true
            }
            16 if v.is_number() => {
                if self.byte_len < 4 || pos > self.byte_len - 4 {
                    return false;
                }
                let f = (if v.is_int() { v.as_int() as f64 } else { v.as_f64() }) as f32;
                let raw = if little { f.to_bits().to_le() } else { f.to_bits().to_be() };
                unsafe { (p.add(pos) as *mut u32).write_unaligned(raw) };
                true
            }
            14 | 15 if v.is_int() => {
                if self.byte_len < 4 || pos > self.byte_len - 4 {
                    return false;
                }
                let u = v.as_int() as u32;
                let raw = if little { u.to_le() } else { u.to_be() };
                unsafe { (p.add(pos) as *mut u32).write_unaligned(raw) };
                true
            }
            12 | 13 if v.is_int() => {
                if self.byte_len < 2 || pos > self.byte_len - 2 {
                    return false;
                }
                let u = v.as_int() as u16;
                let raw = if little { u.to_le() } else { u.to_be() };
                unsafe { (p.add(pos) as *mut u16).write_unaligned(raw) };
                true
            }
            10 | 11 if v.is_int() => {
                if pos >= self.byte_len {
                    return false;
                }
                unsafe { *p.add(pos) = v.as_int() as u8 };
                true
            }
            _ => false,
        }
    }
}

/// Hard cap on simultaneous JS frames. Throws a catchable RangeError rather
/// than growing unbounded. 100k is far beyond any non-pathological recursion
/// and the flat register file makes each frame cheap.
#[cfg(feature = "safe-sandbox")]
const MAX_FRAMES: usize = 4_096;
#[cfg(not(feature = "safe-sandbox"))]
const MAX_FRAMES: usize = 100_000;

/// Hard cap on NESTED `run_loop` entries (native re-entries: builtin
/// callbacks, generator/async resumes, direct evals, JIT bail-outs). Each one
/// is a Rust frame on the OS stack — unlike interpreter calls, which stay flat
/// inside one `run_loop` — so runaway recursion routed through a re-entry
/// (e.g. a generator body that re-enters its driver) must hit this catchable
/// RangeError before the native stack overflows. The native footprint of one
/// re-entry varies substantially across builtin call paths.
#[cfg(feature = "safe-sandbox")]
// Two stacks bound this in the wasm build: the linear-memory shadow stack
// (`-zstack-size=16777216`, 16 MiB, in build-variants.sh and both
// .cargo/config.toml files) and the embedder's machine stack, which V8 caps
// near 1 MiB for wasm frames. Measured on 2026-09-13 with both re-entry caps
// lifted (tests/node/native-depth.cjs): every shape tried — nested Proxy get
// traps, generator-in-generator, sort comparators, replace callbacks, JSON
// toJSON, Python generators inside `sum`/`any` and Python `__iter__` chains —
// ran 256 levels deep and failed between 384 and 512 with a catchable
// RangeError from the machine stack; with node's stack raised to 8 MB the
// shadow stack lasted past 1536. Thirty-two therefore keeps an order of
// magnitude below the first limit. Python-shaped code needs the room: every
// generator resumed by a builtin (`sum(x for ...)`, `''.join(...)`, a
// `for` over a tensor's generator `__iter__`) is one nested entry, and a
// research script nests four or five in ordinary use, where the earlier
// ceiling of three (validated on a 1 MiB shadow stack) failed.
const MAX_RUN_LOOP_DEPTH: u32 = 32;
#[cfg(not(feature = "safe-sandbox"))]
const MAX_RUN_LOOP_DEPTH: u32 = 4096;

/// Hard cap on Rust recursion through guest-controlled object meta-operations.
/// Ordinary JavaScript calls use the VM's explicit frame stack, but transparent
/// Proxy forwarding and a few exotic/prototype algorithms call their Rust
/// implementation recursively. A guest can build an arbitrarily deep wrapper
/// chain before performing one `get`/`has`/`define`/etc.; without a separate
/// budget that single bytecode instruction can exhaust the native/Wasm stack.
#[cfg(feature = "safe-sandbox")]
const MAX_NATIVE_RECURSION_DEPTH: u32 = 32;
#[cfg(not(feature = "safe-sandbox"))]
const MAX_NATIVE_RECURSION_DEPTH: u32 = 4096;

/// Hard cap on builtins entered from builtins (`with_builtin_call_guard`): a
/// `toString` that is itself a builtin, an iterator helper stepping the helper
/// under it. Such a call pushes no interpreter frame and starts no `run_loop`,
/// so neither cap above ever saw it, and
/// `String({toString: String.prototype.trim})` ran off the stack.
///
/// A declared stack is bounded by its floor, which is exact, so the cap is only
/// for a host that declared none (`builtin_call_cap`). In a WebAssembly module
/// it always applies as well: the floor watches the module's own stack, and the
/// machine stack under it, which the embedder owns, cannot be measured from
/// here. It is higher than the two caps above because honest programs chain
/// this way (an iterator pipeline, nested arrays printed) and a level is one
/// call, not a whole interpreter activation.
#[cfg(target_arch = "wasm32")]
pub const MAX_BUILTIN_CALL_DEPTH: u32 = 200;
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_BUILTIN_CALL_DEPTH: u32 = 4096;

/// How deep builtins may enter builtins in a VM made on this thread now.
fn builtin_call_cap() -> u32 {
    if cfg!(target_arch = "wasm32") || helpers_misc::declared_stack_floor() == 0 {
        MAX_BUILTIN_CALL_DEPTH
    } else {
        u32::MAX
    }
}

/// Hard cap on CONSECUTIVE tail-reuse activations (`try_tail_reuse`) with no
/// intervening frame pop. Proper tail calls run in O(1) frames, so runaway
/// strict-mode tail recursion (`return f()` forever) never trips MAX_FRAMES —
/// it would hang. Engines that shipped without PTC (node/V8) throw RangeError
/// on that shape at ~10k depth; this budget matches that OUTCOME while staying
/// ~100x above node's tolerance, so legitimate deep-but-terminating tail loops
/// keep their constant-stack win.
const MAX_TAIL_REUSE_STREAK: u32 = 1_000_000;

/// Extra global slots reserved past `global_count` as JIT scratch "field globals"
/// for object scalar-replacement (SROA). A field-promoted region uses pool slots
/// `[global_count, global_count + n_fields)`; regions reuse the pool (synced per
/// native run, never concurrent), so this caps fields-per-region, not total.
const FIELD_POOL: usize = 64;

/// Extra global slots reserved past the JIT field pool for every binding created
/// after compile time: globals *created or first referenced inside `eval`* /
/// `new Function` (sloppy `x = 1`, `var x`, hoisted function declarations, reads
/// of builtins the main program never named), ShadowRealm names, and EVERY
/// top-level binding of a loader-loaded ES module (exported or not) plus its
/// namespace/source bookkeeping slots.
///
/// The LENGTH grows as slots are handed out (`Vm::alloc_global_pool_slot`), so
/// GC root scans and resident-byte accounting see only slots in use, and
/// exhaustion throws. One bundled module can declare thousands of top-level
/// functions, and an embedder that runs each script through `eval_in_context`
/// gives every script's `var` and function declarations a pool slot: a
/// 1024-slot pool failed real module graphs and script sets outright.
///
/// NOT LARGER than this without fixing eval-global rooting first: past about
/// 21,000 pool slots a function declared by one `eval` is collected while its
/// slot still names it (it reads back as a swept object), which turns the
/// clean "too many global bindings" error into silent wrong results. The
/// defect is older than the pool size — reproduced by raising this constant
/// alone on the base commit — but only a large pool makes it reachable.
const EVAL_POOL: usize = 1 << 14;

/// Pool slots whose CAPACITY is reserved at startup. The x86-64 JIT pins the
/// base pointers of `globals` and `global_gens`, so a JIT build reserves the
/// whole pool and the two never reallocate; a native build's reservation is
/// untouched address space either way. The hardened and wasm profiles, where
/// a reservation is real committed memory, have no JIT: they reserve a small
/// pool and let the two vectors grow past it as slots are handed out.
#[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
const EVAL_POOL_RESERVE: usize = EVAL_POOL;
#[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
const EVAL_POOL_RESERVE: usize = 1024;
#[cfg(jit_native)]
const _: () = assert!(
    EVAL_POOL_RESERVE == EVAL_POOL,
    "the JIT pins `globals`: reserve the whole eval pool"
);

/// A module's top-level bindings, as a direct `eval` in its code sees them
/// (`Vm::module_scopes`). Kept only for a module that holds a direct eval.
pub(crate) struct ModuleScope {
    /// Name to live global slot: the module's declarations and its imports.
    pub(crate) slots: rustc_hash::FxHashMap<Box<str>, u32>,
    /// The names among them that cannot be assigned: `const`s and imports.
    pub(crate) consts: std::sync::Arc<rustc_hash::FxHashSet<Box<str>>>,
}

/// What an unnamed run-time pool slot binds (see `Vm::pool_slot_names`).
pub(crate) enum PoolSlotName {
    /// A module-scope declaration: uninitialized means its TDZ.
    Module(Box<str>),
    /// A ShadowRealm / createRealm name: uninitialized means never declared.
    Realm(Box<str>),
}

/// Sentinel `closure` value for a frame whose callee is a plain (capture-free)
/// function rather than a closure. Real heap indices are always `< u32::MAX`.
const NO_CLOSURE: u32 = u32::MAX;

/// The longest eval source `Vm::direct_eval_cache` keeps, and how many
/// sources it keeps: of direct evals, and of indirect ones. Nothing leaves the
/// cache, so a program that generates thousands of indirect evals must not
/// take the room of the direct evals it repeats.
pub(crate) const DIRECT_EVAL_CACHE_MAX_SOURCE: usize = 1024;
pub(crate) const DIRECT_EVAL_CACHE_MAX_ENTRIES: usize = 4096;
pub(crate) const INDIRECT_EVAL_CACHE_MAX_ENTRIES: usize = 1024;

/// What decides what an eval compiles to, beyond the conditions its caller
/// checks: see `Vm::direct_eval_cache`. An indirect eval has no function or
/// site (`u32::MAX`, `u16::MAX`).
#[derive(PartialEq, Eq, Hash)]
pub(crate) struct DirectEvalKey<'a> {
    pub(crate) func_id: u32,
    pub(crate) site: u16,
    pub(crate) flags: u8,
    pub(crate) mask: u64,
    pub(crate) src: &'a str,
}

impl DirectEvalKey<'_> {
    pub(crate) fn is_indirect(&self) -> bool {
        self.func_id == u32::MAX
    }

    pub(crate) fn hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        Hash::hash(self, &mut h);
        h.finish()
    }
}

/// One cached `eval` program inside `Vm::direct_eval_entries`, linked in an
/// intrusive singly-linked bucket chain headed by `Vm::direct_eval_cache`.
pub(crate) struct DirectEvalEntry {
    func_id: u32,
    site: u16,
    flags: u8,
    mask: u64,
    pub(crate) src: Box<str>,
    pub(crate) base_func: u32,
    pub(crate) next: u32,
    /// What each run declares first; `None` for nothing.
    pub(crate) decls: Option<std::sync::Arc<EvalDecls>>,
}

impl DirectEvalEntry {
    pub(crate) fn new(key: &DirectEvalKey) -> Self {
        Self {
            func_id: key.func_id,
            site: key.site,
            flags: key.flags,
            mask: key.mask,
            src: key.src.into(),
            base_func: 0,
            next: u32::MAX,
            decls: None,
        }
    }

    pub(crate) fn key(&self) -> DirectEvalKey<'_> {
        DirectEvalKey {
            func_id: self.func_id,
            site: self.site,
            flags: self.flags,
            mask: self.mask,
            src: &self.src,
        }
    }
}

/// The declarations of an installed eval program (`Vm::declare_eval`).
pub(crate) struct EvalDecls {
    /// Live global slots: the `var`s; then a script's `let`s, classes and
    /// `const`s, and which of those are `const`s.
    pub(crate) vars: Vec<u32>,
    pub(crate) lexicals: Vec<u32>,
    pub(crate) consts: Vec<u32>,
    /// Names bound in the caller's EvalScope.
    pub(crate) names: Vec<String>,
    /// The program's functions, `start..count` in `eval_funcs`: a declared
    /// one names its global.
    pub(crate) start: usize,
    pub(crate) count: usize,
}

impl EvalDecls {
    pub(crate) fn is_empty(&self, eval_funcs: &[&crate::bytecode::FuncProto]) -> bool {
        self.vars.is_empty()
            && self.lexicals.is_empty()
            && self.consts.is_empty()
            && self.names.is_empty()
            && eval_funcs[self.start..self.count].iter().all(|f| f.name_global.is_none())
    }
}

#[inline(always)]
pub(crate) fn pack_u32_pair(a: u32, b: u32) -> u64 {
    (u64::from(a) << 32) | u64::from(b)
}

#[inline(always)]
pub(crate) fn pack_deleted_intrinsic(idx: u32, bit: u8) -> u64 {
    (u64::from(idx) << 1) | u64::from(bit)
}

/// Exact roots for one active Tier-C native activation.
/// `active` is explicit because a compiled script/plain activation can have no
/// Closure identity while still suspending an outer frame-free activation.
#[cfg(jit_native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// repr(C): the B189b emitted call lane saves/installs/restores this state as
// three raw qwords through `JIT_ACTIVATION_OFFSET`; the layout below is the
// contract (active@0, frame_free@1, _pad0@2, _pad1@4, closure@8, callee@12,
// upvals_raw@16 — 24 bytes, compile-checked in host_api.rs). Keeping
// `(closure, callee)` together as aligned qword 1 lets the activation root
// stack push both GC root indices in one 8-byte load + one 8-byte store.
#[repr(C)]
struct TiercActivationState {
    active: bool,
    frame_free: bool,
    /// The padding, as fields that are always zero: with every byte a field,
    /// the state moves as three whole qwords (`Vm::tierc_activation_words`,
    /// `ActivationRootStack::push_pair`). Copied field by field, its 8-byte
    /// reads spanned the 1- and 4-byte stores that wrote it, which
    /// store-to-load forwarding cannot serve: a stall in every callback a
    /// builtin ran under a frame-free caller, half of `forEach`'s time.
    _pad0: u16,
    _pad1: u32,
    closure: u32,
    callee: u32,
    /// Raw base of `closure`'s `upvalues` slice (0 when there is none), cached
    /// once per entry so the emitted `UpvalGet` needs no closure resolution
    /// (B189). Valid for exactly the activation's lifetime: the closure is
    /// rooted for the whole activation, the collector never moves live boxes,
    /// and a closure's upvalue list is fixed at creation.
    upvals_raw: u64,
}

/// Suspended frame-free Tier-C activations kept as explicit VM roots. A
/// frame-backed outer activation consumes no slot, so retain two levels of
/// headroom under the native-call cap for fail-before-native fallback.
#[cfg(jit_native)]
pub(crate) const TIER_C_ACTIVATION_ROOT_STACK_MAX: usize = JIT_REGION_CALL_MAX as usize - 2;

/// B243: the root stack of suspended frame-free activations, as a FIXED
/// inline array with a depth counter instead of a `Vec`.
///
/// Each slot holds `[closure, callee]` (8 bytes — word 1 of the suspended
/// `TiercActivationState`; every pushed entry is active + frame-free, and GC
/// only traces `closure` and `callee`). The emitted cross-call lane pushes
/// with one aligned 8-byte store into `slots[depth]` then `inc depth`, and
/// pops with one `dec`. Shrinking slots from 24B to 8B also trims 32 KiB
/// from `Vm`. Layout is asserted in `host_api.rs`.
#[cfg(jit_native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct ActivationRootStack {
    depth: u32,
    _pad: u32,
    slots: [[u32; 2]; TIER_C_ACTIVATION_ROOT_STACK_MAX],
}

#[cfg(jit_native)]
impl ActivationRootStack {
    const EMPTY: Self = Self {
        depth: 0,
        _pad: 0,
        slots: [[NO_CLOSURE, NO_CLOSURE]; TIER_C_ACTIVATION_ROOT_STACK_MAX],
    };

    /// Push word 1 (`[closure, callee]` packed as one `u64`) of a suspended
    /// frame-free activation. `false` when full.
    #[inline]
    fn push_pair(&mut self, pair_word: u64) -> bool {
        let d = self.depth as usize;
        if d >= TIER_C_ACTIVATION_ROOT_STACK_MAX {
            return false;
        }
        let p = &mut self.slots[d] as *mut [u32; 2] as *mut u64;
        // SAFETY: `slots` is `repr(C)` at 8-byte alignment (`depth` + `_pad` = 8),
        // and each `[u32; 2]` is 8 bytes matching word 1 of `TiercActivationState`.
        unsafe { p.write(pair_word) };
        self.depth += 1;
        true
    }

    #[inline]
    fn pop(&mut self) -> Option<[u32; 2]> {
        if self.depth == 0 {
            return None;
        }
        self.depth -= 1;
        Some(self.slots[self.depth as usize])
    }

    #[inline]
    fn len(&self) -> usize {
        self.depth as usize
    }

    #[inline]
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.depth == 0
    }

    /// The live prefix. A `depth` past the array is impossible by the push
    /// guard; the slice bounds check is the release backstop if it ever were.
    #[inline]
    fn as_slice(&self) -> &[[u32; 2]] {
        &self.slots[..self.depth as usize]
    }
}

/// By-value restoration record for one Tier-C native entry. A suspended
/// frame-free `prior` is also duplicated in `jit_tierc_activation_stack` so GC
/// can see it while this token lives only in a Rust local. A frame-backed prior
/// needs no duplicate root: its real interpreter `Frame` remains installed.
///
/// The prior state is kept as three words (`TiercActivationState::to_words`):
/// as the padded struct, the token lived across the native call as a stack
/// copy that unaligned 8-byte loads read back across its byte and word
/// stores, which store-to-load forwarding cannot serve (a stall on every
/// cross call).
#[cfg(jit_native)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct TiercActivationToken {
    prior: [u64; 3],
    rooted_prior: bool,
}

#[cfg(jit_native)]
impl TiercActivationState {
    const EMPTY: Self = Self::new(false, false, NO_CLOSURE, NO_CLOSURE, 0);

    /// A state, its padding zero.
    #[inline(always)]
    const fn new(active: bool, frame_free: bool, closure: u32, callee: u32, upvals_raw: u64) -> Self {
        Self {
            active,
            frame_free,
            _pad0: 0,
            _pad1: 0,
            closure,
            callee,
            upvals_raw,
        }
    }

    /// The state as three words, its bytes as they lie: `active |
    /// frame_free << 8`, `closure | callee << 32`, `upvals_raw` (the
    /// padding is zero).
    #[inline(always)]
    fn to_words(self) -> [u64; 3] {
        [
            self.active as u64
                | (self.frame_free as u64) << 8
                | (self._pad0 as u64) << 16
                | (self._pad1 as u64) << 32,
            self.closure as u64 | (self.callee as u64) << 32,
            self.upvals_raw,
        ]
    }

    /// The inverse of [`TiercActivationState::to_words`].
    #[inline(always)]
    fn from_words(w: [u64; 3]) -> Self {
        Self::new(
            w[0] & 1 != 0,
            (w[0] >> 8) & 1 != 0,
            w[1] as u32,
            (w[1] >> 32) as u32,
            w[2],
        )
    }
}

/// Largest length a HOLE-extending operation materializes in an array's dense
/// store (`Vec<Value>`). The spec allows lengths up to 2^32-1, and a dense Vec
/// that long would be 32 GB, so past this cap `new Array(n)`, `arr.length = n`
/// and a large-index write do not grow the Vec: the array becomes VIRTUAL — its
/// JS length lives in the `array_js_len` side table and any element past the
/// dense prefix in the `arr_props` sparse overlay. Nothing throws there. Every
/// builtin sizes its work from `js_array_len`, never from the Vec: a virtual
/// array takes the generic per-index Get/HasProperty protocol, and an operation
/// that has to build a dense result from one (spread, `slice`, `Array.from`,
/// `with`, `fill` materializing the store) may do so up to
/// [`MAX_MATERIALIZED_ARRAY_LEN`] and throws a RangeError beyond it — it never
/// truncates. Arrays grown element by element (`push`) are not capped.
#[cfg(feature = "safe-sandbox")]
pub const MAX_DENSE_ARRAY_LEN: usize = 1 << 22;
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_DENSE_ARRAY_LEN: usize = 1 << 20;

/// The most holes one write past an array's dense end opens in the Vec. A
/// write further out puts the element in the sparse overlay (V8's `kMaxGap`
/// is the same 1024); see `Vm::array_new_index_sparse`, which also takes the
/// array back to the Vec once its elements would fill half of it.
pub const MAX_DENSE_GAP: usize = 1024;

/// Largest dense array one native operation builds from a LENGTH rather than
/// from elements that already exist: materializing a virtual array (see
/// [`MAX_DENSE_ARRAY_LEN`]), draining an iterator eagerly, or copying an
/// array-like by its `length`. Beyond it the operation throws a RangeError
/// instead of attempting a multi-gigabyte allocation (`panic = "abort"` makes
/// an allocation failure fatal). It is never below the dense cap, so any array
/// the engine stores densely can still be copied.
pub const MAX_MATERIALIZED_ARRAY_LEN: usize = if MAX_EAGER_ITER_RESULT > MAX_DENSE_ARRAY_LEN {
    MAX_EAGER_ITER_RESULT
} else {
    MAX_DENSE_ARRAY_LEN
};

/// Maximum materialized string size. The hardened profile keeps a single
/// allocation small enough that the periodic heap poll cannot overshoot a
/// host's budget by hundreds of megabytes. Rope length is capped separately in
/// UTF-16 units; three WTF-8 bytes per unit is its worst-case representation.
///
/// The units ceiling was 2^18 — 262,144 characters. Anything a program hands
/// to a host as text has to fit there, and a data: URL is text: 262,144
/// characters of base64 is about 196 KB, which is two seconds of 48 kHz 16-bit
/// audio. An encoder generating an 8.5-second frame produced 1,093,691
/// characters and could not hold the result at all — not by building it, not
/// by concatenating it. Chunking the encode does not help when the answer is
/// the thing that will not fit.
///
/// The hardened profile now allows 2^26 units (67M characters) and 2^27 bytes;
/// the ordinary profile 2^28 of each. The byte cap is the one a builder of
/// multi-byte text meets first, so every native builder admits its output in
/// BYTES (`preflight_guest_string_size`) before it allocates, not only its
/// length in units. A program that builds these steadily still meets the heap
/// budget, and one absurd request is still refused outright.
#[cfg(feature = "safe-sandbox")]
pub const MAX_STRING_BYTES: usize = 1 << 27;
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_STRING_BYTES: usize = 1 << 28;
#[cfg(feature = "safe-sandbox")]
pub const MAX_STRING_UNITS: usize = 1 << 26;
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_STRING_UNITS: usize = 1 << 28;

/// Maximum amount of host-side iteration one JavaScript builtin may perform
/// without returning to the bytecode dispatch loop. The instruction meter can
/// interrupt JavaScript callbacks, but it cannot see a native loop over holes
/// or an attacker-controlled array-like `length`; keep those operations
/// independently bounded in the hostile-code profile.
// 2^18 units of work meant toBase64 stopped at 262,144 bytes and fromBase64
// at 98,304 — below one Game Boy cartridge, one audio frame, or one image.
// A bundle encoding a file hit "native builtin iteration limit exceeded",
// which names the guard rather than the size and reads like corruption.
// 2^26 covers the payloads a real application moves while still bounding a
// native loop over an attacker-controlled length, which is the point.
#[cfg(feature = "safe-sandbox")]
pub const MAX_NATIVE_ITERATION_WORK: u64 = 1 << 26;
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_NATIVE_ITERATION_WORK: u64 = u64::MAX;

/// Maximum owned memory retained by one compiled RegExp program in the
/// hostile-code profile. Source length alone is not a sufficient bound:
/// Unicode properties expand into owned interval tables or string-alternative
/// programs. The regex parser has independent transient-expansion budgets;
/// this cap covers the immutable program that survives compilation.
#[cfg(feature = "safe-sandbox")]
pub(crate) const MAX_REGEX_PROGRAM_BYTES: usize = 4 << 20;
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) const MAX_REGEX_PROGRAM_BYTES: usize = usize::MAX;

/// Largest length an ITERATION METHOD will materialize eagerly as a dense
/// result (`Array.prototype.map`). Distinct from `MAX_DENSE_ARRAY_LEN`, which
/// is the point at which *storage* spills to the sparse overlay: an array can
/// legitimately be far longer than that (`new Array(1 << 24)` works), and such
/// an array must still `map` correctly rather than silently returning a
/// truncated result. 2^24 elements ≈ 134 MB — the largest array the engine
/// already builds eagerly — beyond which `map` reports a RangeError instead of
/// attempting a multi-gigabyte allocation the host cannot satisfy.
#[cfg(feature = "safe-sandbox")]
pub const MAX_EAGER_ITER_RESULT: usize = 1 << 17;
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_EAGER_ITER_RESULT: usize = 1 << 24;

/// A module's export names and the global slots holding their live bindings.
pub(crate) type ExportSlots = rustc_hash::FxHashMap<String, u32>;

/// One compiled RegExp program in the resident-memory audit: its `Arc`
/// identity and its resident bytes (`Vm::regex_program_resident_bytes`). On a
/// 32-bit target the two pack into one `u64` that orders by identity, so the
/// audit sorts through the engine's one `[u64]` sort (WebAssembly size).
#[cfg(target_pointer_width = "32")]
pub(crate) type RegexAuditEntry = u64;
#[cfg(not(target_pointer_width = "32"))]
pub(crate) type RegexAuditEntry = (usize, usize);

/// An active `try` handler within a frame.
/// One activation record.
pub(crate) struct Frame {
    func: u32,
    /// Base index into `regs` of this frame's register window.
    base: usize,
    /// Instruction pointer within the function's code.
    ip: usize,
    /// Register in the *caller's* window that receives this call's result.
    ret_dst: u16,
    /// Heap index of the `Closure` object this frame is executing, or
    /// `NO_CLOSURE` for a plain function. `UpvalGet`/`UpvalSet` read the
    /// closure's captured cell indices through it.
    closure: u32,
    /// Active `try` handlers in this frame, innermost last. A `Throw` (or a
    /// thrown error bubbling up from a builtin call) unwinds to the innermost
    /// handler here, else propagates to the caller frame.
    handlers: Vec<Handler>,
    /// The function VALUE being invoked in this activation (the object the caller
    /// actually called), or `UNDEFINED` when unknown/irrelevant (top-level script,
    /// eval, generator/async resume). `LoadCallee` returns it so a named function
    /// expression's own name has the SAME identity as the outer reference (rather
    /// than a freshly-allocated `Func`); falls back to the closure/fresh-Func when
    /// `UNDEFINED`.
    callee: Value,
    /// The `new.target` value for this activation: the constructor when entered
    /// via `new` / `Reflect.construct` / `super(...)`, else `undefined` (a plain
    /// call, `.call`/`.apply`, a method, a tagged template, …). Read by the
    /// `LoadNewTarget` op; consumed from `pending_new_target` at frame setup.
    new_target: Value,
    /// A sloppy direct eval's dynamic variable environment for this
    /// activation (heap index of a HeapObj::EvalScope), or u32::MAX. Created
    /// lazily by the DirectEval op for function-context evals.
    eval_scope: u32,
    /// Whether a `super(...)` has completed in THIS activation. A second
    /// `super()` in the same constructor frame throws a ReferenceError (after
    /// running the parent ctor — spec evaluates the SuperCall fully, then
    /// BindThisValue throws on re-initialization).
    super_done: bool,
    /// Heap index of THIS activation's `arguments` object, or u32::MAX. A
    /// MAPPED arguments object's [[ParameterMap]] (see `ArgsMap`) aliases the
    /// param registers only while `frames[frame_idx].args_obj` still equals
    /// its own heap index — the liveness proof (each activation allocates a
    /// fresh object, so a recycled frame slot can never spoof it).
    args_obj: u32,
    /// Absolute index into `regs` of this call's ARGUMENT window — the caller's
    /// staging registers — with `argc` the number of values there. `u32::MAX`
    /// when the arguments were not staged in a register window (a native
    /// `call_value`, a generator/async resume, a JIT bail-out). Only the legacy
    /// `f.arguments` accessor reads them, and only while this frame is live: the
    /// caller is suspended at its call instruction, so its staging registers
    /// cannot change underneath us, and they sit BELOW this frame's base so a
    /// pop can never truncate them away first.
    arg_win: u32,
    argc: u16,
    /// True for the frame running an `eval` program's body. The legacy
    /// `f.caller` walk steps PAST these: an eval is not a function activation,
    /// so `function nest(){ return eval("innermost();"); }` must report `nest`
    /// as `innermost`'s caller, not the eval script.
    is_eval: bool,
    /// Pushed by the interpreter's flat `new F(...)` (`Vm::flat_new_instance`):
    /// its `this` is the instance under construction, so `pop_frame_with`
    /// hands the caller that instance unless the body returned an object, as
    /// [[Construct]] does, and a tail call may not reuse the frame.
    construct_this: bool,
    /// The generator (heap index) this frame resumes inside its consumer's
    /// loop (`Vm::gen_enter_inline`), or u32::MAX. Such a frame also has
    /// `construct_this` set, so its return takes `pop_frame_with`, and a
    /// tail call does not reuse it.
    gen: u32,
}

/// `v` taken apart and put together again: three words, each moved as one. A
/// `Vec` moved whole is copied sixteen bytes at a time, and a load that wide of
/// words just stored one by one waits for them to reach the cache.
#[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
#[inline(always)]
pub(crate) fn move_vec<T>(v: Vec<T>) -> Vec<T> {
    v
}

/// The `Vec` moved a word at a time.
#[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn move_vec<T>(v: Vec<T>) -> Vec<T> {
    let mut v = std::mem::ManuallyDrop::new(v);
    // SAFETY: the parts of a `Vec` that is not used again.
    unsafe { Vec::from_raw_parts(v.as_mut_ptr(), v.len(), v.capacity()) }
}

/// [`move_vec`] of one that is still in the stores that made it, on the stack:
/// its words are read back one by one, whatever the compiler makes of the move
/// around it.
#[inline(always)]
pub(crate) fn settle_vec<T>(v: Vec<T>) -> Vec<T> {
    #[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
    return v;
    #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
    {
        const { assert!(std::mem::size_of::<Vec<T>>() == std::mem::size_of::<[usize; 3]>()) };
        let v = std::mem::ManuallyDrop::new(v);
        let p = std::ptr::from_ref(&v).cast::<std::mem::MaybeUninit<usize>>();
        // SAFETY: the three words of a `Vec` that is not used again, each
        // read once; together they are that `Vec`.
        unsafe {
            let words = [p.read_volatile(), p.add(1).read_volatile(), p.add(2).read_volatile()];
            std::mem::transmute_copy::<[std::mem::MaybeUninit<usize>; 3], Vec<T>>(&words)
        }
    }
}

/// `field`, read on its own: neighbours written a moment ago by two stores
/// are otherwise read by one wider load, which waits for both.
#[inline(always)]
pub(crate) fn read_alone(field: &u32) -> u32 {
    #[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
    return *field;
    #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
    // SAFETY: a live, aligned `u32`.
    unsafe {
        std::ptr::read_volatile(field)
    }
}

/// `frames.push(f)`, each field written in place (see [`move_vec`]): `push`
/// builds the frame on the stack and copies it.
#[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
#[inline(always)]
fn push_frame(frames: &mut Vec<Frame>, f: Frame) {
    use std::ptr::addr_of_mut;
    if frames.len() == frames.capacity() {
        frames.reserve(1);
    }
    let Frame {
        func,
        base,
        ip,
        ret_dst,
        closure,
        handlers,
        callee,
        new_target,
        eval_scope,
        super_done,
        args_obj,
        arg_win,
        argc,
        is_eval,
        construct_this,
        gen,
    } = f;
    let n = frames.len();
    // SAFETY: there is room for one more, every field of it is written, and
    // nothing in between can unwind.
    unsafe {
        let p = frames.as_mut_ptr().add(n);
        addr_of_mut!((*p).func).write(func);
        addr_of_mut!((*p).base).write(base);
        addr_of_mut!((*p).ip).write(ip);
        addr_of_mut!((*p).ret_dst).write(ret_dst);
        addr_of_mut!((*p).closure).write(closure);
        addr_of_mut!((*p).handlers).write(move_vec(handlers));
        addr_of_mut!((*p).callee).write(callee);
        addr_of_mut!((*p).new_target).write(new_target);
        addr_of_mut!((*p).eval_scope).write(eval_scope);
        addr_of_mut!((*p).super_done).write(super_done);
        addr_of_mut!((*p).args_obj).write(args_obj);
        addr_of_mut!((*p).arg_win).write(arg_win);
        addr_of_mut!((*p).argc).write(argc);
        addr_of_mut!((*p).is_eval).write(is_eval);
        addr_of_mut!((*p).construct_this).write(construct_this);
        addr_of_mut!((*p).gen).write(gen);
        frames.set_len(n + 1);
    }
}

// `gen` fits the padding the other fields leave: every call pushes a Frame.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Frame>() == 88, "Frame grew");

/// [[ParameterMap]] bookkeeping for a MAPPED arguments object (sloppy callee
/// with a simple parameter list). While the creating frame is live, a still-
/// mapped index i reads/writes the formal's register `regs[base + 1 + i]`
/// (through its cell when the param is captured), and while the frame is a
/// suspended generator's or async function's, the register parked there.
/// After its end the closures that share a formal go on sharing it with the
/// object, by its cell. The dense element store
/// remains the descriptor/escape store. `None` in `arguments_objs` = an
/// UNMAPPED arguments object (strict, or non-simple params): pure snapshot.
pub(crate) struct ArgsMap {
    /// Expected position of the creating activation in `frames`.
    frame_idx: usize,
    /// The creating frame's register-window base (revalidated with args_obj).
    base: usize,
    /// Indices `0..mapped_count` started mapped: min(param_count, argc).
    mapped_count: usize,
    /// Bit i set = formal i SEVERED from the map (delete / accessor redefine /
    /// writable:false redefine) — permanently back to ordinary semantics.
    /// Formals 0..64 live in `unmapped`; any past that (a sloppy function may
    /// declare more) in `unmapped_hi`, which stays unallocated until needed.
    unmapped: u64,
    unmapped_hi: Vec<u64>,
    /// The generator or async activation the creating frame is of, if any
    /// (`u32::MAX`). Traced from the object, as `cells` are.
    state: u32,
    /// Once the frame has ended: the cell of every formal a closure has,
    /// `UNDEFINED` for the others. Empty when none has.
    cells: Vec<Value>,
}

/// Where a formal a mapped arguments object aliases is now (`ArgsMap`).
enum FormalAt {
    /// The creating frame's register.
    Reg(usize),
    /// The register, parked in this suspended activation.
    Parked(u32, usize),
    /// The cell its closures kept.
    Cell(Value),
}

impl ArgsMap {
    /// Has formal `i` been severed from the map?
    #[inline]
    fn is_unmapped(&self, i: usize) -> bool {
        if i < 64 {
            (self.unmapped >> i) & 1 == 1
        } else {
            let j = i - 64;
            self.unmapped_hi
                .get(j / 64)
                .is_some_and(|w| (w >> (j % 64)) & 1 == 1)
        }
    }

    /// Sever formal `i` from the map.
    fn set_unmapped(&mut self, i: usize) {
        if i < 64 {
            self.unmapped |= 1 << i;
        } else {
            let j = i - 64;
            if self.unmapped_hi.len() <= j / 64 {
                self.unmapped_hi.resize(j / 64 + 1, 0);
            }
            self.unmapped_hi[j / 64] |= 1 << (j % 64);
        }
    }
}

/// One in-flight `AsyncDisposableStack.prototype.disposeAsync`: the spec's
/// DisposeResources loop with an Await after EVERY disposer call. `remaining`
/// is popped from the END (LIFO); a `Value::NULL` entry is the marker a
/// nullish `use()` records (contributes the needs-await tick, calls nothing).
pub(crate) struct DisposeAsyncState {
    remaining: Vec<Value>,
    /// The pending throw completion: a single error stays as-is; each later
    /// error wraps it as SuppressedError{error: new, suppressed: prior}.
    error_chain: Option<Value>,
    /// Whether any real disposer ran (its result got a real Await).
    has_awaited: bool,
    /// Whether a nullish-resource marker was seen (spec still performs one
    /// Await(undefined) before resolving when nothing else awaited).
    needs_await: bool,
}

/// Which array higher-order method `array_each` is driving (callback args are
/// `[element, index]` for all three; only the result handling differs).
#[derive(Clone, Copy)]
pub(crate) enum EachMode {
    Map,
    Filter,
    ForEach,
}

/// Whether a promise reaction is the fulfill or reject handler.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReactionKind {
    Fulfill,
    Reject,
}

/// Where a run of an async generator's body stopped (`async_gen_run`).
#[derive(Clone, Copy)]
pub(crate) enum AsyncGenStop {
    Yield(Value),
    /// Suspended at an `await` of this value, not subscribed to yet.
    Await(Value),
    Done(Value),
    Threw(Value),
}

/// How a suspended async activation is resumed: with an awaited value, or by
/// throwing a rejection into it at the await point.
#[derive(Clone, Copy)]
pub(crate) enum Resume {
    Value(Value),
    Throw(Value),
    /// Resume an async generator suspended at an async `yield*` (AsyncYieldDelegate)
    /// because the consumer called `.return(v)` — the loop delegates to the inner
    /// iterator's `return`. Only meaningful for an async generator at a delegate point.
    Return(Value),
}

/// `Vm::step_tokens`' size, a power of two.
pub(crate) const STEP_TOKEN_SLOTS: usize = 512;

/// B214 latch: `ZIPP_NO_MICROTASK_ROOT=1` restores the pre-B214 whole-task
/// GC suspension (the pricing comparator; it re-opens the TLA starvation).
pub(crate) const COLL_PROOF_SLOTS: usize = 128;

/// B215 latch: `ZIPP_NO_COLL_PROOF_CACHE=1` disables the receiver-half
/// proof cache (every lookup runs the full intrinsic proof).
pub(crate) fn coll_proof_cache_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_COLL_PROOF_CACHE").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

pub(crate) fn microtask_root_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_MICROTASK_ROOT").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// A queued microtask (the whole event loop). `Reaction` runs a promise reaction
/// — `callback` (a JS fn, a native BoundResolver, or undefined for pass-through)
/// applied to the settled `arg`, settling `dependent`. `AsyncResume` resumes a
/// suspended async activation.
#[derive(Clone)]
pub(crate) enum Microtask {
    Reaction {
        callback: Value,
        arg: Value,
        dependent: u32,
        kind: ReactionKind,
        finally: bool,
    },
    AsyncResume {
        activation: u32,
        input: Resume,
    },
    /// A native intrinsic-`Promise.all` resolve-element job. This is the same
    /// FIFO job as the `CombinatorResolver` callback path, represented directly
    /// so the unobservable resolver does not need a heap object of its own.
    CombinatorStep {
        combinator: u32,
        index: u32,
        arg: Value,
    },
    /// PromiseResolveThenableJob: resolving `promise` with a thenable defers
    /// `then.call(thenable, resolveFn, rejectFn)` to this microtask (spec ordering).
    ThenableJob {
        thenable: Value,
        then: Value,
        promise: u32,
        /// Resolving functions are created when the job starts. They are
        /// installed here one allocation at a time so the in-flight task stays
        /// their traced owner across stress collection and arbitrary `then`.
        resolve: Value,
        reject: Value,
    },
    /// CleanupFinalizationRegistry job. The registry owns the callback and
    /// cleared cells; the job roots only the registry identity.
    FinalizationCleanup {
        registry: u32,
    },
}

impl Microtask {
    /// `self`, its fields read one by one. A job that is queued behind nothing
    /// is taken as soon as it is made, and copied whole, sixteen bytes at a
    /// time from the byte past its tag, it waited for its own stores (a tenth
    /// of a loop of `await`s).
    #[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn copied(&self) -> Microtask {
        self.clone()
    }

    /// [`Self::copied`], field by field.
    #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
    #[inline(always)]
    pub(crate) fn copied(&self) -> Microtask {
        // SAFETY: a volatile read of a live, aligned `Copy` field.
        fn get<T: Copy>(v: &T) -> T {
            unsafe { std::ptr::read_volatile(v) }
        }
        match self {
            Microtask::Reaction { callback, arg, dependent, kind, finally } => Microtask::Reaction {
                callback: get(callback),
                arg: get(arg),
                dependent: get(dependent),
                kind: *kind,
                finally: *finally,
            },
            Microtask::AsyncResume { activation, input } => Microtask::AsyncResume {
                activation: get(activation),
                input: match input {
                    Resume::Value(v) => Resume::Value(get(v)),
                    Resume::Throw(v) => Resume::Throw(get(v)),
                    Resume::Return(v) => Resume::Return(get(v)),
                },
            },
            Microtask::CombinatorStep { combinator, index, arg } => {
                Microtask::CombinatorStep { combinator: *combinator, index: *index, arg: get(arg) }
            }
            Microtask::ThenableJob { thenable, then, promise, resolve, reject } => Microtask::ThenableJob {
                thenable: get(thenable),
                then: get(then),
                promise: *promise,
                resolve: get(resolve),
                reject: get(reject),
            },
            Microtask::FinalizationCleanup { registry } => Microtask::FinalizationCleanup { registry: *registry },
        }
    }
}

/// Native (built-in) function ids — the discriminant carried by `HeapObj::Native`.
/// Each maps to an arm of `Vm::call_native`.

/// What `object_enum_own` collects.
#[derive(Clone, Copy)]
pub(crate) enum EnumWhat {
    Keys,
    Values,
    Entries,
}

/// One compile-time class's entry in `Vm::class_values`: its latest
/// evaluation, and whether an earlier one exists. A class inside a function
/// called twice leaves only the latest here; the code of an earlier
/// evaluation finds its own through its brand chain (`Vm::class_value_for`).
#[derive(Clone, Copy, Default)]
pub(crate) struct ClassSlot {
    pub(crate) latest: Option<Value>,
    pub(crate) repeated: bool,
}

/// A module whose dependencies are still evaluating (top-level await):
/// everything needed to execute its body once they settle. Holds NO heap
/// Values (slots/ids only) — the namespace itself is rooted via module_cache.
#[cfg_attr(feature = "wasm-no-fs-loader", allow(dead_code))]
pub(crate) struct DeferredModuleExec {
    pub remaining: usize,
    pub base_func: u32,
    pub ns_idx: u32,
    pub full2: Vec<(String, u32)>,
}

/// The phase of a static module request (ModuleRequest Record [[Phase]]).
/// Evaluation-time walks — InnerModuleEvaluation's request loop,
/// GatherAsynchronousTransitiveDependencies, ReadyForSyncExecution — follow
/// EVALUATION and DEFER requests only; a SOURCE request (`import source`,
/// and the bindingless load-only phase form) is loaded but never linked or
/// evaluated, so it is an edge of the load graph alone.
#[cfg(not(feature = "wasm-no-fs-loader"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleRequestPhase {
    Evaluation,
    Defer,
    Source,
}

/// The deferred Annex B legacy statics: a ROOTED subject plus unit ranges for
/// `regexp_last` slots 2..=13 (lastParen, leftContext, rightContext, `$1`..`$9`).
///
/// `subj` exists purely so GC keeps the subject string alive while the ranges
/// point into it — dropping it would let a collection free the bytes a later
/// `RegExp.leftContext` read still has to slice. `subj_idx` is its heap index (the
/// form `ascii_slice_value` takes). `None` in `ranges` is the empty string, which
/// is what the eager form pushed for a non-participating capture.
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Clone, Copy, Default)]
pub(crate) struct ArraySpeciesWitness {
    pub(crate) ap_ver: u32,
    pub(crate) ctor_ver: u32,
    pub(crate) ctor_slot_ptr: usize,
    pub(crate) species_slot_ptr: usize,
    pub(crate) species_bits: u64,
}

pub(crate) struct RegexpLastLazy {
    pub subj: Value,
    pub subj_idx: u32,
    /// Unit ranges for `regexp_last` slots **1..=13** — lastMatch, lastParen,
    /// leftContext, rightContext, `$1`..`$9`. Slot 0 (`input`) is a whole Value and
    /// stays eager.
    ///
    /// Slot 1 joined this in B71. It used to be eager because `whole` "is computed
    /// for the result array regardless" — true for `exec`, false for `test`, which
    /// returns a boolean and so paid a malloc + memcpy + `is_ascii` rescan of the
    /// matched text per successful call for nothing.
    pub ranges: [Option<(u32, u32)>; 13],
    /// Whether `subj` is ASCII, so a range is a byte slice of the heap string.
    /// Otherwise materialisation decodes the subject to UTF-16 once and slices
    /// the units -- the same text `exec` matched against, recomputed on the
    /// rare read instead of copied for every match.
    pub ascii: bool,
    /// Number of current $1..$9 ranges. Ignore the rest until a getter
    /// materialises them. The lastParen range is independent of this cap.
    pub capture_count: u8,
    /// Starting byte offset within `subj` for fused `str.slice(start).match(re)`
    /// ASCII matches (`0` for whole-string matches). When non-zero, `regexp_last[0]`
    /// holds `Value::UNDEFINED` until materialised (unless overwritten by `RegExp.input = x`).
    #[cfg(not(feature = "safe-sandbox"))]
    pub input_start: u32,
}

/// The standard named properties of a pristine RegExp match-result Array.
///
/// Keeping these four values in a fixed record avoids three owned key strings
/// and the `ObjMap`'s three per-object vectors on every successful
/// `exec`/`matchAll` step. `values[3] == undefined` means the optional `indices`
/// property is absent (under `/d` its value is always an Array, so that sentinel
/// is unambiguous). Reads and presence checks use this record directly;
/// mutation, reflection, and integrity operations materialise ordinary
/// writable/enumerable/configurable data properties into `arr_props` first.
#[derive(Clone, Copy)]
pub(crate) struct RegexpResultProps {
    /// `index`, `input`, `groups`, and optional `indices`, in creation order.
    pub values: [Value; 4],
}

/// Storage for object-method `[[HomeObject]]` edges.
///
/// Heap indices are dense slot ids, so the default uses a direct vector plus an
/// authoritative presence bitmap. An absent slot's value is cleared as well,
/// but the bitmap (rather than a `Value` sentinel) distinguishes absence: every
/// possible `Value`, including `undefined`, remains a valid strong edge. The
/// vectors grow only to the heap's own high-water slot id and, like the heap,
/// retain that capacity after collection.
///
/// The HashMap variant is retained behind `ZIPP_NO_DENSE_CLOSURE_HOME=1` for
/// same-binary A/B and as a simple differential oracle. Both variants expose
/// the same operations and preserve the edge's GC semantics exactly.
#[derive(Default)]
struct DenseClosureHomes {
    values: Vec<Value>,
    present: Vec<u64>,
    len: usize,
    fresh_keys: Vec<u32>,
    fresh_overflow: bool,
}

impl DenseClosureHomes {
    #[inline]
    fn position(key: u32) -> (usize, u64) {
        let slot = key as usize;
        (slot >> 6, 1u64 << (slot & 63))
    }

    #[inline]
    fn contains(&self, key: u32) -> bool {
        let (word, mask) = Self::position(key);
        self.present
            .get(word)
            .is_some_and(|present| present & mask != 0)
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn retain_scan_cost(&self) -> usize {
        // `retain` reads each high-water bitmap word and invokes `keep` once
        // per populated slot. Include both pieces so a very sparse old table
        // prefers direct removals during a minor.
        self.present.len().saturating_add(self.len)
    }

    #[inline]
    fn get(&self, key: &u32) -> Option<&Value> {
        if self.contains(*key) {
            // `insert` grows `values` before publishing the presence bit.
            Some(&self.values[*key as usize])
        } else {
            None
        }
    }

    #[inline]
    fn insert(&mut self, key: u32, value: Value) -> Option<Value> {
        let slot = key as usize;
        let needed = slot
            .checked_add(1)
            .expect("closure-home slot index overflow");
        if self.values.len() < needed {
            self.values.resize(needed, Value::UNDEFINED);
        }
        let (word, mask) = Self::position(key);
        if self.present.len() <= word {
            self.present.resize(word + 1, 0);
        }

        let old = if self.present[word] & mask != 0 {
            Some(self.values[slot])
        } else {
            self.present[word] |= mask;
            self.len += 1;
            if !self.fresh_overflow {
                if self.fresh_keys.len() < 4096 {
                    self.fresh_keys.push(key);
                } else {
                    self.fresh_overflow = true;
                    self.fresh_keys.clear();
                }
            }
            None
        };
        self.values[slot] = value;
        old
    }

    #[inline]
    fn remove(&mut self, key: &u32) -> Option<Value> {
        let slot = *key as usize;
        let (word, mask) = Self::position(*key);
        let present = self.present.get_mut(word)?;
        if *present & mask == 0 {
            return None;
        }
        *present &= !mask;
        self.len -= 1;
        Some(std::mem::replace(&mut self.values[slot], Value::UNDEFINED))
    }

    fn retain<F: FnMut(&u32, &mut Value) -> bool>(&mut self, mut keep: F) {
        for word_idx in 0..self.present.len() {
            // Walk only populated slots. Keep a snapshot because removals update
            // the authoritative word while the iteration is in progress.
            let mut occupied = self.present[word_idx];
            while occupied != 0 {
                let bit = occupied.trailing_zeros() as usize;
                occupied &= occupied - 1;
                let slot = (word_idx << 6) + bit;
                let key = slot as u32;
                if !keep(&key, &mut self.values[slot]) {
                    self.present[word_idx] &= !(1u64 << bit);
                    self.values[slot] = Value::UNDEFINED;
                    self.len -= 1;
                }
            }
        }
        self.fresh_keys.clear();
        self.fresh_overflow = false;
    }
}

enum ClosureHomeTable {
    Dense(DenseClosureHomes),
    #[cfg(not(target_arch = "wasm32"))]
    Map(rustc_hash::FxHashMap<u32, Value>, bool),
}

impl Default for ClosureHomeTable {
    fn default() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self::Dense(DenseClosureHomes::default())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::{AtomicU8, Ordering};
            static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
            let dense = match STATE.load(Ordering::Relaxed) {
                1 => true,
                2 => false,
                _ => {
                    let on = crate::env_var_os("ZIPP_NO_DENSE_CLOSURE_HOME").is_none();
                    STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                    on
                }
            };
            if dense {
                Self::Dense(DenseClosureHomes::default())
            } else {
                Self::Map(rustc_hash::FxHashMap::default(), false)
            }
        }
    }
}

impl ClosureHomeTable {
    #[inline]
    fn get(&self, key: &u32) -> Option<&Value> {
        match self {
            Self::Dense(table) => table.get(key),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Map(table, _) => table.get(key),
        }
    }

    #[inline]
    fn insert(&mut self, key: u32, value: Value, heap_slots: usize) -> Option<Value> {
        // All production callers pass a freshly allocated or otherwise live
        // heap holder. Keep that invariant explicit so a corrupt u32 can never
        // turn the direct-index backend into an attacker-sized allocation.
        assert!(
            (key as usize) < heap_slots,
            "closure-home holder is outside the VM heap"
        );
        match self {
            Self::Dense(table) => table.insert(key, value),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Map(table, has_young) => {
                *has_young = true;
                table.insert(key, value)
            }
        }
    }

    #[cfg(test)]
    #[inline]
    fn remove(&mut self, key: &u32) -> Option<Value> {
        match self {
            Self::Dense(table) => table.remove(key),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Map(table, _) => table.remove(key),
        }
    }

    #[cfg(test)]
    #[inline]
    fn contains_key(&self, key: &u32) -> bool {
        self.get(key).is_some()
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Dense(table) => table.len(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Map(table, _) => table.len(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn retain<F: FnMut(&u32, &mut Value) -> bool>(&mut self, keep: F) {
        match self {
            Self::Dense(table) => table.retain(keep),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Map(table, has_young) => {
                table.retain(keep);
                *has_young = false;
            }
        }
    }

    /// Drop entries whose holder slot was reclaimed by a minor (both `freed`
    /// and `ready`-recycled slots).
    fn prune_freed_both(&mut self, freed: &[u32], ready: &[u32], live_bits: &[bool]) {
        match self {
            Self::Dense(table) => {
                if table.len == 0 {
                    table.fresh_keys.clear();
                    table.fresh_overflow = false;
                    return;
                }
                let total_dead = freed.len() + ready.len();
                if !table.fresh_overflow {
                    if table.fresh_keys.is_empty() {
                        return;
                    }
                    if table.fresh_keys.len() <= total_dead.min(table.retain_scan_cost()) {
                        let mut fresh = std::mem::take(&mut table.fresh_keys);
                        for &k in &fresh {
                            if !live_bits[k as usize] {
                                table.remove(&k);
                            }
                        }
                        fresh.clear();
                        table.fresh_keys = fresh;
                        return;
                    }
                }
                if table.retain_scan_cost() <= total_dead {
                    table.retain(|&key, _| live_bits[key as usize]);
                } else {
                    for key in freed {
                        table.remove(key);
                    }
                    for key in ready {
                        table.remove(key);
                    }
                    table.fresh_keys.clear();
                    table.fresh_overflow = false;
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Self::Map(table, has_young) => {
                if !*has_young || table.is_empty() {
                    *has_young = false;
                    return;
                }
                if table.capacity() <= freed.len() + ready.len() {
                    table.retain(|&key, _| live_bits[key as usize]);
                } else {
                    for key in freed {
                        table.remove(key);
                    }
                    for key in ready {
                        table.remove(key);
                    }
                }
                *has_young = false;
            }
        }
    }

    #[cfg(test)]
    fn dense_for_test() -> Self {
        Self::Dense(DenseClosureHomes::default())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn map_for_test() -> Self {
        Self::Map(rustc_hash::FxHashMap::default(), false)
    }
}

/// Deferred-namespace table: zero-sized compile-time-empty sentinel when the
/// filesystem module loader is compiled out (`wasm-no-fs-loader`), so every
/// `deferred_ns_state.is_empty()` / `contains_key()` check across the engine
/// folds away without sprinkling `#[cfg]` across 90+ call sites.
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub(crate) struct DeferredNsState(
    rustc_hash::FxHashMap<u32, (std::path::PathBuf, Option<String>)>,
);

#[cfg(not(feature = "wasm-no-fs-loader"))]
impl DeferredNsState {
    pub(crate) fn new() -> Self {
        Self(rustc_hash::FxHashMap::default())
    }
}

#[cfg(not(feature = "wasm-no-fs-loader"))]
impl std::ops::Deref for DeferredNsState {
    type Target = rustc_hash::FxHashMap<u32, (std::path::PathBuf, Option<String>)>;
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(not(feature = "wasm-no-fs-loader"))]
impl std::ops::DerefMut for DeferredNsState {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(feature = "wasm-no-fs-loader")]
pub(crate) struct DeferredNsState;

#[cfg(feature = "wasm-no-fs-loader")]
impl DeferredNsState {
    #[inline(always)]
    pub(crate) fn new() -> Self {
        Self
    }
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        true
    }
    #[inline(always)]
    pub(crate) fn contains_key(&self, _k: &u32) -> bool {
        false
    }
}

/// B189: a slot-keyed side map with an inline `nonempty` byte the emitted
/// same-proto call preflight reads through the VM pointer (`HashMap` exposes
/// no field native code could guard on). Reads deref straight to the map;
/// every mutation goes through the wrapper's own methods so the byte cannot
/// miss an insert — there is deliberately NO `DerefMut`, which makes any
/// unrouted mutation a compile error rather than a stale-flag soundness bug.
/// Shrinking ops re-derive the byte from the map, so a map that empties
/// re-arms the native lane.
/// Zero-sized compile-time-empty sentinel on `wasm32` for `$262.createRealm()`
/// guarded maps (`create_realm` is compiled out on `wasm32`, so these tables
/// are empty for the lifetime of every VM there). Native builds alias straight
/// to [`JitGuardedMap`] with zero layout or codegen change.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type RealmGuardedMap = JitGuardedMap;

#[cfg(target_arch = "wasm32")]
pub(crate) struct RealmGuardedMap;

#[cfg(target_arch = "wasm32")]
impl RealmGuardedMap {
    #[inline(always)]
    pub(crate) fn new() -> Self {
        Self
    }
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        true
    }
    #[inline(always)]
    pub(crate) fn contains_key(&self, _k: &u32) -> bool {
        false
    }
    #[inline(always)]
    pub(crate) fn get(&self, _k: &u32) -> Option<&u32> {
        None
    }
    #[inline(always)]
    pub(crate) fn insert(
        &mut self,
        _flags: &mut u8,
        _bit: u8,
        _k: u32,
        _v: u32,
    ) -> Option<u32> {
        None
    }
    #[inline(always)]
    pub(crate) fn keys(&self) -> core::iter::Empty<&u32> {
        core::iter::empty()
    }
    #[inline(always)]
    pub(crate) fn iter(&self) -> core::iter::Empty<(&u32, &u32)> {
        core::iter::empty()
    }
}

/// Zero-sized compile-time-empty sentinel on `wasm32` for secondary maps that
/// only `$262.createRealm()` populates (`realm_ctor_main`, `realm_fns`,
/// `realm_throw_type_errors`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type RealmOnlyMap<V> = rustc_hash::FxHashMap<u32, V>;

#[cfg(target_arch = "wasm32")]
pub(crate) struct RealmOnlyMap<V>(core::marker::PhantomData<V>);

#[cfg(target_arch = "wasm32")]
impl<V> Default for RealmOnlyMap<V> {
    #[inline(always)]
    fn default() -> Self {
        Self(core::marker::PhantomData)
    }
}

#[cfg(target_arch = "wasm32")]
impl<V> RealmOnlyMap<V> {
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        true
    }
    #[inline(always)]
    pub(crate) fn get(&self, _k: &u32) -> Option<&V> {
        None
    }
    #[inline(always)]
    pub(crate) fn insert(&mut self, _k: u32, _v: V) -> Option<V> {
        None
    }
    #[inline(always)]
    pub(crate) fn values(&self) -> core::iter::Empty<&V> {
        core::iter::empty()
    }
}

#[cfg(target_arch = "wasm32")]
impl<'a, V> IntoIterator for &'a RealmOnlyMap<V> {
    type Item = (&'a u32, &'a V);
    type IntoIter = core::iter::Empty<Self::Item>;
    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        core::iter::empty()
    }
}

/// Zero-sized compile-time-empty sentinel on `wasm32` single-agent builds
/// where `SharedArrayBuffer` and `Atomics` are absent from the guest surface.
#[cfg(not(all(feature = "wasm-single-agent", target_arch = "wasm32")))]
pub(crate) type SharedBuffersSet = rustc_hash::FxHashSet<u32>;

#[cfg(all(feature = "wasm-single-agent", target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct SharedBuffersSet;

#[cfg(all(feature = "wasm-single-agent", target_arch = "wasm32"))]
impl SharedBuffersSet {
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        true
    }
    #[inline(always)]
    pub(crate) fn contains(&self, _k: &u32) -> bool {
        false
    }
    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn insert(&mut self, _k: u32) -> bool {
        false
    }
}

pub(crate) struct JitGuardedMap {
    map: rustc_hash::FxHashMap<u32, u32>,
    /// 0 = empty (the native call lane may skip this map's per-callee
    /// checks), 1 = has entries. Read at `JIT_*_NONEMPTY_OFFSET`.
    pub(crate) nonempty_raw: u8,
}

impl JitGuardedMap {
    pub(crate) fn new() -> Self {
        Self {
            map: rustc_hash::FxHashMap::default(),
            nonempty_raw: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.nonempty_raw == 0
    }

    pub(crate) fn insert(&mut self, flags: &mut u8, bit: u8, k: u32, v: u32) -> Option<u32> {
        self.nonempty_raw = 1;
        *flags |= bit;
        self.map.insert(k, v)
    }

    #[allow(dead_code)]
    pub(crate) fn remove(&mut self, flags: &mut u8, bit: u8, k: &u32) -> Option<u32> {
        let out = self.map.remove(k);
        let non_empty = !self.map.is_empty();
        self.nonempty_raw = u8::from(non_empty);
        if !non_empty {
            *flags &= !bit;
        }
        out
    }

    pub(crate) fn retain<F: FnMut(&u32, &mut u32) -> bool>(&mut self, flags: &mut u8, bit: u8, f: F) {
        self.map.retain(f);
        let non_empty = !self.map.is_empty();
        self.nonempty_raw = u8::from(non_empty);
        if !non_empty {
            *flags &= !bit;
        }
    }

    #[inline(never)]
    pub(crate) fn prune_freed_both(
        &mut self,
        flags: &mut u8,
        bit: u8,
        freed: &[u32],
        ready: &[u32],
        live: &[bool],
    ) {
        crate::vm::gc::SlotKeyed::prune_freed_both(&mut self.map, freed, ready, live);
        let non_empty = !self.map.is_empty();
        self.nonempty_raw = u8::from(non_empty);
        if !non_empty {
            *flags &= !bit;
        }
    }
}

impl std::ops::Deref for JitGuardedMap {
    type Target = rustc_hash::FxHashMap<u32, u32>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

/// Explicit-layout owner for the VM's contiguous register file.
///
/// `storage.len()` is the initialized high-water extent and never decreases.
/// `logical_len` is the live prefix visible to the interpreter, GC and safe
/// indexing. Keeping those lengths separate lets native calls cheaply revive a
/// previously initialized window without writing `Vec`'s private fields. The
/// first two fields are an emitted-code ABI; their offsets are compile-checked
/// in `host_api`.
///
/// Invariants after every safe operation (and after `set_len`):
///
/// * `logical_len <= storage.len() <= storage.capacity()`;
/// * `ptr_mirror == storage.as_ptr().expose_provenance()`;
/// * every element in `storage` is an initialized `Value`, while only
///   `storage[..logical_len]` is live or traced.
///
/// The checked profile has its own definition below: it emits no code, so it
/// has no window to revive and no layout to keep.
/// `v` into `p[i..end]`: the fill of a register window's slots past its
/// arguments, on every interpreted call. Explicit 16-byte stores on x86-64.
/// As a plain loop, the PGO build vectorized it with a masked tail (its
/// profile saw short windows, and SSE2 has no masked store, so each pass of
/// two slots ran about twenty instructions and a branch per slot): a quarter
/// of a React render's interpreter time, where 0.0.32 had run two plain
/// stores per four slots. The loop vectorizer leaves a loop of vector stores
/// as written.
///
/// # Safety
/// `p[i..end]` must be initialized storage of one allocation.
#[cfg(not(feature = "safe-sandbox"))]
#[inline(always)]
unsafe fn fill_values(p: *mut Value, mut i: usize, end: usize, v: Value) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the caller's range; SSE2 is part of the x86-64 baseline.
    unsafe {
        use std::arch::x86_64::{__m128i, _mm_set1_epi64x, _mm_storeu_si128};
        let pair = _mm_set1_epi64x(v.bits() as i64);
        // Four slots a pass: windows of dozens of registers are common (a
        // function's every temporary has one), and two a pass ran 3-5% more
        // instructions than the plain build's vectorized loop on those calls.
        while i + 4 <= end {
            _mm_storeu_si128(p.add(i).cast::<__m128i>(), pair);
            _mm_storeu_si128(p.add(i + 2).cast::<__m128i>(), pair);
            i += 4;
        }
        if i + 2 <= end {
            _mm_storeu_si128(p.add(i).cast::<__m128i>(), pair);
            i += 2;
        }
        if i < end {
            p.add(i).write(v);
        }
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the caller's range; NEON is part of ARM64.
    unsafe {
        use std::arch::aarch64::{vdupq_n_u64, vst1q_u64};
        let pair = vdupq_n_u64(v.bits());
        while i + 4 <= end {
            vst1q_u64(p.add(i).cast::<u64>(), pair);
            vst1q_u64(p.add(i + 2).cast::<u64>(), pair);
            i += 4;
        }
        if i + 2 <= end {
            vst1q_u64(p.add(i).cast::<u64>(), pair);
            i += 2;
        }
        if i < end {
            p.add(i).write(v);
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    // SAFETY: the caller's range.
    unsafe {
        while i < end {
            p.add(i).write(v);
            i += 1;
        }
    }
}

/// `src` into `dst` (of the same length): the copy of a suspended body's
/// register window, in and out of the register file, a value at a time. The
/// values were stored one by one a few nanoseconds earlier, and `memcpy`'s
/// wide loads over such stores wait until every one of them has left the
/// store buffer: a third of a generator's step. A large window (past what the
/// store buffer holds) is copied in bulk.
#[inline(always)]
pub(crate) fn copy_window(dst: &mut [Value], src: &[Value]) {
    #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
    if src.len() <= 64 && dst.len() == src.len() {
        let (d, s) = (dst.as_mut_ptr(), src.as_ptr());
        let mut i = 0;
        while i < src.len() {
            // SAFETY: `i` is below both lengths. The read is volatile so that
            // the loop stays one: as a plain one it was made a `memcpy`.
            unsafe { d.add(i).write(s.add(i).read_volatile()) };
            i += 1;
        }
        return;
    }
    dst.copy_from_slice(src);
}

/// `src`, a suspended body's window, into the buffer it was resumed from.
#[inline(always)]
pub(crate) fn park_window(buf: &mut Vec<Value>, src: &[Value]) {
    if buf.len() == src.len() {
        copy_window(buf, src);
    } else {
        buf.clear();
        buf.extend_from_slice(src);
    }
}

#[cfg(not(feature = "safe-sandbox"))]
#[repr(C)]
pub(crate) struct RegisterFile {
    /// Exposed allocation address for emitted machine code. This is an integer
    /// deliberately: retaining a raw pointer returned by `Vec::as_mut_ptr`
    /// across ordinary safe element references is outside that method's narrow
    /// aliasing guarantee. Rust callers always derive a fresh pointer from the
    /// owning `Vec` through `as_ptr` / `as_mut_ptr` below.
    ptr_mirror: usize,
    logical_len: usize,
    storage: Vec<Value>,
}

#[cfg(not(feature = "safe-sandbox"))]
impl RegisterFile {
    #[inline]
    pub(crate) fn new() -> Self {
        Self::from_vec(Vec::new())
    }

    /// The live prefix. Every safe `regs[i]` goes through it, so it does not
    /// check what the invariant guarantees: an index is then checked once,
    /// against the live length, instead of the prefix within the storage
    /// first.
    #[inline(always)]
    fn live(&self) -> &[Value] {
        debug_assert!(self.logical_len <= self.storage.len());
        // SAFETY: `logical_len <= storage.len()` after every operation (the
        // type's invariant; `set_len` asserts it).
        unsafe { self.storage.get_unchecked(..self.logical_len) }
    }

    #[inline(always)]
    fn live_mut(&mut self) -> &mut [Value] {
        debug_assert!(self.logical_len <= self.storage.len());
        // SAFETY: as `live`.
        unsafe { self.storage.get_unchecked_mut(..self.logical_len) }
    }

    #[inline]
    pub(crate) fn from_vec(mut storage: Vec<Value>) -> Self {
        let logical_len = storage.len();
        let ptr_mirror = storage.as_mut_ptr().expose_provenance();
        Self {
            ptr_mirror,
            logical_len,
            storage,
        }
    }

    #[inline(always)]
    fn refresh_ptr(&mut self) {
        self.ptr_mirror = self.storage.as_mut_ptr().expose_provenance();
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.logical_len
    }

    #[inline(always)]
    #[allow(dead_code)] // Vec-compatible surface; used by feature-specific paths.
    pub(crate) fn is_empty(&self) -> bool {
        self.logical_len == 0
    }

    #[inline(always)]
    pub(crate) fn capacity(&self) -> usize {
        self.storage.capacity()
    }

    #[inline(always)]
    #[allow(dead_code)] // Native/JIT pointer API; absent callers in safe builds.
    pub(crate) fn as_ptr(&self) -> *const Value {
        self.storage.as_ptr()
    }

    #[inline(always)]
    #[allow(dead_code)] // Native/JIT pointer API; absent callers in safe builds.
    pub(crate) fn as_mut_ptr(&mut self) -> *mut Value {
        self.storage.as_mut_ptr()
    }

    #[inline(always)]
    // Read by the JIT plan builders and the full instrument tracer only (the
    // meter-only profile compiles no trace consumer).
    #[cfg(any(
        feature = "jit",
        all(feature = "instrument", not(feature = "meter-only"))
    ))]
    // The plan builders are x86-64 only; an aarch64 test build has no reader.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn get(&self, index: usize) -> Option<&Value> {
        self.storage[..self.logical_len].get(index)
    }

    #[inline(always)]
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) unsafe fn get_unchecked(&self, index: usize) -> &Value {
        // SAFETY: forwarded from the caller, who proves `index < logical_len`;
        // `logical_len <= storage.len()` always, so the slot is initialized
        // storage. Indexing the whole storage rather than the live slice
        // matters: the slice is bounds-checked itself, two loads, a compare
        // and a branch on every register read and write of the interpreter,
        // which the optimizer cannot prove away.
        debug_assert!(index < self.logical_len, "register read past the live prefix");
        unsafe { self.storage.get_unchecked(index) }
    }

    #[inline(always)]
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) unsafe fn get_unchecked_mut(&mut self, index: usize) -> &mut Value {
        // SAFETY: as `get_unchecked`; callers prove `index < logical_len`.
        debug_assert!(index < self.logical_len, "register write past the live prefix");
        unsafe { self.storage.get_unchecked_mut(index) }
    }

    /// Set the live length, preserving all backing elements as initialized.
    ///
    /// # Safety
    /// Callers must additionally establish that every newly exposed slot holds
    /// a semantically valid `Value`. The hard bound check keeps this operation
    /// memory-safe in release builds as well as debug builds.
    #[inline(always)]
    // Only the x86-64 JIT call protocol resizes the file without initialising;
    // elsewhere (an aarch64 build has no JIT) its unit test is the one caller.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit"))]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) unsafe fn set_len(&mut self, new_len: usize) {
        assert!(
            new_len <= self.storage.len(),
            "register logical length exceeds initialized high-water"
        );
        self.logical_len = new_len;
    }

    /// Vec-compatible resize of the live prefix. Revived inactive slots are
    /// overwritten with `fill`; shrinking never reduces the initialized extent.
    ///
    /// Every interpreted call grows the live prefix by the callee's window,
    /// almost always inside the initialized extent a previous call left: that
    /// case only overwrites the revived slots (no reallocation, so the pointer
    /// mirror stands) and stays inline at the call site. It was an out-of-line
    /// call costing 7% of an interpreted recursive call.
    #[inline(always)]
    pub(crate) fn resize(&mut self, new_len: usize, fill: Value) {
        let old_logical = self.logical_len;
        if new_len > old_logical && new_len <= self.storage.len() {
            // SAFETY: `old_logical < new_len <= storage.len()`: initialized
            // storage.
            unsafe { fill_values(self.storage.as_mut_ptr(), old_logical, new_len, fill) };
            self.logical_len = new_len;
            return;
        }
        self.resize_general(new_len, fill);
    }

    /// Open a lean call's window of `len` registers at the live end: the
    /// first `this`, the next `n` copied from `src..src + n` (the caller's
    /// argument registers), the rest `undefined`. Inside the initialized
    /// extent (nearly every call: the previous one left it) that is one
    /// store, one copy and the fill of what the arguments leave; the general
    /// resize filled the whole window first, and each argument's copy then
    /// checked both its indices.
    #[inline(always)]
    pub(crate) fn open_window(&mut self, len: usize, this: Value, src: usize, n: usize) {
        let base = self.logical_len;
        let end = base + len;
        if n >= len || src + n > base || end > self.storage.len() {
            return self.open_window_general(len, this, src, n);
        }
        // SAFETY: `end <= storage.len()`, so every slot written is
        // initialized storage, and the source (below `base`) and the
        // destination (from `base`) do not overlap.
        unsafe {
            let p = self.storage.as_mut_ptr();
            p.add(base).write(this);
            // A call's few arguments, each by a load of its own: they were
            // stored one at a time, and a load of two waits for both stores
            // (see `Vm::get_arg`).
            let (s, d) = (p.add(src), p.add(base + 1));
            match n {
                0 => {}
                1 => d.write(s.read()),
                2..=8 => {
                    for k in 0..n {
                        d.add(k).write(s.add(k).read_volatile());
                    }
                }
                _ => std::ptr::copy_nonoverlapping(s, d, n),
            }
            fill_values(p, base + 1 + n, end, Value::UNDEFINED);
        }
        self.logical_len = end;
    }

    /// [`Self::open_window`] past the initialized extent, as the push did it
    /// before (or with arguments a compiled window never has).
    #[cold]
    #[inline(never)]
    fn open_window_general(&mut self, len: usize, this: Value, src: usize, n: usize) {
        let base = self.logical_len;
        self.resize(base + len, Value::UNDEFINED);
        self.live_mut()[base] = this;
        for i in 0..n {
            let v = self.live()[src + i];
            self.live_mut()[base + 1 + i] = v;
        }
    }

    /// [`Self::open_window`] for a proper tail call: the live window at
    /// `base` becomes the callee's, its `n` arguments moved down from their
    /// registers `src..src + n` above `base`. `false`, with nothing done,
    /// past the initialized extent or for arguments elsewhere.
    #[cfg(not(feature = "meter-only"))]
    #[inline(always)]
    pub(crate) fn reopen_window(&mut self, base: usize, len: usize, this: Value, src: usize, n: usize) -> bool {
        let end = base + len;
        if n >= len || src <= base || src + n > self.logical_len || end > self.storage.len() {
            return false;
        }
        // SAFETY: `end` and `src + n` are within `storage.len()`, so every
        // slot read or written is initialized storage. Each destination is
        // below its source, so moving upwards reads every argument before
        // anything overwrites it.
        unsafe {
            let p = self.storage.as_mut_ptr();
            p.add(base).write(this);
            let mut i = 0;
            while i < n {
                p.add(base + 1 + i).write(p.add(src + i).read());
                i += 1;
            }
            fill_values(p, base + 1 + n, end, Value::UNDEFINED);
        }
        self.logical_len = end;
        true
    }

    #[inline(never)]
    fn resize_general(&mut self, new_len: usize, fill: Value) {
        let old_logical = self.logical_len;
        if new_len > old_logical {
            let old_high_water = self.storage.len();
            if new_len > old_high_water {
                self.storage.resize(new_len, fill);
            }
            let revived_end = new_len.min(old_high_water);
            if old_logical < revived_end {
                self.storage[old_logical..revived_end].fill(fill);
            }
        }
        self.logical_len = new_len;
        self.refresh_ptr();
    }

    #[inline]
    pub(crate) fn truncate(&mut self, new_len: usize) {
        self.logical_len = self.logical_len.min(new_len);
    }

    #[inline]
    #[allow(dead_code)] // Vec-compatible surface; used by feature-specific paths.
    pub(crate) fn clear(&mut self) {
        self.logical_len = 0;
    }

    /// Reserve relative to the live length, matching `Vec::reserve` even when
    /// the initialized inactive tail is longer than the live prefix.
    pub(crate) fn reserve(&mut self, additional: usize) {
        let wanted = self
            .logical_len
            .checked_add(additional)
            .expect("capacity overflow");
        if wanted > self.storage.capacity() {
            self.storage.reserve(wanted - self.storage.len());
        }
        self.refresh_ptr();
    }

    /// Append to the live prefix, reusing and overwriting initialized inactive
    /// storage before extending the high-water extent.
    #[inline]
    pub(crate) fn extend_from_slice(&mut self, values: &[Value]) {
        let old_logical = self.logical_len;
        let n = values.len();
        if n <= self.storage.len() - old_logical {
            // Fast path: backing storage already initialized and cannot
            // reallocate, so `ptr_mirror` is unchanged.
            copy_window(&mut self.storage[old_logical..old_logical + n], values);
            self.logical_len = old_logical + n;
            return;
        }
        self.extend_from_slice_grow(values);
    }

    #[cold]
    #[inline(never)]
    fn extend_from_slice_grow(&mut self, values: &[Value]) {
        let old_logical = self.logical_len;
        let new_len = old_logical
            .checked_add(values.len())
            .expect("capacity overflow");
        self.reserve(values.len());

        let revived = (self.storage.len() - old_logical).min(values.len());
        if revived != 0 {
            self.storage[old_logical..old_logical + revived].copy_from_slice(&values[..revived]);
        }
        if revived < values.len() {
            self.storage.extend_from_slice(&values[revived..]);
        }
        self.logical_len = new_len;
        self.refresh_ptr();
    }

    /// Detach a copy of the logical tail while retaining initialized backing
    /// storage in this file for later window reuse.
    pub(crate) fn split_off(&mut self, at: usize) -> Vec<Value> {
        assert!(at <= self.logical_len, "split index out of bounds");
        let tail = self.storage[at..self.logical_len].to_vec();
        self.logical_len = at;
        tail
    }

    #[inline(always)]
    #[allow(dead_code)] // JIT high-water proof and focused invariant tests.
    pub(crate) fn initialized_len(&self) -> usize {
        self.storage.len()
    }
}

/// The checked profile's register file: the `Vec` itself, its length the
/// live length.
///
/// The interpreter reads and writes a register two or three times an
/// instruction, and in this profile each access is bounds-checked. Against a
/// live prefix of a longer backing store that is two checks, the prefix
/// within the store and the index within the prefix, and the first is a
/// range index: a call into `Vec`'s `Index` that a size-first build does not
/// inline. It was 38% of an integer loop in the Lite module. With no emitted
/// code there is no window to revive without writing it, so the backing
/// store need not outlive the live length, and an access is one check
/// against the `Vec`'s own length through the slice the compiler indexes
/// itself.
///
/// The surface and what it does are the other definition's: growing writes
/// `fill` into every slot it exposes, and shrinking keeps the allocation.
#[cfg(feature = "safe-sandbox")]
pub(crate) struct RegisterFile {
    storage: Vec<Value>,
}

#[cfg(feature = "safe-sandbox")]
impl RegisterFile {
    #[inline]
    pub(crate) fn new() -> Self {
        Self::from_vec(Vec::new())
    }

    #[inline]
    pub(crate) fn from_vec(storage: Vec<Value>) -> Self {
        Self { storage }
    }

    /// The live registers. `as_slice` and an index by `usize` are all an
    /// access costs; nothing here goes through `Vec`'s `Index`.
    #[inline(always)]
    fn live(&self) -> &[Value] {
        self.storage.as_slice()
    }

    #[inline(always)]
    fn live_mut(&mut self) -> &mut [Value] {
        self.storage.as_mut_slice()
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.storage.len()
    }

    #[inline(always)]
    #[allow(dead_code)] // Vec-compatible surface; used by feature-specific paths.
    pub(crate) fn is_empty(&self) -> bool {
        self.storage.is_empty()
    }

    #[inline(always)]
    pub(crate) fn capacity(&self) -> usize {
        self.storage.capacity()
    }

    #[inline(always)]
    // Read by the full instrument tracer only (the meter-only profile
    // compiles no trace consumer).
    #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
    pub(crate) fn get(&self, index: usize) -> Option<&Value> {
        self.storage.get(index)
    }

    pub(crate) fn resize(&mut self, new_len: usize, fill: Value) {
        self.storage.resize(new_len, fill);
    }

    /// The other definition's lean-call window: `this`, `n` arguments from
    /// `src`, the rest `undefined`.
    #[inline(always)]
    pub(crate) fn open_window(&mut self, len: usize, this: Value, src: usize, n: usize) {
        let base = self.storage.len();
        self.storage.resize(base + len, Value::UNDEFINED);
        let s = self.storage.as_mut_slice();
        s[base] = this;
        for i in 0..n {
            s[base + 1 + i] = s[src + i];
        }
    }

    #[inline]
    pub(crate) fn truncate(&mut self, new_len: usize) {
        self.storage.truncate(new_len);
    }

    #[inline]
    #[allow(dead_code)] // Vec-compatible surface; used by feature-specific paths.
    pub(crate) fn clear(&mut self) {
        self.storage.clear();
    }

    pub(crate) fn extend_from_slice(&mut self, values: &[Value]) {
        self.storage.extend_from_slice(values);
    }

    /// Detach a copy of the tail, keeping this file's allocation.
    pub(crate) fn split_off(&mut self, at: usize) -> Vec<Value> {
        assert!(at <= self.storage.len(), "split index out of bounds");
        let tail = self.storage.as_slice()[at..].to_vec();
        self.storage.truncate(at);
        tail
    }

    #[inline(always)]
    #[allow(dead_code)] // Focused invariant tests.
    pub(crate) fn initialized_len(&self) -> usize {
        self.storage.len()
    }
}

impl Default for RegisterFile {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Vec<Value>> for RegisterFile {
    fn from(storage: Vec<Value>) -> Self {
        Self::from_vec(storage)
    }
}

impl std::ops::Deref for RegisterFile {
    type Target = [Value];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.live()
    }
}

impl std::ops::DerefMut for RegisterFile {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.live_mut()
    }
}

impl<'a> IntoIterator for &'a RegisterFile {
    type Item = &'a Value;
    type IntoIter = std::slice::Iter<'a, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.live().iter()
    }
}

impl<'a> IntoIterator for &'a mut RegisterFile {
    type Item = &'a mut Value;
    type IntoIter = std::slice::IterMut<'a, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.live_mut().iter_mut()
    }
}

#[cfg(all(test, feature = "safe-sandbox"))]
mod checked_register_file_tests {
    use super::*;

    #[test]
    fn truncate_then_resize_overwrites_every_revived_slot() {
        let mut regs = RegisterFile::from_vec(vec![Value::int(1), Value::int(2), Value::int(3)]);
        let capacity = regs.capacity();
        regs.truncate(1);
        assert_eq!(regs.len(), 1);
        assert_eq!(regs.initialized_len(), 1);
        regs.resize(3, Value::int(9));
        assert_eq!(&*regs, &[Value::int(1), Value::int(9), Value::int(9)]);
        assert_eq!(regs.capacity(), capacity, "shrinking keeps the allocation");
    }

    #[test]
    fn split_off_detaches_the_tail_and_keeps_the_allocation() {
        let mut regs = RegisterFile::from_vec(vec![
            Value::int(1),
            Value::int(2),
            Value::int(3),
            Value::int(4),
        ]);
        let capacity = regs.capacity();
        let tail = regs.split_off(2);
        assert_eq!(tail, vec![Value::int(3), Value::int(4)]);
        assert_eq!(&*regs, &[Value::int(1), Value::int(2)]);
        assert_eq!(regs.capacity(), capacity);

        regs.extend_from_slice(&[Value::int(7), Value::int(8)]);
        assert_eq!(
            &*regs,
            &[Value::int(1), Value::int(2), Value::int(7), Value::int(8)]
        );
        assert_eq!((&regs).into_iter().count(), 4);
    }

    #[test]
    fn an_access_past_the_live_length_is_refused() {
        let mut regs = RegisterFile::from_vec(vec![Value::int(1), Value::int(2), Value::int(3)]);
        regs.truncate(2);
        assert_eq!(regs[1], Value::int(2));
        // Slot 2 is still inside the allocation; it is not a register.
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| regs[2]));
        assert!(read.is_err());
        let write = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut regs = RegisterFile::from_vec(vec![Value::int(1)]);
            regs[1] = Value::int(5);
        }));
        assert!(write.is_err());
    }
}

#[cfg(all(test, not(feature = "safe-sandbox")))]
mod register_file_tests {
    use super::*;

    #[test]
    fn pointer_mirror_refreshes_after_reserve_and_growth() {
        let mut regs = RegisterFile::from_vec(vec![Value::int(1)]);
        regs.reserve(4_096);
        assert_eq!(regs.ptr_mirror, regs.storage.as_ptr().expose_provenance());
        regs.resize(4_097, Value::UNDEFINED);
        assert_eq!(regs.ptr_mirror, regs.storage.as_ptr().expose_provenance());
        assert_eq!(regs.len(), 4_097);
        assert_eq!(regs.initialized_len(), 4_097);
    }

    #[test]
    fn truncate_then_resize_overwrites_every_revived_slot() {
        let mut regs = RegisterFile::from_vec(vec![Value::int(1), Value::int(2), Value::int(3)]);
        regs.truncate(1);
        assert_eq!(regs.initialized_len(), 3);
        regs.resize(3, Value::int(9));
        assert_eq!(&*regs, &[Value::int(1), Value::int(9), Value::int(9)]);
        assert_eq!(regs.initialized_len(), 3);
    }

    #[test]
    fn split_off_detaches_logical_tail_without_shrinking_backing() {
        let mut regs = RegisterFile::from_vec(vec![
            Value::int(1),
            Value::int(2),
            Value::int(3),
            Value::int(4),
        ]);
        let tail = regs.split_off(2);
        assert_eq!(tail, vec![Value::int(3), Value::int(4)]);
        assert_eq!(&*regs, &[Value::int(1), Value::int(2)]);
        assert_eq!(regs.initialized_len(), 4);

        regs.extend_from_slice(&[Value::int(7), Value::int(8)]);
        assert_eq!(
            &*regs,
            &[Value::int(1), Value::int(2), Value::int(7), Value::int(8)]
        );
        assert_eq!(regs.initialized_len(), 4);
    }

    #[test]
    // Same gate as `set_len` itself: only the x86-64 JIT call protocol has it.
    #[cfg(all(not(feature = "safe-sandbox"), feature = "jit"))]
    fn unsafe_logical_set_len_is_bounded_by_initialized_high_water() {
        let mut regs = RegisterFile::from_vec(vec![Value::int(1), Value::int(2)]);
        regs.truncate(1);
        // SAFETY: slot 1 remains initialized in the retained backing extent.
        unsafe { regs.set_len(2) };
        assert_eq!(&*regs, &[Value::int(1), Value::int(2)]);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // This intentionally violates the API precondition; the hard check
            // must reject it before logical state changes.
            unsafe { regs.set_len(3) };
        }));
        assert!(result.is_err());
        assert_eq!(regs.len(), 2);
        assert_eq!(regs.initialized_len(), 2);
    }
}

/// The console stream a line was written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleStream {
    /// `console.log`/`info`/`debug` and `print`.
    Stdout,
    /// `console.error`/`warn`.
    Stderr,
}

/// What every object a regex literal makes shares: its core (compiled
/// program, source, flags, and the byte-optimized twin once one is built).
/// Keyed by the constants the site loads, compared by their bits.
pub(crate) struct RegExpLiteralSite {
    pattern_bits: u64,
    flags_bits: u64,
    core: std::sync::Arc<crate::heap::RegExpCore>,
    uses: u32,
}

pub struct Vm<'p> {
    /// First, so dropped first: the JIT's helper thread reads the bytecode.
    #[cfg(jit_native)]
    _opt_worker: crate::codegen::OptWorkerGuard,
    program: &'p Program,
    /// Functions compiled at runtime by `eval` / `new Function`. Each is a leaked
    /// `Box<FuncProto>` so its address is stable (the whole-function JIT and the
    /// run loop hold raw pointers into FuncProtos, so they must never move). A
    /// unified `func_id` addresses `program.functions` for `id < main_func_count`
    /// and `eval_funcs[id - main_func_count]` beyond it.
    eval_funcs: Vec<&'p crate::bytecode::FuncProto>,
    /// Every function by its unified id: the program's, then `eval_funcs`.
    /// `func` reads this one table, so a lookup is one bounds-checked load
    /// whichever kind the id names. The program's prototypes are behind
    /// shared pointers (`FuncTable`), which would cost a second load on every
    /// lookup, and the two-table form cost a compare before that.
    /// `main_func_count` and `eval_funcs` remain the boundary other code asks
    /// about. Appended to only by `install_func`; an entry changes only when
    /// a deferred body replaces its stub (`engine::lazy_install`), so code
    /// that asks about a function's code reads it here, not in `program`.
    funcs: Vec<&'p crate::bytecode::FuncProto>,
    /// What each function's frames dispatch on (`Vm::entered_code`), `None`
    /// until its first entry. Cleared when a body replaces its stub.
    entered_code: Vec<Option<&'p [crate::bytecode::Instr]>>,
    /// Each function's frame facts for tail calls and megamorphic call ICs
    /// (`Vm::frame_desc_cached`), 0 until first asked. Cleared when a body
    /// replaces its stub.
    #[cfg(not(feature = "meter-only"))]
    frame_descs: Vec<u32>,
    /// Pure-Rust interpreter loop kernels (counted Float32/Float64 TypedArray
    /// MAC & SAXPY loops), lazily scanned per `func_id`. Cleared when a body
    /// replaces its stub.
    #[cfg(not(feature = "meter-only"))]
    interp_ta_loops: Vec<Option<Box<[crate::vm::typedarray::InterpTaLoop]>>>,
    /// The compiler of the program's deferred function bodies, each compiled
    /// at its function's first call (`compile::LazySession`); `None` when
    /// every body compiled with the program.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    lazy: Option<Box<crate::compile::LazySession<'p>>>,
    /// The live slot of each global slot `lazy`'s compiles numbered past the
    /// program's (`u32::MAX` until one asks).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    lazy_gmap: Vec<u32>,
    /// Aggregate retained static-key plans across the main Program and every
    /// successfully/partially prepared eval/module Program. Incoming programs
    /// beyond either ceiling are rewritten to legacy NewObject before leaking.
    static_key_plan_sites: usize,
    static_key_plan_retained_bytes: usize,
    /// Number of functions in the compile-time `program` (the boundary between
    /// program function ids and runtime `eval_funcs` ids).
    main_func_count: usize,
    /// Classes compiled at runtime by `eval`. Like `eval_funcs`: each lives in
    /// `eval_arena`, addressed by a unified class_id (`program.classes` below
    /// `main_class_count`, `eval_classes` beyond). Their func-id members and the
    /// referencing `MakeClass`/`Super*` ops are re-indexed at install time.
    eval_classes: Vec<&'p crate::bytecode::ClassDef>,
    /// Where the functions and classes installed at run time live (see
    /// `eval_arena`): beside the `Program` in an embedder's state, so they are
    /// freed with it. The tails make an append one step.
    eval_arena: &'p eval_arena::EvalArena,
    eval_func_tail: Option<&'p eval_arena::Node<crate::bytecode::FuncProto>>,
    eval_class_tail: Option<&'p eval_arena::Node<crate::bytecode::ClassDef>>,
    /// Number of classes in the compile-time `program` (boundary between program
    /// and runtime `eval_classes` class ids).
    main_class_count: usize,
    /// Globals introduced by `eval`: maps a global NAME (one not present in the
    /// compile-time `program.global_names`) to the EVAL_POOL slot it was assigned.
    /// Persists across `eval` calls so repeated evals see each other's globals.
    eval_global_map: rustc_hash::FxHashMap<String, u32>,
    /// The inverse of `eval_global_map` (slot -> name), kept beside it so that
    /// naming an eval-introduced slot is one lookup: a read of a global that
    /// lives on the global object names its slot on every execution, and
    /// scanning the whole map made it linear in the globals earlier scripts
    /// introduced.
    eval_global_names: rustc_hash::FxHashMap<u32, String>,
    /// `program.global_names` by name (first position, as `position()` found
    /// it): the main program's slot for a name in one lookup. Every
    /// global-object property path (`globalThis.x` reads and writes, its
    /// descriptors, deletes and key listings) used to scan the whole table.
    main_global_index: rustc_hash::FxHashMap<&'p str, u32>,
    /// Pool slots that deliberately have NO `eval_global_map` entry, by what
    /// they bind: a loaded module's own declarations (per-module, so two
    /// modules' same-named bindings never collide) and ShadowRealm names.
    /// Consulted only when such a slot is read or written uninitialized, so
    /// the error names the binding and no global-object fallback runs for a
    /// name the incubating realm could shadow.
    pool_slot_names: rustc_hash::FxHashMap<u32, PoolSlotName>,
    /// Next free EVAL_POOL slot — always `globals.len()`. Starts at
    /// `global_count + FIELD_POOL`; bumped as pool slots are handed out, capped
    /// at `+ EVAL_POOL` (the reserved capacity in a JIT build).
    eval_global_next: u32,
    /// Every builtin global NAME → its heap value, recorded at setup regardless of
    /// whether the running program referenced it. Lets `eval`'d code resolve
    /// builtins the main program never named (`eval("new RangeError()")`,
    /// `eval("Object.keys(x)")`) instead of seeing the never-declared sentinel.
    /// Values are permanent roots (traced in gc, never pruned).
    builtin_globals: rustc_hash::FxHashMap<String, u32>,
    /// Hash-free twin of `builtin_globals` for the namespaces the intrinsic
    /// guards probe per operation (`helpers_misc::builtin_ns_index`);
    /// `u32::MAX` = not registered. Filled beside the map at boot.
    builtin_ns_slots: [u32; crate::vm::helpers_misc::BUILTIN_NS_COUNT],
    /// Per-`MathFn` memo for the bare `MathOp` guard: (heap generation of the
    /// `Math` object when the slot was resolved, own slot index of `Math.<op>`);
    /// `u32::MAX` slot = not resolved. See `Vm::math_bare_is_intrinsic`.
    math_bare_memo: [(u32, u32); crate::bytecode::MATH_FN_COUNT],
    /// Boot `Value` bits for each `Math.<op>` native (`MATH_METHODS` order),
    /// letting `math_method_is_intrinsic` and `loop_tier` verify intrinsic Math
    /// methods with a single `u64` compare (zero `Heap::objs` load).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) math_method_bits: [u64; crate::bytecode::MATH_FN_COUNT],
    /// Most-recent class value per class_id (filled by `MakeClass`), so a
    /// `super` call can reach its lexical superclass value at runtime, and
    /// whether the class was evaluated before (`Vm::class_value_for`).
    class_values: Vec<ClassSlot>,
    /// Bumped when a class evaluated once is evaluated again (`class_values`),
    /// or a decorator replaces it: nothing relies on the value of one that has
    /// not been evaluated, or that has been twice.
    /// The JIT method-inline `super.m()` arm bakes this epoch + a pointer to it
    /// and re-checks it each call: a re-executed class declaration swaps
    /// `class_values[home_class_id]` to a new class WITHOUT mutating the old
    /// prototype objects the inline's hop guards watch, so this coarse epoch is
    /// the discriminator that makes the inline match the interpreter's live
    /// `class_values[id]` resolution (a mismatch falls to the helper).
    mi_class_epoch: u32,
    /// The same by class, for compiled code: the entry of a class's id (its
    /// low byte) moves with it (`codegen::ClassStamp`).
    #[cfg(jit_native)]
    class_epochs: [u32; 256],
    /// Bumped whenever a class's member tables stop describing live objects:
    /// the first divergence of its `C.prototype` (`ClassData::proto_dirty`) or
    /// the first instance given an explicit `[[Prototype]]`
    /// (`ClassData::reproto_instances`). Both flags are sticky, so this moves at
    /// most twice per class. Every cache that resolved a member through the
    /// tables — the interpreter's `Class*` IC ways and the JIT's class
    /// method/accessor inline arms — bakes it and misses once it moves.
    pub(crate) class_proto_epoch: u32,
    /// Bumped on every GC sweep that frees or recycles heap slots so
    /// `class_member_cache` never hands out a reclaimed heap index.
    pub(crate) class_member_gc_epoch: u32,
    /// Direct-mapped cache over `Vm::class_member_lookup` for clean class chains
    /// and public/private keys <= 32 bytes, keyed by `(class, proto_epoch, gc_epoch, key)`.
    pub(crate) class_member_cache: Box<[std::cell::Cell<props::ClassMemberSlot>]>,
    /// Direct-mapped cache of prototype-chain walks (`Vm::chain_cached`),
    /// keyed by the chain's first object and the key, each entry guarded by
    /// the versions of the objects its walk read.
    pub(crate) chain_cache: Box<[std::cell::Cell<props::ChainSlot>]>,
    /// Compact bitset cache over `Vm::global_real_own_route(idx)` for global slots
    /// `0..4096` (512 bytes vs the previous 16 KB direct-mapped table), validated by
    /// `(global_own_bits_gver, global_own_bits_epoch)`.
    pub(crate) global_own_bits_gver: std::cell::Cell<u32>,
    pub(crate) global_own_bits_epoch: std::cell::Cell<u32>,
    pub(crate) global_own_bits: Box<[std::cell::Cell<u64>]>,
    /// 256-slot ASCII `toLowerCase`/`toUpperCase` identity cache for short
    /// strings (`<= 32B`, e.g. DOM tag names `"DIV"` -> `"div"`):
    /// `(src_idx, src_ver, dst_idx, dst_ver, tag: 0=empty, 1=lower, 2=upper)`.
    /// Both `src` and `dst` are frozen so neither can mutate in place; returning
    /// the same `dst_idx` eliminates repeat allocations AND lets subsequent
    /// `table[tag.toLowerCase()]` hit `emit_keyed_memo_get_stub` in O(1).
    pub(crate) ascii_case_cache: Box<[(u32, u32, u32, u32, u8)]>,
    /// Direct-mapped shape transition cache for `jit_append_data_prop` keyed by
    /// `(before_shape, packed_name)` -> `after_shape`, avoiding thread-local
    /// `SHAPE_TABLE` lookups on repeated object-literal appends.
    #[cfg(jit_native)]
    pub(crate) static_append_shape_cache: Box<[(u32, u64, u32)]>,
    /// Q7 method/accessor-inline receiver recording: per `(func_id<<32)|ip`
    /// CallMethod/GetProp/SetProp site that resolved a Class method/getter/setter,
    /// the ≤8 distinct receiver Value-bits seen at IC-fill time (warmup). The JIT
    /// planner reads this to bake a per-receiver-instance inline arm — the
    /// class-keyed IC records no instances, and the obj-reg/array trace is
    /// unreliable for `var o = arr[i]; o.x` (o is loaded indirectly). NOT a GC
    /// root: a stale/reused-slot entry is rebuilt-from-live at compile time and
    /// each arm is runtime identity+version-guarded, so a dead entry is harmless.
    #[cfg(jit_native)]
    #[cfg(jit_native)]
    mi_recv: rustc_hash::FxHashMap<u64, Vec<u64>>,
    /// Reusable scratch buffer for the `GetIndexConcat`/`SetIndexConcat` fused
    /// computed-key fast path: the `"prefix" + i` key is assembled here and
    /// looked up by `&str`, so the dictionary-churn idiom never allocates a
    /// throwaway heap string per access. Taken via `mem::take` for the duration
    /// of a single op (no aliasing) and returned; grows once, then reused.
    idx_key_scratch: String,
    /// Where `o[k]` last found the flat string key `k` among the plain object
    /// `o`'s own properties: a direct-mapped table of (receiver, key, slot)
    /// that predicts the slot, which every use verifies (`keyed_memo_slot`).
    /// Allocated lazily on first keyed put so small VMs pay zero boot cost.
    pub(crate) keyed_slot_memo: Vec<indexing_date::KeyedSlotMemo>,
    /// Where a shaped object holds a named key, or that it does not
    /// (`Vm::own_pos`): a direct-mapped table keyed by (shape, key bytes).
    pub(crate) own_slot_cache: Box<[std::cell::Cell<ic::OwnSlot>]>,
    /// JSON.stringify fast-path cache: `(obj_proto version, arr_proto version,
    /// either default prototype has a callable `toJSON`)`. Keyed on the two proto
    /// shape versions so any mutation that adds/removes `toJSON` on the default
    /// Object/Array prototype auto-invalidates it (no manual invalidation). Lets
    /// the serializer skip the per-value `get_prop(v,"toJSON")` chain walk for a
    /// plain object/array when no default prototype carries `toJSON`.
    json_default_tj: Option<(u32, u32, bool)>,
    /// Interpreter inline caches: per main-program or loader-recorded module
    /// function (outer index = func_id), per instruction (inner index = ip), a lazily-allocated
    /// per-site cache for the hot call/property paths. See `vm/ic.rs` for the
    /// guard model; intentionally NOT a GC root (entries are validated or
    /// re-read against live, guard-checked objects before any use).
    site_ics: Vec<Option<ic::IcTable>>,
    /// The Python runtime's registry (`vm::py_rt`), once it bound itself.
    #[cfg(feature = "python")]
    py_rt: Option<Box<py_rt::PyRt>>,
    /// Bytes of `site_ics` storage drawn by runtime-installed (`eval` /
    /// `new Function`) functions, against `ic::DYNAMIC_IC_BUDGET_BYTES`.
    dynamic_ic_bytes: usize,
    /// Bounded interpreter `LoadConst` memo for short string literals, keyed by
    /// the immutable unified `(func_id, constant-slot)` pair. JavaScript strings
    /// are primitives, so repeated loads may share a representation; entries
    /// are explicit GC roots because the map is VM-internal. See
    /// `const_cache.rs` for the mutation exclusion and resource bounds.
    const_string_cache: rustc_hash::FxHashMap<u64, Value>,
    /// The heap strings `const_string_cache` gained since the last
    /// collection's root walk: all a minor has to root of it, since every
    /// earlier value was rooted by that walk and is old now (an entry is
    /// only ever added). At most the map's own size.
    const_string_fresh: Vec<u32>,
    /// The buffer each in-place append to a GLOBAL (`Vm::append_site`) built
    /// and may go on growing. Emptied before any code runs that could read or
    /// replace a global (`Vm::forget_global_buffers`), so it holds an entry or
    /// two at most.
    global_buffers: Vec<(u64, u32)>,
    /// The same entries by function and slot (every source-bounded function,
    /// `const_cache::CONST_DENSE_FUNCS` runtime ones), `UNDEFINED` where none:
    /// a loaded literal is two indexed reads instead of a hash probe, which
    /// was 14% of an interpreted `switch (typeof x)` loop. The map stays the
    /// owner (and the GC root).
    const_string_dense: Vec<Vec<Value>>,
    /// The cached representation of each literal text, so every slot holding
    /// that text shares one string; a subset of `const_string_cache`'s values.
    const_string_texts: rustc_hash::FxHashMap<&'p str, Value>,
    /// The heap string enumeration hands out for a property key, by the key's
    /// stored text (`Vm::alloc_key_str`). `for (k in o)`, `Object.keys` and
    /// their kin made a fresh string for every key of every object on every
    /// pass: 77 ns a key against V8's 1.3, and every one of them young
    /// garbage (485,000 of the 485,000 a walk of a 150,000-node tree
    /// allocated). Bounded by `KEY_STR_CACHE_MAX_ENTRIES` short keys; the
    /// values are roots (`Vm::mark_roots`) and frozen, since many holders
    /// name each one.
    pub(crate) key_str_cache: rustc_hash::FxHashMap<Box<str>, u64>,
    /// `key_str_cache`'s strings for the array indices `0..len`, by index
    /// (`Vm::index_key_strs_upto`): an array's keys are its index texts, and
    /// formatting each one to find it in the table was most of what
    /// `Object.keys` of an array cost. Every entry is held by
    /// `key_str_cache`, which roots it and never drops it.
    pub(crate) index_key_strs: Vec<Value>,
    /// `key_str_cache`'s answers for short keys, direct-mapped by the key's
    /// words (`Vm::cached_key_str_front`).
    pub(crate) key_value_front: Box<[std::cell::Cell<props::KeyValueFront>]>,
    /// Where Proxy handlers keep their traps, by handler shape and trap
    /// (`Vm::trap_front_get`).
    pub(crate) proxy_trap_front: Box<[std::cell::Cell<props::TrapFront>]>,
    /// The own enumerable string keys an object of a given shape has, in
    /// spec order, as `key_str_cache`'s strings (which root them): a shape
    /// names a key sequence with its attributes, so every object of the
    /// shape enumerates the same list. Filled by `shaped_own_enum_keys`.
    ///
    /// Indexed by the shape id: ids are small and dense (`shape.rs` issues
    /// at most 4,096 and never reuses one), so the list is one bounds check
    /// away, and the modules do not carry a hash table instantiated for this
    /// one map (1.5 KB of each).
    pub(crate) enum_key_cache: Vec<Option<Box<[Value]>>>,
    /// The for-in list of a layout, by its shape id, once the layout has been
    /// listed twice (0 for none): what `ForInKeys` answers for every object
    /// of the layout whose prototypes yield no key. Its first element is the
    /// shape id where a list of one object has that object, and nothing ever
    /// writes to it.
    pub(crate) forin_lists: Vec<u32>,
    /// The lists of `forin_lists`, which keep them, and how many a collection
    /// has seen.
    forin_list_roots: Vec<Value>,
    forin_list_roots_old: usize,
    /// `Object.prototype`'s version when a for-in last found that it yields
    /// no key (`for_in_barren`).
    for_in_top_ver: u32,
    /// Classes whose instances find `Object.prototype` right behind them, as
    /// no prototype object of the class or its parents exists, with the
    /// class's version and `class_proto_epoch` at the time: making such an
    /// object moves both.
    for_in_classes: [(u32, u32, u32); 8],
    /// Latched at VM construction so `ZIPP_NO_CONST_STRING_CACHE=1` is a
    /// same-binary ablation with no environment lookup in the dispatch loop.
    const_string_cache_enabled: bool,
    /// `ZIPP_BUILTINSTATS` sampled once per native VM. The global histogram is
    /// still process-wide; this removes an atomic latch from every disabled
    /// builtin dispatch. The field is absent from wasm32, where the diagnostic
    /// call sites compile to a no-op.
    #[cfg(not(target_arch = "wasm32"))]
    builtin_stats_enabled: bool,
    heap: Heap,
    globals: Vec<Value>,
    /// Raw base of `globals`, loaded by Tier-C code through the live VM on
    /// entry. The vector's capacity is reserved to its final FIELD_POOL +
    /// EVAL_POOL extent at boot and never exceeded, so neither growing its
    /// length nor moving `Vm` invalidates the allocation address. Kept explicit: emitted code must not depend on
    /// Rust's private `Vec` field layout.
    #[cfg(jit_native)]
    globals_raw: u64,
    /// One contiguous register file shared by all live frames; each frame owns
    /// the window `[base, base + reg_count)`.
    regs: RegisterFile,
    frames: FrameStack,
    /// Step budget / abort flag / execution trace, when an embedder has asked
    /// for them. `None` — the only state a default build can be in — means the
    /// dispatch hook returns immediately. Boxed so the `Option` costs one
    /// pointer in the hot struct rather than the recorder's whole footprint.
    #[cfg(feature = "instrument")]
    pub(crate) instr_rec: Option<Box<instrument::Recorder>>,
    /// The dispatch hook's countdown, held here rather than in the boxed
    /// recorder so the per-instruction cost is one decrement and one test
    /// with no load through the box. With a recorder installed the real
    /// countdown is `Recorder::countdown + step_hot`; every other reader of
    /// the recorder folds this in first (`rec_mut!`) or passes it along, and
    /// the hook's slow path, taken when this goes negative, folds it, steps
    /// exactly as before and reloads it. `i64::MAX` without a recorder.
    #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
    pub(crate) step_hot: i64,
    /// B269: what the last exact heap audit counted BEYOND the heap's own O(1)
    /// resident figure (VM-owned side tables, frames, regex programs). The
    /// per-operation headroom checks add it to the cheap figure, so between
    /// audits they answer exactly what the audit did for everything but heap
    /// objects that grew in place -- which is the case the strided audit exists
    /// to reconcile.
    pub(crate) heap_audit_extra: std::cell::Cell<usize>,
    /// Steps lent to the native tier, charged directly by compiled code as
    /// `sub QWORD [rdi + off], <block length>` — `rdi` is the VM pointer every
    /// region and whole-function body already holds, so this needs no spare
    /// register and no frame slot. Reconciled against the real budget by
    /// `meter_lend`/`meter_return`; 0 and unread in an unmetered VM.
    ///
    /// A plain field rather than part of the boxed `Recorder` so its offset from
    /// the VM pointer is fixed for compiled code, and so the hot path is one
    /// memory operand rather than a pointer chase.
    #[cfg(feature = "instrument")]
    pub(crate) jit_steps: i64,
    /// Lines produced by console.log/info/debug (stdout), in order.
    pub output: Vec<String>,
    /// Lines produced by `console.error`/`console.warn` (→ stderr in node).
    pub errput: Vec<String>,
    /// Which stream each console line went to, in production order, so the
    /// two buffers can be merged back into one chronological log. One byte
    /// per line; the lines themselves are stored once, above.
    pub console_order: Vec<ConsoleStream>,
    /// When set, console lines go to this sink as they are produced instead
    /// of into the buffers above (a CLI that prints progress while a long
    /// program runs). `None` everywhere else.
    pub(crate) console_sink: Option<Box<dyn FnMut(ConsoleStream, &str)>>,
    /// Raw byte output sink for frontends whose stdout/stderr carry unframed
    /// bytes without trailing newlines or `inspect_line` truncation (for
    /// example the native `zipp py` CLI). Empty slice signals an explicit flush.
    pub(crate) raw_output_sink: Option<Box<dyn FnMut(ConsoleStream, &[u8])>>,
    /// Embedder host hook, backing the `HOST_CALL` native. `None` in every
    /// engine-internal path (`run`, `run_module_file`, the CLI, test262), so a
    /// stock build has no host surface at all; only `crate::embed` installs one.
    /// Taken out of the `Vm` for the duration of the call so the closure may
    /// re-enter the VM (a host that evaluates JS re-borrows `&mut self`).
    pub(crate) host: Option<Box<dyn FnMut(&str, &[String]) -> Result<String, String>>>,
    /// The context-taking twin of `host`: the closure receives the VM as
    /// [`crate::vm::host_api::HostCtx`], so a host may resolve the guest's
    /// typed arrays to memory regions and call guest functions while the
    /// call runs. Preferred over `host` when both are installed; taken out
    /// of the `Vm` for the duration of the call like `host`.
    pub(crate) host_ctx: Option<crate::vm::host_api::HostCallCtx>,
    /// Monotonic-clock reading at VM start — the zero point for
    /// `performance.now()` (which reports fractional milliseconds elapsed
    /// since the program began). A host-installed clock's reading when one
    /// is installed (see `clock::now_mono_ms`).
    start_mono_ms: f64,
    /// The JS value currently being thrown, set when a `Throw` (or an internal
    /// error) begins unwinding and cleared when a `catch` handler receives it.
    /// Carrying the real `Value` (not just a message) lets `catch (e)` bind the
    /// exact thrown object/string/number, and survives propagation across
    /// nested `run_loop` invocations (builtin callbacks) until caught.
    pending_throw: Option<Value>,
    /// One-shot `new.target` for the NEXT frame entered: `construct` /
    /// `Reflect.construct` / `super(...)` set it to the constructor right before
    /// invoking the body; the frame-setup path consumes it into `Frame::new_target`
    /// and resets it to `undefined`, so ordinary calls observe `new.target` undefined.
    pending_new_target: Value,
    /// The list an interpreted `f.apply(t, list)` enters `f` with
    /// (`Vm::setup_apply_frame`), kept between calls so a call allocates
    /// none. Empty outside one.
    apply_scratch: Vec<Value>,
    /// What each object rest pattern made of the layouts it met
    /// (`Vm::object_rest_direct`); empty until the first.
    rest_layouts: Vec<dispatch_cold::RestLayout>,
    /// The builtins that compiled method calls remember (`engine/native_site.rs`):
    /// empty until the first.
    #[cfg(jit_native)]
    native_sites: Vec<engine::native_site::NativeSite>,
    /// The receivers whose `hasOwnProperty` compiled code proved
    /// (`Vm::has_own_is_boot`): empty until the first.
    #[cfg(jit_native)]
    own_asks: Vec<engine::native_ask::OwnAsk>,
    /// The receivers whose tag was found to be `[object Object]`
    /// (`Vm::plain_tag`), and that text.
    #[cfg(jit_native)]
    tag_asks: Vec<engine::native_ask::OwnAsk>,
    #[cfg(jit_native)]
    plain_tag: Value,
    /// The day whose year, month and date `Vm::date_field` last found.
    #[cfg(jit_native)]
    date_day: (i64, [i32; 3]),
    /// One-shot "the NEXT frame entered runs an eval program" flag, set right
    /// before `execute_eval_program` invokes the compiled eval script and
    /// consumed into `Frame::is_eval` at frame setup (same one-shot idiom as
    /// `pending_new_target`). Lets the legacy `f.caller` walk skip eval frames.
    pending_eval_frame: bool,
    /// One-shot "the NEXT do_eval compiles a CreateDynamicFunction wrapper"
    /// flag, set by `build_function_kind` (`new Function` & kin) and consumed
    /// into `compile_eval`'s `fn_ctor` (same one-shot idiom as
    /// `pending_eval_frame`). Suppresses the "anonymous" wrapper's self-name
    /// binding (constructor-binding.js).
    pending_fn_ctor_eval: bool,
    /// `new Function` & kin, by the exact source they assembled: the installed
    /// eval program's base function, re-run on a repeat (see `do_eval`).
    fn_ctor_cache: rustc_hash::FxHashMap<Box<[u8]>, u32>,
    /// Evals, by the hash of (caller function, eval site, which of the site's
    /// caller bindings were live, compile flags, source): a repeat re-runs the
    /// installed program, over the caller's cells, instead of parsing,
    /// compiling and installing the same code again (see the `DirectEval` arm
    /// of `dispatch_cold`, and `do_eval` for an indirect one).
    direct_eval_cache: rustc_hash::FxHashMap<u64, u32>,
    direct_eval_entries: Vec<DirectEvalEntry>,
    /// How many of them are indirect evals'.
    indirect_eval_entries: usize,
    /// One-shot, from `cached_direct_eval` to the `do_eval` after its miss:
    /// the entry to fill in.
    direct_eval_want: Option<Box<DirectEvalEntry>>,
    /// One-shot, from `do_eval` to the `prepare_eval_program` it runs next:
    /// that entry, for a program that can be run again.
    eval_cache_entry: Option<Box<DirectEvalEntry>>,
    /// Host policy for a VM that may execute its already-compiled main program
    /// but must not compile or load any additional source. This is independent
    /// of instrumentation and leaves every JIT tier enabled. All runtime source
    /// entry points check it before parsing or reading: eval/Function-family/
    /// ShadowRealm.evaluate, `$262.evalScript`, agents, and module loading.
    external_code_disabled: bool,
    /// Set by a `Yield` op to hand a generator's yielded value (+ the yield's
    /// bytecode ip, for the resume point) back to `generator_method`, which
    /// `.take()`s it to distinguish a suspension from a normal return.
    pending_yield: Option<(Value, usize)>,
    /// Set by the `Yield`/`GenStart` ops to the suspending frame's active `try`
    /// handlers, so a SYNC generator's `generator_method` can park them in the
    /// `HeapObj::Generator` and restore them on resume (enabling `gen.throw(e)`
    /// to land in an enclosing `try`/`catch`). The ASYNC `drive_async_gen`
    /// consumer ignores this — async-gen suspension semantics are unchanged.
    pending_yield_handlers: Vec<Handler>,
    /// The suspending frame's dynamic EvalScope (or u32::MAX), captured with
    /// `pending_yield`; the parker stamps it on the generator so a resume can
    /// restore it (param-prologue evals outlive the GenStart suspension).
    pending_yield_eval_scope: u32,
    /// Set by `IterDelegate` when its not-done step is about to be yielded by the
    /// following `YieldDelegate`: the yielded value IS the inner iterator's raw
    /// result object, and `gen_resume` must forward it to the caller VERBATIM
    /// (spec GeneratorYield(innerResult)) instead of re-wrapping in a fresh
    /// `{value, done}` — the inner object's identity/extra props are observable.
    pending_yield_raw: bool,
    /// Set by an `Await` op (the awaited value + the Await's ip + the activation's
    /// live `try` handlers); `drive_async` `.take()`s it to suspend the async
    /// activation, mirroring `pending_yield`. Unlike generators, async activations
    /// PRESERVE handlers across a suspension so `try { await p } catch` works.
    pending_await: Option<(Value, usize, Vec<Handler>)>,
    /// The frame index of the async activation `drive_async` is running
    /// as its own `AsyncResume` job with the settled-await trampoline on
    /// (`usize::MAX`: none). An `Await` in exactly that frame of an
    /// already-fulfilled promise or a primitive, with the microtask queue
    /// empty, continues in place instead of suspending (see
    /// `Vm::await_settled_inline`). Saved and restored around every drive.
    async_inline_frame: usize,
    /// Settled awaits that activation may still continue without a round
    /// trip through the queue, shared by the `Await` arm and the trampoline
    /// in `drive_async`: at zero the next await suspends for real, and
    /// the job boundary it reaches is the drain's collector and WeakRef
    /// checkpoint.
    async_inline_budget: u32,
    /// An async generator with requests to go on with once the activation that
    /// is running has suspended (`async_gen_step_awaited`), or `u32::MAX`.
    async_gen_deferred: u32,
    /// The activation whose frame `async_inline_frame` is.
    async_inline_activation: u32,
    /// Activations on the stack that run the jobs of what they await
    /// (`await_callee_in_place`).
    async_nest: u32,
    /// The `await` that is suspending has queued for its promise already.
    await_subscribed: bool,
    /// Scratch slot for NewPromiseCapability: the capturing executor (CAP_EXECUTOR)
    /// writes its (resolve, reject) arguments here during `new C(executor)`, which
    /// `new_promise_capability` `.take()`s immediately after construction. `Some`
    /// while a capture is in flight (a second executor call → TypeError).
    cap_capture: Option<(Value, Value)>,
    /// FIFO microtask queue — the entire event loop (no timers/IO exist). Drained
    /// to empty by `drain_microtasks` after the main script returns; a microtask
    /// may enqueue more, which run in the same drain.
    /// B215: the receiver half of the collection intrinsic proof, cached
    /// per (idx, method) under the receiver's heap version (see
    /// `collection_method_is_intrinsic`). Direct-mapped; entries are
    /// (idx, version, name_id, kind); idx == u32::MAX is empty.
    pub(crate) coll_proof_cache: [(u32, u32, u8, u8); COLL_PROOF_SLOTS],
    microtasks: std::collections::VecDeque<Microtask>,
    /// The executing job and any callers suspended by nested drains.
    /// All remain GC roots while callbacks and resumed modules allocate.
    active_microtasks: Vec<Microtask>,
    /// How many jobs at the front of `microtasks` were already queued when
    /// the last collection finished. Every Value they hold was a root of that
    /// collection and survived it, so it is OLD now, and a job never changes
    /// once queued: a minor's root walk skips them (see `Vm::mark_roots`).
    /// The end of every collection sets it to the queue's length, and each
    /// pop from the front takes one off. Jobs only ever leave from the front.
    microtasks_old: usize,
    /// Heap Values held only in Rust by an in-flight Promise abstract operation:
    /// fresh targets, capability functions, and transient constructor results.
    /// Executors/callbacks/`then` getters may re-enter and collect, so keep a
    /// small nesting stack in the VM root set instead of disabling GC across
    /// arbitrary JavaScript.
    promise_resolution_roots: Vec<u32>,
    /// Test262 host reporting (`ZIPP_REPORT_UNHANDLED=1`, which
    /// tools/run_test262.py sets): promises that a THROWING JOB rejected while
    /// no handler was attached, in rejection order. GC ROOTS: a `.then`
    /// dependent is unreachable once its reaction has run, and that is exactly
    /// the rejection being reported. `report_unhandled_errors` names the ones
    /// still unhandled at exit. Never pushed when reporting is off.
    unhandled_rejections: Vec<u32>,
    /// Set only while `reject_thrown_job` is settling a promise, so `settle`
    /// can tell an exception that escaped a job from an ordinary
    /// `reject(value)`. Test262 scores the first as a lost failure and the
    /// second not at all.
    rejecting_thrown_job: bool,
    /// Marker lines for exceptions that escaped a `setTimeout` callback,
    /// recorded only while reporting is on (the event loop otherwise drops
    /// them, as it has no HostReportErrors hook).
    uncaught_timer_errors: Vec<String>,
    report_unhandled: bool,
    /// HostPromiseRejectionTracker for a host that asked to hear of
    /// unhandled rejections (#77): the `zipp` command, which ends the program
    /// on one as Node does (`fatal_rejections`), or an embedder's
    /// `set_unhandled_rejection_sink` / `set_promise_rejection_hook`. Off,
    /// nothing is recorded.
    pub(crate) track_rejections: bool,
    /// Promises rejected while no handler was attached, since the last
    /// microtask checkpoint, in rejection order (HTML's about-to-be-notified
    /// rejected promises list). GC ROOTS until `rejection_checkpoint` looks
    /// at them; the ones that gained a handler meanwhile are dropped there.
    pending_rejections: Vec<u32>,
    /// Promises reported unhandled to `rejection_hook`, kept for its
    /// "rejectionhandled" call should one gain a handler later (HTML's
    /// outstanding rejected promises weak set). WEAK: a promise nothing
    /// reaches can never gain a handler, so the collector drops it.
    pub(crate) notified_rejections: Vec<u32>,
    /// The embedder's `set_unhandled_rejection_sink`: called with the reason's
    /// message for each rejection still unhandled at a checkpoint.
    pub(crate) rejection_sink: Option<Box<dyn FnMut(&str)>>,
    /// The embedder's `set_promise_rejection_hook` function, called as
    /// `hook("unhandledrejection" | "rejectionhandled", promise, reason)`.
    /// A GC root.
    pub(crate) rejection_hook: Option<Value>,
    /// End the event loop on the first rejection still unhandled at a
    /// checkpoint, which becomes the program's error (Node's default
    /// `--unhandled-rejections=throw`). Set for the `zipp` command; never
    /// with the Test262 report, which scores such rejections itself.
    fatal_rejections: bool,
    /// `uncaught_timer_throw` holds such a rejection's reason, not a throw.
    uncaught_in_promise: bool,
    /// The `.raw` array of a tagged-template strings object, keyed by the cooked
    /// array's heap index. Arrays don't carry named properties here, so a
    /// template object's `raw` lives in this side table (read by `get_prop`).
    template_raws: rustc_hash::FxHashMap<u32, Value>,
    /// GetTemplateObject memoization: the canonical frozen tagged-template object
    /// per source call site, keyed by (function id, per-function site index). The
    /// cached objects are permanent GC roots (they live as long as the realm).
    template_cache: rustc_hash::FxHashMap<u64, Value>,
    /// `(JIT ic site, receiver shape) -> slot`, for the JIT's named-property
    /// Get/Set MISS paths.
    ///
    /// The JIT's cache ways are keyed on receiver IDENTITY, so a site reading one
    /// property from many objects of the SAME shape thrashes all eight ways and
    /// misses every time — measured as a cliff at exactly 9 receivers, flat and
    /// 100% miss thereafter. Every one of those misses then re-ran `map.pos(key)`,
    /// a string scan, to rediscover a slot the shape already determines.
    ///
    /// Sound for the same reason the interpreter's shape guard is: a named
    /// property's key is a compile-time constant (`string_constants[name]`),
    /// and a shape fixes the whole key -> slot mapping. Both helpers still
    /// revalidate live bounds, key and descriptor before reading/writing.
    /// Bounded because shapes and sites are bounded; pure memo entries may be
    /// dropped freely.
    #[cfg(jit_native)]
    jit_shape_slot: rustc_hash::FxHashMap<(u32, u32), u32>,
    /// (site, receiver shape) pairs whose property miss resolved to an
    /// accessor while the site's ways thrashed: the next miss there takes
    /// `PROP_VIA_IC` straight away. A hint only (that route serves every
    /// property); bounded like `jit_shape_slot`.
    #[cfg(jit_native)]
    jit_acc_route: rustc_hash::FxHashSet<(u32, u32)>,
    /// The sites `jit_shape_slot` holds an entry for, kept with it (neither
    /// ever drops one): the direct-miss gate's proof set.
    #[cfg(jit_native)]
    jit_shape_slot_sites: rustc_hash::FxHashSet<u32>,
    /// The last property append each JIT `SetProp` site proved, by IC site
    /// index (`helpers_misc::AddWay`): a constructor's `this.x = v` adds a
    /// key to a new object every time, which no identity or shape way can
    /// serve, and the miss path re-walked the prototype chain and refilled
    /// every cache for each one. Pure memo: every hit rechecks it live.
    #[cfg(jit_native)]
    jit_add_ways: Vec<AddWay>,
    /// Direct-mapped polymorphic property-append memo keyed by
    /// `(before_shape, class_or_proto, key_id)`: serves polymorphic DOM/AST
    /// constructors (`Node`, `Element`, `HTMLElement`) whose `this.x = v`
    /// sites see dozens of subclasses without thrashing 1-way `jit_add_ways`.
    #[cfg(jit_native)]
    jit_add_memo: Vec<AddMemoEntry>,
    /// Raw pointer mirror of `jit_add_memo` for zero-FFI inline transitions in
    /// `emit_mega_set_prop_stub` (0 until `jit_add_memo` is lazily allocated).
    #[cfg(jit_native)]
    pub(crate) jit_add_memo_raw: usize,
    /// Polymorphic `(shape, slot)` observations harvested from Tier O cold
    /// `<stub:mega_prop>` hits, keyed by `(target_func_id, target_ip)` so both
    /// top-level and inlined `GetPropShape` / `InlineMegaGetProp` sites can
    /// self-upgrade to `Op::GetPropPoly` on replan.
    #[cfg(jit_native)]
    opt_poly_obs: rustc_hash::FxHashMap<(u32, u32), Vec<(u32, u32)>>,
    /// Number of poly-shape replans performed per Tier O caller `func_id` (capped at 2).
    #[cfg(jit_native)]
    opt_poly_replans: rustc_hash::FxHashMap<u32, u32>,
    /// Callers that observed at least one new `(shape, slot)` during their current
    /// poly-harvest budget window and should replan once their budget hits 0.
    #[cfg(jit_native)]
    opt_poly_harvest_gained: rustc_hash::FxHashSet<u32>,
    /// Per-`func_id` countdown budget checked inline on Tier O cold `<stub:mega_prop>`
    /// hits (`0` = skip harvest; `> 0` = call `jit_opt_poly_harvest`).
    #[cfg(jit_native)]
    opt_harvest_budget: Vec<u32>,
    /// Raw pointer mirror of `opt_harvest_budget` (`0` until first Tier O compile).
    #[cfg(jit_native)]
    pub(crate) opt_harvest_budget_raw: usize,
    /// Direct-mapped Symbol-keyed class-instance property-append memo for
    /// `jit_set_index` and interpreter `set_index` (`this[NEXT] = ...` in LinkeDOM).
    sym_add_memo: Vec<SymAddMemoEntry>,
    /// A class instance's named stores that its class chain answers (a
    /// setter, a method to shadow): `helpers_misc::class_set_memo_hit` and
    /// the shared store stub's setter probe (`emit_mega_set_prop_stub`).
    /// Empty until the first such store.
    #[cfg(jit_native)]
    class_set_memo: Vec<ClassSetMemo>,
    /// Elements of short Arrays a callback was called for while it had no
    /// register entry, by its function's low bits (`Vm::cb_kernel_ok`).
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    short_cb_warm: Box<[u16; 256]>,
    /// The getter a read is to call (`helpers_misc::jit_get_prop_miss_acc`),
    /// read by the compiled code that asked, before anything else runs.
    #[cfg(jit_native)]
    pub(crate) jit_accessor_bits: u64,
    /// `class_set_memo`'s address, 0 while it is empty.
    #[cfg(jit_native)]
    pub(crate) class_set_memo_raw: u64,
    /// The shapes the keys of `FinalizeObjectKeyed` sites made
    /// (`helpers_misc::KeyedLiterals`); none until the first such literal.
    /// Pure memo: every hit compares the keys it is given with the shape's
    /// own.
    keyed_literals: Option<Box<helpers_misc::KeyedLiterals>>,
    /// The shape plans compiled code names by address for a
    /// `FinalizeObjectKeyed` site whose keys are constants
    /// (`Vm::keyed_literal_plans`), by shape: each boxed once and kept for
    /// the VM's life, since `shape_key_plans` may move its own.
    #[cfg(jit_native)]
    keyed_literal_pins: rustc_hash::FxHashMap<u32, Box<crate::bytecode::StaticKeyPlan>>,
    /// Raw pointer mirror of `sym_add_memo` for zero-FFI inline Symbol appends
    /// in `emit_keyed_memo_set_stub` (0 until `sym_add_memo` is allocated).
    #[cfg(jit_native)]
    pub(crate) sym_add_memo_raw: usize,
    /// The proofs of Tier O's fused constructor stores (`Op::AddRun`), in
    /// sets of two by site, shape and class (`helpers_misc::AddRunEntry`,
    /// `jit_add_run_prove`). Empty until the first proof is asked for.
    #[cfg(jit_native)]
    add_run_memo: Vec<helpers_misc::AddRunEntry>,
    /// The address of `add_run_memo`'s first entry (0 while it is empty).
    #[cfg(jit_native)]
    pub(crate) add_run_memo_raw: usize,
    /// 64-entry direct-mapped cache for `resolve_ctor_chain_cached`: resolves
    /// ctor-less derived class chains + `ctor_fn` + `(fid, closure)` in O(1),
    /// guarded by `versions[start_ci]` and `heap.chain_epoch`.
    #[cfg(jit_native)]
    derived_ctor_chain_cache: [engine::DerivedCtorChainEntry; engine::DERIVED_CTOR_CHAIN_SLOTS],
    /// Direct-mapped cache for `native_cb_entry`: skips repeated `proto_has_handler_ops`
    /// scans and `Jit::compiled`/`cross_entry` map lookups on hot array HOF callbacks.
    #[cfg(jit_native)]
    native_cb_cache: [misc_methods::NativeCbCacheEntry; misc_methods::NATIVE_CB_CACHE_SLOTS],
    /// The class method each JIT `GetProp` site last read off a class
    /// instance, by IC site index (`helpers_misc::ClassRead`): no way of the
    /// emitted probe serves a key that lives on the class, so every read
    /// came to the miss helper. Pure memo: every hit rechecks it live.
    #[cfg(jit_native)]
    jit_class_reads: Vec<ClassRead>,
    /// The own data slot an inlined leaf body's `GetProp` last read, by its
    /// `(callee fid, name)` key, direct-mapped (`helpers_misc::LeafRead`).
    /// Pure memo: every hit rechecks the receiver's shape live.
    #[cfg(jit_native)]
    jit_leaf_reads: Box<[LeafRead]>,
    /// The class method each compiled class-method `CallMethod` site last
    /// resolved, direct-mapped by site (`helpers_misc::MethodMemo`). Pure
    /// memo: every hit rechecks the cache way's guards live.
    #[cfg(jit_native)]
    jit_method_memo: Box<[MethodMemo]>,
    /// The async or generator method each compiled `CallMethod` site last
    /// called, as `jit_method_memo`, with `class` `u32::MAX` for an own data
    /// property and `ver` its slot (`Vm::jit_suspending_method`).
    #[cfg(jit_native)]
    jit_suspending_memo: Box<[MethodMemo]>,
    /// One byte per class declaration a compiled private-field lane baked a
    /// brand of (`codegen::PrivLane::flag`), at an address that never moves:
    /// 1 while that declaration has been evaluated once, cleared by the
    /// second evaluation (`MakeClass`) before any of its code runs, since
    /// from then on the same compiled method can run under another brand.
    #[cfg(jit_native)]
    pub(crate) jit_private_class_flags: rustc_hash::FxHashMap<u32, Box<u8>>,
    /// Per constructor body: whether it only stores its arguments and
    /// constants into `this`, and the proof of the last receiver a compiled
    /// `new` answered that way (`engine::ctor_store`).
    #[cfg(jit_native)]
    ctor_stores: rustc_hash::FxHashMap<u32, engine::ctor_store::CtorStore>,
    /// The constructions Tier O may build in line, by callee bits.
    #[cfg(jit_native)]
    ctor_inlines: rustc_hash::FxHashMap<u64, engine::ctor_inline::CtorInlineMemo>,
    /// The static members of classes compiled code names (`Vm::plan_statics`).
    #[cfg(jit_native)]
    static_uses: engine::statics::StaticUses,
    /// The constructor `ctor_store_new` served last: its fid, stores and
    /// proof (a copy of its `ctor_stores` entry, rechecked at every use).
    #[cfg(jit_native)]
    ctor_store_last: engine::ctor_store::CtorStoreLast,
    /// Per function: 0 not yet scanned, 1 its body cannot observe its frame's
    /// `new.target` (so a compiled `new` may run it frame-free), 2 it can
    /// (`Vm::ctor_body_framefree`).
    #[cfg(jit_native)]
    ctor_framefree: Vec<u8>,
    /// Per derived constructor function: 0 not yet scanned, 1 frame-free with
    /// `this_tdz` skipped (linear/unbypassable `SuperCtor` before any
    /// `ThisCheck`), 2 frame-free with `this_tdz` tracked, 3 must run framed.
    #[cfg(jit_native)]
    ctor_derived_ff: Vec<u8>,
    /// Stack of active frame-free derived constructor activations, rooted in
    /// `mark_roots` and accessed via `derived_ctor_stack_raw` by `<stub:super_ctor>`.
    #[cfg(jit_native)]
    pub(crate) derived_ctor_stack: Box<DerivedCtorStack>,
    #[cfg(jit_native)]
    pub(crate) derived_ctor_stack_raw: u64,
    /// Each shape's key list as a shared plan, by shape id, for the objects
    /// the JIT's add ways and the interpreter's cached adds append to
    /// (`helpers_misc::shape_key_plan`): built once an add reaches the
    /// shape, `None` where the list is too long.
    shape_key_plans: helpers_misc::ShapePlans,
    /// Prototype objects known to contribute NOTHING to a `for-in`: no own key
    /// is enumerable, and none can shadow a farther level because the walk ends
    /// there. Keyed by heap index, valued by the heap version the answer was
    /// computed at, so any structural change to the object invalidates it.
    ///
    /// This exists for one shape, which is almost every shape:
    /// `obj -> %Object.prototype% -> null`. `%Object.prototype%` carries a dozen
    /// own methods, all non-enumerable, and the walk re-derived that on EVERY
    /// `for-in` — running `spec_key_order` over its whole key list and testing
    /// each key. Measured, `for (k in o)` on a one-key object cost 185ns against
    /// node's 3.
    for_in_barren: rustc_hash::FxHashMap<u32, u32>,
    /// Prototype levels a `for-in` has found to contribute no key, keyed as
    /// `for_in_barren` is, without its requirement that the level end the
    /// chain: `%Array.prototype%`, below which an Array's own keys are the
    /// whole list when `%Object.prototype%` is barren too.
    for_in_silent: rustc_hash::FxHashMap<u32, u32>,
    /// Lazy %RegExpStringIterator% state, keyed by the iterator's heap index —
    /// see [`proxy_regexp::RegexpIterRec`] for the record's fields.
    // W11 (B124): FxHashMap — the fused matchAll step probes this map once
    // per step (600k/run on regex-log-scan); SipHash was ~17ns of that probe.
    regexp_string_iters: crate::slot_table::YoungTrackMap<u32, proxy_regexp::RegexpIterRec>,
    /// Drained matchAll scans for live `ITFB_FUSED` iterators, keyed by the
    /// same iterator heap index as (and pruned alongside) the
    /// `regexp_string_iters` record — see [`proxy_regexp::MatchBatch`].
    /// Integers only: GC never traces it (the paired record roots the
    /// matcher and subject).
    matchall_batches: crate::slot_table::YoungTrackMap<u32, proxy_regexp::MatchBatch>,
    /// Allocation scratch for the batch's per-step publish (the capture Vec a
    /// `regress::Match` owns) and per-drain triple storage: taken empty,
    /// returned cleared, so the steady state re-mallocs neither. Plain ranges
    /// and integers — never traced, never pruned.
    matchall_caps_scratch: Vec<Option<std::ops::Range<usize>>>,
    matchall_flat_scratch: Vec<u32>,
    /// The UTF-16 code units of the last non-ASCII RegExp exec subject, so a
    /// global exec/match/split/replace loop over one string encodes it once
    /// instead of once per exec (see [`proxy_regexp::RegexSubjectUnits`]).
    /// Integers only: never traced; a major GC drops it with its subject.
    regex_subject_units: Option<proxy_regexp::RegexSubjectUnits>,
    /// The ASCII stretch the last exec over a non-ASCII subject ran in (see
    /// [`proxy_regexp::RegexAsciiStretch`]). Positions only: never traced,
    /// and keyed by the slot version as the buffer above is.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    regex_ascii_stretch: proxy_regexp::RegexAsciiStretch,
    /// The profile's regex pattern, array join, JSON nesting and BigInt caps
    /// for this VM (`ScriptState::set_sandbox_caps`).
    #[cfg(feature = "safe-sandbox")]
    pub(crate) sandbox_caps: host_api::SandboxCaps,
    /// Native bytes owned by completed RegExp matches that an outer operation
    /// retains while guest code can re-enter the VM (notably functional
    /// replacement callbacks). `heap_bytes()` cannot see those Rust-local
    /// `Vec`s, so every nested bounded search subtracts this process-wide-for-
    /// the-VM reservation from both its fixed regex allowance and finite heap
    /// headroom. An `Arc` lets the scoped guard release without borrowing the
    /// VM across the callback.
    #[cfg(feature = "safe-sandbox")]
    regex_transient_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Single pending result for the exact MEM-only non-global exec region.
    /// No native/user-code re-entry is permitted while populated; every
    /// region exit first materializes it into its skipped global binding.
    #[cfg(jit_native)]
    regexp_scalar_exec_pending: Option<proxy_regexp::RegexpScalarExecPending>,
    /// Allocation-free span cache for Tier O escape-free `re.exec(s)` results:
    /// holds raw byte spans `(start, end)` for groups `0..=8` plus the subject
    /// and regex handles so `.length`, `+m[k]`, `.index`, and `.groups` reads
    /// avoid heap allocations, while cold bails materialize the exact Array.
    #[cfg(jit_native)]
    pub(crate) exec_spans: ExecSpansCache,
    /// RegExp legacy statics backing `RegExp.input`/`$_`/`lastMatch`/`$&`/
    /// `lastParen`/`$+`/`leftContext`/`$``/`rightContext`/`$'`/`$1`–`$9`, laid
    /// out as [input, lastMatch, lastParen, leftContext, rightContext, $1..$9]
    /// (14 slots). Refreshed by every successful RegExpBuiltinExec; empty until
    /// the first match (the accessors then yield their empty-string defaults).
    regexp_last: Vec<Value>,
    /// Native iterator steps taken so far, for the heap-ceiling re-check
    /// inside long drains (`iterhelpers::note_iterator_drain_step`). Wraps.
    pub(crate) iterator_drain_steps: u32,
    /// The eight `typeof` result strings, interned once in `setup_globals` (so
    /// below `gc_floor` and pinned for the VM's lifetime). Indexed by position in
    /// [`crate::bytecode::TYPEOF_NAMES`]. `UNDEFINED` before setup runs, which
    /// `typeof_value` treats as "not ready" and falls back to allocating.
    ///
    /// Before this, every unfused `typeof` allocated a fresh string and the
    /// `t === "number"` that follows content-compared it: 65ns per evaluation
    /// against the fused `TypeOfIs` form's 4ns.
    typeof_strs: [Value; 8],
    /// Deferred form of `regexp_last`'s slots 2..=13 after a successful match on a
    /// flat-ASCII subject: the twelve of them are all slices of that one subject,
    /// and materialising them cost ~8.7% of `regex-log-scan` for values almost no
    /// program reads (see `regexp_exec_impl` and `regexp_last_materialise`).
    /// `Some` means slots 2..=13 of `regexp_last` hold placeholders and the getter
    /// must materialise first. Cleared by the eager (non-ASCII) path.
    regexp_last_lazy: Option<RegexpLastLazy>,
    /// Native re-entry depth of `run_loop`: calls INSIDE one interpreter
    /// invocation stay flat (frame push + re-loop), but every NESTED entry — a
    /// builtin callback's `call_value`, a generator/async resume, a direct
    /// eval, a JIT bail-out — is a real Rust frame on the OS stack. Runaway
    /// recursion THROUGH those re-entries (a generator body re-entering its
    /// driver) would overflow the native stack long before MAX_FRAMES, so the
    /// nesting is capped (see MAX_RUN_LOOP_DEPTH) and surfaces as a catchable
    /// RangeError instead.
    run_loop_depth: u32,
    /// The lowest stack address a nested re-entry may start from: below it
    /// `run_loop` (and every other native re-entry and recursion edge) throws
    /// the same RangeError as the depth caps. Taken from the stack the host
    /// declared on the thread that made this VM
    /// ([`set_native_stack_bytes`]); 0 when none was declared, so only the
    /// depth caps apply. The caps alone assumed a level's native frames fit
    /// `stack / cap` bytes, which a target or compiler with larger frames
    /// does not promise.
    stack_floor: usize,
    /// Active Rust recursion edges through guest-controlled Proxy/prototype
    /// meta-operations. Unlike `run_loop_depth`, this covers transparent native
    /// forwarding that never re-enters the bytecode loop.
    native_recursion_depth: u32,
    /// Builtins entered from builtins and still running, and how many may be
    /// (see [`MAX_BUILTIN_CALL_DEPTH`]).
    builtin_call_depth: u32,
    builtin_call_cap: u32,
    /// Consecutive `try_tail_reuse` activations since the last frame pop.
    /// Tail reuse grows neither `frames` nor the native stack, so runaway
    /// tail recursion is invisible to both depth guards — this streak counter
    /// is its budget (see MAX_TAIL_REUSE_STREAK). Reset by `pop_frame_with`;
    /// any terminating tail loop pops eventually and starts fresh.
    tail_reuse_streak: u32,
    /// Heap indices currently being stringified by Array join/toString/
    /// toLocaleString. A recursive encounter contributes an empty element;
    /// the bounded stack also prevents acyclic guest graphs from consuming the
    /// native/WASM stack inside one VM instruction.
    array_stringify_active: Vec<u32>,
    /// RegExp heap idx → EXACT WTF-8 bytes of its [[OriginalSource]], present
    /// ONLY when the pattern holds lone surrogates (the struct's `source:
    /// String` field is the LOSSY view — U+FFFD per surrogate). The `source`
    /// getter / `toString` / re-compile paths check this first so a
    /// lone-surrogate pattern round-trips exactly. Holds no `Value`s (pure
    /// bytes, idx-keyed): GC only needs the sweep-time retain in gc.rs.
    regexp_exact_source: crate::slot_table::YoungTrackMap<u32, Vec<u8>>,
    /// Compiled-pattern cache, keyed by (source text, regress flags, byteopt):
    /// `RegExp.prototype[@@matchAll]` / `@@split` CONSTRUCT a species clone of
    /// the regex per call (per spec), which would re-parse + re-compile the
    /// same pattern on every iteration of a hot loop. The compiled program is
    /// immutable, so identical (source, flags) share one `Arc`.
    /// Lone-surrogate patterns (exact-bytes side channel) bypass the cache.
    /// Holds no `Value`s; cleared wholesale when it exceeds a small cap.
    regex_compile_cache:
        rustc_hash::FxHashMap<(String, String, bool), std::sync::Arc<regress::Regex>>,
    /// Direct-mapped 256-slot cache of `(source, flags) -> Arc<RegExpCore>` for
    /// zero-allocation `new RegExp(pattern, flags)` hits (sharing the compiled
    /// program, `source`/`flags` `Arc<str>`, and lazy ASCII twin / pure-literal
    /// searcher across repeated constructions). Lazy-allocated on first use.
    regex_core_cache: Vec<Option<std::sync::Arc<crate::heap::RegExpCore>>>,
    /// Reusable mark-worklist buffer shared across `gc_minor` and `gc_major`
    /// so collections avoid allocating and freeing a 4 KiB stack per cycle.
    gc_mark_stack: Vec<u32>,
    /// A minor collection's table of ephemeron edges waiting for their key,
    /// empty between collections and kept for its room (`gc_minor`).
    gc_ephemerons: gc::PendingEphemerons,
    /// A regex literal's site (`func_id << 32 | ip` of its `NewRegExp`) and
    /// what each evaluation's new object shares (`Vm::new_regexp_literal`).
    pub(crate) regexp_literal_sites: rustc_hash::FxHashMap<u64, RegExpLiteralSite>,
    /// The core a `/re/.test(x)` literal's `RegExpLitProbe`/`RegExpLitTest`
    /// share, by function and the pattern's and flags' constant indices
    /// (`Vm::regexp_literal_entry`); `None` for one never served that way.
    pub(crate) regexp_literal_cores: rustc_hash::FxHashMap<
        (u32, u32, u32),
        Option<std::sync::Arc<crate::heap::RegExpCore>>,
    >,
    /// The hidden RegExp a literal's fused `test` runs on instead of the
    /// object it would have made (`Vm::regexp_literal_test`); 0 until first
    /// used. A GC root, never visible to a program.
    pub(crate) regexp_vehicle: u32,
    /// Direct-mapped 256-slot cache of hidden main-realm `HeapObj::RegExp`
    /// vehicles for elided single-use inline regex literals in Tier O
    /// (`Vm::regexp_lit_cached_vehicle`); empty until first used.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    pub(crate) regexp_lit_cache: Vec<RegExpLitCacheSlot>,
    /// The plain JSON walk's per-shape key decisions (`mathjson::JsonShapes`),
    /// kept across `JSON.stringify` calls: a shape id is never reissued.
    pub(crate) json_shapes: mathjson::JsonShapes,
    /// `JSON.parse`'s key plans: for an object's member names in order (each
    /// followed by a 0 byte, which no escape-free member name holds), the
    /// plan its objects share and their shape (`mathjson::JsonKeyPlans`).
    pub(crate) json_key_plans: mathjson::JsonKeyPlans,
    /// Where in its text the running `JSON.parse` next looks at the heap
    /// ceiling; `usize::MAX` without a recorder.
    json_poll_at: usize,
    /// Short-subject ASCII execs each RegExp without a byte-optimized twin
    /// has run on its base program (`ensure_regexp_ascii_twin_deferred`),
    /// keyed by heap index; an entry leaves when its twin is built. A reused
    /// index only moves when a twin gets built. Holds no `Value`s; cleared
    /// wholesale at a small cap.
    regex_twin_defer: rustc_hash::FxHashMap<u32, u32>,
    /// Emptied `Frame::handlers` buffers for the next frame's first `try`
    /// push (see `handler_pool`). Holds no `Value`s.
    handler_pool: Vec<Vec<Handler>>,
    /// Empty async/generator windows and cumulative retained space through
    /// each entry. Popping restores the previous space count in O(1).
    activation_regs_pool: Vec<(Vec<Value>, usize)>,
    /// Handler pushes a frame-free Tier C activation's lazy bracket deferred
    /// on its way out (`jit_lazy_push`), keyed by the activation's window
    /// base, for the frame its bail or throw materializes
    /// (`Vm::adopt_lazy_handlers`). Empty except between such an exit and its
    /// finish. Holds no `Value`s.
    #[cfg(jit_native)]
    pub(crate) lazy_handlers: Vec<(usize, Handler)>,
    /// Reusable pointer/size pairs for deduplicating shared compiled RegExp
    /// programs during the periodic resident-memory audit. Regex literals,
    /// species clones, the compile cache, and inline ASCII twins can all hold
    /// the same `Arc`; charging it once per reference would reject harmless
    /// clones while still failing to describe actual resident memory.
    regex_program_audit_scratch: std::cell::RefCell<Vec<RegexAuditEntry>>,
    /// Lazy SameValueZero hash index over a Map/Set/WeakMap/WeakSet's backing
    /// Vec, keyed by the collection's heap index (see vm/collections.rs). An
    /// ABSENT entry means linear-scan behavior (always correct); an entry is
    /// built once a collection crosses the size threshold and maintained by
    /// the coll_* helpers every mutation routes through. Holds NO `Value`s
    /// (u32 hash tags -> u32 slot positions): GC only needs the sweep-time
    /// hygiene retain in gc.rs.
    collection_index: crate::slot_table::SlotTable<collections::CollIndex>,
    /// The entry numbers of each Map and Set that has been compacted, by heap
    /// index: what a walk of one keeps instead of a slot (`vm/coll_compact.rs`).
    /// Holds no `Value`s; swept like `collection_index`.
    coll_numbers: crate::slot_table::SlotTable<coll_compact::CollNumbers>,
    /// The array [`Vm::iter_pair`] fills anew for each step. Not a root: a
    /// collection forgets it first (`Vm::gc`).
    iter_pair: coll_compact::IterPair,
    /// The `next` of the built-in Array, Map and Set iterators.
    iter_next_bits: [u64; 3],
    /// Monotone counter minting a fresh private brand per class evaluation (1 = first;
    /// 0 = unbranded).
    next_private_brand: u64,
    /// A class method/getter/setter VALUE (and the class VALUE itself, for ctor /
    /// field-init / static blocks) heap index → the ORDERED lexical private-brand
    /// CHAIN of its class body: own brand first, then each lexically ENCLOSING
    /// class's brand. A private access threaded with lexical DEPTH d checks the
    /// receiver against `chain[d]` — the SPECIFIC declaring class's brand. Pruned by GC.
    method_brand: crate::slot_table::SlotTable<Vec<u64>>,
    /// Lazily-cached per-`func_id` flag indicating whether a closure of that
    /// function can ever observe `method_brand` (0 = unknown, 1 = no, 2 = yes).
    /// Lets `inherit_private_brands` skip cloning a `Vec<u64>` and inserting into
    /// `method_brand` for pure leaf/callback closures created inside class methods.
    func_needs_brands: Vec<u8>,
    /// The class a kept constructor or field-thunk callable (`class_body_fn`)
    /// belongs to, for a class with a brand chain: what `running_class_value`
    /// finds through `method_brand` and `brand_owner`, in one load. Pruned
    /// when either the callable or the class dies.
    pub(crate) ctor_owner: crate::slot_table::SlotTable<u32>,
    /// Private names (as `helpers_numeric::private_key` spells them) declared by the class owning each brand.
    /// Lets a private access resolve "#x" to the innermost brand in the lexical
    /// chain whose class actually declares it (precise + shadow-aware) instead of
    /// accepting ANY chain brand. A name absent here falls back to the lenient
    /// any-brand check. Keyed by brand; pruned by GC to brands still referenced.
    brand_private_names: rustc_hash::FxHashMap<u64, Vec<(String, u8)>>,
    /// The key an ordinary object's own map holds a private element under
    /// (`values::brand_in_map`), by brand and name id; made by its first add.
    priv_keys: rustc_hash::FxHashMap<(u64, u32), std::rc::Rc<str>>,
    /// How many classes with private names keep them in their instances'
    /// maps. Each has layouts of its own, which are never freed.
    priv_map_brands: u32,
    /// The private-name sites whose caches hold layouts and the field each
    /// names (its brand and name id), by the class that declares the name
    /// (`Vm::ic_private_shape_fill`).
    priv_sites: rustc_hash::FxHashMap<u32, rustc_hash::FxHashMap<(u32, u32), (u64, u32)>>,
    /// The brands a function with such a site runs under, innermost first, as
    /// one of its callees had them: which class declares a name there.
    priv_chains: rustc_hash::FxHashMap<u32, Box<[u64]>>,
    /// The private-name sites that met an object no layout way can stand for:
    /// one without a layout, one that has not the member, one layout too
    /// many. Compiled code leaves where its ways miss, which teaches any
    /// other site the layout it left for; these go to their helper.
    priv_unfit: rustc_hash::FxHashSet<(u32, u32)>,
    /// `brand_private_names.len()` after its last prune: a minor prunes it
    /// again only once it has doubled since (`gc.rs`).
    brand_names_pruned_len: usize,
    /// Brand -> heap index of the class VALUE that minted it (the DECLARING
    /// class), so a private access resolves members from the declaring class
    /// rather than the receiver's chain (kind-aware: shadowed/missing
    /// getter/setter errors). NOT a GC root: pruned when the class dies (no
    /// live accessor can then need it).
    brand_owner: crate::slot_table::YoungTrackMap<u64, u32>,
    /// Remembered answers of `resolve_private_in`, keyed by the innermost
    /// brand of the accessing chain and the private name's id (see
    /// `Vm::resolve_private_memo`). Lazily allocated on first private-member
    /// resolution so programs without `#private` fields skip the 32 KiB init.
    private_memo: Vec<values::PrivateMemo>,
    /// Bumped whenever the collector drops a `brand_owner` entry (a class
    /// with private names died), as it clears `private_memo`: the private
    /// method ways (`IcEntry::PrivateMethod`) filled before hold methods such
    /// a class kept alive, and miss from then on.
    private_epoch: u32,
    /// Lazily-created `.prototype` object for a function/class value, keyed by the
    /// callable's heap index. `Fn.prototype` / `Class.prototype` must return a
    /// stable object (identity: `C.prototype === C.prototype`), so it is built on
    /// first access and cached here. For a class it carries the own methods +
    /// `constructor`; for a plain function just `constructor`.
    prototypes: crate::slot_table::SlotTable<u32>,
    /// Reverse of `prototypes` for CLASS values only: materialized prototype
    /// object → its class. Consulted (behind `ObjMap::class_proto`) when such a
    /// prototype is mutated; an entry is trusted only while `prototypes` still
    /// pairs the two. Pruned with the other slot-keyed tables.
    class_proto_owner: crate::slot_table::YoungTrackMap<u32, u32>,
    /// Plain objects (typically TypeScript/JS enum tables like `State`) whose
    /// constant integer properties were baked into a Tier-C switch jump table.
    /// Marked with `ObjMap::class_proto` + `pin_mirror_dict` so every mutation
    /// goes through `note_class_proto_mutation`, which steps `Heap::versions[idx]`
    /// to invalidate the switch guard immediately.
    #[cfg(jit_native)]
    const_watched_objs: crate::slot_table::YoungTrackSet,
    /// Objects that were previously in `const_watched_objs` and later mutated;
    /// excluded from future `build_const_prop_plan` auto-watching.
    #[cfg(jit_native)]
    const_watched_invalidated: crate::slot_table::YoungTrackSet,
    /// Cached static purity proofs for 1-arg pure closure factories (`fid -> info`),
    /// cleared on every major GC so no global/prototype state or heap slot pins permanently.
    #[cfg(jit_native)]
    pub(crate) pure_factory_info: rustc_hash::FxHashMap<u32, Option<PureFactoryInfo>>,
    /// Bounded (16-entry) content-keyed memo cache for non-escaping call-only
    /// 1-arg pure closure-factory calls (`29A`), rooted across minor GC and
    /// cleared on every major GC.
    #[cfg(jit_native)]
    pub(crate) pure_factory_memo: Vec<PureFactoryEntry>,
    /// A built-in constructor object's `name` as created ([[InitialName]]),
    /// captured just before the first redefinition or deletion of its own
    /// `name` so `Function.prototype.toString` keeps rendering a well-formed
    /// NativeFunction. Pruned with the other slot-keyed tables.
    ctor_initial_name: crate::slot_table::YoungTrackMap<u32, String>,
    /// Explicit `[[Prototype]]` recorded for an `Object.create(proto)` object,
    /// keyed by the new object's heap index (read by `Object.getPrototypeOf`).
    proto_of: crate::slot_table::ProtoTable,
    /// The lite loop's tables (`vm/lite.rs`).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    lite: lite::LiteState<'p>,
    /// Per-function-id LEARNED own-property count of the instances a user
    /// constructor produces, used to pre-size the next instance's `ObjMap`.
    ///
    /// An object literal gets its size from `NewObject { hint }` or its
    /// compiler-prepared `NewPlannedObject` key count; a constructor has no
    /// equivalent, so `new P(a, b)` started from an EMPTY map and every
    /// `this.x = v` paid an allocation-or-regrow of all three parallel vectors.
    /// Measured, that made a two-field constructor 71ns/field against the same
    /// two fields in a literal at 28ns/field.
    ///
    /// Learned rather than computed from the bytecode because the property count
    /// is a runtime fact — conditional assignments, a loop over a config object,
    /// a superclass — and getting it slightly wrong costs only capacity. It is a
    /// pure allocation hint: it never changes which properties exist, so a stale
    /// or absent entry is always correct.
    ctor_field_hint: Vec<u16>,
    /// Own properties set on a function value (`fn.x = y`, e.g. `assert.sameValue`),
    /// keyed by the callable's heap index. Functions can't carry an inline ObjMap,
    /// so their (rare) own props live here.
    fn_props: crate::slot_table::PropsTable,
    /// The own-property state of every exotic object that has nowhere inline to
    /// put it, keyed by its heap index: an Array's named props (`arr.foo = 1`,
    /// and a regex match-result's `index`/`input`/`groups`), a Map/Set/Date/
    /// RegExp/Intl instance's assigned props, and the per-object
    /// extensible/sealed/frozen markers. `HeapObj::Array` is a dense `Vec<Value>`
    /// with no inline property map, so this mirrors `fn_props` for callables.
    ///
    /// NOT only named keys, despite the name: a SPARSE element past the dense
    /// prefix and a `defineProperty`'d index override both live here under the
    /// canonical decimal key, and `length` can too. That is why the dense-array
    /// fast paths cannot use mere presence as their disqualifier — they have to
    /// ask whether any key here actually names an element.
    ///
    /// Keyed by heap slot, so it is a [`crate::slot_table::SlotTable`] rather than
    /// a hash map: `exec`/`matchAll` park `index`/`input`/`groups` here, which on
    /// `regex-log-scan` inflates the table to hundreds of thousands of entries
    /// inside one phase. Ablating those four properties is −14.9% of that row and
    /// **79% of it survives when only the table insert is removed** — the cost was
    /// the container, not the properties. See the `slot_table` module note.
    arr_props: crate::slot_table::PropsTable,
    /// Compact pristine `RegExpBuiltinExec` result metadata. This is disjoint
    /// from `arr_props`: the first operation that can change descriptors, key
    /// order, or extensibility moves the record there. Its Values are GC roots
    /// while the owning Array is live, just like an `arr_props` entry's values.
    regexp_result_props: crate::slot_table::SlotTable<RegexpResultProps, true>,
    /// Resizable ArrayBuffers: heap idx → maxByteLength. Presence marks a buffer
    /// as resizable (a side table avoids changing the ArrayBuffer heap variant).
    ab_max: crate::slot_table::YoungTrackMap<u32, u32>,
    /// Length-tracking TypedArrays/DataViews (created on a resizable buffer with
    /// no explicit length): heap idx set. Their effective length follows the
    /// buffer's current byte length.
    ta_tracking: crate::slot_table::YoungTrackSet,
    /// Heap indices of async activations (`AsyncState` / `AsyncGenerator`) that
    /// may still be suspended. A suspended activation is referenced only by the
    /// await-reaction it registered — a cycle the program cannot otherwise reach
    /// — so the collector must root it explicitly. It used to find them by
    /// LINEARLY SCANNING THE WHOLE HEAP on every collection, which costs
    /// ~2.8ns per slot in every program, including programs with no async code
    /// at all (measured 1.9% of the benchmark suite, streaming hundreds of MB to
    /// find nothing). Registering the two allocation sites instead makes the
    /// root phase proportional to the number of activations. Stale entries are
    /// pruned in the same pass that roots them, so completion needs no
    /// deregistration at any of the 11 sites that finish an activation.
    async_activations: Vec<u32>,
    /// Length-tracking DataViews (created on a resizable/growable buffer with no
    /// explicit byteLength): heap idx set. Their byteLength follows the buffer's
    /// current size, and byteLength/byteOffset throw (IsViewOutOfBounds) once the
    /// offset exceeds the shrunk buffer.
    dv_tracking: rustc_hash::FxHashSet<u32>,
    /// Callables expose `name`/`length` as synthesized own properties (computed
    /// from the proto, not stored). They're `configurable: true`, so `delete
    /// fn.name` must make them vanish — recorded here as `(heap_idx, 0=name |
    /// 1=length)`. Empty in normal programs; only `delete` on these keys fills it.
    deleted_callable_intrinsics: rustc_hash::FxHashSet<u64>,
    /// Lightweight per-callable `"name"` intrinsic override (`writable: false`,
    /// `enumerable: false`, `configurable: true`) set by `Object.defineProperty(fn,
    /// "name", { value, configurable: true })` (e.g. esbuild's `__name` helper)
    /// without allocating a 112-byte `ObjMap` side table or touching `fn_props`
    /// / `deleted_callable_intrinsics`.
    fn_name_override: crate::slot_table::SlotTable<Value>,
    /// Names of built-in globals (`Number`, `Date`, …) removed via
    /// `delete globalThis.X`. They live in `builtin_globals`/`globals`, not as own
    /// `global_this` entries, so deletion is recorded here and `global_by_name`
    /// gates on it — making get/has-own/descriptor all agree the property is gone.
    /// Empty in normal programs; cleared for a name when it's re-defined.
    deleted_globals: rustc_hash::FxHashSet<String>,
    /// THE GLOBAL-ROUTE EPOCH. Bumped whenever a global slot stops being the thing
    /// compiled code assumes every slot is — "a live, plain, writable data binding
    /// readable and writable as `[r12 + idx*8]`".
    ///
    /// Compiled code checks that assumption ONCE, at compile time
    /// (`globals_ok` in the Tier A/C gate, `region_globals_ok`,
    /// `build_leaf_inline_plan`), and those checks all rest on "once a slot holds a
    /// real value it can never go back". That is false in exactly two ways, and both
    /// were silent wrong answers at default thresholds (B66's first two open items):
    ///
    /// * `delete implicitG` returns the slot to `UNINITIALIZED`. The interpreter's
    ///   `LoadGlobal` throws ReferenceError on the sentinel; the emitted
    ///   `mov rax, [r12 + idx*8]` handed it back as a value, which prints
    ///   `undefined`.
    /// * a REAL own property appears on the global object behind a slot
    ///   (`Object.defineProperty(globalThis, "x", …)`), after which a store must
    ///   route through `[[Set]]` — `global_real_own_route`, which the interpreter
    ///   consults and native code did not.
    ///
    /// `0` — the value for every program that does neither — makes the entry check a
    /// single compare against zero, so the common path pays one `cmp`. See
    /// `Vm::jit_globals_still_routable`.
    global_route_epoch: u32,
    /// `Vm::jit_proto_slots`' last answer.
    #[cfg(jit_native)]
    jit_proto_slots: std::cell::RefCell<Option<std::rc::Rc<crate::codegen::ProtoSlots>>>,
    /// Monotonic epoch bumped whenever any `ArrayBuffer` is detached or a GC
    /// collects (so a non-resizable, non-shared fixed-length `TypedArray`'s
    /// raw data pointer and length cached in `ta_read_cache` remain valid while
    /// this value matches). Never 0 (0 = empty cache slot).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) ab_detach_epoch: u32,
    /// 128-slot direct-mapped cache of fixed-length, non-resizable, non-shared
    /// `TypedArray` backing pointers indexed by [`ta_read_cache_slot`], guarded by
    /// `ab_detach_epoch`. Heap-boxed so `struct Vm` stays compact while neural-net
    /// loops accessing 20+ weight arrays avoid slot collisions.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) ta_read_cache: Box<[TaReadSlot; TA_READ_CACHE_LEN]>,
    /// Stable raw base pointer to [`Self::ta_read_cache`] for zero-FFI JIT probes.
    #[cfg(all(
        jit_native,
        not(any(feature = "meter-only", feature = "safe-sandbox"))
    ))]
    pub(crate) ta_read_cache_raw: u64,
    /// Single-entry cache for the most recent fixed-length DataView window,
    /// guarded by `ab_detach_epoch` and `dv_tracking.is_empty()`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) dv_cache: DvCacheSlot,
    /// The windows compiled DataView accesses read through, by the view's
    /// heap index (`DV_WINDOWS`).
    #[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
    pub(crate) dv_windows: [DvWindow; DV_WINDOWS],
    /// Set when `global_route_epoch` moves: a route changed while the native
    /// code now running was already past its entry check. A callback under a
    /// compiled loop that deletes a global, or puts a getter, a setter or
    /// read-only attributes behind one, left that loop reading and writing
    /// the raw slot for the rest of its run: the entry check had passed. A
    /// compiled global access tests this byte first and, when it is set,
    /// hands the instruction to the interpreter (`codegen::emit_route_guard`).
    /// A native run starts with it clear, its routes just validated, and
    /// gives its caller's back when it ends (`Vm::route_run_begin`).
    jit_route_dirty: u8,
    /// Memo for the (rare) non-zero-epoch entry check: `func_id` → the epoch at
    /// which its direct global accesses were last VALIDATED, and the verdict. Keeps a
    /// hot function that survived a global delete from re-scanning its whole body on
    /// every call. Only ever touched while `global_route_epoch != 0`.
    jit_global_route_ok: Vec<(u32, bool)>,
    /// One u32 GENERATION per global slot, bumped by every NON-BYTECODE Rust
    /// write to `globals` (`Vm::bump_global_gen`). A spliced leaf call whose
    /// callee register provably holds slot g's value guards `global_gens[g]`
    /// (one 32-bit compare) instead of re-checking the callee bits+version per
    /// execution — sound only for slots NO bytecode store can ever hit (see
    /// `bytecode_stored_slots`), which makes the enumerated Rust writers
    /// exhaustive. Reserved with `globals` at boot, grown in lockstep with it
    /// and NEVER reallocated (the JIT bakes element addresses); module
    /// bookkeeping draws from that same preallocated pool.
    global_gens: Vec<u32>,
    /// Global slots ANY bytecode store op targets (StoreGlobal / -Strict /
    /// -Resolved / -Dyn / EvalScopeSet), collected over the main program at
    /// boot and extended by every eval/Function registration. `slot_guard`
    /// keying declines for members — fail-closed: a slot writable by bytecode
    /// could change without a `bump_global_gen`.
    bytecode_stored_slots: rustc_hash::FxHashSet<u32>,
    /// The global slots whose function Tier O bodies have held as a constant
    /// (`Vm::fold_global`), and whether any may still.
    #[cfg(jit_native)]
    folded_globals: rustc_hash::FxHashMap<u32, bool>,
    /// Global-slot indices that `CheckGlobalResolvable` (a strict `name = …` on
    /// a name this program never declares) found UNRESOLVABLE when the reference
    /// was created, i.e. before the RHS evaluated. PutValue's ReferenceError
    /// fires only AFTER the RHS (an RHS throw wins), so the check records here
    /// and the matching `StoreGlobalResolved` raises at store time. Nested
    /// assignments stack (`a = (b = 1)`); a later check that finds the slot
    /// resolvable clears any stale entry a caught RHS throw left behind.
    strict_unresolvable_globals: Vec<u32>,
    /// Heap indices of arrays whose `length` was made non-writable via
    /// `Object.defineProperty(arr, "length", { writable: false })`. An array's
    /// length lives in the dense Vec with no per-array attribute state, so the
    /// (rare) non-writable flag is recorded here — read by the length descriptor,
    /// `arr.length = n`, and the push/pop/shift/unshift mutators.
    ///
    /// A bit a slot (`SlotSet`): every dense-array pin snapshot and compiled
    /// append tests it, and the test is one load. It was a hash set of its
    /// own kind, which each WebAssembly module carried a table for.
    array_length_nonwritable: crate::slot_table::SlotSet,
    /// SPARSE arrays: heap idx → the JS `length` when it EXCEEDS the dense
    /// element count (`new Array(4e9)`, `a[3e9] = v`, `a.length = 2**32-1`).
    /// Sparse elements themselves live in `arr_props` under canonical index
    /// keys (GC-traced there); this table holds no Values — sweep-only. Absent
    /// for every fully-materialized array, so dense behavior is unchanged
    /// (`js_array_len` falls back to `items.len()`). Values are `1..=u32::MAX`
    /// (a JS length is at most 2^32-1) and always exceed the dense length: a
    /// write past `MAX_DENSE_ARRAY_LEN` or more than `MAX_DENSE_GAP` past the
    /// dense end, a `length` past the cap, or a shrink that stays past the
    /// dense prefix inserts one, and the Vec growing to it removes it
    /// (`Vm::array_dense_grew`).
    array_js_len: crate::slot_table::SlotTable<u32>,
    /// The INDEXED-PROTOTYPE PROTECTOR, inverted: `false` means "nothing in a plain
    /// array's prototype chain can supply an integer index", which is the state every
    /// hole/OOB/append/bounded-gap fast path — interpreter and JIT helper alike —
    /// requires before it may answer absence itself.
    ///
    /// Sticky: it is set, never cleared, for the life of the VM. Reconstructing
    /// validity after the mutations that invalidate it is not worth the correctness
    /// risk, and they are rare. Two distinct mutations invalidate it, and BOTH must
    /// go through [`Vm::invalidate_indexed_proto_protector`]:
    ///
    /// 1. an integer-like own property DEFINED on `Array.prototype`/`Object.prototype`
    ///    or, for a string read past its end, `String.prototype`
    ///    (`note_array_proto_index`);
    /// 2. RE-PROTOTYPING one of them — `Object.setPrototypeOf(Array.prototype, x)`
    ///    splices a whole new chain in, and `x` may supply the index now or gain one
    ///    later. B66 left this half open: the protector saw only (1), so a hot
    ///    `a[5]` kept inventing `undefined` where the interpreter answered `"M5"`.
    ///
    /// Every reader must treat `true` as "MAY supply an index" — i.e. as a demand for
    /// the full protocol — never as an assertion that one exists.
    array_proto_has_index: bool,
    /// Heap indices of derived-class instances whose `super(...)` has run during
    /// construction (set by the SuperCtor ops, read+cleared in `construct`). A
    /// derived constructor that returns `undefined` without `super()` having run
    /// throws a ReferenceError. Transient — entries live only across one
    /// in-flight `construct`.
    super_called: crate::slot_table::SlotSet,
    /// Heap indices of derived-class instances whose `this` is still in the
    /// constructor TDZ (between derived-ctor entry and its `super()`
    /// completing). The `ThisCheck` op throws a ReferenceError while the
    /// instance is here. Transient — inserted by `construct`/`run_class_ctor`,
    /// removed on `super()` completion and cleared on every `construct` exit.
    this_tdz: crate::slot_table::SlotSet,
    /// The produced `this` of a completed `super(...)` whose parent ctor
    /// RETURN-OVERRODE the instance, keyed by the pre-allocated instance's heap
    /// index. A derived ctor that then returns `undefined` must yield THIS
    /// value as the construction result (reg 0 was rebound, but the original
    /// instance is what `construct` holds). Read+cleared by `construct` /
    /// `run_class_ctor`; transient like `super_called`.
    super_this: crate::slot_table::SlotTable<Value>,
    /// The `newTarget` of a derived class's construction when it is not the
    /// class itself, keyed by the pre-allocated instance. `Get(newTarget,
    /// "prototype")` belongs to OrdinaryCreateFromConstructor in the base that
    /// creates the object, so it waits here until `super()` reaches that base
    /// (`settle_pending_ctor_proto`); a Proxy parent makes its own object and
    /// drops the entry. Transient like `super_this`.
    pending_ctor_proto: crate::slot_table::SlotTable<Value>,
    /// Private FIELD storage — spec [[PrivateElements]] of kind "field":
    /// instance heap idx -> its `(brand, name id, value)` list, in definition
    /// order. Keyed by the per-evaluation brand so same-named fields of
    /// sibling classes or other evaluations never collide; invisible to
    /// reflection, proxy traps and property enumeration by construction.
    /// Values are GC roots; entries pruned when the instance dies.
    ///
    /// The list also holds the object's private brands, each as
    /// `(brand, values::BRAND_ENTRY, undefined)` where its class installed it
    /// (`instance_has_brand`): an instance's, at each class's
    /// InitializeInstanceElements, and a return-override object's, which
    /// receives a class's brand without becoming an instance of it.
    ///
    /// It was a SipHash map per instance from `(brand, String)`: every
    /// construction of a class with a private field allocated a map and a
    /// String per field, and every access hashed the name.
    private_fields: crate::slot_table::SlotTable<Vec<(u64, u32, Value)>, true>,
    /// Private names, interned once (`Vm::private_name_id`): the `u32` the
    /// field lists store.
    private_name_ids: rustc_hash::FxHashMap<Box<str>, u32>,
    /// Heap index of the canonical %eval% native — the DirectEval op's runtime
    /// identity check (a REBOUND global `eval` gets an ordinary call).
    eval_fn_idx: u32,
    /// EvalScope stamps for closures created in frames that carry one (so
    /// arrows/functions made during or after the eval still see its
    /// bindings). Keyed by the closure value's heap index; pruned at GC.
    closure_eval_scope: JitGuardedMap,
    /// EvalScope → the ENCLOSING EvalScope it was created under (child → parent).
    /// A closure stamped with its creator's scope that then runs a direct eval of
    /// its own gets a fresh scope of its own — which used to REPLACE the stamp,
    /// hiding the creator's eval `var`s from the rest of the closure body
    /// (staging/sm/regress/regress-554955-{2,3}.js: `b` read the global 1, not
    /// the 2 the creator's `eval("var b = 2")` had bound). Pruned at GC.
    eval_scope_parent: rustc_hash::FxHashMap<u32, u32>,
    /// Memo per func id: 0 unknown, 1 no, 2 yes — "code contains a sloppy
    /// function-context DirectEval". Drives EAGER EvalScope creation at
    /// closure-stamp time, so closures made before the eval call share the
    /// scope the eval later populates.
    sloppy_eval_memo: Vec<u8>,
    /// Per func id, once computed: the ips of the `HasProp` sites whose
    /// loop `recognize_in_probe_reduce` accepts (its answer depends on the
    /// code alone), usually none. `try_in_probe_reduce` ran the recognizer
    /// on every `in` it saw.
    pub(crate) in_probe_sites: Vec<Option<Box<[u32]>>>,
    /// Heap indices of the built-in prototype objects (`Object.prototype`,
    /// `Function.prototype`, `Array.prototype`), built by `setup_globals`. Used as
    /// the [[Prototype]] for plain objects / functions / arrays so their methods
    /// resolve as values and `getPrototypeOf` returns them. 0 until set up.
    pub(crate) obj_proto: u32,
    pub(crate) fn_proto: u32,
    /// The `Function` constructor object — identified in `construct` /
    /// `call_ctor_as_function` so `new Function(args, body)` / `Function(...)`
    /// compile and return a real function (via `do_eval` of a function literal).
    function_ctor: u32,
    /// The %GeneratorFunction% / %AsyncFunction% / %AsyncGeneratorFunction%
    /// intrinsic constructors and their `.prototype` objects. Not global — reached
    /// via `Object.getPrototypeOf(function*(){}).constructor` etc. A generator/
    /// async/async-generator function's [[Prototype]] is the matching `*_fn_proto`
    /// (so its `.constructor` resolves to the matching ctor); the ctors build new
    /// functions via `do_eval` of `(function*|async ... anonymous(){...})`.
    gen_fn_ctor: u32,
    gen_fn_proto: u32,
    async_fn_ctor: u32,
    async_fn_proto: u32,
    asyncgen_fn_ctor: u32,
    asyncgen_fn_proto: u32,
    arr_proto: u32,
    /// %Array.prototype%'s own `length` (it is an Array EXOTIC object):
    /// tracks integer-index definitions on it; writable, non-enumerable,
    /// non-configurable.
    arr_proto_len: u32,
    /// The `Array` constructor (the `%Array%` intrinsic). 0 until setup. Used by
    /// ArraySpeciesCreate to take the fast dense path when the resolved species is
    /// just `%Array%` itself.
    array_ctor: u32,
    /// The `Object` constructor (the `%Object%` intrinsic). 0 until setup.
    #[cfg(jit_native)]
    object_ctor: u32,
    /// Exact main-realm identities for the guarded `GlobalFn` bytecode, indexed
    /// by `GlobalFn::index()`. A fixed table keeps the hot guard hash-free.
    #[cfg_attr(not(jit_native), allow(dead_code))]
    pub(crate) global_fn_intrinsics: [u32; crate::bytecode::GlobalFn::COUNT],
    /// Exact main-realm identities for captured `RegExpMethod` calls. Unlike a
    /// live prototype-slot proof these remain valid when an argument mutates
    /// the property after EvaluateCall has already captured its old value.
    regexp_method_intrinsics: [u32; crate::bytecode::RegExpMethod::COUNT],
    /// Exact main-realm identity of `%String.prototype%.split` for Tier O's
    /// direct register-arg `jit_str_split_direct_reg` lane (rooted in GC).
    #[cfg_attr(
        not(all(jit_native, not(feature = "safe-sandbox"))),
        allow(dead_code)
    )]
    pub(crate) str_split_intrinsic: u32,
    /// Exact main-realm identities consumed by RegExp protocol-collapse proofs
    /// (`exec`, Symbol methods, flags accessors, and `@@species`). Native ids are
    /// shared by realm copies, so they are not an identity proof.
    regexp_protocol_intrinsics: [u32; proxy_regexp::REGEXP_PROTOCOL_INTRINSIC_COUNT],
    /// `String.prototype` — primitive string values delegate here for method
    /// access (`"x".charAt`, `"x".slice`, …, as values), 0 until `setup_globals`.
    str_proto: u32,
    /// `Map`/`Set`/`Date`/`Promise`.prototype — instances delegate here for
    /// method access as VALUES (`new Map().set`, `d.getHours`). 0 until set up.
    map_proto: u32,
    set_proto: u32,
    /// `Map` / `Set` constructor heap indices for fast 0-arg `new Map()` / `new Set()`.
    map_ctor: u32,
    set_ctor: u32,
    date_ctor: u32,
    /// The results of an array callback that runs in line, until their Array
    /// is made (`inline_callback.rs`). No collection runs meanwhile, and what
    /// is left here afterwards is nobody's.
    #[cfg(jit_native)]
    cb_buf: [Value; inline_callback::CB_BUF],
    /// B183: memo for `collection_method_is_intrinsic`'s prototype half —
    /// per (kind: 0=Set,1=Map) × (method-name id) the proven
    /// `(proto_version, slot, method fn bits)`. A hit re-checks the LIVE
    /// version (key add/remove/redefine/freeze/setPrototypeOf all bump it)
    /// AND the live slot's Value bits (an in-place overwrite of the same
    /// slot bumps nothing — the B78-style value guard is what makes a
    /// version cache sound here, exactly as the string-method doc warns).
    /// Pure cache: entries self-validate, nothing invalidates them.
    coll_intrinsic_memo: [[Option<(u32, u32, u64)>; COLL_MEMO_NAMES]; 2],
    /// The same memo for %WeakMap.prototype%'s get/set/has/delete and
    /// %WeakSet.prototype%'s has (`weakmap_method_is_intrinsic` / `weak_collection_method_is_intrinsic`).
    weakmap_intrinsic_memo: [Option<(u32, u32, u64)>; 5],
    /// Memo for `%ArrayIteratorPrototype%.next`: `(arr_iter_proto_ver, data_slot)`.
    /// Reading `map.val_at(data_slot)` while `version_of(arr_iter_proto) == ver`
    /// observes in-place data overwrites with zero string lookup.
    #[cfg(jit_native)]
    arr_iter_next_memo: (u32, u32),
    /// B191: boot-time snapshots of %String.prototype% / %Array.prototype%'s
    /// own method slots (`name` → the installed native's Value bits, captured
    /// at the end of `setup_globals`, when the native heap slots are pinned
    /// below the GC floor). The primitive-method dispatch fast paths and the
    /// JIT's dedicated helpers prove `live slot bits == baseline[name]`
    /// before serving an intrinsic by name — overwriting, deleting, or
    /// accessorizing a prototype method sends the call down the generic
    /// property-Get route, which observes the override (the class the
    /// string_regexp guard's doc records; B191 completes it).
    str_proto_baseline: rustc_hash::FxHashMap<Box<str>, u64>,
    arr_proto_baseline: rustc_hash::FxHashMap<Box<str>, u64>,
    /// B191 memo over the proof above, exactly the B183 form: per hot name,
    /// `(proto version, slot, fn bits)` — version+bits BOTH required (an
    /// in-place overwrite bumps no version). Indexed by the small name enums
    /// in builtins.rs.
    str_intrinsic_memo: [Option<(u32, u32, u64)>; STR_MEMO_NAMES],
    arr_intrinsic_memo: [Option<(u32, u32, u64)>; ARR_MEMO_NAMES],
    date_proto: u32,
    promise_proto: u32,
    /// `Number`/`Boolean`.prototype — number/boolean PRIMITIVES delegate here for
    /// method-as-value access (`(5).toFixed`, `true.toString`). 0 until set up.
    num_proto: u32,
    bool_proto: u32,
    /// `WeakMap`/`WeakSet`/`WeakRef`.prototype — instances delegate here.
    weakmap_proto: u32,
    weakset_proto: u32,
    weakref_proto: u32,
    finreg_proto: u32,
    /// The `WeakRef` / `FinalizationRegistry` constructor objects, so the
    /// value-form `[[Construct]]` (Reflect.construct / subclassing) can build an
    /// instance and honour `newTarget.prototype`.
    weakref_ctor: u32,
    finreg_ctor: u32,
    /// `TextEncoder` / `TextDecoder` (vm/text_codec.rs): their prototypes and
    /// constructor objects.
    text_encoder_proto: u32,
    text_decoder_proto: u32,
    text_encoder_ctor: u32,
    text_decoder_ctor: u32,
    /// The `WeakMap` / `WeakSet` constructor objects, so the value-form
    /// `[[Construct]]` (Reflect.construct / subclassing) builds an instance,
    /// honours `newTarget.prototype`, and AddEntriesFromIterable via the adder.
    weakmap_ctor: u32,
    weakset_ctor: u32,
    /// Error prototypes, indexed by the canonical error kind (0=Error.prototype,
    /// 1=TypeError.prototype, …, 7=AggregateError.prototype). The subtype protos
    /// chain to `error_protos[0]`; every error instance links here via `proto_of`
    /// so `.constructor`/`.name`/`.message`/`.toString`/`instanceof` resolve. 0
    /// until `setup_globals`.
    error_protos: [u32; 8],
    /// The matching error constructor function values (`Error`, `TypeError`, …),
    /// indexed the same way. Stored on each proto as `.constructor` and used by the
    /// runtime `new (TypeError)()` / `Reflect.construct` path.
    error_ctors: [u32; 8],
    /// `Symbol.prototype` heap index (toString/valueOf/description) and the `Symbol`
    /// constructor object heap index (callable, NOT constructable). 0 until setup.
    symbol_proto: u32,
    symbol_ctor: u32,
    /// `BigInt.prototype` and the `BigInt` constructor object (callable, NOT
    /// constructable — like `Symbol`). 0 until setup.
    bigint_proto: u32,
    bigint_ctor: u32,
    /// `RegExp.prototype` and the `RegExp` constructor object. 0 until setup.
    regexp_proto: u32,
    regexp_ctor: u32,
    /// `%RegExpStringIteratorPrototype%` — the prototype of the iterator returned
    /// by `RegExp.prototype[Symbol.matchAll]` / `String.prototype.matchAll`.
    regexp_string_iter_proto: u32,
    /// Monotonic latch for `HeapObj::RegExp` side-table overrides (sits on the
    /// same cache line as `regexp_proto`):
    /// - bit 0 (`1`): some `RegExp` received a `proto_of` entry (subclass,
    ///   cross-realm, or `setPrototypeOf`).
    /// - bit 1 (`2`): some `RegExp` received an `arr_props` entry (own property,
    ///   descriptor override, or `preventExtensions`/`seal`/`freeze`).
    /// When 0 (virtually all JS programs), regex fast-ok guards skip both the
    /// 1.4 MB `proto_of` lookup and the 2-level paged `arr_props` lookup.
    regexp_custom_state: u8,
    /// Monotonic latch set once any `HeapObj::Func` or `HeapObj::Closure`
    /// receives an explicit `proto_of` entry (sits in the padding byte right
    /// after `regexp_custom_state`, zero extra `Vm` size).
    fn_custom_proto: u8,
    /// The `%TypedArray%` intrinsic (abstract base ctor) + its prototype, the 11
    /// concrete TypedArray ctors + their prototypes (indexed by `kind`), and the
    /// `ArrayBuffer`/`DataView` ctors + prototypes. 0 until setup.
    ta_base_ctor: u32,
    ta_base_proto: u32,
    ta_ctors: [u32; 12],
    ta_protos: [u32; 12],
    arraybuffer_ctor: u32,
    arraybuffer_proto: u32,
    dataview_ctor: u32,
    dataview_proto: u32,
    /// Boot snapshot for the interpreter's main-realm DataView getter proof.
    /// The shape proves the prototype's exact key/descriptor layout; exact
    /// `Value` bits prove each numeric getter still names its pinned intrinsic
    /// function object (a native id alone would not prove realm identity).
    dataview_proto_shape: u32,
    /// Boot heap version (guard-marked) of `dataview_proto` once its intrinsic
    /// methods are installed. Matching `heap.version_of(dataview_proto)` proves
    /// `dataview_proto`'s layout and descriptors are unchanged, so
    /// `dataview_proto_vals_ptr[0..20]` still addresses its live own data slots.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    dataview_proto_clean_ver: u32,
    /// Raw `vals` base of `dataview_proto` valid while
    /// `heap.version_of(dataview_proto) == dataview_proto_clean_ver`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    dataview_proto_vals_ptr: *const Value,
    /// First heap slot of the contiguous boot `DV_PROTO_METHODS` natives (`0` if
    /// not contiguous or not yet populated), letting `dataview_site_captured_cached`
    /// decode `callee` to its accessor slot without loading `Heap::objs[callee]`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    dataview_native_base: u32,
    dataview_numeric_getter_bits: [u64; 8],
    /// The same for the numeric setters (`setInt8`..`setFloat64`, the
    /// prototype's entries 10..18), proving `dataview_interp_set_fast`'s
    /// callee.
    dataview_numeric_setter_bits: [u64; 8],
    /// The BigInt accessors' boot bits (prototype entries 8, 9, 18 and 19),
    /// proving `dataview_interp_big_fast`'s callee as the numeric ones do.
    dataview_bigint_bits: [u64; 4],
    /// `SharedArrayBuffer` ctor + prototype. A SharedArrayBuffer reuses the
    /// `HeapObj::ArrayBuffer` representation; its heap index is recorded in
    /// `shared_buffers` so property/prototype/`instanceof` resolution treats it as
    /// shared (growable instead of resizable, never detached, `SharedArrayBuffer`
    /// toStringTag). 0 until setup.
    #[cfg_attr(all(feature = "wasm-single-agent", target_arch = "wasm32"), allow(dead_code))]
    sab_ctor: u32,
    sab_proto: u32,
    /// Heap indices of ArrayBuffers that are actually SharedArrayBuffers.
    shared_buffers: SharedBuffersSet,
    /// Heap indices of ArrayBuffers that are immutable (ES2026): their `immutable`
    /// getter is true, they are never resizable/detachable, and writes through a
    /// TypedArray view throw a TypeError.
    immutable_buffers: rustc_hash::FxHashSet<u32>,
    /// ArrayBuffers a host holds a view over ([`HostCtx::typed_array_region`]):
    /// GC roots for the VM's lifetime, and never resized, transferred or
    /// detached, so the host's view stays over the bytes it was given.
    pub(crate) pinned_buffers: rustc_hash::FxHashSet<u32>,
    /// Presence is [[ErrorData]], including an empty stack for an error
    /// created outside a running frame. The first stack read replaces the
    /// frames with text without dropping the brand. Pruned on GC sweep.
    error_stacks: crate::slot_table::SlotTable<error_stack::ErrorStack>,
    /// The name the main program's frames give their script in a stack, as
    /// the host supplies it (the zipp command, a file's path); None is
    /// <anonymous>.
    pub(crate) script_name: Option<std::sync::Arc<str>>,
    /// The compiled caller of the construction running now, as the JIT's
    /// `new` helper hands it over (`func << 32 | ip`), and the frame count
    /// then; `error_stack::NO_JIT_SITE` otherwise. Read by `mark_error_data`.
    pub(crate) jit_new_site: (u64, usize),
    /// The last class a compiled `new` resolved (`jit_new_base_class`): its
    /// Value bits, its slot's version then, and its constructor's fid,
    /// closure and Value bits. All-zero (no class has bits 0) until set.
    #[cfg(jit_native)]
    pub(crate) new_class_memo: (u64, u32, u32, u32, u64),
    /// The callee of the last `new` the interpreter asked `new_stored` about.
    #[cfg(jit_native)]
    pub(crate) new_stored_memo: engine::ctor_store::NewStoredMemo,
    /// Set by the module loader just before executing a MODULE BODY: the
    /// next alloc_async (the body's own activation) marks its result promise
    /// in module_body_results. Consumed (mem::take) at alloc_async entry.
    pending_module_body_marker: bool,
    /// Result promises of MODULE BODY activations: they settle with
    /// UNDEFINED, never the body's completion value — spec Evaluate()
    /// resolves the capability with undefined, so a thenable completion
    /// value (e.g. a promise-valued last statement) must NOT be adopted
    /// (adoption makes a completed module look suspended and deadlocks its
    /// importers). Entries are removed at settle; pruned on GC sweep.
    module_body_results: crate::slot_table::YoungTrackSet,
    /// Body promises of modules whose evaluation SUSPENDED (top-level await,
    /// or deps still pending): canonical path → the promise importers settle
    /// from. A LATER import of the same module (its namespace is already
    /// cached) re-publishes this as pending_module_body so the new importer
    /// chains on the SAME TopLevelCapability instead of resolving with the
    /// incomplete namespace. Entries persist after settlement.
    /// The bool: true = registered via the DEPS-PENDING (capability) path —
    /// an ANCESTOR whose body waits on other suspended modules (a cycle
    /// root); false = a direct top-level-await suspension. Late importers of
    /// a TLA module inside a cycle wait on the cycle ROOT's capability.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_body_promise: std::collections::HashMap<std::path::PathBuf, (Value, bool)>,
    /// Typed-module cache: (canonical path, type attribute) → namespace for
    /// `with { type: "json" | "text" }` imports — DISTINCT records from the
    /// same file's JS module. Values are GC roots like module_cache.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    typed_module_cache: std::collections::HashMap<(std::path::PathBuf, String), Value>,
    /// The function VALUE being invoked for the generator/async allocation in
    /// flight (set by the call site just before alloc_generator /
    /// alloc_async / alloc_async_generator; consumed at their entry).
    pending_gen_callee: Value,
    /// The generator or async method a method call site has just resolved to
    /// (`ic_note_callee`), for the compiled call that asked
    /// (`jit_region_call_impl`, which clears it first); undefined otherwise.
    /// Read at once, so it holds nothing alive.
    #[cfg(jit_native)]
    ic_suspending: Value,
    /// AsyncGenerator heap index → the function value that created it.
    /// Resumes bind it as Frame.callee so LoadCallee (a named function
    /// expression's self-name) keeps the caller-visible identity across
    /// suspensions. Values are GC roots; keys pruned on sweep. A sync
    /// generator keeps its own (`GeneratorData::callee`).
    gen_callee: crate::slot_table::SlotTable<Value>,
    /// Heap indices of IMMUTABLE cells — named function expressions' own-name
    /// bindings (MakeCellFnName). UpvalSet/StoreUpvalDyn writes through one
    /// no-op in sloppy code and throw TypeError in strict code. Pruned on GC
    /// sweep (the cells themselves are ordinary traced heap objects).
    fn_name_cells: crate::slot_table::SlotSet,
    /// Heap indices of `const`/`using` cells (MarkCellConst). A write through a
    /// closure or a direct eval (UpvalSet/StoreUpvalDyn) is a TypeError in BOTH
    /// modes — the compiler can only reject the declaring function's own
    /// assignments, since `Binding::Upvalue` carries no const-ness. Pruned on GC
    /// sweep like `fn_name_cells`.
    const_cells: crate::slot_table::SlotSet,
    /// B201: sticky "a const cell exists" byte for the emitted inline cell
    /// ops (set at the single insert site, never cleared — GC pruning may
    /// empty the set but the sticky byte just keeps the inline lane
    /// declined, which is the safe direction).
    pub(crate) const_cells_nonempty: u8,
    /// B201: sticky nonempty byte for `fn_name_cells`, same contract.
    pub(crate) fn_name_cells_nonempty: u8,
    /// `$262.evalScript` flag: the NEXT eval-program instantiation uses SCRIPT
    /// GlobalDeclarationInstantiation semantics (non-configurable brandNew
    /// bindings, lexical-collision SyntaxErrors, realm-persistent lexicals)
    /// instead of EvalDeclarationInstantiation. Consumed (mem::take) by
    /// prepare_eval_program.
    eval_script_gdi: bool,
    /// One-shot flag consumed by `prepare_eval_program`: this script is a
    /// Node CommonJS module or builtin layer loaded from disk/bundle, so its
    /// functions belong in `module_func_ranges` (immutable module code) and do
    /// not pay throwaway `eval()` whole-function compile delays.
    eval_cjs_module: bool,
    /// Realm slots bound as LEXICALS (let/const/class) by `$262.evalScript`
    /// scripts: collision SyntaxErrors + invisible to global-object property
    /// reflection (the main program's own lexicals live in
    /// program.lexical_globals).
    eval_lexical_globals: rustc_hash::FxHashSet<u32>,
    /// The `const` subset of eval_lexical_globals: a write to an INITIALIZED
    /// one throws TypeError (the initializing write sees UNINITIALIZED).
    eval_const_globals: rustc_hash::FxHashSet<u32>,
    /// Private global slots of synchronously-evaluated, eval-free ES module
    /// `const` declarations whose values are permanently initialized and
    /// immutable (never overwritten or collected while the VM lives).
    #[allow(dead_code)]
    immutable_module_consts: rustc_hash::FxHashSet<u32>,
    /// Realm slots declared var/function by `$262.evalScript` scripts —
    /// HasVarDeclaration for later scripts' lexical-collision checks.
    eval_var_globals: rustc_hash::FxHashSet<u32>,
    /// Set while a PRELUDE script runs (`run_with_prelude` — the test262 harness).
    /// CreateGlobalVar/FunctionBinding then initializes the SLOT rather than
    /// parking an own property and leaving the slot UNINITIALIZED. A prelude is a
    /// realm-setup script, not observed code, and the own-property representation
    /// is only correct for paths that carry the interpreter's own-prop fallback:
    /// every JIT tier reads the slot directly, so an own-backed binding read from
    /// compiled code yields `undefined` and the two tiers disagree. Ordinary
    /// `$262.evalScript` keeps the own-property behaviour, which the
    /// non-configurability and reflection tests depend on.
    pub(crate) eval_prelude_mode: bool,
    /// `arguments` exotic objects (Array-backed): heap index → the live
    /// [[ParameterMap]] for a MAPPED one (sloppy + simple params), or `None`
    /// for an unmapped one (strict / non-simple). Presence alone drives the
    /// `[object Arguments]` toString tag and the Array-exotic carve-outs
    /// (ordinary `length`, no Vec growth). Pruned on GC sweep.
    arguments_objs: crate::slot_table::SlotTable<Option<ArgsMap>>,
    /// Generator/async-function activations with a MAPPED `arguments` object:
    /// state heap index (HeapObj::Generator / AsyncState / AsyncGenState) → the
    /// arguments object's heap index. Each resume re-links the [[ParameterMap]]
    /// to the freshly spliced frame (`relink_mapped_args`), so the live aliasing
    /// survives suspension. Pruned on GC sweep alongside `arguments_objs`.
    gen_args_obj: rustc_hash::FxHashMap<u32, u32>,
    /// Per generator function: whether a `for-of` step may resume it in the
    /// consumer's loop (`Vm::gen_enter_inline`). 0 undecided, 1 yes, 2 no.
    gen_inline_ok: Vec<u8>,
    /// Directory the running script was loaded from, used to resolve a dynamic
    /// `import(specifier)` against the filesystem (relative + bare specifiers).
    /// `None` when running from a string (eval/embedding) — then `import()` has no
    /// host loader and rejects.
    module_base_dir: Option<std::path::PathBuf>,
    /// Optional canonical filesystem boundary for the module loader. Every
    /// module read (including typed/deferred/source-phase imports and recursive
    /// re-exports) must remain below this directory. `None` preserves the
    /// unrestricted loader used by the compatibility CLI and test262. When set,
    /// aggregate path/byte/depth budgets in `engine::modules` also apply.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_root: Option<std::path::PathBuf>,
    /// Maximum bytes read from any one module while `module_root` is active.
    /// `None` preserves the unrestricted compatibility loader.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_max_bytes: Option<u64>,
    /// Canonical confined module paths and the largest byte length successfully
    /// observed for each. All loader variants share this ledger, so rereading a
    /// file (including as a typed/deferred/source-phase module) does not charge
    /// it twice; if it grows, only the growth is charged.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_read_bytes: std::collections::HashMap<std::path::PathBuf, u64>,
    /// Sum of `module_read_bytes`, bounded independently of the per-file cap.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_total_bytes: u64,
    /// Current confined module-loader recursion depth. This covers recursive
    /// evaluation, prescans, and export/request graph walks.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_load_depth: u32,
    /// Dynamic-import namespace cache: resolved module path → its namespace value.
    /// A module is evaluated at most once, so re-importing the same path returns the
    /// SAME namespace object (identity). Values are GC roots (modules persist).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_cache: std::collections::HashMap<std::path::PathBuf, Value>,
    /// Module Namespace exotic objects: namespace heap index → its (export name →
    /// global slot) map. Each module's exported bindings live in PER-MODULE fresh
    /// global slots (see run_eval_program module mode), so a namespace's [[Get]]
    /// reads the LIVE binding without colliding with another module's same-named
    /// export. [[Set]] is a no-op. Pruned on GC sweep.
    ///
    /// Fx-hashed, both levels: every property cache check asks whether its
    /// receiver is a namespace (`ic_obj_ok`) once any module is loaded, and
    /// SipHash there was a fifth of a module program's run. (A `SlotTable`
    /// here was tried: it made every program 4-6% slower, modules or not,
    /// by moving the `Vm`'s hot fields; this struct's layout is load-bearing.)
    module_namespaces: crate::slot_table::YoungTrackMap<u32, ExportSlots>,
    /// Modules CURRENTLY being linked (cycle detection): resolved path → its OWN
    /// export name→live-slot map (re-exports not yet resolved). Present only during
    /// `import_module`; a re-export back into an in-progress module (a self/mutual
    /// cycle) resolves against this own-exports snapshot instead of recursing. Holds
    /// only slot indices into `globals` (a GC root), so it needs no separate rooting.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_own: std::collections::HashMap<std::path::PathBuf, ExportSlots>,
    /// Per-namespace AMBIGUOUS export names (a name supplied by two different
    /// `export *` sources): excluded from the namespace; resolving one by name
    /// through `export {x} from` / `import {x}` is a SyntaxError.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_ambiguous: rustc_hash::FxHashMap<u32, rustc_hash::FxHashSet<String>>,
    /// CANONICAL live global slot of each module's NAMESPACE binding
    /// (canonical path → slot into `globals`, which is a GC root). Every
    /// `import * as ns from M` local and `export * as n from M` entry aliases
    /// THIS slot, so (a) the binding identity matches the spec's
    /// (module, ~namespace~) ResolvedBinding — two star-export routes to the
    /// same module's namespace are UNAMBIGUOUS — and (b) the namespace object
    /// is trivially identical everywhere. Slot indices only — no rooting.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_ns_slots: std::collections::HashMap<std::path::PathBuf, u32>,
    /// CANONICAL live global slot of each module's ModuleSource binding
    /// (`import source x from M`; the synthetic `<module source>` host module
    /// included). The slot holds the target's %AbstractModuleSource%-linked
    /// source object; aliasing it gives source re-exports the spec's
    /// (module, ~source~) binding identity. Slot indices only — no rooting.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_source_slots: std::collections::HashMap<std::path::PathBuf, u32>,
    /// Per-module `import.meta` objects (module key = its namespace heap index
    /// → the lazily-created meta object). Values are GC ROOTS (gc.rs).
    module_metas: rustc_hash::FxHashMap<u32, u32>,
    /// Unified-function-id ranges owned by loader-loaded modules:
    /// (start, end, namespace heap index). The `ImportMeta` op resolves the
    /// CURRENT module as the one whose range contains the executing frame's
    /// func id (each module's functions install contiguously at prepare time);
    /// ids outside every range (entry script / eval code) use the Vm-wide
    /// `import_meta` singleton.
    module_func_ranges: Vec<(u32, u32, u32)>,
    /// The top-level bindings of each module that holds a direct `eval`
    /// (`ModuleScope`): what the eval'd code's free names are before they
    /// are globals.
    module_scopes: Vec<ModuleScope>,
    /// Function id ranges `[start, end)` whose direct evals see a module's
    /// scope, with its index in `module_scopes`: the module's own functions,
    /// and those of each program a direct eval in them installed that holds
    /// an eval of its own. In order of `start`: ids are only ever appended.
    module_scope_ranges: Vec<(u32, u32, u32)>,
    /// One-shot, from the `DirectEval` arm to `do_eval`: the module scope of
    /// the calling function.
    eval_caller_scope: Option<u32>,
    /// One-shot, from `do_eval` to the `prepare_eval_program` it runs next.
    eval_link_scope: Option<u32>,
    /// The names of the main program's top-level `const`s, made at the
    /// first run-time compile that asks (`Vm::main_const_names`); the inner
    /// `None` is a program with none.
    main_consts: Option<Option<std::sync::Arc<rustc_hash::FxHashSet<Box<str>>>>>,
    /// The same for its top-level `let`s and classes (`Vm::main_lexical_names`).
    main_lexicals: Option<Option<std::sync::Arc<rustc_hash::FxHashSet<Box<str>>>>>,
    /// Unified-function-id ranges of main-program nested functions installed
    /// past `main_func_count` by `LazySession` when pre-parser-skipped bodies
    /// compile on demand. Merged when contiguous so this holds only a few entries.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    lazy_func_ranges: Vec<(u32, u32)>,
    /// The lazily-created `import.meta` object (for NON-loader code: the entry
    /// script / direct `run_module` pipeline; host-defined, ordinary extensible
    /// null-proto). 0 = not yet allocated. Loader-loaded modules each get a
    /// DISTINCT object via `module_metas`.
    import_meta: u32,
    /// AgentCanSuspend: false when launched with ZIPP_CAN_BLOCK=0 (the
    /// test262 CanBlockIsFalse harness mode) — Atomics.wait then throws.
    #[cfg_attr(feature = "wasm-single-agent", allow(dead_code))]
    can_block: bool,
    /// The body promise of the most recent `import_module` whose top-level
    /// await SUSPENDED (still Pending on return). Taken by the dynamic-import
    /// site (which settles its promise from it) or by a static importer
    /// (which rejects — stage-1 TLA). GC ROOT while set.
    pending_module_body: Option<Value>,
    /// Body/capability promises of STATIC dependencies that suspended at
    /// top-level await, collected during the CURRENT import_module's link
    /// (mark/split_off discipline keeps nested links separate). GC ROOTS.
    link_pending_deps: Vec<Value>,
    /// Registered Atomics.waitAsync waiters: (buffer heap idx, byte address,
    /// pending promise idx, optional deadline, global-registry waiter id).
    /// `notify` (local or via the cross-thread mailbox) resolves matching
    /// entries "ok"; a due deadline resolves "timed-out" in the event loop —
    /// unless its registry entry is already gone (a notify won the race).
    /// Buffer + promise indices are GC ROOTS; the id needs no rooting.
    async_waiters: Vec<(u32, usize, u32, Option<clock::Instant>, u64)>,
    /// `$262.agent.setTimeout` macrotasks: (due, callback). Callback Values
    /// are GC ROOTS.
    timer_queue: Vec<(clock::Instant, Value)>,
    /// The callbacks (bits) of the queued timeouts Node's `unref()` was
    /// called on: the loop ends when only these remain.
    pub(crate) timer_unref: rustc_hash::FxHashSet<u64>,
    /// Monotonic-clock reading at VM construction — the
    /// `$262.agent.monotonicNow()` epoch.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    vm_start_mono_ms: f64,
    /// Cross-agent state for the `$262.agent` worker subsystem (report FIFO +
    /// one handle per started agent). `None` until the first `agent.start` —
    /// a run that never starts an agent pays nothing; each worker Vm holds a
    /// clone of the same Arc.
    #[cfg(not(feature = "wasm-single-agent"))]
    agent_shared: Option<std::sync::Arc<agents::AgentShared>>,
    /// Whether this Vm is the CLI entry agent (`Main`) or an `agent.start`
    /// worker thread's Vm (`Worker`).
    #[cfg(not(feature = "wasm-single-agent"))]
    agent_role: agents::AgentRole,
    /// Worker-side `$262.agent.receiveBroadcast` callback, invoked as
    /// `cb(sab, id)` for each broadcast retrieved. GC ROOT (gc.rs).
    #[cfg(not(feature = "wasm-single-agent"))]
    broadcast_cb: Value,
    /// In the single-agent artifact profile, preserve main-side report/FIFO
    /// semantics without retaining Arc/Mutex/channel worker state.
    #[cfg(feature = "wasm-single-agent")]
    agent_reports: std::collections::VecDeque<String>,
    /// This Vm's cross-thread `Atomics.waitAsync` wake channel: a `notify`
    /// in ANY agent pushes a woken waiter's id here and signals the condvar;
    /// the event loop sleeps on that condvar and drains the ids first each
    /// iteration. Created unconditionally so a remote notify never races a
    /// lazy init; holds no Values (nothing to root).
    mailbox: std::sync::Arc<agents::Mailbox>,
    /// The ShadowRealm whose code is CURRENTLY evaluating (heap index of the
    /// realm object), if any — global-name resolution inside `evaluate` binds
    /// non-builtin names to that realm's own slot table.
    active_realm: Option<u32>,
    /// Per-ShadowRealm global bindings: realm object idx → name → live global
    /// slot. Slot values live in `globals` (rooted wholesale); the map is
    /// pruned when its realm object dies.
    realm_globals: Vec<(u32, rustc_hash::FxHashMap<String, u32>)>,
    /// Canonical paths of modules whose BODY is currently executing — a
    /// deferred-namespace trigger targeting one is a TypeError (you cannot
    /// synchronously evaluate a module that is already mid-evaluation).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    executing_modules: std::collections::HashSet<std::path::PathBuf>,
    /// Modules whose evaluation completed ABRUPTLY: the thrown error is
    /// permanent — every later import re-throws it without re-running the
    /// body. Values are GC ROOTS.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_errors: std::collections::HashMap<std::path::PathBuf, Value>,
    /// Spec [[DFSIndex]] / [[DFSAncestorIndex]] of every module on an
    /// evaluation DFS stack (InnerModuleEvaluation's `stack`): canonical
    /// path → (index, ancestor index). A module is present exactly while its
    /// [[Status]] is EVALUATING — from the start of its link until its
    /// strongly connected component closes — so membership is the engine's
    /// EVALUATING test: it covers `module_loading`, `executing_modules` AND
    /// the finished members of a component whose root has not closed yet.
    /// Holds paths only (nothing to root).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_dfs: std::collections::HashMap<std::path::PathBuf, (u32, u32)>,
    /// The evaluation DFS stack itself: pushed at link entry, popped when
    /// the component closes or the evaluation aborts.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_dfs_stack: Vec<std::path::PathBuf>,
    /// The next [[DFSIndex]]. Monotonic for the life of the Vm so segment
    /// bases stay comparable.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_dfs_next: u32,
    /// The [[DFSIndex]] at which the CURRENT Evaluate() invocation's stack
    /// segment starts. A dynamic import, a deferred-namespace trigger and
    /// the entry load are each a fresh Evaluate() with a stack of their own;
    /// the engine runs some of them inline while an outer body executes, so
    /// a module below the base belongs to that OUTER evaluation and is not
    /// "on this stack" for cycle bookkeeping.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_dfs_seg_base: u32,
    /// Modules whose LINK (dependency loop + re-export link) is in flight,
    /// innermost last, each with its `link_pending_deps` mark: the top is
    /// the requester of every static request edge taken right now.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_link_stack: Vec<(std::path::PathBuf, usize)>,
    /// Recorded [[CycleRoot]] of every module that closed as a member of a
    /// NON-TRIVIAL strongly connected component (a module that is its own
    /// root has no entry): canonical path → root path. Evaluate step 2.a
    /// redirects a later import of a member to this root: its error, its
    /// pending capability. Recorded at DFS time (InnerModuleEvaluation step
    /// 16), never re-derived from the static graph — an `import defer` or
    /// `import source` request is not an evaluation edge and creates no
    /// component. Paths only.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_cycle_root: std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>,
    /// Parsed request lists (LoadRequestedModules' view of a file): canonical
    /// path → its direct requests in source order, each with its phase.
    /// Filled on first use — module source is immutable for the life of the
    /// loader, so no walk re-reads or re-parses a file. Paths only.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_requests_cache: std::collections::HashMap<
        std::path::PathBuf,
        std::sync::Arc<Vec<(std::path::PathBuf, ModuleRequestPhase)>>,
    >,
    /// Memoised [[HasTLA]] per canonical path (the check compiles the file).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_tla_cache: std::collections::HashMap<std::path::PathBuf, bool>,
    /// Per-module DEFERRED namespace singleton (`import defer * as ns`):
    /// canonical path → the deferred namespace object. Values are GC ROOTS.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    deferred_ns_cache: std::collections::HashMap<(std::path::PathBuf, Option<String>), Value>,
    /// Deferred namespaces NOT YET evaluated: object idx → module path.
    /// Zero-sized under `wasm-no-fs-loader`.
    deferred_ns_state: DeferredNsState,
    /// Async modules waiting on pending dependencies: capability-promise
    /// index → the state needed to run the body once the last dependency
    /// settles. Keys are GC roots (the capability promise must survive).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    deferred_mods: rustc_hash::FxHashMap<u32, DeferredModuleExec>,
    /// Canonical paths of modules whose IMPORT RESOLUTION is in flight —
    /// guards static-import cycles (self-imports alias instead).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_loading: std::collections::HashSet<std::path::PathBuf>,
    /// Static `export … from` (exported, imported, specifier) + `export *`
    /// specifiers + `export * as name from` (exported, specifier) entries +
    /// base dir of modules whose LINK is in flight: a cyclic resolve_export
    /// back into one walks these statically (spec ResolveExport through a
    /// cycle) instead of failing or re-evaluating.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    module_pending_reexports: std::collections::HashMap<
        std::path::PathBuf,
        std::sync::Arc<(
            Vec<(String, String, String)>,
            Vec<String>,
            Vec<(String, String)>,
            Option<std::path::PathBuf>,
        )>,
    >,
    /// Requested path -> canonical module path, for the re-export walks: a
    /// barrel file's `export *` list is walked for every name imported through
    /// it, and each step canonicalized its specifier with a filesystem call.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_canon_memo: std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>,
    /// Verified non-symlink directories (`symlink_metadata` checked once per dir),
    /// letting relative `../` imports across sibling folders collapse lexically
    /// and hit `module_canon_memo` without redundant `canonicalize` syscalls.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_real_dirs: rustc_hash::FxHashMap<std::path::PathBuf, bool>,
    /// `(base_dir, specifier) -> resolved path` memoized per VM so repeated
    /// package/relative imports skip redundant `node_modules` directory probes.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_spec_memo:
        std::collections::HashMap<(Option<std::path::PathBuf>, String), std::path::PathBuf>,
    /// (in-flight module, export name) -> the live slot its pending re-exports
    /// resolved it to. A slot never changes once bound.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_pending_resolved: std::collections::HashMap<(std::path::PathBuf, String), u32>,
    /// A module's exports as its source declares them, read once without
    /// running it (see `Vm::static_export`).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_static_exports: std::collections::HashMap<std::path::PathBuf, ModuleStaticExports>,
    /// Forward bindings: an export of a module not loaded yet, which a cycle
    /// member importing through an in-flight `export *` (a barrel file) bound
    /// before that module's turn to evaluate came. (canonical path, exported
    /// name) -> the live slot the module adopts for that export when it loads.
    /// Resolving the binding by loading the module there instead evaluated it
    /// out of order — ahead of the modules listed before it in the barrel.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_forward: std::collections::HashMap<(std::path::PathBuf, String), u32>,
    /// `[[HomeObject]]` for OBJECT-LITERAL methods/accessors (and arrows nested in
    /// them), keyed by the closure's heap index → the object the method was defined
    /// in. `super.x` in such a method resolves via GetPrototypeOf(home). Class
    /// methods use the compile-time `home_class_id` path instead. GC treats each
    /// entry as a strong edge FROM the keyed closure to the value; dead closure/home
    /// cycles are collectible, and dead keys are pruned on sweep.
    closure_home: ClosureHomeTable,
    /// Lexically-captured `new.target` for ARROW closures created inside a
    /// constructed activation (and arrows nested in those), keyed by the
    /// closure's heap index. An arrow's own frame has no [[NewTarget]];
    /// `new.target` inside it must observe the enclosing function's. Only
    /// non-undefined values are recorded. GC traces the value from a reachable
    /// keyed closure; dead keys are pruned on sweep (mirrors `closure_home`).
    closure_new_target: crate::slot_table::SlotTable<Value>,
    /// Memoized final shape per `FinalizeObject` plan, keyed by (unified
    /// func id, plan index). The value is the exact fold of `shape::add` over
    /// the plan's keys with data attributes — what per-field appends would
    /// produce. Shape ids are thread-local and the transition tree never prunes
    /// ids, so a memo computed on this VM's thread stays valid for its life;
    /// (fid, plan) keys are append-only over the program + eval tables, so an
    /// entry can never alias a different plan.
    finalize_shapes: rustc_hash::FxHashMap<u64, u32>,
    /// `finalize_shapes`' direct-mapped front (`Vm::finalize_shape`):
    /// (function, plan, shape), `(u32::MAX, u16::MAX, _)` empty.
    finalize_memo: [(u32, u16, u32); natives::FINALIZE_MEMO_SLOTS],
    /// `Vm::array_species_is_default`'s memo of where its two by-name reads
    /// landed: (%Array.prototype% version, its `constructor` slot, %Array%
    /// version, its @@species slot, the default getter's bits); a version of
    /// `u32::MAX` is empty. A version guards a slot's position, never its
    /// value: the values are re-read on every hit.
    /// Direct slot-pointer witness for `Vm::array_species_proto_is_default`:
    /// pins `%Array.prototype%.constructor` and `%Array%[@@species]` while both
    /// objects and the intrinsic `SPECIES_GET` native live below `gc_floor`.
    #[cfg(not(feature = "safe-sandbox"))]
    species_witness: core::cell::Cell<ArraySpeciesWitness>,
    species_memo: core::cell::Cell<(u32, u32, u32, u32, u64)>,
    /// The versions of %Array.prototype% and %Object.prototype% at which
    /// neither held `@@isConcatSpreadable` (`array_spreadable_by_default`);
    /// `u32::MAX` is not proved.
    spreadable_memo: core::cell::Cell<(u32, u32)>,
    /// Version of `%Object.prototype%` at which every property other than
    /// `"__proto__"` was proved to be a writable data property (and its
    /// `[[Prototype]]` is `null`), so adding any non-`__proto__` own property
    /// to a default-prototype plain object skips hashing into `Object.prototype`.
    /// `u32::MAX` means not proved.
    obj_proto_add_clear_ver: core::cell::Cell<u32>,
    /// The shape two data appends of `value` and `done` reach, the layout of
    /// an iterator result object, made at the first result (`Vm::iter_result`).
    iter_result_shape: Option<u32>,
    /// A shape known to have no `then` (`Vm::object_then_absent`), or `DICT`.
    then_absent_shape: u32,
    /// The same for the two kinds of property descriptor object: a data
    /// property's, and an accessor's.
    descriptor_shapes: [Option<u32>; 2],
    /// The result object each step register last got from the bound-next
    /// fast path (`Vm::bound_step_call`), direct-mapped by the register's
    /// absolute index: (absolute register, heap index, heap version), with
    /// `u32::MAX` for a register no step has written. `STEP_TOKEN_SLOTS` of
    /// them.
    step_tokens: Box<[(u32, u32, u32)]>,
    /// The lazily-compiled `Array.fromAsync` JS polyfill (an async function value).
    /// Compiled on first call via `do_eval`, then cached + GC-rooted. `None` until
    /// the first `Array.fromAsync(...)` invocation.
    from_async_fn: Option<Value>,
    /// The lazily-compiled `%AsyncIteratorPrototype%[@@asyncDispose]` JS polyfill
    /// (an async function). Compiled on first call via `do_eval`, cached + GC-rooted.
    async_dispose_fn: Option<Value>,
    /// The lazily-compiled body of GetDisposeMethod's async-hint fallback closure
    /// (see `sync_dispose_shim`). Cached + GC-rooted like the polyfills above.
    sync_dispose_shim_fn: Option<Value>,
    /// `DisposableStack` ctor + prototype. An instance is a plain Object linked to
    /// `disposablestack_proto`; its disposer stack + disposed flag live in
    /// `dispose_stacks` (the disposers are zero-arg callable thunks, GC-traced).
    disposablestack_ctor: u32,
    disposablestack_proto: u32,
    dispose_stacks: rustc_hash::FxHashMap<u32, (Vec<Value>, bool)>,
    /// `AsyncDisposableStack` ctor + prototype, and the set of dispose-stack
    /// instances that are ASYNC (their `use` prefers @@asyncDispose and their
    /// disposal goes through `disposeAsync`, which returns a Promise).
    asyncdisposablestack_ctor: u32,
    asyncdisposablestack_proto: u32,
    async_stacks: rustc_hash::FxHashSet<u32>,
    /// In-flight `AsyncDisposableStack.prototype.disposeAsync` drivers, keyed
    /// by the capability promise heap index. Each disposer's result is awaited
    /// before the next runs (the DISPOSE_ASYNC_STEP reactions re-enter
    /// `dispose_async_drive`). GC: keys + held Values are roots (gc.rs).
    dispose_async_state: Vec<(u32, DisposeAsyncState)>,
    /// `SuppressedError` ctor + prototype (ES2026). Unlike the 8 standard errors,
    /// it carries `error` + `suppressed` own properties; its prototype chains to
    /// %Error.prototype% so `instanceof Error` holds.
    suppressederror_ctor: u32,
    suppressederror_proto: u32,
    /// `ShadowRealm` ctor + prototype, and the set of branded instances. Note the
    /// realm is NOT truly isolated (evaluate reuses the shared global eval path);
    /// isolation-specific tests won't pass, but structure + evaluate of a string
    /// to a primitive + the argument/return TypeError checks do.
    shadowrealm_ctor: u32,
    shadowrealm_proto: u32,
    shadow_realms: rustc_hash::FxHashSet<u32>,
    /// Callable created by a ShadowRealm's `evaluate` → its realm INSTANCE heap
    /// idx. A WrappedFunction call switches `active_realm` to the target's
    /// realm so `globalThis.x` in its body binds the realm's slots at CALL time
    /// (not just during `evaluate`). u32→u32 (no Values); gc.rs roots the realm
    /// instances and retains live keys.
    shadow_fn_realm: rustc_hash::FxHashMap<u32, u32>,
    /// `%AbstractModuleSource%` ctor + prototype (source-phase-imports proposal).
    /// Reached via `$262.AbstractModuleSource`; the ctor always throws when
    /// called/constructed and the prototype carries the @@toStringTag accessor.
    abstractmodulesource_ctor: u32,
    abstractmodulesource_proto: u32,
    /// The prototype of the ModuleSource objects `import source` yields: its own
    /// [[Prototype]] is `abstractmodulesource_proto`.
    module_source_proto: u32,
    /// CreateResolvingFunctions [[AlreadyResolved]] records: `resolver_pair_next`
    /// hands out fresh pair ids; a pair id's bit in `resolved_pairs` is set the
    /// first time either function of the pair fires (ids only — no `Value`s,
    /// GC-inert). A bit per pair ever created, where a hash set of fired ids
    /// cost a SipHash insert per resolution and kept about ten bytes for each.
    resolver_pair_next: u32,
    resolved_pairs: Vec<u64>,
    /// The intrinsic %Promise% constructor and %Promise.prototype.then% heap
    /// indices (the objects built in setup_globals), independent of later
    /// patches — identity anchors for the adoption fast-path check.
    promise_ctor_intrinsic: u32,
    promise_then_intrinsic: u32,
    /// The pristine-%Promise.prototype% proof resolved to slot indices plus
    /// the versions guarding them (see [`async_runtime::PromisePristineSlots`]).
    /// `None` until first proven pristine (and whenever last proven NOT
    /// pristine); validated per call by version compares, re-resolved by the
    /// full proof on any guard mismatch.
    promise_pristine_slots: Option<async_runtime::PromisePristineSlots>,
    /// `(version + 1, slot)` of %Promise%'s own data property `resolve` when
    /// last found (0 = not recorded): GetPromiseResolve's Get read straight
    /// from the slot while the version holds (`Vm::promise_ctor_resolve_get`).
    promise_resolve_memo: (u32, u32),
    /// `(version + 1)` of %Array.prototype% and %Object.prototype% when both
    /// were last proven to have no `then` (0 = not proven): see
    /// `Vm::array_then_absent`.
    array_then_memo: (u32, u32),
    /// The prototype/constructor half of `regexp_matchall_fast_ok` resolved
    /// to slot indices plus the versions guarding them (see
    /// [`proxy_regexp::MatchallFastSlots`]). `None` until first proven
    /// pristine (and whenever last proven NOT pristine); validated per call
    /// by version compares, re-resolved by the full gate on any mismatch.
    matchall_fast_slots: Option<proxy_regexp::MatchallFastSlots>,
    /// Collections run so far, minor and major: what `RegexpIterRec::born`
    /// and `MatchallSpares` are stamped with.
    pub(crate) gc_runs: u64,
    /// See [`proxy_regexp::MatchallSpares`].
    matchall_spares: proxy_regexp::MatchallSpares,
    /// The pristine for-of protocol of a %RegExpStringIterator%, as slots
    /// (`Vm::regexp_iter_protocol_memo`; a `Cell` for the `&self` proofs).
    #[cfg(jit_native)]
    regexp_iter_protocol: std::cell::Cell<Option<proxy_regexp::RegexpIterProtocolMemo>>,
    /// Cached `%RegExp.prototype%` intrinsic slot guards for `replace`/`exec`/
    /// `split`/`flags` fast paths (`Cell` so `&self` predicates can populate it).
    regexp_proto_fast_slots: std::cell::Cell<Option<proxy_regexp::RegexpProtoFastSlots>>,
    /// Cached `(fn_proto_ver, obj_proto_ver)` pair proving that neither
    /// `%Function.prototype%` nor `%Object.prototype%` holds any non-writable
    /// or accessor property outside `__proto__`/`caller`/`arguments`/`name`/
    /// `length`. Lets `set_prop` skip `has_own_property` + prototype-chain walks
    /// when assigning ordinary properties onto `Func`/`Closure` instances.
    fn_proto_clean: std::cell::Cell<Option<(u32, u32)>>,
    /// `$262.createRealm()` realm registry. `realms[r]` maps a MAIN-realm intrinsic
    /// prototype heap index to realm `r`'s corresponding prototype (realm 0 = the
    /// main realm, an empty map). `obj_realm` tags a heap index (a realm's
    /// constructor, its prototype, or an object created in it) with its realm id —
    /// `GetFunctionRealm`. Used so `Reflect.construct(C, args, newTargetFromRealmR)`
    /// with a non-object `newTarget.prototype` falls back to realm R's `%C.prototype%`.
    realms: Vec<rustc_hash::FxHashMap<u32, u32>>,
    obj_realm: RealmGuardedMap,
    /// A realm constructor's heap index → the MAIN-realm constructor it mirrors, so
    /// `new other.Array()` / `other.Symbol('x')` route to the real construction /
    /// call behaviour (with the realm's prototype + realm tag).
    realm_ctor_main: RealmOnlyMap<u32>,
    /// A `$262.createRealm()` child realm's GLOBAL object heap index → its realm
    /// id. Doubles as the `active_realm`/`realm_globals` key space for child
    /// realms (disjoint from ShadowRealm instance indices) and as the gate for
    /// the realm-global property interception in `get_member`/`set_prop`.
    /// Keys are GC roots (gc.rs) so the id mapping never goes stale.
    realm_global_objs: RealmGuardedMap,
    /// `other.eval` / `realm.evalScript` function objects (per createRealm child):
    /// fn heap index → (the child's global-object index, kind 0=eval 1=evalScript).
    /// `call_value` intercepts these and runs the code with `active_realm` set to
    /// the child, so its globals bind in the CHILD's table. Keys are GC roots.
    realm_fns: RealmOnlyMap<(u32, u8)>,
    /// The realm of the realm-COPIED built-in currently executing via
    /// `call_native` (None for main-realm built-ins): `this === %RegExp
    /// .prototype%`-style HOME checks resolve against the COPY's realm image
    /// (`native_home`). Saved/restored around the call; holds no Values.
    native_callee_realm: Option<u32>,
    /// Per-createRealm-child %ThrowTypeError% singleton (realm id → fn heap
    /// index): a strict arguments object built for a CHILD-realm function gets
    /// the child's thrower, so the `callee` accessor identity is stable within
    /// a realm and distinct across realms. Values are GC roots.
    realm_throw_type_errors: RealmOnlyMap<u32>,
    /// An explicit `fn.prototype = value` assignment, for ANY value — including a
    /// NON-object (undefined/null/primitive) which the `prototypes` map (heap-only)
    /// can't hold. Consulted FIRST by the `.prototype` read / `prototype_of` /
    /// getOwnPropertyDescriptor, so a function whose prototype was set to a
    /// non-object reports it (and OrdinaryCreateFromConstructor then falls back).
    fn_proto_override: rustc_hash::FxHashMap<u32, Value>,
    /// `instanceof`'s right-hand side checks for an ordinary function
    /// (`instanceof_fast`): no own `@@hasInstance` or own `prototype` in its
    /// `fn_props`, no [[Prototype]] of its own, a constructable non-arrow, and
    /// the `prototype` object those leave it. By heap slot, valid while the
    /// slot's version (a `prototype` assignment bumps it) and
    /// `fn_props_gen` (every `fn_props` write moves it) are what they were.
    instanceof_memo: Box<[InstanceofMemo]>,
    /// Direct-mapped `(v_proto_or_class, ctor) -> bool` result cache for
    /// `instanceof_fast`, guarded by `Heap::chain_epoch`, `fn_props_gen`, and
    /// `class_proto_epoch`.
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    instanceof_pair_memo: Box<[InstanceofPairMemo]>,
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    pub(crate) instanceof_pair_memo_raw: u64,
    /// Moved by every write to `fn_props`, which keeps a function's own
    /// properties without bumping its version (`instanceof_memo`).
    fn_props_gen: u32,
    /// Non-zero once any `fn_props` write ever defines/sets an own `"call"`,
    /// `"apply"`, or `"bind"` property on a callable; read directly by
    /// `emit_fn_call_dyn_stub`, `try_fn_call_apply_inline`, and
    /// `fn_call_apply_pristine` to skip per-call `fn_props` probes.
    pub(crate) fn_props_has_call: u8,
    pub(crate) fn_props_has_apply: u8,
    pub(crate) fn_props_has_bind: u8,
    /// Direct-mapped `(first_proto, func, name) -> (vals_ptr, slot)` memo for
    /// polymorphic ES5 prototype-chain reads and proved absences (`jit_get_prop_miss`
    /// and `jit_get_prop_leaf`), allocated lazily on first ES5 prototype miss.
    #[cfg(jit_native)]
    pub(crate) es5_proto_memo: Vec<Es5ProtoMemo>,
    #[cfg(jit_native)]
    pub(crate) es5_proto_memo_raw: u64,
    /// Indices of populated slots in `es5_proto_memo` so Tier-C/Tier-O
    /// planners scan only live entries instead of all 4,096 slots.
    #[cfg(jit_native)]
    pub(crate) es5_proto_memo_occupied: Vec<u16>,
    /// Direct-mapped `(idx, packed) -> (ver, vals_ptr, slot)` memo for
    /// dictionary-mode (`shape::DICT`) own DATA reads (`jit_get_prop_miss` and
    /// `mega_get_prop_stub`), allocated lazily on first DICT miss.
    #[cfg(jit_native)]
    pub(crate) dict_prop_memo: Vec<DictPropMemo>,
    #[cfg(jit_native)]
    pub(crate) dict_prop_memo_raw: u64,
    /// 2-way `(shape, key_id) -> slot` memo for megamorphic shaped
    /// `GetProp` misses (>32 AST shapes), probed inline from `mega_get_prop_stub`.
    #[cfg(jit_native)]
    pub(crate) shape_prop_memo: Vec<ShapePropMemo>,
    #[cfg(jit_native)]
    pub(crate) shape_prop_memo_raw: u64,
    /// 2-way `(coll_idx, op, key) -> ans` memo for proved `Map.get`/`Map.has`/`Set.has`
    /// lookups on packed 1..=8B ASCII strings and `i32` keys, guarded by
    /// `Heap::version_of(coll_idx)` and probed zero-FFI from `<stub:coll_lookup>`.
    #[cfg(jit_native)]
    pub(crate) coll_lookup_memo: Vec<CollLookupMemo>,
    #[cfg(jit_native)]
    pub(crate) coll_lookup_memo_raw: u64,
    /// 1-slot cache for `jit_array_push` 1-hop Array subclass prototypes (e.g.
    /// DOM `NodeList extends Array`): `(first_proto_idx, proto_ver, chain_epoch)`.
    #[cfg(jit_native)]
    pub(crate) arr_push_sub_cache: (u32, u32, u32),
    /// 1-slot cache for zero-FFI `<stub:arr_search>` / `<stub:arr_push>` /
    /// `<stub:arr_pop>` / `<stub:arr_at>` on plain 1-hop Array subclasses (e.g.
    /// `NodeList extends Array`) proven to reach `arr_proto` with no indexed keys
    /// and no override of `push`/`pop`/`indexOf`/`includes`/`at`.
    #[cfg(jit_native)]
    pub(crate) arr_sub_proto_bits: u64,
    #[cfg(jit_native)]
    pub(crate) arr_sub_proto_ver: u32,
    #[cfg(jit_native)]
    pub(crate) arr_sub_proto_epoch: u32,
    /// Direct-mapped 1024-entry `(before_shape, after_shape)` transition cache for
    /// `init_data_prop_dyn_object`, `init_data_prop_static_object`, `define_field_append`,
    /// and `object_define_property_inner` (verified against `shape_key_plans[after]`).
    pub(crate) init_prop_cache: [(u32, u32); 1024],
    /// Version of `self.obj_proto` last proved to contain none of the 6
    /// property-descriptor keys (`enumerable`, `configurable`, `value`,
    /// `writable`, `get`, `set`), enabling single-pass own-slot scanning in
    /// `plain_descriptor_fields` without 6 `plain_chain_get_str` lookups.
    pub(crate) obj_proto_desc_clean_ver: std::cell::Cell<Option<u32>>,
    /// Direct-mapped `(class_id, key_id) -> value_bits` memo for class methods
    /// and proved-absent properties across all receiver shapes of a class,
    /// probed inline from `mega_get_prop_stub`.
    #[cfg(jit_native)]
    pub(crate) class_prop_memo: Vec<ClassPropMemo>,
    #[cfg(jit_native)]
    pub(crate) class_prop_memo_raw: u64,
    /// Canonical VM-wide property-name -> `u32` ID (`1..`) so megamorphic
    /// `(shape, key_id)` / `(first_proto, key_id)` / `(idx, key_id)` memos are
    /// shared across every function in the program without per-function thrashing.
    #[cfg(jit_native)]
    pub(crate) prop_key_map: rustc_hash::FxHashMap<Box<str>, u32>,
    #[cfg(jit_native)]
    pub(crate) prop_key_cache: Vec<Vec<u32>>,
    /// `KEYED_ID_MEMO_SLOTS` entries once a computed read has missed
    /// `keyed_slot_memo` (`Vm::keyed_get_by_id`), and the base compiled code
    /// probes (0 while empty).
    #[cfg(jit_native)]
    pub(crate) keyed_id_memo: Vec<KeyedIdMemo>,
    #[cfg(jit_native)]
    pub(crate) keyed_id_memo_raw: u64,
    /// Cached raw base of `Vm::keyed_slot_memo` (0 while empty; fixed 4096-slot
    /// buffer once allocated) for direct x86-64 `keyed_memo_get_stub` probing.
    #[cfg(jit_native)]
    pub(crate) keyed_slot_memo_raw: u64,
    /// Per-`(func_id, ip)` constant-key shaped `GetIndex` feedback (e.g.
    /// `ownerDocument[MIME]`, `this[NEXT]`) consumed by Tier O to emit inline
    /// shape-guarded slot loads ahead of `<stub:keyed_get>`.
    #[cfg(jit_native)]
    pub(crate) keyed_get_ic: rustc_hash::FxHashMap<(u32, u32), indexing_date::KeyedGetSite>,
    /// Per-`(func_id, ip)` constant-key shaped `SetIndex` feedback (e.g.
    /// `node[NEXT] = next`, `node[PREV] = prev`) consumed by Tier O to emit
    /// inline shape-guarded slot stores ahead of `<stub:keyed_set>`.
    #[cfg(jit_native)]
    pub(crate) keyed_set_ic: rustc_hash::FxHashMap<(u32, u32), indexing_date::KeyedGetSite>,
    /// Write-through non-empty flag for `deferred_ns_state` so x86-64 stubs
    /// guard it in 1 byte load.
    #[cfg(any(not(feature = "wasm-no-fs-loader"), jit_native))]
    pub(crate) deferred_ns_nonempty: u8,
    /// Snapshot of pristine `%Function.prototype%` (`shape`, `"call"` slot,
    /// `FN_CALL` native bits) and `Array`/`Array.isArray` bits recorded at the
    /// end of `setup_globals` for native `fn.call` and `Array.isArray` stubs.
    #[cfg(jit_native)]
    pub(crate) fn_proto_shape: u32,
    #[cfg(jit_native)]
    pub(crate) fn_proto_call_slot: u32,
    #[cfg(jit_native)]
    pub(crate) fn_call_native_bits: u64,
    #[cfg(jit_native)]
    pub(crate) fn_proto_apply_slot: u32,
    #[cfg(jit_native)]
    pub(crate) fn_apply_native_bits: u64,
    #[cfg(jit_native)]
    pub(crate) array_ctor_bits: u64,
    #[cfg(jit_native)]
    pub(crate) array_is_array_bits: u64,
    #[cfg(jit_native)]
    pub(crate) proto_has_own_bits: u64,
    #[cfg(jit_native)]
    pub(crate) proto_to_string_bits: u64,
    /// Snapshot of `heap.version_of(obj_proto)` at the end of `setup_globals`,
    /// guarding `SHAPE_PAIR_ABSENT_SLOT` inline shape-way hits in `emit_ic_probe`
    /// and the native `structuredClone` fast path.
    #[cfg(any(feature = "node", jit_native))]
    pub(crate) obj_proto_setup_ver: u32,
    /// Snapshot of `Symbol.iterator` Value bits and pristine
    /// `%Array.prototype%[Symbol.iterator]` slot pointer & version for inline
    /// `arr[Symbol.iterator]` resolution in `emit_keyed_memo_get_stub`.
    #[cfg(jit_native)]
    pub(crate) sym_iterator_bits: u64,
    #[cfg(jit_native)]
    pub(crate) arr_proto_iter_slot_ptr: u64,
    #[cfg(jit_native)]
    pub(crate) arr_proto_iter_ver: u32,
    /// Snapshot of pristine `%String.prototype%.charCodeAt` slot pointer and
    /// value bits for inline ASCII `charCodeAt` (guarded by `STR_PROTO_CCA_CLEAN`).
    #[cfg(jit_native)]
    pub(crate) str_proto_cca_slot_ptr: u64,
    #[cfg(jit_native)]
    pub(crate) str_proto_cca_fn_bits: u64,
    /// Ordinary functions whose `prototype` was made non-writable
    /// (`Object.defineProperty(f, "prototype", {writable: false})`,
    /// `Object.freeze(f)`). Each also has a `fn_proto_override` entry (its
    /// value). Both collectors prune the two with the function.
    fn_proto_readonly: rustc_hash::FxHashSet<u32>,
    /// `object_proto_native_resolves`'s memo for `hasOwnProperty`,
    /// `propertyIsEnumerable` and `isPrototypeOf`: (receiver shape,
    /// %Object.prototype% version, slot).
    objproto_method_memo: [(u32, u32, u32); 3],
    /// Heap indices of `[[IsHTMLDDA]]` exotic objects (`$262.IsHTMLDDA`, the
    /// `document.all` emulation): `typeof` is "undefined", loose `== null`/`==
    /// undefined` is true, ToBoolean is false, and calling it returns undefined —
    /// yet it is otherwise an ordinary object (and `Object.is`/`===` do NOT treat
    /// it as undefined).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    is_htmldda: rustc_hash::FxHashSet<u32>,
    /// Scalar mirror of the singleton `is_htmldda` member, or `u32::MAX` before
    /// globals are installed / if the set ever stops being a singleton. The set
    /// remains the authoritative representation and the
    /// `ZIPP_NO_HTMLDDA_SCALAR=1` fallback; setup is the sole insertion site, so
    /// an exact integer comparison can replace a randomized hash-table probe on
    /// the hot `typeof` / loose-null / truthiness paths.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    htmldda_idx: u32,
    /// VM-construction-latched same-binary ablation for `htmldda_idx`.
    htmldda_scalar_enabled: bool,
    /// Upper bound of special non-plain-object setup indices (`fn_proto`,
    /// `symbol_ctor`, `bigint_ctor`, and the singleton `htmldda_idx`), or
    /// `u32::MAX` when the scalar HTMLDDA lane is disabled. Any heap object
    /// with `idx > typeof_special_max`, non-DICT JS shape, and plain/class fid
    /// mirror word is guaranteed `typeof === "object"` without an FFI call.
    #[cfg(jit_native)]
    typeof_special_max: u32,
    /// The `Proxy` constructor object (no `.prototype`). 0 until setup.
    proxy_ctor: u32,
    /// The `Temporal` namespace object + `Temporal.Duration`/`PlainDate` ctors/protos.
    temporal_ns: u32,
    duration_ctor: u32,
    duration_proto: u32,
    plaindate_ctor: u32,
    plaindate_proto: u32,
    plaintime_ctor: u32,
    plaintime_proto: u32,
    plaindatetime_ctor: u32,
    plaindatetime_proto: u32,
    instant_ctor: u32,
    instant_proto: u32,
    plainyearmonth_ctor: u32,
    plainyearmonth_proto: u32,
    plainmonthday_ctor: u32,
    plainmonthday_proto: u32,
    zoneddatetime_ctor: u32,
    zoneddatetime_proto: u32,
    /// `Temporal.ZonedDateTime` time-zone id per instance heap index (the id is a
    /// heap string, kept here so it's GC-traced — the `Temporal{fields:Vec<i64>}`
    /// layout can't hold a heap reference). The instance's `fields` are
    /// `[epochNs hi, epochNs lo, offsetNanoseconds]`.
    #[cfg(not(feature = "wasm-lite"))]
    zdt_tz: rustc_hash::FxHashMap<u32, Value>,
    /// The `[[Calendar]]` slot of every calendar-bearing Temporal instance, as a
    /// `Cal` discriminant keyed by heap index. Absent means `iso8601`, so an
    /// ISO-only program never touches this map. Instances always store their
    /// *ISO* date in `fields`; the calendar is the view applied on read
    /// (see `vm/temporal/calendar.rs`).
    #[cfg(not(feature = "wasm-lite"))]
    temporal_cal: rustc_hash::FxHashMap<u32, u32>,
    intl_ns: u32,
    intl_ctors: [u32; native::INTL_KINDS],
    intl_protos: [u32; native::INTL_KINDS],
    /// realm id (0 = main) → that realm's `%Intl%.[[FallbackSymbol]]`.
    #[cfg(not(feature = "wasm-lite"))]
    intl_fallback_syms: rustc_hash::FxHashMap<u32, Value>,
    /// Monotonic counter giving each `Symbol()` a unique internal property key
    /// (`@@sym:N`), so distinct symbols never collide as object keys.
    symbol_counter: u64,
    /// The `Symbol.for` global registry: registry key string → the shared Symbol.
    symbol_registry: rustc_hash::FxHashMap<String, Value>,
    /// Internal prop_key (`@@iterator`, `@@sym:N`, …) → the Symbol value, so a
    /// symbol-keyed own property can be reflected back to its Symbol by
    /// `Object.getOwnPropertySymbols`. Weak for a symbol whose key was never
    /// read (`heap::SymbolKey`).
    symbol_keys: rustc_hash::FxHashMap<String, Value>,
    /// The symbols made since the last collection, which a minor one looks at.
    symbols_fresh: Vec<u32>,
    /// `%Iterator.prototype%` (the shared root of all iterator prototypes; holds
    /// the ES2025 helper methods), `%IteratorHelperPrototype%` (next/return for
    /// lazy helpers, chains to the root), and the `Iterator` constructor.
    iterator_proto_root: u32,
    iterator_helper_proto: u32,
    /// `%GeneratorPrototype%` — the prototype of generator instances: next/return/
    /// throw + @@iterator + @@toStringTag, chaining to %Iterator.prototype% so a
    /// generator inherits the iterator-helper methods (`g().map(...)` etc.).
    gen_proto: u32,
    /// `%AsyncGeneratorPrototype%` — async-generator instances: next/return/throw
    /// (returning Promises) + @@asyncIterator + @@toStringTag, chaining to
    /// %AsyncIteratorPrototype%.
    asyncgen_proto: u32,
    /// The default `Array.prototype[Symbol.iterator]` (the `values` function), so
    /// array destructuring can fast-path plain arrays yet still honour a replaced
    /// `Array.prototype[Symbol.iterator]` (drain via the iterator protocol).
    default_array_iter: Value,
    /// The pristine %ArrayIteratorPrototype%.next (see default_array_iter).
    default_array_iter_next: Value,
    /// The pristine `@@iterator` of the other kinds IterNext and spread walk
    /// positionally (String.prototype / Map.prototype.entries /
    /// Set.prototype.values / %TypedArray%.prototype.values) and the pristine
    /// `next` of the String/Map/Set iterator prototypes (a TypedArray's
    /// iterator is an Array Iterator). See `Vm::builtin_iter_pristine`.
    /// The default `@@iterator` of Set.prototype (`values`), Map.prototype
    /// (`entries`), String.prototype and %TypedArray%.prototype (`values`): the
    /// positional for-of / spread / destructuring shortcuts for those kinds are
    /// taken only while the method GetIterator reads is still this one
    /// (`builtin_iter_pristine`).
    default_set_iter: Value,
    default_map_iter: Value,
    default_string_iter: Value,
    default_ta_iter: Value,
    /// Memo for the prototype half of `builtin_iter_pristine`, per built-in
    /// iterator prototype (Array, Set, Map, String): the heap versions and the
    /// `next` slot/bits of the last successful proof. Pure cache — a hit
    /// re-checks every version and the live `next` bits (an in-place
    /// overwrite bumps no version), so nothing has to invalidate it.
    iter_proto_memo: [std::cell::Cell<construct::IterProtoProof>; 4],
    /// The last proofs that a generator's `next` is the intrinsic
    /// (`Vm::gen_method_pristine`), by the generator's first prototype,
    /// rechecked on every use. A pipeline of generators steps several
    /// generator functions in turn, and one proof was the other's each time.
    gen_next_memo: [std::cell::Cell<construct::GenNextProof>; 16],
    /// The same of a generator's `return`.
    gen_return_memo: [std::cell::Cell<construct::GenNextProof>; 4],
    /// The same of a generator's `@@iterator` (`Vm::gen_iterator_pristine`).
    #[cfg(jit_native)]
    gen_iter_memo: [std::cell::Cell<construct::GenIterProof>; 16],
    /// The generators suspended in a `yield*` whose innermost generator is
    /// being stepped in their stead, outermost first
    /// (`Vm::gen_native_delegate`). Each is reachable from the one before it,
    /// and the first from whoever steps it.
    #[cfg(jit_native)]
    gen_chain: Vec<async_runtime::GenDelegating>,
    /// The same kind of memo for `builtin_iter_fast`'s holder half: per
    /// Array / Set / Map / String prototype, `(heap version + 1, slot)` of
    /// the own `@@iterator` data property last proven to be the default.
    iter_method_memo: [std::cell::Cell<(u32, u32)>; 4],
    /// `array_iter_pristine`'s cheapest proof, the Array memos above reduced
    /// to versions and two slot addresses (`construct::ArrayIterWitness`).
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    array_iter_witness: std::cell::Cell<construct::ArrayIterWitness>,
    /// 4-entry memo of 1-hop Array-subclass prototypes (e.g. `NodeList.prototype`,
    /// `HTMLCollection.prototype`) proven to inherit `arr_proto` with no own
    /// `@@iterator`: `(first_proto_idx, first_proto_ver, holder_idx)`.
    array_subproto_iter_memo: [std::cell::Cell<(u32, u32, u32)>; 4],
    /// The slots of `exec` and `test` in %RegExp.prototype%'s map where
    /// `Vm::regexp_proto_pos` last found them, rechecked by key on every use.
    regexp_proto_slots: [std::cell::Cell<u32>; 2],
    /// Memoized `(version_of(str_proto), match_slot)` for fast intrinsic
    /// `String.prototype.match` verification in fused `str.slice(start).match(re)`.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    str_match_slot_memo: std::cell::Cell<(u32, u32)>,
    /// The single canonical %ThrowTypeError% intrinsic — shared by
    /// Function.prototype.{caller,arguments} and a strict (unmapped) arguments
    /// object's `callee` poison-pill, so all references compare `===`.
    throw_type_error: Value,
    iterator_ctor: u32,
    /// The test262 `$262` host object (0 until set up).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    dollar262: u32,
    /// Whether to install `$262` at all.
    ///
    /// It is a TEST HARNESS object — `agent.start()` spawns detached OS threads
    /// running their own VMs, `createRealm` builds a fresh global, `evalScript`
    /// and `detachArrayBuffer` reach past ordinary JS — and a host running code
    /// it did not write wants none of it. `zipp js` and the test262 runner keep
    /// it; `embed::compile_script` turns it off, because that API exists
    /// precisely for untrusted code.
    pub(crate) host_262: bool,
    /// `%ArrayIteratorPrototype%` — the prototype of Array entries/keys/values
    /// iterators (and the default array `@@iterator`). 0 until set up.
    array_iter_proto: u32,
    /// `%MapIteratorPrototype%` / `%SetIteratorPrototype%` — distinct prototypes so
    /// `getPrototypeOf(map.entries())` differs from a Set/Array iterator's.
    map_iter_proto: u32,
    set_iter_proto: u32,
    string_iter_proto: u32,
    /// The `globalThis` object (an empty Object at this heap index); property
    /// access on it is routed to the global slots by name. 0 until `setup_globals`.
    global_this: u32,
    /// Pre-boxed `Value::heap(global_this).bits()` (or `Value::UNDEFINED.bits()`
    /// while `global_this == 0`), read directly by `cross3_dyn_stub` for sloppy
    /// plain calls.
    #[cfg(jit_native)]
    pub(crate) global_this_bits: u64,
    /// `Math.random()` PRNG state (xorshift64*). Deterministically seeded, so a
    /// program's random sequence is reproducible run-to-run (and JIT-on == off).
    rng_state: u64,
    /// Native JIT tier (`feature = "jit"`): the mature x86-64 multi-tier backend
    /// and the guarded ARM64 integer baseline. Both share this VM's register
    /// window and bail to the interpreter at an exact bytecode ip.
    #[cfg(jit_native)]
    jit: crate::codegen::Jit,
    /// JIT on/off (set from `ZIPP_NOJIT` env var at construction) — lets a
    /// single binary A/B the JIT against the pure interpreter for honest
    /// measurement.
    #[cfg(jit_native)]
    jit_enabled: bool,
    /// The JIT refused rather than only not wanted: `ZIPP_NOJIT`, the
    /// embedder turning it off (`set_jit_enabled(false)`, as the sandbox's
    /// child does), a trace being recorded. The VM's WebAssembly then runs on
    /// wasmi (`Vm::wasm_runtime`). A program that starts interpreted for its
    /// size (`jit_wanted`) or because it compiles lazily still compiles its
    /// WebAssembly: that choice is about its own JavaScript.
    #[cfg(jit_native)]
    jit_refused: bool,
    /// Current native self-recursion depth (guards `jit_self_call`).
    #[cfg(jit_native)]
    jit_recurse_depth: u32,
    /// How deep `jit.hot.call_depth` may go in this VM (`native_call_cap`).
    #[cfg(jit_native)]
    jit_call_cap: u32,
    /// Exact root identities for the current Tier-C native activation. Every
    /// nested activation saves the complete prior state below: frame-free
    /// callable identity must survive GC while native callers are suspended.
    #[cfg(jit_native)]
    jit_tierc_activation: TiercActivationState,
    #[cfg(jit_native)]
    jit_tierc_activation_stack: ActivationRootStack,
    /// One-shot flag a region call helper sets when its bail is NOT a
    /// region-quality signal (depth-cap deopt, or a throw the call legitimately
    /// produced): `try_run_osr` consumes it and skips the deopt-eviction count
    /// for that exit, so legal recursion / caught throws don't evict hot regions.
    #[cfg(jit_native)]
    osr_deopt_exempt: bool,
    /// An iterator and the result object its step gave compiled code that
    /// could not read it (`jit_iter_step_raw`): the interpreter, which resumes
    /// at that step, takes it from here.
    pub(crate) iter_raw_step: (Value, Value),
    /// Heap strings interned AT REGION-COMPILE TIME for the region's multi-char
    /// string `LoadConst`s (their bits are embedded in the native code as
    /// immediates). A GC ROOT: compiled code is not traced, so without this the
    /// embedded strings could be swept and their slots reused while the region
    /// still materializes them. Grows only at compile time; bounded by the
    /// number of string constants across compiled regions.
    #[cfg(jit_native)]
    jit_const_strings: Vec<Value>,
    /// The BigInt literals compiled code embeds that are no immediates, by
    /// function and position; `jit_const_strings` roots them.
    #[cfg(jit_native)]
    jit_big_literals: rustc_hash::FxHashMap<(u32, u32), u64>,
    /// Prefix of `jit_const_strings` already promoted to OLD by prior GCs.
    #[cfg(jit_native)]
    jit_const_strings_old: usize,
    /// Deduplication set for non-extensible watched-table function values rooted
    /// in `jit_const_strings` (e.g. ESM namespace exports like `boolbase.falseFunc`).
    #[cfg(jit_native)]
    pub(crate) const_props_rooted_fns: rustc_hash::FxHashSet<u64>,
    /// Method-inlining (MI) eligibility memo, indexed by unified `func_id`:
    /// `i32::MIN` = not yet computed; `-1` = ineligible (the off-frame evaluator
    /// declines this body's SHAPE — fall to the frame call); `≥ 0` = the
    /// straight-line body length to evaluate. Filled once per fid by
    /// `method_body_inlinable`, so the hot per-call path skips the body re-scan.
    /// Sound because a FuncProto's code is immutable for the program's life.
    #[cfg(jit_native)]
    mi_cache: Vec<i32>,
    /// Runs of each function's body off-frame from a compiled caller, up to
    /// where its own compiled body serves the calls (`Vm::mi_hot`).
    #[cfg(jit_native)]
    mi_runs: Vec<u16>,
    /// B82 `%Function.prototype%` SLOT memo for the `f.call`/`f.apply`/`f.bind`
    /// fast paths: `(fn_proto version when computed, own "call" slot, own
    /// "apply" slot, own "bind" slot)`, `u32::MAX` = no such own key. Slot
    /// INDEXES are version-guarded (a key add/remove/descriptor change bumps
    /// `version_of(fn_proto)`), so the memo skips the per-call key scan; the
    /// slot's VALUE is re-read on every call (an in-place overwrite bumps
    /// nothing — the fn-bits re-read precedent), so `Function.prototype.call = g`
    /// falls back immediately.
    #[cfg(jit_native)]
    ci_pristine: CiPristine,
    /// The PROTOTYPE half of the pristine `ta.length` proof
    /// (`ta_length_is_intrinsic`), memoized in two parts. The shared part,
    /// `ta_len_base`, is `(version of %TypedArray%.prototype%, its own
    /// "length" slot, the built-in getter's Value bits)`; zero bits = not
    /// proven. The per-kind part is the version of that kind's prototype
    /// when it was last proved to carry no own `length` and to inherit from
    /// %TypedArray%.prototype%, valid while its bit in `ta_len_kinds` is
    /// set. The versions cover everything that can re-point or shadow the
    /// chain (a key add, delete or redefinition, and `setPrototypeOf`, each
    /// advance one); the getter is re-read from its slot on every use,
    /// because an in-place accessor swap advances nothing. The receiver half
    /// (own shadow, the instance's [[Prototype]]) is not memoized. See
    /// `Vm::ta_length_fast`.
    ta_len_base: (u32, u32, u64),
    ta_len_kind_ver: [u32; 12],
    ta_len_kinds: u16,
    /// The prototype half of `ta.<method>` (`Vm::ta_proto_method_read`),
    /// memoized like `ta_len_*`: per kind, the version of its prototype when
    /// it was last proved to shadow no `%TypedArray%.prototype` method and to
    /// inherit from %TypedArray%.prototype% (valid while its bit in
    /// `ta_meth_kinds` is set); per method (its `TA_PROTO_METHODS`
    /// position), the version of %TypedArray%.prototype% and the slot its
    /// name was found at. Slot values are re-read on every use.
    ta_meth_kind_ver: [u32; 12],
    ta_meth_kinds: u16,
    ta_meth_slots: Box<[(u32, u32)]>,
    /// The prototype half of `ta_species_default`, per kind: the versions of
    /// the kind's prototype, its constructor and %TypedArray% when proved,
    /// then the prototype's `constructor` slot and %TypedArray%'s `@@species`
    /// slot (their values re-read on every use). `u32::MAX` versions: not
    /// proved.
    ta_species_memo: [(u32, u32, u32, u32, u32); 12],
    /// Pinned register-file capacity: `self.regs` is reserved to this at startup
    /// and NEVER allowed to grow past it (every call/recursion site checks),
    /// so the Vec never reallocates while native JIT code holds a raw pointer
    /// into it. 0 until `reserve_jit_regs` runs (interpreter-only builds ignore
    /// it). Exceeding it throws RangeError — a tighter bound than MAX_FRAMES.
    #[cfg(jit_native)]
    reg_capacity: usize,
    /// One-past-the-end byte address of the pinned register buffer
    /// (`regs.as_ptr().add(reg_capacity) as usize`), 0 until `reserve_jit_regs`
    /// runs. Lets Tier-C / region prologues perform the leaf-inline headroom
    /// check (`regs_end - base >= needed * 8`) inline instead of calling
    /// `jit_regs_fits`.
    #[cfg(jit_native)]
    regs_end_raw: usize,
    /// High-water mark: the largest `regs.len()` ever reached (and thus
    /// initialized). A native self-call window at or below this can be exposed
    /// with `set_len` instead of a zero-filling `resize` — its slots already hold
    /// valid `Value` bits (stale, but the compiled code defs-before-use). This
    /// avoids re-zeroing the callee window on every recursive call once the
    /// recursion has reached its deepest native level. Backing buffer is pinned
    /// (`reserve_jit_regs`) so initialized slots stay valid for the VM's life.
    #[cfg(jit_native)]
    regs_hw: usize,
    /// Mark-sweep GC. `gc_floor` is the first collectable slot: everything below
    /// it (the interned strings + all built-ins allocated during setup) is pinned
    /// and never freed. `gc_lock` > 0 disables collection during native built-ins
    /// that hold un-rooted `Vec<Value>` working sets across a callback re-entry
    /// (array iteration, sort, iterate_to_vec, …). `gc_stress` (ZIPP_GC_STRESS)
    /// forces a collection at every safe point to flush out missed roots/edges.
    gc_floor: u32,
    #[cfg(not(feature = "safe-sandbox"))]
    gc_lock: u32,
    #[cfg(feature = "safe-sandbox")]
    gc_lock: std::rc::Rc<std::cell::Cell<u32>>,
    gc_stress: bool,
    /// Heap slots currently occupied by WeakMap/WeakSet/WeakRef/registry
    /// objects. This is an index only, never a root; the weak phase validates
    /// each slot's current variant and prunes dead/reused entries.
    weak_containers: crate::slot_table::YoungTrackSet,
    /// WeakMap/WeakSet entries written or updated since the last GC: `(container_idx, pos)`
    /// where `pos == usize::MAX` requests a full scan of that container on the next minor.
    /// Entries untouched since the last GC have OLD keys and OLD values, so minor GC
    /// skips them completely (still scanned in full on major GC).
    weak_young_entries: Vec<(u32, usize)>,
    /// Subset of `weak_containers` that are `WeakRef` or `FinalizationRegistry` (typically
    /// tiny/empty), so minor GC never walks long-lived `WeakMap`s in `weak_containers`.
    weak_nonmap_containers: Vec<u32>,
    /// Slots inserted into `key_str_cache` since the last GC (minor-GC delta roots).
    key_str_fresh: Vec<u32>,
    /// Prototype object slots inserted into `prototypes` since the last GC (minor-GC delta roots).
    prototypes_fresh: Vec<u32>,
    /// WeakRef targets kept through the current ECMAScript job by
    /// AddToKeptObjects (constructor and successful deref). Cleared only at a
    /// main-script or microtask boundary.
    kept_alive: rustc_hash::FxHashSet<u64>,
    /// Values a call or embedding entry owns only in Rust locals: arguments before
    /// the callee's frame exists, and results across rendering or a microtask
    /// drain after it is gone. The collector traces this stack while guest
    /// getters and queued jobs run (ZA-05 and the 12 September input-root
    /// regression). Nested entries preserve their caller's stack prefix.
    /// Native built-ins also park their working sets here (getter and trap
    /// results collected across later guest re-entry — spread, rest,
    /// Object.values/entries, CreateListFromArrayLike; 15 September audit).
    host_result_roots: Vec<Value>,
    /// What the interpreter last ran `new` of, by site (`Vm::note_new_site`).
    #[cfg(jit_native)]
    pub(crate) new_sites: Vec<engine::ctor_store::NewSite>,
    /// Node's globals (`lang/js/node`): installed for this run, the partial
    /// lines `process.stdout`/`stderr.write` left, and the function the
    /// run's end calls (a root).
    #[cfg(feature = "node")]
    pub(crate) node_installed: bool,
    #[cfg(feature = "node")]
    pub(crate) node_partial: [String; 2],
    #[cfg(feature = "node")]
    pub(crate) node_exit_hook: Value,
    /// `process.nextTick`'s queue runner (a root), and whether it has work:
    /// ticks run before the microtasks at each checkpoint.
    #[cfg(feature = "node")]
    pub(crate) node_tick_hook: Value,
    #[cfg(feature = "node")]
    pub(crate) node_tick_pending: bool,
    /// The host object, and the CommonJS loader (both roots).
    #[cfg(feature = "node")]
    pub(crate) node_host: Value,
    /// The globals whose names the main script declares for itself, and the
    /// slots files it loads have them in (`Vm::node_outer_slots`).
    #[cfg(feature = "node")]
    pub(crate) node_outer: Vec<(Box<str>, Option<u32>)>,
    #[cfg(feature = "node")]
    pub(crate) node_cjs: Value,
    /// The texts of module files read before they are loaded, by path
    /// (`Vm::module_text`): what deciding a file's format or its requests had
    /// to read is not read, compiled or parsed again.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) module_texts: rustc_hash::FxHashMap<std::path::PathBuf, engine::ModuleText>,
    /// Raw byte output buffer for PHP (`lang/php/vm/php_natives.rs`) when not
    /// streaming directly to OS stdout (tests, HTTP SAPI responses, embedders).
    #[cfg(feature = "php")]
    pub(crate) php_output: Vec<u8>,
    /// Canonical paths already included in this PHP VM (`include_once`/`require_once`).
    #[cfg(feature = "php")]
    pub(crate) php_included: rustc_hash::FxHashSet<String>,
    /// Live GD image buffers indexed by 1-based handle ID (`lang/php/vm/php_gd.rs`).
    #[cfg(feature = "php")]
    pub(crate) php_gd_images: Vec<Option<php_gd::GdImage>>,
    /// Lazy caches & templates for PHP fast natives (`lang/php/vm/php_fast.rs`).
    #[cfg(feature = "php")]
    pub(crate) php_fast: Option<Box<php_fast::PhpFastState>>,
    /// GC-rooted shared copy-on-write empty `PhpArray` singleton (used on `preg_match` misses).
    #[cfg(feature = "php")]
    pub(crate) php_empty_cow_arr: Value,
    /// Buffered stdout/stderr and native handle tables for Rust programs (`lang/rust/vm/rust_natives.rs`).
    #[cfg(feature = "rust")]
    pub(crate) rust_output: Vec<u8>,
    #[cfg(feature = "rust")]
    pub(crate) rust_stderr: Vec<u8>,
    #[cfg(feature = "rust")]
    pub(crate) rust_state: Option<Box<rust_natives::RustVmState>>,
    /// `WebAssembly`'s runtime, made on first use (vm/webassembly).
    #[cfg(feature = "webassembly")]
    pub(crate) wasm: Option<Box<webassembly::WasmRuntime>>,
    /// Bytes of WebAssembly memories and tables the runtime's limiter has
    /// granted (tables at 8 bytes an element). Neither shrinks while the VM
    /// lives, so this is what they hold: the heap audit counts it, and a
    /// growth is admitted against the heap ceiling first
    /// (`webassembly::grow`). Kept on the VM, not in the store, for the audit
    /// to read while a runtime is growing one.
    #[cfg(feature = "webassembly")]
    pub(crate) wasm_resident: usize,
    /// The `WebAssembly` namespace object, and the members its accessors hand
    /// out once the layer has loaded (both roots).
    #[cfg(feature = "webassembly")]
    pub(crate) wasm_ns: Value,
    #[cfg(feature = "webassembly")]
    pub(crate) wasm_layer: Value,
    /// The first exception a `setTimeout` callback let escape. It ends the
    /// event loop and becomes the program's error when the main job itself
    /// completed normally (Node's uncaught-exception exit). Rooted.
    uncaught_timer_throw: Option<Value>,
    /// Dynamically registered plugin native functions (`id >= PLUGIN_NATIVE_BASE`).
    #[cfg(feature = "plugin-host")]
    pub(crate) plugin_natives: Vec<plugin_host::PluginNativeEntry>,
    /// Opaque per-VM state entries owned by loaded plugins.
    #[cfg(feature = "plugin-host")]
    pub(crate) plugin_states: rustc_hash::FxHashMap<u64, plugin_host::PluginStateEntry>,
    /// Last error string recorded by a plugin callback via `vm_throw_error`.
    #[cfg(feature = "plugin-host")]
    pub(crate) plugin_last_error: Option<String>,
    /// Raw stdout buffer populated by `vm_write_output` when `console_sink` is None.
    #[cfg(feature = "plugin-host")]
    pub(crate) plugin_raw_output: String,
}

/// B191 memo widths (hot names; anything else takes the full per-call proof).
pub(crate) const STR_MEMO_NAMES: usize = 32;
pub(crate) const ARR_MEMO_NAMES: usize = 32;

/// Method-name arity of [`Vm::coll_intrinsic_memo`]: get/set/has/add/delete/clear.
pub(crate) const COLL_MEMO_NAMES: usize = 6;

/// A thrown JS value rendered to a message (v1 throws are strings/RangeError).
#[derive(Debug)]
pub struct Thrown(pub String);

impl Thrown {
    /// Share allocation of fixed error messages out of line across all builds
    /// (native, JS WASM, and Lite WASM) so the 900+ cold error branches keep
    /// hot dispatch and native-call functions compact.
    #[cold]
    #[inline(never)]
    pub(crate) fn from_static(message: &'static str) -> Self {
        Self(message.to_owned())
    }

    /// A compile error, thrown from code that compiles at run time. Most of
    /// the compiler's errors are bare text and are SyntaxErrors; the ones
    /// that name their kind (an invalid regular expression, a reserved word
    /// in strict code, `import.meta` outside a module, nesting past the
    /// limit as a RangeError) are thrown as that. Prefixing those again made
    /// `eval("/(/")` throw a SyntaxError whose message began "SyntaxError: ".
    #[cold]
    #[inline(never)]
    pub(crate) fn from_compile_error(e: String) -> Self {
        if e.starts_with("SyntaxError: ") || e.starts_with("RangeError: ") {
            Self(e)
        } else {
            Self::join2("SyntaxError: ", &e)
        }
    }

    /// Out-of-line multi-piece error builder avoiding inline `core::fmt::Arguments`
    /// setup in cold error paths across native, JS WASM, and Lite WASM.
    #[cold]
    #[inline(never)]
    pub(crate) fn join(parts: &[&str]) -> Self {
        let cap: usize = parts.iter().map(|p| p.len()).sum();
        let mut s = String::with_capacity(cap);
        for p in parts {
            s.push_str(p);
        }
        Self(s)
    }

    /// Out-of-line 2-piece error builder avoiding inline `core::fmt::Arguments`
    /// setup in hot interpreter and builtin match arms.
    #[cold]
    #[inline(never)]
    pub(crate) fn join2(a: &str, b: &str) -> Self {
        Self::join(&[a, b])
    }

    /// Out-of-line 3-piece error builder avoiding inline `core::fmt::Arguments`.
    #[cold]
    #[inline(never)]
    pub(crate) fn join3(a: &str, b: &str, c: &str) -> Self {
        Self::join(&[a, b, c])
    }
}

impl<'p> Vm<'p> {
    /// Heap-ceiling re-check inside a native iterator drain; see the
    /// instrumented twin in `instrument.rs`. Nothing to check without a
    /// recorder.
    #[cfg(not(feature = "instrument"))]
    #[inline(always)]
    pub(crate) fn instrument_drain_heap_check(&mut self, _steps: usize) -> Result<(), Thrown> {
        Ok(())
    }
}

/// Units of native work ([`Vm::charge_native_work`]) in one step.
pub(crate) const NATIVE_STEP_UNITS: u64 = 64;

impl<'p> Vm<'p> {
    /// Admit `count` items of `size` bytes that one instruction is about to
    /// take (`instrument_admit_bulk`). Nothing to ask without a recorder.
    #[inline]
    pub(crate) fn admit_bulk(&mut self, count: usize, size: usize) -> Result<(), Thrown> {
        #[cfg(feature = "instrument")]
        self.instrument_admit_bulk(count.saturating_mul(size))
            .map_err(|message| Thrown(message.into()))?;
        #[cfg(not(feature = "instrument"))]
        let _ = (count, size);
        Ok(())
    }

    /// Charge native work that grows with its input to the step budget: a unit
    /// for each element copied, [`NATIVE_STEP_UNITS`] for each property looked
    /// up (`instrument_native_work`).
    #[inline]
    pub(crate) fn charge_native_work(&mut self, units: u64) -> Result<(), Thrown> {
        #[cfg(feature = "instrument")]
        self.instrument_native_work(units)
            .map_err(|message| Thrown(message.into()))?;
        #[cfg(not(feature = "instrument"))]
        let _ = units;
        Ok(())
    }

    /// Bound a loop over `count` guest elements inside one instruction
    /// (`preflight_native_iteration_work`) and charge the step budget for it.
    /// For a count known before the loop; a running total is only bounded.
    #[inline]
    pub(crate) fn admit_native_work(&mut self, count: u64) -> Result<(), Thrown> {
        self.preflight_native_iteration_work(count)?;
        self.charge_native_work(count)
    }

    /// [`Self::admit_native_work`] for a loop that looks each of `count`
    /// indices up as a property (an array-like, an array with an overlay).
    #[inline]
    pub(crate) fn admit_lookups(&mut self, count: u64) -> Result<(), Thrown> {
        self.preflight_native_iteration_work(count)?;
        self.charge_native_work(count.saturating_mul(NATIVE_STEP_UNITS))
    }

    /// Charge a set operation for the elements of the Sets among `sets`, each
    /// of which it may look up.
    pub(crate) fn charge_set_walk(&mut self, sets: &[Value]) -> Result<(), Thrown> {
        let mut elements = 0u64;
        for v in sets {
            if let Some(crate::heap::HeapObj::Set(items)) = v.is_heap().then(|| self.heap.get(v.heap_index())) {
                elements += items.len() as u64;
            }
        }
        self.charge_native_work(elements.saturating_mul(NATIVE_STEP_UNITS))
    }

    /// Bound, charge and watch the memory of a loop that steps an iterator it
    /// does not know the length of; `done` is how many elements it has had.
    #[inline]
    pub(crate) fn bound_native_loop(&mut self, done: u64) -> Result<(), Thrown> {
        self.preflight_native_iteration_work(done)?;
        self.instrument_drain_heap_check(done as usize)
    }

    /// The error for memory the allocator refused: the heap ceiling's own
    /// under a ceiling, a RangeError the guest can catch without one.
    #[cold]
    pub(crate) fn allocation_refused(&mut self) -> Thrown {
        #[cfg(feature = "instrument")]
        if let Some(message) = self.instrument_allocation_refused() {
            return Thrown(message.into());
        }
        Thrown::from_static("RangeError: array allocation failed")
    }
}

impl<'p> Vm<'p> {
    /// May another native re-entry (a nested `run_loop`, a compiled callback's
    /// native entry) not start here? Past the depth cap, or below the floor
    /// of the stack the host declared (`stack_floor`). Every site that either
    /// re-enters or leaves the refusal to `run_loop` asks this one question,
    /// so a fast path never carries on below a floor `run_loop` would refuse.
    #[inline(always)]
    pub(crate) fn reentry_exhausted(&self) -> bool {
        self.run_loop_depth >= MAX_RUN_LOOP_DEPTH || helpers_misc::stack_addr() < self.stack_floor
    }

    /// Execute one guest-controlled native recursion edge under the shared
    /// stack budget. Keeping the increment/decrement in this closure wrapper is
    /// deliberate: both `Ok` and ordinary abrupt completion (`Err`) restore the
    /// counter before control returns to JavaScript, so a caught RangeError does
    /// not poison later operations in the same VM.
    pub(crate) fn with_native_recursion_guard<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Thrown>,
    ) -> Result<T, Thrown> {
        if self.native_recursion_depth >= MAX_NATIVE_RECURSION_DEPTH
            || helpers_misc::stack_addr() < self.stack_floor
        {
            return Err(native_recursion_exceeded());
        }
        self.native_recursion_depth += 1;
        let result = f(self);
        self.native_recursion_depth -= 1;
        result
    }

    /// Run a builtin that another builtin calls (`call_value` with a native
    /// callee, and the natives that recurse into themselves over nested data).
    /// The interpreter's own calls of a builtin do not come this way: they
    /// start from a `run_loop`, which is bounded already.
    #[inline]
    pub(crate) fn with_builtin_call_guard<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Thrown>,
    ) -> Result<T, Thrown> {
        if self.builtin_call_depth >= self.builtin_call_cap
            || helpers_misc::stack_addr() < self.stack_floor
        {
            return Err(native_recursion_exceeded());
        }
        self.builtin_call_depth += 1;
        let result = f(self);
        self.builtin_call_depth -= 1;
        result
    }
}

/// The refusal of the two guards above, out of the generic bodies: one copy of
/// the message's construction, not one per caller.
#[cold]
#[inline(never)]
fn native_recursion_exceeded() -> Thrown {
    Thrown::from_static("RangeError: Maximum call stack size exceeded")
}

/// The recorder for a mutable use outside the dispatch hook: the hook's
/// `step_hot` folded into it first (`Vm::meter_fold`), then the field
/// itself, so the borrow is of the field alone, as `instr_rec.as_mut()` was.
#[cfg(feature = "instrument")]
macro_rules! rec_mut {
    ($vm:expr) => {{
        $vm.meter_fold();
        $vm.instr_rec.as_mut()
    }};
}

// submodules (split from the former monolithic vm.rs)
mod access;
mod async_runtime;
mod builtins;
#[cfg(feature = "census")]
mod census;
#[cfg(feature = "census")]
pub(crate) use census::take_census;
pub(crate) mod clock;
pub(crate) mod eval_arena;
mod dispatch;
mod dispatch_cold;
mod engine;
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub(crate) use engine::{file_url, strip_verbatim, ModuleText};
#[cfg(jit_native)]
pub(crate) use engine::native_ask::{jit_ask_has_own, jit_ask_has_own_call, jit_ask_has_own_read, jit_ask_tag};
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub(crate) use base64::decode_base64;
pub(crate) use engine::large_programs_run_jit;
#[cfg(jit_native)]
pub(crate) use engine::{CTOR_CHAIN_NEW_CLASS_OK, CTOR_CHAIN_PLAIN};
pub(crate) mod host_api;
#[cfg(feature = "plugin-host")]
pub mod plugin_host;
mod indexing_date;
#[cfg(jit_native)]
pub(crate) use construct::instanceof_memo_on as instanceof_memo_enabled;
#[cfg(jit_native)]
pub(crate) use indexing_date::{
    KSM_ABSENT_MASK, KSM_ABSENT_NULL_PROTO, KSM_CLASS_MASK, KSM_CLASS_PRESENT, KSM_ES5_PROTO,
    KSM_IMMUTABLE_KEY, KSM_PURE_SHAPE, KSM_WRITABLE_DATA,
};
/// Step budget, cooperative abort, and the optional execution trace. Off by
/// default: the hook it adds to the inner dispatch loop is not something a
/// `zipp js file.js` run should pay for.
#[cfg(feature = "instrument")]
pub mod instrument;
mod mathjson;
pub(crate) mod natives;
#[cfg(feature = "webassembly")]
pub(crate) mod webassembly;
mod props;
mod setup;
pub(crate) use builtins::builtin_stats;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use dispatch::interp_stats;
mod agents;
mod array_ops;
pub(crate) mod base64;
pub(crate) mod bigint;
mod cldr_alias;
mod cldr_alias_data;
mod cldr_ar_eg;
mod cldr_de;
mod cldr_dtf_en;
mod cldr_en;
mod cldr_ja;
mod cldr_zh;
#[cfg(jit_native)]
mod closure_make_jit;
mod coerce;
pub(crate) use coerce::fmt_i32_buf;
mod coll_compact;
mod collections;
mod const_cache;
mod construct;
#[cfg(all(feature = "meter-only", not(feature = "jit")))]
mod counted_loop;
mod dtf_locale;
mod dtf_pattern;
mod enum_stream;
mod error_stack;
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
mod lite;
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
mod loop_tier;
pub(crate) mod text_codec;
#[cfg(jit_native)]
mod field_stream;
#[cfg(jit_native)]
mod function_literal_jit;
pub(crate) mod gc;
mod helpers_datetime;
mod helpers_json;
#[cfg(jit_native)]
#[repr(C)]
pub(crate) struct ExecSpansCache {
    /// `[start_0, end_0, ..., start_8, end_8]` (`u32::MAX` = unmatched).
    /// Byte offsets when `valid == 1` (ASCII), UTF-16 code-unit offsets when `valid == 2`.
    pub(crate) spans: [u32; 18],
    pub(crate) ngroups: u32,
    pub(crate) s_idx: u32,
    pub(crate) re_idx: u32,
    /// `0` = invalid, `1` = ASCII byte spans, `2` = UTF-16 code-unit spans.
    pub(crate) valid: u32,
    pub(crate) has_named: u32,
    /// UTF-16 code-unit `m.index` (equals `spans[0]` for ASCII; exact UTF-16 offset for non-ASCII).
    pub(crate) match_index_u16: u32,
    pub(crate) subject: Value,
    pub(crate) materialized: Value,
    /// Starting byte offset inside `subject` for fused `str.slice(start).match(re)`
    /// (`0` for whole-string matches).
    pub(crate) slice_start: u32,
}

#[cfg(jit_native)]
impl ExecSpansCache {
    pub(crate) const EMPTY: Self = Self {
        spans: [u32::MAX; 18],
        ngroups: 0,
        s_idx: 0,
        re_idx: 0,
        valid: 0,
        has_named: 0,
        match_index_u16: 0,
        subject: Value::UNDEFINED,
        materialized: Value::UNDEFINED,
        slice_start: 0,
    };
}

mod helpers_misc;
pub(crate) mod helpers_num2;
pub(crate) mod js_pow;
pub(crate) mod helpers_numeric;
mod index_walk;
#[cfg(jit_native)]
pub(crate) mod inline_callback;
mod collate;
mod intl;
#[cfg(jit_native)]
mod iter_jit;
mod iterhelpers;
mod locale_tag;
mod misc_methods;
#[cfg(jit_native)]
pub(crate) use misc_methods::IterStep;
pub(crate) mod native;
#[cfg(jit_native)]
mod object_literal_jit;
#[cfg(all(feature = "meter-only", not(feature = "jit")))]
mod object_loop;
#[cfg(jit_native)]
mod opt_osr;
#[cfg(jit_native)]
mod jit_bigint;
#[cfg(jit_native)]
pub(crate) use jit_bigint::{
    jit_big_binop, jit_big_from_raw, jit_big_low64, jit_big_to_f64, jit_number_slow, jit_to_big, BIG_BINOP_POLL,
};
#[cfg(jit_native)]
pub(crate) use opt_osr::jit_osr_poll;
mod proxy_regexp;
mod segmenter;
mod special_casing;
mod string_ops;
pub(crate) mod temporal;
pub(crate) mod typedarray;
mod values;

pub(crate) use access::htmldda_membership_stats;
pub(crate) use async_runtime::async_inline_await_stats;
pub(crate) use async_runtime::async_job_window_stats;
pub(crate) use async_runtime::async_stats;
pub(crate) use coerce::concat_pair_stats;
pub(crate) use coerce::pad2_concat_stats;
#[cfg(jit_native)]
pub(crate) use coerce::pad2_concat_stats_enabled;
pub(crate) use coerce::pad2_conditional_stats;
pub(crate) use coerce::append_site;
pub(crate) use coerce::SMALL_CONCAT_FLAT_UNITS;
#[cfg(jit_native)]
pub(crate) use coerce::{
    jit_str_append_cursor_begin, jit_str_append_cursor_commit, STR_APPEND_CURSOR_ACC_BITS_OFF,
    STR_APPEND_CURSOR_ACTIVE_OFF, STR_APPEND_CURSOR_FRAME_BYTES,
    STR_APPEND_CURSOR_OUT_CAPACITY_OFF, STR_APPEND_CURSOR_OUT_LEN_OFF,
    STR_APPEND_CURSOR_OUT_PTR_OFF, STR_APPEND_CURSOR_SOURCE_BITS_OFF,
    STR_APPEND_CURSOR_SOURCE_LEN_OFF, STR_APPEND_CURSOR_SOURCE_PTR_OFF,
    STR_APPEND_CURSOR_SOURCE_VERSION_OFF,
};
pub(crate) use gc::gc_gen_stats;
pub(crate) use gc::gc_nursery_stats;
pub(crate) use gc::gc_stats;
pub(crate) use gc::gc_young_budget_stats;
pub(crate) use helpers_misc::call_inline_stats;
pub(crate) use helpers_misc::computed_call_stats;
pub(crate) use helpers_misc::concat_set_stats;
pub(crate) use helpers_misc::cross_decline_stats;
pub(crate) use helpers_misc::cross_fill_stats;
pub(crate) use helpers_misc::hasprop_pin_absent_stats;
pub(crate) use helpers_misc::ic_stats;
pub(crate) use helpers_misc::iter_region_stats;
#[cfg(jit_native)]
pub(crate) use helpers_misc::jit_init_data_prop_dyn;
#[cfg(jit_native)]
pub(crate) use helpers_misc::jit_super_ctor_fetch;
#[cfg(jit_native)]
pub(crate) use helpers_misc::jit_super_ctor_ic;
#[cfg(jit_native)]
pub(crate) use helpers_misc::jit_math_bare_is_intrinsic;
/// Verified global/prototype snapshot guarding a statically pure 1-arg
/// closure factory (`Step 29A`).
#[cfg(jit_native)]
pub(crate) struct PureFactoryInfo {
    pub(crate) deps: Box<[(u32, u64)]>,
    pub(crate) route_epoch: u32,
    pub(crate) arr_proto_ver: u32,
    pub(crate) obj_proto_ver: u32,
}

/// One memoized `(fid, dense prim/str array elements) -> closure` result for
/// a non-escaping call-only factory site (`Step 29A`).
#[cfg(jit_native)]
pub(crate) struct PureFactoryEntry {
    pub(crate) fid: u32,
    pub(crate) arg_idx: u32,
    pub(crate) elems: Box<[u64]>,
    pub(crate) result: Value,
}

#[cfg(jit_native)]
pub(crate) use helpers_misc::jit_shape_set_barrier;
#[cfg(jit_native)]
pub(crate) use helpers_misc::{add_run_salt, jit_add_run_prove, ADD_RUN_PLAIN};
pub(crate) use proxy_regexp::{ITFB_GLOBAL, ITFB_INDICES, ITFB_STICKY, ITFB_UNICODE};
pub(crate) use proxy_regexp::regexp_call_direct_enabled;
#[cfg(jit_native)]
pub(crate) use proxy_regexp::rx_scalar_exec_enabled;
#[cfg(jit_native)]
pub(crate) use proxy_regexp::rx_scalar_matchall_enabled;
pub(crate) use proxy_regexp::rxstats::dump as regexp_result_stats;
pub(crate) use proxy_regexp::rxstats::dump_call_direct as regexp_call_direct_stats;
pub(crate) use proxy_regexp::rxstats::dump_scalar_exec as regexp_scalar_exec_stats;
pub(crate) use proxy_regexp::rxstats::dump_scalar_matchall as regexp_scalar_matchall_stats;
pub(crate) use proxy_regexp::rxstats::dump_string_call_direct as regexp_string_call_direct_stats;
pub(crate) use proxy_regexp::string_regexp_call_direct_enabled;
mod handler_pool;
pub(crate) mod prof;
// ── Node's globals ── for a program the command runs from a file
// (`lang/js/node/`): a module of `vm` for the same reason as Python's below.
#[path = "../lang/js/node/mod.rs"]
pub(crate) mod node;

// ── PHP's half of the VM ── private natives (`__zipp_php_*`).
#[cfg(feature = "php")]
#[path = "../lang/php/vm/php_aes.rs"]
mod php_aes;
#[cfg(feature = "php")]
#[path = "../lang/php/vm/php_fast.rs"]
mod php_fast;
#[cfg(feature = "php")]
#[path = "../lang/php/vm/php_gd.rs"]
mod php_gd;
#[cfg(feature = "php")]
#[path = "../lang/php/vm/php_natives.rs"]
mod php_natives;
// ── Rust's half of the VM ── private natives (`__zipp_rs_*`).
#[cfg(feature = "rust")]
#[path = "../lang/rust/vm/rust_natives.rs"]
mod rust_natives;
// ── Python's half of the VM ── its instructions' semantics, runtime
// tables and library natives. The files live with the rest of the language
// in `lang/python/vm/`; they are modules of `vm` because they implement the
// VM itself and work on its private state.
#[cfg(feature = "python")]
#[path = "../lang/python/vm/prof_py.rs"]
pub(crate) mod prof_py;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_attr.rs"]
mod py_attr;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_ops.rs"]
mod py_ops;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_rt.rs"]
mod py_rt;
#[cfg(all(feature = "python", jit_native, not(feature = "safe-sandbox")))]
pub(crate) use py_rt::py_inst_static_plan;
#[cfg(feature = "python")]
#[cfg_attr(not(jit_native), allow(unused_imports))]
pub(crate) use py_rt::py_frame_guard_start;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_gen.rs"]
mod py_gen;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_in.rs"]
mod py_in;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_json.rs"]
mod py_json;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_lazy.rs"]
mod py_lazy;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_str.rs"]
mod py_str;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_table.rs"]
pub(crate) mod py_table;
#[cfg(feature = "python")]
#[path = "../lang/python/vm/py_tensor.rs"]
mod py_tensor;
#[cfg(any(feature = "python", feature = "php"))]
#[path = "../lang/python/vm/py_zlib.rs"]
mod py_zlib;
pub(crate) use prof::dump as prof_stats;
pub(crate) use temporal::tzdb_version;
pub(crate) mod decorators;
mod ic;

pub(crate) use bigint::*;
#[cfg(jit_native)]
pub(crate) use closure_make_jit::*;
#[cfg(jit_native)]
pub(crate) use field_stream::*;
#[cfg(jit_native)]
pub(crate) use function_literal_jit::*;
pub(crate) use helpers_datetime::*;
pub(crate) use helpers_json::*;
pub(crate) use helpers_misc::*;
pub(crate) use helpers_num2::*;
pub(crate) use helpers_numeric::*;
pub(crate) use ic::{GetAct, SetAct, RET_DISCARD};
#[cfg(jit_native)]
pub(crate) use iter_jit::*;
#[cfg(jit_native)]
pub(crate) use object_literal_jit::*;

impl<'p> Vm<'p> {
    /// Append one console line to its stream, recording the order so
    /// `ScriptState::take_console` can merge the streams chronologically, or
    /// hand it straight to the embedder's console sink when one is set.
    /// Every console emission goes through here.
    #[inline]
    pub(crate) fn push_console_line(&mut self, line: String, to_stderr: bool) {
        // A partial line `process.stdout.write` left begins this one.
        #[cfg(feature = "node")]
        {
            let partial = &mut self.node_partial[to_stderr as usize];
            if !partial.is_empty() {
                let mut joined = std::mem::take(partial);
                joined.push_str(&line);
                return self.push_console_line_raw(joined, to_stderr);
            }
        }
        self.push_console_line_raw(line, to_stderr)
    }

    /// [`Self::push_console_line`] without a partial line to join.
    #[inline]
    pub(crate) fn push_console_line_raw(&mut self, line: String, to_stderr: bool) {
        if let Some(sink) = self.console_sink.as_mut() {
            let stream = if to_stderr {
                ConsoleStream::Stderr
            } else {
                ConsoleStream::Stdout
            };
            sink(stream, &line);
            return;
        }
        if to_stderr {
            self.console_order.push(ConsoleStream::Stderr);
            self.errput.push(line);
        } else {
            self.console_order.push(ConsoleStream::Stdout);
            self.output.push(line);
        }
    }
}

#[cfg(jit_native)]
impl<'p> Vm<'p> {
    /// Canonical VM-wide property key ID (`1..`) for `(func_id, name_idx)` so
    /// megamorphic `(shape, key_id)` / `(first_proto, key_id)` / `(idx, key_id)`
    /// memos are shared across every function in the VM.
    #[inline(always)]
    pub(crate) fn prop_key_id(&mut self, func_id: u32, name_idx: u32) -> u32 {
        let f = func_id as usize;
        let n = name_idx as usize;
        if let Some(id) = self
            .prop_key_cache
            .get(f)
            .and_then(|v| v.get(n))
            .copied()
            .filter(|&id| id != 0)
        {
            return id;
        }
        self.prop_key_id_slow(func_id, name_idx)
    }

    #[cold]
    #[inline(never)]
    fn prop_key_id_slow(&mut self, func_id: u32, name_idx: u32) -> u32 {
        let f = func_id as usize;
        let n = name_idx as usize;
        let existing = {
            let key: &str = self.func(f).string_constants[n].as_str();
            self.prop_key_map.get(key).copied()
        };
        let id = if let Some(id) = existing {
            id
        } else {
            let owned: Box<str> = Box::from(self.func(f).string_constants[n].as_str());
            let next = (self.prop_key_map.len() as u32).saturating_add(1);
            self.prop_key_map.insert(owned, next);
            next
        };
        if self.prop_key_cache.len() <= f {
            self.prop_key_cache.resize_with(f + 1, Vec::new);
        }
        let slot = &mut self.prop_key_cache[f];
        if slot.len() <= n {
            slot.resize(n + 1, 0);
        }
        slot[n] = id;
        id
    }

    #[inline]
    pub(crate) fn prop_key_id_str(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.prop_key_map.get(key) {
            return id;
        }
        let next = (self.prop_key_map.len() as u32).saturating_add(1);
        self.prop_key_map.insert(Box::from(key), next);
        next
    }

    /// Precompute canonical VM-wide property key IDs for every `GetProp`,
    /// `SetProp`, and `CallMethod` string constant in `func_id`, returning a
    /// dense slice indexed by `name_idx` (`0` for unused non-property constants).
    pub(crate) fn build_prop_key_ids(&mut self, func_id: u32) -> Vec<u32> {
        let proto = self.func(func_id as usize);
        let mut out = Vec::new();
        for instr in &proto.code {
            let name = match *instr {
                crate::bytecode::Instr::GetProp { name, .. }
                | crate::bytecode::Instr::SetProp { name, .. }
                | crate::bytecode::Instr::CallMethod { name, .. } => name,
                _ => continue,
            };
            if name as usize >= out.len() {
                if out.is_empty() {
                    out.reserve(proto.string_constants.len().min(32));
                }
                out.resize(name as usize + 1, 0);
            }
            if out[name as usize] == 0 {
                out[name as usize] = self.prop_key_id(func_id, name);
            }
        }
        out
    }
}

/// A module's exports as its parsed source declares them (`Vm::static_export`).
#[cfg(not(feature = "wasm-no-fs-loader"))]
#[derive(Default)]
pub(crate) struct ModuleStaticExports {
    /// Exported name -> whether its own local binding is a `var`.
    pub(crate) own: std::collections::HashMap<String, bool>,
    /// Names exported through a re-export (`export { x } from`, `export * as x`).
    pub(crate) indirect: std::collections::HashSet<String>,
    /// The module has an `export * from`, which may supply any other name.
    pub(crate) star: bool,
    /// The source could not be read or parsed: nothing is known.
    pub(crate) unknown: bool,
    /// Exported names whose binding is a function declaration.
    pub(crate) functions: std::collections::HashSet<String>,
    /// The module's top level only declares (functions, and bindings of
    /// literals and function expressions) and imports nothing, so running it
    /// ahead of its turn is unobservable.
    pub(crate) inert: bool,
}
