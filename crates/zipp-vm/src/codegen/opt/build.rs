//! Tier O's IR and its construction from bytecode.
//!
//! Steps, over the function's reachable blocks in reverse postorder:
//! bytecode liveness per position (frame states name only live registers,
//! phis exist only for live ones), a forward dataflow fixing each live
//! register's representation at every block entry (so a loop's phis know
//! theirs before the loop body is built), then SSA construction: each
//! bytecode op becomes IR values, its operands converted to the
//! representation it computes in, every conversion that can fail a guard
//! with the frame state of the op's own position. A multi-predecessor
//! block gets a phi per live register; each predecessor converts its value
//! to the phi's representation (only widenings: i32 to f64, anything to a
//! boxed value, which cannot fail) before its terminator.
//!
//! A call whose site has one plain user-function callee (`Site`) is
//! inlined when the callee is straight-line code Tier O admits, behind a
//! guard on the callee's function id (and, for a method, the receiver's
//! shape): every guard of the inlined body resumes the interpreter at the
//! call itself, which runs it again whole (the body has no effect to
//! repeat). Any other call is a call-out through the interpreter cache's
//! native helper, with the frame state written into the window first: the
//! callee's arguments, the collector's roots, and where the interpreter
//! goes on if the call throws or declines.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::bytecode::{BitwiseOp, FuncProto, Instr, MathFn};
use crate::value::Value;

use super::super::{ClassStamp, SuperKind, BIG_LIT_BIT, ELEM_ARRAY, ELEM_INTS, ELEM_NUMS, ELEM_PUT};
use super::{MathIntrinsicGuard, PropShapePlan};

/// An SSA value: an index into `Func::insts`.
pub(crate) type V = u32;
/// A block: an index into `Func::blocks` (reverse postorder; 0 the entry).
pub(crate) type B = u32;

/// A value's representation (`Void`: a guard with no value).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Rep {
    I32,
    F64,
    Bool,
    Tagged,
    Void,
    /// A raw machine word (an object's values pointer, `ShapeVals`): never
    /// boxed, never in a frame state or a phi.
    Raw,
}

impl Rep {
    /// The representation that holds both: i32 widens to f64, anything else
    /// mixed is boxed.
    pub(crate) fn join(a: Rep, b: Rep) -> Rep {
        match (a, b) {
            (x, y) if x == y => x,
            (Rep::I32, Rep::F64) | (Rep::F64, Rep::I32) => Rep::F64,
            _ => Rep::Tagged,
        }
    }
}

/// A Number comparison.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

/// Maximum candidate arms for a polymorphic inlined call site (`Site::PolyCall`).
pub(crate) const MAX_POLY_INLINE_ARMS: usize = 4;

/// What the builder knows at a block's start of shapes, atoms, constant
/// objects and globals (the `Builder`'s memos of those names).
type BlockMemos = (Vec<(V, u32, V)>, Vec<(V, V)>, Vec<(V, u32, u32)>, Vec<(u32, V)>);

/// A call site's plain user-function callee(s), from the cross-call plan.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Site {
    Call { fid: u32 },
    /// Polymorphic plain call site: up to `MAX_POLY_INLINE_ARMS` candidate `fid`s,
    /// dispatched via non-deopting `Op::IsFid` branches with an `Op::CallOut` fallback.
    PolyCall {
        fids: [u32; MAX_POLY_INLINE_ARMS],
        len: u8,
    },
    /// An own data method: the receiver's shape and the slot holding it.
    Method { shape: u32, slot: u32, fid: u32 },
    /// A method of the receiver's class (`ClassReadLane`): the receiver's
    /// shape (no own property of the key), its class and that class's
    /// version, and the class-prototype epoch fix which method it is.
    ClassMethod {
        recv_shape: u32,
        class: u32,
        ver: u32,
        epoch: u32,
        fid: u32,
        value: u64,
    },
    /// A `GetProp`'s getter on the receiver's class, with the guards of
    /// `ClassMethod`.
    ClassGetter {
        recv_shape: u32,
        class: u32,
        ver: u32,
        epoch: u32,
        fid: u32,
        value: u64,
    },
    /// Polymorphic same-callee class getter (2..=8 receiver `(shape, class, ver)`
    /// ways in `Inputs::poly_getters`), dispatched via non-deopting `Op::IsClassPoly`.
    ClassGetterPoly {
        epoch: u32,
        fid: u32,
        value: u64,
    },
    /// Polymorphic same-callee class method (2..=8 receiver `(shape, class, ver)`
    /// ways in `Inputs::poly_methods`), dispatched via non-deopting `Op::IsClassPoly`.
    ClassMethodPoly {
        epoch: u32,
        fid: u32,
        value: u64,
    },
    /// A class method or getter that is a different function for different
    /// receivers (`Inputs::class_arms`, the first of them here).
    ClassArms {
        fids: [u32; MAX_POLY_INLINE_ARMS],
        len: u8,
    },
    /// Polymorphic same-callee ES5 prototype getter (`Inputs::proto_getters`),
    /// dispatched via non-deopting `Op::IsProtoPoly`.
    ProtoGetterPoly {
        fid: u32,
    },
    /// Polymorphic same-callee ES5 prototype method (`Inputs::proto_methods`),
    /// dispatched via non-deopting `Op::IsProtoPoly`.
    ProtoMethodPoly {
        fid: u32,
    },
}

impl Site {
    pub(crate) fn single_fid(self) -> Option<u32> {
        match self {
            Site::Call { fid }
            | Site::Method { fid, .. }
            | Site::ClassMethod { fid, .. }
            | Site::ClassGetter { fid, .. }
            | Site::ClassGetterPoly { fid, .. }
            | Site::ClassMethodPoly { fid, .. }
            | Site::ProtoGetterPoly { fid, .. }
            | Site::ProtoMethodPoly { fid, .. } => Some(fid),
            Site::PolyCall { .. } | Site::ClassArms { .. } => None,
        }
    }

    pub(crate) fn for_each_fid(self, mut f: impl FnMut(u32)) {
        match self {
            Site::Call { fid }
            | Site::Method { fid, .. }
            | Site::ClassMethod { fid, .. }
            | Site::ClassGetter { fid, .. }
            | Site::ClassGetterPoly { fid, .. }
            | Site::ClassMethodPoly { fid, .. }
            | Site::ProtoGetterPoly { fid, .. }
            | Site::ProtoMethodPoly { fid, .. } => f(fid),
            Site::PolyCall { fids, len } | Site::ClassArms { fids, len } => {
                for &fid in &fids[..usize::from(len)] {
                    f(fid);
                }
            }
        }
    }

    fn method(self) -> bool {
        !matches!(self, Site::Call { .. } | Site::PolyCall { .. })
    }
}

/// Slow-path strategy for `Op::GetPropShape` and `Op::GetPropPoly`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PropSlow {
    /// Deopt to the op's frame state on shape miss.
    Deopt,
    /// Top-level `GetProp`: out-of-line megamorphic probe then `jit_opt_get_prop_slow`.
    Top { ip: u32, packed: u64 },
    /// Inlined callee `GetProp`: out-of-line `mega_prop_full(r8d = -1)` then pure
    /// `jit_inline_mega_get_prop`, deopting to `call_fs` only on getters/Proxy/non-heap.
    InlineMega {
        allow_getter: bool,
        key_id: u32,
        callee_fid: u32,
        callee_ip: u32,
        name: u32,
    },
}

/// What a compile knows besides the function: its property and call sites,
/// and the bodies of the callees it may inline (each with its own
/// property plan).
/// What a register held when a loop's body was planned (`OsrEntry::kinds`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OsrKind {
    Boxed,
    Int,
    Double,
}

/// The loop a body is built for instead of a whole call (`super::osr`): it is
/// entered at the loop's head over the live window of the running call, and
/// leaves for the interpreter wherever control leaves the loop.
#[derive(Clone)]
pub(crate) struct OsrEntry {
    pub(crate) head: u32,
    /// The loop's last back-edge.
    pub(crate) end: u32,
    /// By register, for the ones live at the head: a Number is unboxed once at
    /// the entry, behind a guard, where the loop keeps it as one.
    pub(crate) kinds: Vec<OsrKind>,
}

pub(crate) struct Inputs<'a> {
    /// The loop to build, or the whole function.
    pub(crate) osr: Option<&'a OsrEntry>,
    pub(crate) prop_shape: &'a PropShapePlan,
    pub(crate) sites: &'a FxHashMap<usize, Site>,
    pub(crate) callees: &'a FxHashMap<u32, super::OptCallee<'a>>,
    /// The function's string constants, as the shared strings Tier C loads.
    pub(crate) const_strs: &'a FxHashMap<u32, u64>,
    /// The intrinsic `Math` and its methods, as compiled code proves them.
    pub(crate) math: Option<MathIntrinsicGuard>,
    /// The sites earlier bodies of the function deopted at
    /// (`FrameState::why`): built here without the speculation that failed.
    pub(crate) generic: Option<&'a rustc_hash::FxHashSet<u32>>,
    /// The `New` sites with Tier C's allocation lane (`CrossSite::new_lane`).
    pub(crate) new_lanes: &'a FxHashMap<usize, &'static super::super::NewLanePlan>,
    /// `OptCallees::class_values` and `super_parents`.
    pub(crate) class_values: &'a FxHashMap<u32, (u64, ClassStamp)>,
    pub(crate) super_parents: &'a FxHashMap<u32, (u32, u64, ClassStamp)>,
    /// `OptCallees::poly`.
    pub(crate) poly: &'a FxHashMap<usize, Vec<(u32, u32)>>,
    pub(crate) supers: &'a super::super::SuperPlan,
    /// Polymorphic same-FID class getters and methods (`OptCallees::poly_getters/poly_methods`).
    pub(crate) poly_getters: &'a super::super::ClassPolyPlan,
    pub(crate) poly_methods: &'a super::super::ClassPolyPlan,
    pub(crate) class_arms: &'a FxHashMap<usize, Vec<super::super::ClassPolyLane>>,
    /// Polymorphic ES5 prototype getters, methods, and inherited data (`OptCallees::proto_*`).
    pub(crate) proto_getters: &'a super::super::ProtoPolyPlan,
    pub(crate) proto_methods: &'a super::super::ProtoPolyPlan,
    pub(crate) proto_data: &'a super::super::ProtoPolyPlan,
    /// Constant own-data primitive properties on `const_watched_objs` (`ip -> (oidx, ver, bits)`).
    pub(crate) const_props: &'a FxHashMap<usize, (u32, u32, u64)>,
    /// Constant-key shaped `GetIndex` plans (`ip -> KeyedGetPlan`).
    pub(crate) keyed_get: &'a FxHashMap<usize, super::KeyedGetPlan>,
    /// Constant-key shaped writable `SetIndex` plans (`ip -> KeyedGetPlan`).
    pub(crate) keyed_set: &'a FxHashMap<usize, super::KeyedGetPlan>,
    /// Constant-string `HasProp` inline shape IC plans (`ip -> HasPropPlan`).
    pub(crate) has_prop: &'a FxHashMap<usize, super::HasPropPlan>,
    /// Zero-arg `new Map()` / `new Set()` sites (`ip -> (ctor_bits, is_set)`).
    pub(crate) new_empty_colls: &'a FxHashMap<usize, (u64, bool)>,
    /// `OptCallees::news`.
    pub(crate) news: &'a FxHashMap<usize, super::NewSite>,
    pub(crate) statics: &'a FxHashMap<usize, super::super::StaticSite>,
    /// Native-to-native `SuperCtor` plans (`ip -> &'static SuperCtorPlan`).
    pub(crate) super_ctors: &'a FxHashMap<usize, &'static super::super::SuperCtorPlan>,
    /// Pure property-append (`AddWay`) `SetProp` sites (`OptCallees::add_sets`).
    pub(crate) add_sets: &'a rustc_hash::FxHashSet<usize>,
    /// Whether cold `<stub:mega_prop>` hits may harvest `(shape, slot)` ways.
    pub(crate) harvest_poly: bool,
    /// Constant enum-object switch jump-table plans keyed by chain start ip.
    pub(crate) enum_switches: &'a FxHashMap<usize, super::super::EnumSwitchPlan>,
    /// Global slots not directly routable at compile time.
    pub(crate) slow_global_loads: &'a rustc_hash::FxHashSet<u32>,
    /// Tier C per-IP arithmetic type feedback (`ARITH_FB_DOUBLE` / `ARITH_FB_OTHER`).
    pub(crate) arith_fb: Option<&'a [u8]>,
    /// `Jit::ta_site_kinds`.
    pub(crate) ta_kinds: &'a [u8],
    /// `Env::param_ints`.
    pub(crate) param_ints: u64,
    /// Statically proven plain closure plans (`CallableMakePlan::plain_closures`).
    pub(crate) plain_closures: &'a FxHashMap<usize, super::super::PlainClosurePlan>,
    /// Statically proven plain capture-free function plans (`CallableMakePlan::plain_makefunc`).
    pub(crate) plain_makefunc: &'a FxHashMap<usize, u32>,
    /// Helper addresses + compile-time `atoms` snapshot (`HeapHelpers::is_atom_bits`).
    pub(crate) heap: &'a super::super::HeapHelpers,
    /// `CompilePlans::atoms` and `CompilePlans::lit_shapes`.
    pub(crate) atoms: &'a super::super::AtomSet,
    pub(crate) lit_shapes: &'a super::super::LitShapes,
    /// Cross-call and class-read plans plus already-proven non-D3 functions,
    /// used to gate D3 probes on normal Tier O call sites.
    pub(crate) cross_plan: &'a super::CrossCallPlan,
    pub(crate) class_read: &'a super::ClassReadPlan,
    pub(crate) opt_non_d3: &'a rustc_hash::FxHashSet<u32>,
    /// Immutable evaluated ES module `const` global values (`gidx -> Value bits`).
    pub(crate) const_globals: &'a FxHashMap<u32, u64>,
    /// `OptCallees::callbacks`.
    pub(crate) callbacks: &'a FxHashMap<usize, (u8, u32)>,
    /// `OptCallees::folded_globals`.
    pub(crate) folded_globals: &'a rustc_hash::FxHashSet<u32>,
    /// Verified `func_id`s for folded `const_globals` holding user functions/closures.
    pub(crate) const_global_fids: &'a FxHashMap<u64, u32>,
    /// Folded `const_props` function `Value` bits rooted in `Vm::jit_const_strings`.
    pub(crate) const_rooted_fns: &'a rustc_hash::FxHashSet<u64>,
    pub(crate) const_identity_bits: &'a rustc_hash::FxHashSet<u64>,
    /// `OptCallees::const_key_texts` and `keyed_lits`.
    pub(crate) const_key_texts: &'a FxHashMap<u64, Box<str>>,
    pub(crate) keyed_lits: &'a FxHashMap<usize, Vec<(u32, u64)>>,
    /// `OptCallees::const_syms`.
    pub(crate) const_syms: &'a rustc_hash::FxHashSet<u64>,
}

/// A question of `vm/engine/native_ask.rs`, by the name that is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    /// `o.hasOwnProperty(k)`.
    HasOwn,
    /// `f.call(o, k)`, where `f` may be `hasOwnProperty`.
    HasOwnCall,
    /// `f.call(x)`, where `f` may be `Object.prototype.toString`.
    TagCall,
    /// The read of `o.hasOwnProperty`, apart from its call.
    HasOwnRead,
}

impl Ask {
    pub(crate) fn of(p: &FuncProto, i: &Instr) -> Option<Self> {
        let (name, argc) = match *i {
            Instr::CallMethod { name, argc, .. } => (name as u32, argc),
            Instr::CallWithThis { name, argc, .. } if name != crate::bytecode::NO_NAME => (name, argc),
            Instr::GetProp { name, .. } => {
                let read = p.string_constants.get(name as usize)? == "hasOwnProperty";
                return read.then_some(Ask::HasOwnRead);
            }
            _ => return None,
        };
        match (p.string_constants.get(name as usize)?.as_str(), argc) {
            ("hasOwnProperty", 1) => Some(Ask::HasOwn),
            ("call", 2) => Some(Ask::HasOwnCall),
            ("call", 1) => Some(Ask::TagCall),
            _ => None,
        }
    }
}

/// The registers of a call Tier C's emitted cross-call lanes make ahead of
/// the call-out's helper (`Func::cross` holds their plans).
#[derive(Clone, Copy, Debug)]
pub(crate) enum CallLane {
    None,
    /// A guarded, nested method call in void tail position. Its arguments
    /// exist in SSA only. A decline resumes the original outer call.
    InlineTail {
        fid: u32,
        callee_v: V,
        this_v: V,
        args_v: [Option<V>; 3],
    },
    /// `Call` (no `this`) or `CallWithThis`: the site's arms.
    Plain {
        callee: u16,
        callee_v: V,
        this: Option<u16>,
        this_v: Option<V>,
        arg_base: u16,
        args_v: [Option<V>; 3],
        dst: u16,
        d3_probe: bool,
        /// The pure prefix of this callee was already inlined.
        partial_fallback: bool,
        /// Optional loop-hoisted `(TryD3Target(callee_v), ReadD3EvictGen)` pair
        /// validated against `JitHotTables::d3_evict_gen` in one L1 compare.
        d3_cached: Option<(V, V)>,
    },
    /// `CallMethod`: a dedicated helper for its name (`intr`), then the
    /// own-method lane, class-method arms, and inline megamorphic lookup.
    Method {
        obj: u16,
        obj_v: V,
        arg_base: u16,
        args_v: [Option<V>; 4],
        dst: u16,
        intr: Option<MethodIntr>,
        mega_ok: bool,
        d3_probe: bool,
        class_proven: bool,
    },
    /// `GetProp` read by its slow helper: Tier C's inline proto/class/cache
    /// fast paths first (`Func::ic_sites`), receivers of any kind, chains
    /// included. `obj_v` is flushed to `[rbx + 8*obj]` before the probe; full
    /// frame state is deferred until probe decline / getter invocation.
    Prop {
        obj: u16,
        obj_v: V,
        dst: u16,
        name: u32,
        is_call: bool,
        is_apply: bool,
        is_last_index: bool,
        is_size: bool,
        is_groups: bool,
        str_char_code_at: bool,
        str_slot_ptr: u64,
        arr_slot_ptr: u64,
        kind_idx: Option<u8>,
        class_proven: bool,
    },
    /// `SetProp` written via Tier C's inline cache probe + `mega_set_prop_stub`
    /// first (`Func::ic_sites`), falling back to `jit_set_prop_slow`.
    /// `obj_v`/`val_v` are flushed before the probe; full frame state is
    /// deferred until probe decline.
    SetProp {
        obj: u16,
        obj_v: V,
        val: u16,
        val_v: V,
        name: u32,
        is_last_index: bool,
    },
    /// `CallMethodComputed` (`obj[key](args...)`): zero-FFI `<stub:keyed_get_pure>`
    /// + `<stub:cross3_dyn>` fast path ahead of `jit_call_method_computed_dense`.
    Computed {
        obj: u16,
        key: u16,
        arg_base: u16,
        dst: u16,
    },
    /// `f(...list)` / `o.m(...list)`: `<stub:spread_dyn>` over the argument
    /// list ahead of the helper.
    Spread {
        callee: u16,
        this: Option<u16>,
        args: u16,
        dst: u16,
    },
}

/// Execution mode for `Op::RegExpMethod` (`Exec` / `Match`), refined by `hoist::optimize_regexp_exec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegExpExecMode {
    /// Ordinary `re.exec(s)` / `s.match(re)` returning a real JS match Array or `null`.
    Normal,
    /// Escape-free boolean-only `re.exec(s)` / `s.match(re)` (only nullness/truthiness observed):
    /// returns `Value::TRUE` on match or `Value::NULL` on miss without allocating.
    BoolOnly,
    /// Escape-free span-cached `re.exec(s)` / non-global `s.match(re)`: stores capture spans
    /// in `Vm::exec_spans` and returns `Value::TRUE` on match / `Value::NULL` on miss; consumers
    /// read spans via `Op::RegExpSpan*` and cold bails materialize the real Array/groups on demand.
    Spans {
        req_len_mask: u16,
        req_num_mask: u16,
        req_str_mask: u16,
        allow_named: bool,
        require_arr_iter: bool,
    },
    /// Escape-free `[...s.matchAll(re)].length` count fusion: returns the raw
    /// match count (`0..=i32::MAX`) without allocating a cloned `RegExp`,
    /// `RegExpStringIterator`, result `Array`, match `Array`s, or captures,
    /// recording Annex-B statics once for the final match if `count > 0`.
    CountOnly,
    /// Direct global `s.match(re).length`. A miss must replay the original
    /// call so the property access on null throws at the correct bytecode.
    CountNonEmpty,
}

/// A method a `CallMethod` makes through one of Tier C's dedicated pure
/// helpers by its name and arity, before the general route: the helper
/// declines, before any effect, a receiver it is not for (a user `push`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum MethodIntr {
    CharCodeAt,
    IndexOf,
    Push,
    /// `substring` / `slice`, the helper's mode bits.
    Substring(i32),
    Get,
    Has,
    /// Map/Set `set`, `clear`, `add`, `delete`: the helper's op, and argc.
    Mutate(i32, u16),
    Upper,
    Pop,
    /// Dedicated 1-arg string helper (`charAt`, `at`, etc.) via `str_unit_helper`.
    StrUnit(u64),
    /// String/Array builtin via `jit_str_method` (`builtin_lane_packed`).
    StrArrBuiltin(u32),
    /// Dense Array mutator via `jit_array_mutate` (`shift`/`unshift`/`splice`/`reverse`/`fill`).
    ArrMutate(u8, u16),
    /// Effectful callback driver, with the ordinary caller window flushed.
    ArrCallback(u8, u16),
    /// `fn.call(thisArg, ...)` via `fn_call_dyn_stub` -> `cross3_dyn_stub`.
    FnCall(u16),
    /// `fn.apply(thisArg, argArray)` via `fn_apply_arr_stub`/`fn_apply_dyn_stub` -> `cross3_dyn_stub`.
    FnApply(u16),
    /// `fn.apply(thisArg, rest)` in a `proto_rest_apply_only` function: unpacks
    /// a zero-alloc `TAG_INT` rest token in `rreg` directly to `fn_apply_dyn`,
    /// materializing the real Array lazily only on decline.
    FnApplyRest(u16),
    /// Non-global, non-sticky `re.test(flatStr)` via zero-GC `jit_d3_regexp_test_method`.
    RegExpTest,
    /// Pristine `DataView.prototype.{get,set}*` via `jit_dv_method_call` (Step 49A).
    DataView(u8, u16),
}

impl MethodIntr {
    /// True when the helper never allocates, triggers GC, throws, or runs JS,
    /// so only `obj` and `args[0..argc]` need to be flushed to the window
    /// before calling it and full `write_state` can be deferred until decline.
    #[inline]
    pub(crate) fn is_pure_no_gc(self) -> bool {
        matches!(
            self,
            MethodIntr::CharCodeAt
                | MethodIntr::IndexOf
                | MethodIntr::Get
                | MethodIntr::Has
                | MethodIntr::Pop
                | MethodIntr::RegExpTest
                | MethodIntr::DataView(0..=7 | 10..=17, _)
        )
    }
}

/// `MethodIntr` for a method `key` called with `argc` arguments, as Tier C
/// picks its lanes (`proto_mem`'s `CallMethod`).
fn method_intr(key: &str, argc: u16) -> Option<MethodIntr> {
    let one_arg_substring = super::super::substring1_intrinsic_enabled();
    if let Some(m) = match (key, argc) {
        ("charCodeAt", 1) => Some(MethodIntr::CharCodeAt),
        ("indexOf", 1) => Some(MethodIntr::IndexOf),
        ("push", 1) => Some(MethodIntr::Push),
        ("substring" | "slice", 2) | ("substring" | "slice", 1) if argc == 2 || one_arg_substring => {
            Some(MethodIntr::Substring((key == "slice") as i32 | (((argc == 1) as i32) << 1)))
        }
        ("get", 1) => Some(MethodIntr::Get),
        ("has", 1) => Some(MethodIntr::Has),
        ("set", 2) | ("clear", 0) | ("add", 1) | ("delete", 1)
            if super::super::proto_mem::tierc_coll_mutate_enabled() =>
        {
            let op = match key {
                "set" => 0,
                "clear" => 1,
                "add" => 2,
                _ => 3,
            };
            Some(MethodIntr::Mutate(op, argc))
        }
        ("toUpperCase", 0) if super::super::proto_mem::tierc_string_upper_enabled() => Some(MethodIntr::Upper),
        ("pop", 0) => Some(MethodIntr::Pop),
        ("call", n) if n <= 256 => Some(MethodIntr::FnCall(n)),
        ("apply", n) if n <= 256 => Some(MethodIntr::FnApply(n)),
        ("test", 1) => Some(MethodIntr::RegExpTest),
        _ => None,
    } {
        return Some(m);
    }
    if argc == 1 {
        if let Some(h) = crate::vm::str_unit_helper(key) {
            return Some(MethodIntr::StrUnit(h as u64));
        }
    }
    if let Some(packed) = crate::vm::builtin_lane_packed(key, argc) {
        return Some(MethodIntr::StrArrBuiltin(packed));
    }
    if let Some(op) = crate::vm::arr_mutate_op(key, argc) {
        return Some(MethodIntr::ArrMutate(op, argc));
    }
    if let Some(memo) = crate::vm::arr_callback_memo(key, argc) {
        return Some(MethodIntr::ArrCallback(memo, argc));
    }
    if (1..=3).contains(&argc)
        && super::super::proto_mem::tierc_dv_lane_enabled()
        && super::opt_dv_intr_enabled()
    {
        if let Some(slot) = crate::vm::typedarray::dataview_proto_slot(key) {
            return Some(MethodIntr::DataView(slot as u8, argc));
        }
    }
    None
}

/// A helper's address, for a call-out.
fn helper(f: *const ()) -> u64 {
    f as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StrAddMode {
    Inline,
    Field,
}

#[derive(Clone, Debug)]
pub(crate) enum Op {
    ConstI32(i32),
    ConstF64(f64),
    ConstBool(bool),
    ConstTagged(u64),
    /// The window's register at entry: `this` or a parameter.
    Param(u16),
    /// Inputs in the block's `preds` order.
    Phi(Vec<V>),
    I32ToF64(V),
    /// A Number unboxed (an Int converted); anything else fails the guard.
    TaggedToF64(V),
    /// ToInt32 of a double; NaN, the infinities and |x| >= 2^63 fail.
    F64ToI32(V),
    /// ToInt32 of a boxed Number (an Int as it is), as `F64ToI32`;
    /// anything but a Number fails.
    TaggedToI32(V),
    /// Exact int32 unbox of a boxed value: succeeds ONLY for `Value::is_int`
    /// (tag `0x7FF9`); any double or non-number deopts.
    TaggedToI32Exact(V),
    /// `a >>> k` for a constant `k` in 1..=31, which always fits an i32.
    /// (By 0, of a Bool: the i32 0 or 1 it is in its register.)
    UshrI(V, u8),
    /// Any representation boxed (a double by `Value::num`'s rule).
    Box(V),
    /// A boxed value's truthiness (a heap value's through `jit_truthy`).
    TaggedTruthy(V),
    F64Truthy(V),
    I32Truthy(V),
    AddF(V, V),
    SubF(V, V),
    /// `a + b` / `a - b` / `a + k` on i32s; an overflow fails, unless the
    /// result is observed only through ToInt32 (`wrap`, Tier C's
    /// `trunc_only_arith_ips` proof), where it wraps.
    AddI(V, V, bool),
    SubI(V, V, bool),
    AddIK(V, i32, bool),
    /// `a % b` on i32s. Fails for a divisor of 0 or -1 (NaN, and the one
    /// quotient that does not fit) and for a zero of a negative dividend (-0).
    ModI(V, V),
    MulF(V, V),
    DivF(V, V),
    NegF(V),
    /// `&`, `|`, `^`, `<<`, `>>` on i32s.
    Bit(BitwiseOp, V, V),
    /// `a >>> b`, a Number.
    UshrF(V, V),
    CmpF(Cmp, V, V),
    /// A compare of two i32s.
    CmpI(Cmp, V, V),
    /// Signed inclusive integer range check `lo <= x && x <= hi` (`lo <= hi`),
    /// emitted via one unsigned compare `(x.wrapping_sub(lo) as u32) <= (hi.wrapping_sub(lo) as u32)` (Step 38A).
    InRangeI(V, i32, i32),
    /// 64-bit integer equality bitmask check over a dense span `<= 63`
    /// (`d = x - base; d <= span && ((mask >> d) & 1) != 0`, `mask != 0`, Step 39A).
    /// Supports both `Rep::I32` and `Rep::Tagged` (exact IEEE-754 `f64` parity).
    InBitmaskI(V, i32, u64),
    /// `===` (true) or `!==` of two booleans.
    CmpB(bool, V, V),
    NotB(V),
    /// `===` (true) or `!==` of two boxed values; two different heap values
    /// (strings may be equal) fail.
    #[allow(dead_code)]
    StrictEqT(bool, V, V),
    /// An own data property read behind the receiver's shape; anything else
    /// follows `slow` (`Deopt`, top-level `GetProp` call-out, or inlined
    /// megamorphic lookup).
    GetPropShape {
        obj: V,
        shape: u32,
        slot: u32,
        slow: PropSlow,
    },
    /// The `done` (a Bool) of the step this body returns the value of, or
    /// `ITER_RAW` (an I32) when it returns a result object
    /// (`hoist::iter_results`). Written where the caller reads it
    /// (`JitHotTables::iter_done`).
    IterDone(V),
    /// An object literal of a known plan and shape (Tier C's baked form):
    /// a ready object filled directly from SSA `vals` (deferring window flush
    /// to cold `jit_finalize_object_thin` on ready-pool miss).
    Literal {
        inlined: bool,
        plan_ptr: u64,
        shape: u32,
        val_base: u16,
        count: u16,
        ip: u32,
        vals: Vec<V>,
    },
    /// A small dense array literal (`<= READY_ARRAY_CAP`) filled directly from
    /// SSA `vals` via `ready_arrays` (both windowed Tier O and Pure D3), falling
    /// back to `jit_new_array` on empty pool or GC stress.
    NewArrayLit {
        vals: Vec<V>,
        ip: u32,
        a: u64,
        b: u64,
        /// In a callee's body, which has no window for the helper: a miss
        /// runs the whole call again.
        inlined: bool,
    },
    /// Stands for an instance under construction in line (`Virt`). In no
    /// block, and read by no op of a body that was built.
    Unmade,
    /// The callee of a `New` built in line is `plan`'s still (`callee`: its
    /// value, when that is not known) and nothing its proof read has moved.
    GuardNew {
        callee: Option<V>,
        plan: &'static super::super::NewLanePlan,
    },
    /// A plain Array iterates as the built-in one does: what `Op::IterToArray`
    /// asks of one made in this body (`hoist::local_array_lists`).
    GuardArrIter,
    /// The Array has the prototype it was made with.
    GuardArrProto(V),
    /// An Array that has nothing of its own but elements (`Op::ArrBase`'s
    /// question, whose answer no append changes).
    GuardArr(V),
    /// The function is the built-in one, for an Array with nothing of its own
    /// by that name.
    GuardArrayFn(ArrayFn),
    /// The two are not one object.
    GuardNotSame(V, V),
    /// `StoreGlobal` of the slot may be made as it is: it is routed where it
    /// was and out of its TDZ. The store itself follows with no frame state
    /// (`Virt::stores`).
    GuardGlobalSet(u32),
    /// The values of an instance made before they were known, because it is in
    /// one of them (`Builder::inline_new`). Nothing has read it yet.
    InitInst { obj: V, vals: Vec<V> },
    /// The instance a construction built in line made (`Builder::inline_new`):
    /// a ready object of `plan`'s shape and class with these values. Out of
    /// ready objects, the `New` at `ip` runs as a call (`inlined`: the call it
    /// is inside does).
    NewInst {
        vals: Vec<V>,
        plan: &'static super::super::NewLanePlan,
        inlined: bool,
        ip: u32,
        packed: u64,
        argc: u16,
    },
    /// An array or object literal at `ip` through its allocating helper
    /// (`jit_new_array`, `jit_finalize_object`: `vm`, window, `a`, `b`),
    /// which reads its values from the window the frame state fills.
    AllocOut { helper: u64, ip: u32, a: u64, b: u64 },
    /// `obj.length` with no shape plan: a dense Array's through its mirror,
    /// else a string's / Array's / TypedArray's through `quick_len`, else
    /// either a deopt (`pure_deopt: true`, unlocking LICM/GVN) or `GetProp`
    /// call-out (`pure_deopt: false`, after deopting on a generic receiver).
    Length { obj: V, ip: u32, packed: u64, pure_deopt: bool },
    /// Hoistable non-deopting string prefix check for `str.charCodeAt(idx)`:
    /// verifies `obj` is a heap String and `%String.prototype%.charCodeAt` is
    /// unpatched, returning `upvals_mirror[oidx]` (`> 1` flat ASCII ptr, `< 0`
    /// packed 1..=8B ASCII, `0`/`1` slow) as `Rep::Raw`.
    CharCodeStr(V),
    /// Deopting string guard for split `GetProp(obj, "charCodeAt")`: proves
    /// `obj` is a heap String (flattening a `Cons` rope if needed) and
    /// `%String.prototype%.charCodeAt` is unpatched, returning the same
    /// `Rep::Raw` mirror word as `CharCodeStr` (which GVN reuses at the
    /// matching `CallWithThis`) and deopting on non-strings / patched proto.
    GuardCharCodeStr(V),
    /// The same for the boot method `StrFn`: `obj` is a String, and its mirror
    /// word is the answer (0 or 1 for text only the helper reads).
    GuardStrFn(V, StrFn),
    /// `obj.startsWith(lit, at)`, or `obj.endsWith(lit)` for `end`, where
    /// `GuardStrFn` holds and `ptr` is its answer. `bits` is the String `lit`.
    StrHas { ptr: V, obj: V, at: Option<V>, lit: StrLit, bits: u64, end: bool },
    /// Deopts unless `%DataView.prototype%`'s accessor `slot`
    /// (`native::DV_PROTO_METHODS`) is the boot one (`DvFacts`).
    DvIntrinsic { slot: u8 },
    /// The address of the DataView `obj`'s first byte, through its
    /// `Vm::dv_windows` slot; deopts for anything a window cannot describe
    /// (another object, a view with own properties, a resizable buffer).
    DvBase(V),
    /// The byte length of the view whose `DvBase` is `base`.
    DvLen { obj: V, base: V },
    /// A numeric accessor of the view `obj` (`base`, `len`: its `DvBase` and
    /// `DvLen`) at byte `pos`, `le` a Bool; `kind` indexes `TA_KINDS`. Deopts
    /// out of bounds, and for a Uint32 past i32 when the result is an i32.
    /// `obj` stays an operand so that a collection keeps the buffer.
    DvGet { obj: V, base: V, len: V, pos: V, le: V, kind: u8 },
    /// The setter: `val` an i32 for an integer kind, else an f64.
    DvSet { obj: V, base: V, len: V, pos: V, val: V, le: V, kind: u8 },
    /// The address of the first element of the typed array `obj` of `kind`
    /// (`TA_KINDS`, a number's), through its `Vm::ta_read_cache` slot; deopts
    /// for anything else, a resizable or immutable buffer included.
    TaBase { obj: V, kind: u8 },
    /// The element count of the typed array whose `TaBase` is `base`.
    TaLen { obj: V, base: V, kind: u8 },
    /// An element, an i32 for an integer kind (a Uint32's bits) and an f64
    /// for the rest; deopts out of bounds. `obj` as in `DvGet`.
    TaGet { obj: V, base: V, len: V, key: V, kind: u8 },
    /// `val` an i32 for an integer kind (of Uint8Clamped, an f64 too), else
    /// an f64. Nothing is written out of bounds.
    TaSet { obj: V, base: V, len: V, key: V, val: V, kind: u8 },
    /// The address of the first element of the Array `obj`, by its mirror
    /// entry (`Heap::arr_mirror`); deopts for anything whose elements an
    /// entry cannot answer for.
    ArrBase(V),
    /// The entry's length.
    ArrLen { obj: V, base: V },
    /// An element. Boxed, `undefined` for a hole or past the end, a deopt when
    /// a prototype might answer; as an I32 or F64, a deopt for any element
    /// that is none. `obj` as in `DvGet`.
    /// `full`: where there is no element it fails.
    ArrGet { obj: V, base: V, len: V, key: V, full: bool },
    /// Overwrites an element, which moves nothing; deopts for a hole or past
    /// the end.
    ArrSet { obj: V, base: V, len: V, key: V, val: V },
    /// How many elements a callback of the array method `kind` that runs in
    /// line goes over, an i32, or -1 where the call must be made
    /// (`vm::inline_callback`). It never fails, and runs no program code. The
    /// Array may have holes: a read of one is to fail (`ArrGet`'s `full`).
    CbStart { arr: V, kind: u32 },
    /// Keep `val`, boxed, at place `at` of the results (`Vm::cb_buf`).
    CbPut { at: V, val: V },
    /// The Array of the first `n` results.
    CbTake { n: V },
    /// `obj.push(...vals)` where `GuardArrayFn` holds, and its answer; a deopt,
    /// nothing done, for what is no Array an entry can answer for. No program
    /// code runs and nothing is collected, whether the elements fit or move.
    ArrPush { obj: V, vals: Vec<V> },
    /// `obj.pop()`, as `ArrPush`.
    ArrPop(V),
    /// `obj[key] = val` for an element of an Array or the one after its last;
    /// a deopt, with nothing done, for anything else.
    ArrPut { obj: V, key: V, val: V },
    /// Register-based flat-ASCII `str.charCodeAt(idx)` using pre-validated `ptr`
    /// from `Op::CharCodeStr(obj)`: inline zero-FFI byte load via `this_mirror`
    /// + `[ptr + idx]`, cold pure helper `jit_char_code_at`, deopt on decline.
    CharCodeAt { ptr: V, obj: V, idx: V },
    /// Register-based `str.toLowerCase()` / `str.toUpperCase()` / `str.trim()`:
    /// inline SWAR (packed 1..=8B ASCII) + flat-ASCII identity check returning
    /// `obj` unchanged with zero FFI/allocation, cold pure pin helper, then top-level
    /// `jit_str_method` / `jit_call_method_ic` fallback (or deopt when inlined).
    StrCase {
        obj: V,
        fold: StrFold,
        ip: u32,
        packed: u64,
        inlined: bool,
    },
    /// An own data property read for receivers of several shapes (the
    /// cache's ways, `ways`), else `slow` (`Top`, `InlineMega`, or `Deopt`).
    GetPropPoly {
        obj: V,
        ways: Vec<(u32, u32)>,
        slow: PropSlow,
    },
    /// Megamorphic `GetProp` inside an inlined callee: probes `mega_prop_full`
    /// (`r8d = -1`) inline, else pure `jit_inline_mega_get_prop`, deopting to
    /// `call_fs` only on getters/Proxy/non-heap receivers.
    InlineMegaGetProp {
        obj: V,
        key_id: u32,
        callee_fid: u32,
        callee_ip: u32,
        name: u32,
        /// Whether a getter it finds may run (a direct entry's, which writes
        /// nothing).
        allow_getter: bool,
    },
    /// `a + b`, the whole operator (`jit_concat`: strings, coercions), with
    /// the frame state written first; a boxed result.
    AddT(V, V),
    /// String-only `a + b` for inlined callees or a field update. Both
    /// helpers bail before any coercion, collection, or observable store.
    AddStrPure(V, V, StrAddMode),
    /// In-place string append (`StrAppendInPlace`), calling `heap.str_append`
    /// with the op's `append_site` and falling back to `jit_concat` on
    /// `SELF_CALL_DEOPT`.
    StrAppend(V, V, u64),
    /// `===` (true) or `!==` of two boxed values, two heap values compared
    /// by `jit_strict_eq`.
    StrictEqH(bool, V, V),
    /// Strict equality to an integer, boolean, null or undefined constant.
    /// Integers also match their equivalent IEEE-754 encoding.
    StrictEqBits(bool, V, u64),
    /// Pure boolean test: true iff `v` is NOT a heap value OR its `Heap::atoms`
    /// bit is set (so identity comparison against any interned string atom is
    /// exact). CSE'd across `node.type === "..."` switch chains.
    IsAtomOrPrim(V),
    /// `a === atom_bits` (or `!==`) against a compile-time interned string atom,
    /// using precomputed `atom_ok = IsAtomOrPrim(a)` to skip `eq_stub` in 5
    /// register-only instructions whenever `a` is an atom or non-heap primitive.
    StrictEqAtom {
        eq: bool,
        a: V,
        atom_bits: u64,
        atom_ok: V,
    },
    /// Pure boolean test: true iff `v` has bit-identity `===` semantics against
    /// every JS value (`Bool`, `Null`, canonical small `BigInt`, `Undefined`, or
    /// a non-`Str`/non-`BigInt` heap object identified via `HotMirror`).
    IsIdentityVal(V),
    /// `a === b` (or `!==`) using a loop-hoisted `b_id = IsIdentityVal(b)` flag:
    /// when `b_id != 0`, reduces to a single `cmp a, b`; otherwise falls out of
    /// line to full `emit_strict_eq_h`.
    StrictEqId {
        eq: bool,
        a: V,
        b: V,
        b_id: V,
    },
    /// A relational compare of two boxed values: Numbers inline, two
    /// strings through `jit_str_relational`; anything else fails.
    CmpT(Cmp, V, V),
    /// A numeric operator on two boxed BigInts: immediates inline, larger
    /// ones through `jit_big_binop`. Two Numbers take the helper too; any
    /// other pair, whose conversion could run code or throw, fails.
    BigBin(BigArith, V, V),
    /// A relational compare as [`Op::CmpT`]'s, with immediate BigInts inline.
    BigCmp(Cmp, V, V),
    /// The BigInt of the raw 64-bit word `raw`: an immediate inline, else
    /// `jit_big_from_raw`. Dead when nothing names it.
    BigFromRaw { raw: V, signed: bool },
    /// `& k` or `>> k` on the BigInt of the raw word `raw`, for a `k` whose
    /// result is always an immediate.
    BigRawBit { raw: V, k: u64, shr: bool, signed: bool },
    /// `BigInt(v)`: an i32, and a double that is an immediate's value,
    /// inline; other primitives through `jit_to_big`; anything else fails.
    BigFromNum(V),
    /// `Number(v)` of a boxed BigInt; anything else fails.
    BigToF64(V),
    /// The same of the BigInt of a raw word.
    BigRawToF64 { raw: V, signed: bool },
    /// The low 64 bits of a boxed BigInt; anything else fails.
    BigLow64(V),
    /// `<upvalue idx> = v`; a const or TDZ cell fails.
    UpvalSet(u16, V),
    /// A class value fixed while `epoch` stands; a class
    /// evaluated since fails.
    ClassConst { bits: u64, epoch: ClassStamp },
    /// `obj[key]` (`key` an i32, a double or boxed): a present element of a
    /// dense Array through its mirror, else `keyed_get_stub` / `jit_get_index`,
    /// else (when `!inlined`) the whole `GetIndex` at `ip` as a call-out
    /// (`jit_opt_index_full`, `packed`), or (when `inlined`) a deopt to `call_fs`.
    /// `ta`: the typed-array record the op's receiver register keeps
    /// (`Func::ta_records`), tried after the mirror.
    GetIndex {
        obj: V,
        key: V,
        ip: u32,
        packed: u64,
        ta: Option<u8>,
        inlined: bool,
        f64_ok: bool,
        keyed: Option<super::KeyedGetPlan>,
    },
    /// `obj[key] = val`, as `GetIndex`: a present element overwritten, else
    /// `jit_set_index`, else the whole `SetIndex`.
    SetIndex {
        obj: V,
        key: V,
        val: V,
        ip: u32,
        packed: u64,
        ta: Option<u8>,
        keyed: Option<super::KeyedGetPlan>,
    },
    /// `new` at `ip` (registers `callee`, `arg_base`, `dst`) whose
    /// constructor only stores its arguments: Tier C's allocation lane over
    /// the window the frame state fills, else `jit_new_ic` as a call-out.
    NewLane {
        lane: &'static super::super::NewLanePlan,
        callee: u16,
        arg_base: u16,
        dst: u16,
        ip: u32,
        packed: u64,
        argc: u16,
    },
    /// Zero-arg `new Map()` / `new Set()`: inline guard on `callee == ctor_bits`,
    /// `gc_requested == 0`, and `obj_realm_nonempty == 0` calling the non-GC
    /// thin settled allocator (`jit_alloc_empty_map_nogc` / `jit_alloc_empty_set_nogc`),
    /// else out-of-line `jit_new_ic`.
    NewEmptyColl {
        callee: V,
        ctor_bits: u64,
        is_set: bool,
        /// As `NewArrayLit`'s.
        inlined: bool,
        ip: u32,
        packed: u64,
    },
    /// General `new Class(...)` (`argc <= 255`): probes `derived_ctor_chain_cache`
    /// in shared zero-FFI `<stub:new_class>` (base, derived, and empty-base
    /// classes, monomorphic or polymorphic), else out-of-line `jit_new_ic`.
    NewClass {
        callee: u16,
        arg_base: u16,
        ip: u32,
        packed: u64,
        argc: u16,
    },
    /// `obj`'s values pointer behind its shape (`Raw`); another shape fails.
    /// Made once per object and block (`Builder::shape_memo`) while nothing
    /// that may reshape it runs (`Op::may_reshape`).
    ShapeVals { obj: V, shape: u32 },
    /// [`Op::ShapeVals`] for an object of any of these layouts, in order.
    ShapeValsAny { obj: V, set: Vec<u32> },
    /// Non-deopting shape check producing `hot_mirror[obj].vals` (`Raw`) when
    /// `obj` is a heap object of `shape`, or `0` on mismatch. Synthesized by
    /// `hoist::try_shape_cse` for `>= 2` dominated `GetPropShape`/`SetPropShape`
    /// accesses on the same `(obj, shape)` with no intervening unrelated reshape.
    TryShapeVals { obj: V, shape: u32 },
    /// Read `JitHotTables::d3_evict_gen` (`I32`) as a loop-entry snapshot
    /// paired with hoisted `Op::TryD3Target` entries.
    ReadD3EvictGen,
    /// Non-deopting preheader probe of `d3_table[hot_mirror[callee].fid]`
    /// (`Raw`): returns raw `d3_table` entry (bit 0 = commit-tail flag) or `0`
    /// if `callee` is not a heap function with a live D3 entry.
    TryD3Target(V),
    /// Unchecked `hot_mirror[obj].vals` pointer load (`Raw`), emitted only by
    /// `hoist::dom_gvn` when a dominating `GuardClass` already proved `obj` is
    /// a heap object with its expected shape and no intervening reshape occurred.
    HotVals(V),
    /// The value in `slot` of a values pointer.
    LoadSlot { vals: V, slot: u32 },
    /// Fast slot load from a `TryShapeVals` pointer (`vals != 0`), falling back
    /// to `slow` (non-deopting `<stub:mega_prop>` + poly harvest, or deopt) when
    /// `vals == 0`.
    LoadSlotOrSlow {
        vals: V,
        obj: V,
        slot: u32,
        slow: PropSlow,
    },
    /// `val` into `slot` of `obj`'s values pointer, the nursery barrier
    /// after a heap value.
    StoreSlot { vals: V, obj: V, val: V, slot: u32 },
    /// Fast slot store + nursery barrier into a `TryShapeVals` pointer
    /// (`vals != 0`), falling back to `SetPropSlow` when `vals == 0`.
    StoreSlotOrSlow {
        vals: V,
        obj: V,
        val: V,
        slot: u32,
        ip: u32,
        packed: u64,
    },
    /// `GetIterator` / `IterPrime` through their pure helpers (`vm`, the
    /// value); a decline deopts.
    IterPure { helper: u64, src: V },
    /// `IterNext` at `ip` over the window the frame state fills: a dense
    /// Array's step through its mirror, else `jit_iter_next` (`packed`,
    /// the cursor register `idx`), which write the value, done and cursor
    /// registers there (`WindowLoad` reads them back).
    IterStep {
        ip: u32,
        packed: u64,
        value_dst: u16,
        done_dst: u16,
        iter: u16,
        idx: u16,
        pair: bool,
    },
    /// The window's register, as a call-out left it.
    WindowLoad(u16),
    /// A total helper of the frame's handler stack (`jit_push_finally`,
    /// `jit_push_catch`, `jit_pop_finally`), `vm` and `packed`.
    Handler { helper: u64, packed: u64 },
    /// `EndFinally` at `ip` with the frame state (every register) written:
    /// a normal completion goes on; a `break` routes on and leaves the body
    /// at the ip `jit_end_finally_route` names; a return or throw leaves it
    /// at `ip` for the interpreter.
    EndFinally { kind: u16, val: u16, ip: u32 },
    /// `IterCloseFinally` at `ip`: normal/jump completions and built-in
    /// iterables without an own `"return"` are no-ops (`jit_iter_close_finally_fast`);
    /// any other leaves the body at `ip`.
    IterCloseFin { iter: u16, kind: u16, ip: u32 },
    /// The way out of a body with a `finally` or `catch` to route through
    /// (every register written): `JumpFinally` routing (`target`, `floor`),
    /// `Throw` of `v`, or a return of `v` that a `finally` intercepts
    /// (`jit_return_finally_opt`; none, and the return goes on).
    JumpFinally {
        target: u32,
        floor: u16,
        back: bool,
        mode: JumpFinallyMode,
    },
    Throw { v: V, ip: u32 },
    ReturnFinally {
        v: V,
        ip: u32,
        lazy_iters: Vec<V>,
        must_bail: bool,
        has_pushed: bool,
    },
    /// A global's slot; a binding in its TDZ fails.
    LoadGlobal(u32),
    /// Fails once a global's route has changed while this code was running
    /// (`Vm::jit_route_dirty`): what stands for a read of a slot whose value
    /// is folded and may yet be written (`Inputs::folded_globals`).
    RouteGuard,
    /// Fails once the class that declares a private name has been evaluated
    /// again (`PrivLane::flag`): until then every closure that runs this code
    /// means the same field by the name.
    PrivOnce { flag: usize },
    /// `#x in obj` for an object of one of these layouts, each with whether
    /// it has the element (1 or 0); anything else fails.
    PrivIn { obj: V, ways: Vec<(u32, u32)> },
    /// Non-directly-routable `LoadGlobal` via `jit_load_global_slow`; plain bail on decline.
    LoadGlobalSlow { idx: u32, ip: u32 },
    /// Non-directly-routable `LoadGlobalOrUndefined` via `jit_load_global_or_undef`; plain bail on decline.
    LoadGlobalOrUndefSlow { idx: u32, ip: u32 },
    /// Guard that `obj` is `Value::heap(oidx)` and `Heap::versions[oidx] == ver`
    /// (for objects in `const_watched_objs`); else deopts.
    GuardConstObj { obj: V, oidx: u32, ver: u32 },
    /// `GuardConstObj` of a class, and where its static members' values are
    /// at that version (`StaticSite`).
    StaticVals { obj: V, class: u32, ver: u32, vals: u64 },
    /// `super.name` is still the method it was (`Func::super_lanes[lane]`).
    GuardSuper { lane: u16 },
    /// `v` is a function of id `fid`; anything else fails.
    GuardFid { v: V, fid: u32 },
    /// Pure boolean test: true iff `v` is a heap `Func`/`Closure` of id `fid`
    /// (branch-fused into `Term::Branch`, non-deopting).
    IsFid { v: V, fid: u32 },
    /// Inlined callee's captured variable `idx` read from `upvals_mirror[callee]`
    /// -> `cell_vals_mirror` (or directly from `HeapObj::Closure`'s `Upvals::Vals`
    /// when `is_vals == true`).
    CalleeUpvalGet {
        callee: V,
        idx: u16,
        n_upvals: u16,
        is_vals: bool,
    },
    /// Commit-tail primitive cell store for an inlined closure (`depth == 0`,
    /// no deopting/mutating op reachable after it): validates `upvals_mirror`,
    /// non-const/non-TDZ cell, and non-heap value before committing to
    /// `cell_vals_mirror`; deopts cleanly to `call_fs` on any guard miss.
    CalleeUpvalSet {
        callee: V,
        idx: u16,
        n_upvals: u16,
        val: V,
    },
    /// Inlined arrow callee's lexically captured `this` read from
    /// `this_mirror[callee]`; deopts to `call_fs` on uninitialized `this`.
    CalleeThis { callee: V },
    /// `obj` is an instance of `class` of shape `recv_shape`, the class at
    /// version `ver` and the class prototypes at `epoch`; else fails.
    GuardClass {
        obj: V,
        recv_shape: u32,
        class: u32,
        ver: u32,
        epoch: u32,
    },
    /// In a partial inline, a shape miss can take the same original call
    /// as a falsy receiver. Only the successful edge proves the shape.
    TruthyShape { obj: V, shape: u32 },
    /// Complete a TruthyShape check after a speculative TryShapeVals.
    /// Only the true edge can dereference the nullable backing pointer.
    TruthyVals { obj: V, vals: V },
    /// Pure non-deopting polymorphic class check: true iff `obj` is a heap
    /// object matching one of `ways` `(recv_shape, class, ver)` while
    /// `class_proto_epoch == epoch` (branch-fused into `Term::Branch`).
    IsClassPoly {
        obj: V,
        ways: Vec<(u32, u32, u32)>,
        epoch: u32,
    },
    /// Pure non-deopting polymorphic ES5 prototype check (`Func::proto_poly_plans[plan]`):
    /// true iff `obj` is a plain shaped object (`FID_MIRROR_NONE`) with
    /// `shape ∈ recv_shapes`, `proto_of[obj] ∈ first_protos`,
    /// `heap.chain_epoch == chain_epoch`, and (when `check_slot_addr != 0`)
    /// `*(check_slot_addr) == value`.
    IsProtoPoly {
        obj: V,
        plan: u16,
    },
    /// Live load of a `chain_epoch`-guarded ES5 prototype data slot (only valid
    /// inside the true arm of its dominating `Op::IsProtoPoly`).
    LoadProtoSlot {
        addr: u64,
    },
    /// The op at `ip` through a native helper of the call protocol (`vm`,
    /// window, `(func_id << 32) | ip`, `packed`, `argc`), the frame state
    /// written first (`Inst::fs`): a call, `new`, a class value, a property
    /// access the caches do not answer here. Its result boxed (`Void`: none).
    CallOut {
        helper: u64,
        ip: u32,
        packed: u64,
        argc: u16,
        lane: CallLane,
    },
    /// `obj.<key> = val` into the own data slot the receiver's shape has, the
    /// nursery barrier after a heap value; any other receiver takes the
    /// `SetProp` at `ip` through `jit_set_prop_slow` (`packed`), as a
    /// call-out.
    SetPropShape {
        obj: V,
        val: V,
        shape: u32,
        slot: u32,
        ip: u32,
        packed: u64,
    },
    /// Polymorphic `obj.<key> = val` across up to 8 writable own-data shapes
    /// (grouped by slot index), with shared nursery barrier and `SetPropSlow`
    /// fallback on unseen shapes (never deopts).
    SetPropPoly {
        obj: V,
        val: V,
        ways: Vec<(u32, u32)>,
        ip: u32,
        packed: u64,
    },
    /// Pure property-append `SetProp` (`AddWay`, e.g. `this.x = v` in class
    /// constructors): invokes `<stub:mega_set_dict>` directly on GPRs without
    /// window spills or empty `ic_table` overwrite probes, falling back to
    /// `jit_set_prop_slow` only on non-zero return.
    SetPropAdd {
        obj: V,
        val: V,
        ip: u32,
        packed: u64,
    },
    /// A run of appends to `obj` committed at once (`this.a = x; this.b =
    /// y; this[SYM] = z` in a constructor), true when it did. `obj` must be
    /// an ordinary young instance of a class whose shape and class the VM
    /// has proved the run for (`Vm::add_run_memo`, `jit_add_run_prove`: the
    /// proof each store's own slow path makes, chained): then `vals` are stored in
    /// order and the shape, key list, lengths, mirror and version are set
    /// once, as the stores' stubs would have left them. False with nothing
    /// changed otherwise; the stores themselves follow on that edge
    /// (`Builder::fuse_add_runs`). `site` is the run's `AddRunSite`.
    AddRun {
        obj: V,
        vals: Vec<V>,
        site: u64,
    },
    /// The running closure's captured variable; one in its TDZ, or no
    /// activation to read it from, fails.
    UpvalGet(u16),
    /// `globals[idx] = v`; a routed global or one in its TDZ fails.
    StoreGlobal(u32, V),
    /// `Math`'s method `op` is the intrinsic: through `recv` (the receiver a
    /// `Math.<op>` read was made on) or the global `gidx` (a bare `MathOp`);
    /// anything else fails.
    MathGuard { recv: Option<V>, gidx: u32, op: u8 },
    /// `Math.max` (or `min`) of two doubles, and of two i32s.
    MinMaxF(bool, V, V),
    MinMaxI(bool, V, V),
    Clz32(V),
    /// `Math.random()`: steps `Vm::rng_state`.
    Random,
    /// `v` is `Math`'s intrinsic `op`; anything else fails.
    GuardCallee { v: V, op: MathFn },
    /// `v` equals the exact boot intrinsic Value `bits` (e.g. `Boolean`);
    /// bails/deopts on mismatch so the following inline op stays spec-exact.
    GuardBits { v: V, bits: u64, ip: u32, inlined: bool },
    /// `Math.<op>(x)` in one instruction (`sqrt`, `abs`, `floor`, `ceil`,
    /// `trunc`).
    MathF1(MathFn, V),
    /// `Math.<op>` through its pure helpers.
    MathCall1(MathFn, V),
    MathCall2(MathFn, V, V),
    Hypot3(V, V, V),
    /// `Math.imul` on ToInt32s.
    ImulI(V, V),
    /// `a % b` on Numbers (fmod).
    ModF(V, V),
    /// `~a` on i32.
    BitNotI(V),
    /// `a == b` / `a != b` via per-function `emit_loose_eq_stub`; bail/deopt on decline.
    LooseEq { is_ne: bool, a: V, b: V, ip: u32, inlined: bool },
    /// `a == null` / `a != null` / `a == undefined` / `a != undefined` inline
    /// (zero calls, preserves `shape_memo`, branch-fused into `Term::Branch`).
    IsNullish { is_ne: bool, a: V, ip: u32, inlined: bool },
    /// `Array.isArray(val)` via per-function `emit_is_array_stub`; bail/deopt on decline.
    IsArray { val: V, callee: V, this_v: V, ip: u32, inlined: bool },
    /// `val instanceof ctor`: probe `emit_instanceof_pair_stub`, else `jit_instanceof_ic`.
    InstanceOf { val: V, ctor: V, ip: u32, packed: u64 },
    /// `typeof a` via `heap.typeof_str` (allocates; frame state written first).
    TypeOf(V),
    /// Fused `typeof a === <code_str>` (`neg` flips result); pure.
    TypeOfIs { a: V, code: u8, neg: bool },
    /// Whether `a`, a double or any value, is a Number of this kind; pure.
    NumIs(V, NumTest),
    /// Fused `typeof a === typeof b` (`neg` flips result); pure.
    TypeOfSame { a: V, b: V, neg: bool },
    /// `LoadGlobalOrUndefined`: global slot, or `undefined` if UNINITIALIZED.
    LoadGlobalOrUndef(u32),
    /// Active callee value via `jit_load_callee`; plain bail on decline.
    LoadCallee { ip: u32 },
    /// Active `[[NewTarget]]` via `jit_load_new_target`; plain bail on decline.
    LoadNewTarget { ip: u32 },
    /// `TailCall` depth check: plain bail at `ip` when `call_depth >= native_call_cap`.
    TailCallGuard { ip: u32 },
    /// `CheckCoercible`: plain bail (or deopt when `inlined`) when `src` is null or undefined.
    CheckCoercible { src: V, ip: u32, inlined: bool },
    /// Unconditional cold handoff to interpreter at `ip` (writes state, no deopt count).
    BailOnly { ip: u32 },
    /// `StrConcatChain` via `jit_concat_chain_fast` / `jit_concat_chain_suffix_fast`
    /// (frame state written first).
    ConcatChain {
        a: V,
        b: V,
        next_leaf: Option<u16>,
        hint: u32,
        ip: u32,
    },
    /// Inline `cell_vals_mirror[cell_idx]`; plain bail on UNINITIALIZED (TDZ).
    CellGet { cell: V, ip: u32 },
    /// Cell store: inline mirror + nursery barrier when `!checked`, else `jit_cell_set_tdz_checked`.
    CellSet { cell: V, src: V, checked: bool, ip: u32 },
    /// `MakeCell` / `MakeCellTdz` / `MakeCellFnName`: inline `ReadyCells` pop
    /// (when `!fn_name`), falling back to `jit_make_cell`.
    MakeCell {
        reg: u16,
        init: Option<V>,
        tdz: bool,
        fn_name: bool,
        ip: u32,
    },
    /// `MakeClosure` / `MakeArrow`: inline `ReadyClosures` pop when
    /// `Func::plain_closure_plan(ip, inlined_plan)` has a plan, else
    /// `jit_make_closure` (top-level only).
    MakeClosure {
        dst: u16,
        ip: u32,
        captures: Vec<(u16, V)>,
        inlined_plan: Option<u32>,
    },
    /// `ThisCheck`: inline zero-FFI check when `this_tdz` and `super_this` are
    /// both empty, else `jit_this_check_ic`.
    ThisCheck { src: V, ip: u32 },
    /// Scalarized non-escaping stack-of-literals array allocation (Step 27B):
    /// stores flattened stride-`count` field values `[f0, f1, ...]` directly in
    /// the `HeapObj::Array` and records the array bits in `virt_stack_base[stack_slot]`
    /// so any bail exit materializes `[{k0: f0, k1: f1}, ...]` in place.
    #[cfg(not(feature = "safe-sandbox"))]
    NewFlatArray {
        vals: Vec<V>,
        stack_slot: u16,
    },
    /// The flat array recorded in `stack_slot` is dead: clear the slot, so a
    /// later bail leaves its heap index alone (`hoist::clear_dead_flat_array`).
    #[cfg(not(feature = "safe-sandbox"))]
    FlatArrayDead { stack_slot: u16 },
    /// Pure guard proving `%Array.prototype%.push` matches `want_bits` at
    /// `slot_ptr`, single-realm, and `!array_proto_has_index` (Step 27B).
    #[cfg(not(feature = "safe-sandbox"))]
    GuardArrPush {
        slot_ptr: u64,
        want_bits: u64,
    },
    /// Inline stride-`count` pop from a scalarized flat stack array (Step 27B).
    /// Returns a `Rep::Raw` pointer to `&elems[new_len]` read immediately by
    /// adjacent `Op::LoadSlot` instructions before any allocation or call.
    #[cfg(not(feature = "safe-sandbox"))]
    ArrPopFlat {
        arr: V,
        count: u8,
        slot_ptr: u64,
        want_bits: u64,
    },
    /// Inline stride-`vals.len()` push onto a scalarized flat stack array
    /// (Step 27B). Grows via `jit_opt_arr_push_flat` on capacity miss or old-gen
    /// write barrier. Its frame state names every register but `arg_reg`, whose
    /// suppressed literal a bail makes from `vals` (`Func::flat_push_states`).
    #[cfg(not(feature = "safe-sandbox"))]
    ArrPushFlat {
        arr: V,
        vals: Vec<V>,
        plan_ptr: u64,
        shape: u32,
        arg_reg: u16,
    },
    /// `SuperCtorFetch`: inline `proto_of[home_idx]` / baked `parent_bits` under
    /// its stamp, else `jit_super_ctor_fetch`.
    SuperCtorFetch {
        home_class_id: u32,
        baked: Option<(u32, u64, ClassStamp)>,
    },
    /// Native-to-native `SuperCtor` via `<stub:super_ctor>`, falling back to
    /// `jit_super_ctor_ic` when any guard misses.
    SuperCtorDirect {
        plan: &'static super::super::SuperCtorPlan,
        ctor: u16,
        arg_base: u16,
        argc: u16,
        /// `super(...list)`: the register of the list, the arguments its
        /// elements.
        spread: Option<u16>,
        ip: u32,
        packed: u64,
    },
    /// `ToPropKey`: inline non-nullish `obj` + primitive/flat-string `src` pass-through,
    /// else `jit_cold_op_ic` (cold_op 14).
    ToPropKey { obj: V, src: V, ip: u32 },
    /// `ToConcatKey`: inline primitive/flat-string `src` pass-through,
    /// else `jit_cold_op_ic` (cold_op 17).
    ToConcatKey { src: V, ip: u32 },
    /// `InitDataPropDyn`: `jit_init_data_prop_dyn` fast path, else `jit_cold_op_ic` (cold_op 15).
    InitDataPropDyn { obj_reg: u16, obj: V, key: V, val: V, ip: u32 },
    /// `MakeFunc` via `jit_make_func(vm, (func_id<<32)|ip)`.
    MakeFunc { ip: u32 },
    /// `NewObject` via `jit_new_object(vm, hint)`.
    /// (`inlined`: as `NewArrayLit`'s.)
    NewObject { hint: u16, ip: u32, inlined: bool },
    /// `NewPlannedObject` via `jit_new_planned_object(vm, (func_id<<32)|plan)`.
    NewPlannedObject { plan: u32, ip: u32 },
    /// `AppendDataProp` via `jit_append_data_prop(vm, obj, (func_id<<32)|name, val)`.
    AppendDataProp { obj: V, name: u32, val: V, ip: u32 },
    /// `Object.keys(obj)` via `jit_object_keys`.
    ObjectKeys { obj: V, callee: V, this_v: V, ip: u32 },
    /// `key in obj` (non-brand) via optional inline shape/class IC (`Func::has_prop_plans`),
    /// falling back to `<stub:has_prop>` / `heap.has_property`; plain bail/deopt on decline.
    HasProp { key: V, obj: V, ip: u32, inlined: bool, plan: Option<u16> },
    /// Pure speculative dense-Array `includes`/`indexOf` via `<stub:arr_search>`:
    /// returns the JS result (`TRUE`/`FALSE` or `Int`) on fast-path hit, or
    /// `Value::UNINITIALIZED` on miss (non-Array, sparse/hole, patched proto) so
    /// the caller can branch to an exact unspecialized fallback. Never deopts,
    /// allocates, or throws. With `any`, test whether the receiver includes
    /// any element of the needle array (only for short arrays of atoms).
    TryArrSearch { arr: V, needle: V, is_includes: bool, any: bool },
    /// `LenOf` via `heap.len_of` (pure, total).
    LenOf { obj: V },
    /// Whether a list of the arguments will do for the use `kind`, with `f`
    /// (`jit_args_list_will_do`; pure).
    ArgsList { kind: u8, f: V },
    /// The same for a read at the key: a non-negative int, with nothing at an
    /// index of the prototypes. Anything else fails.
    GuardArgsKey(V),
    /// `ForInKeys`: `jit_forin_list`'s answer, else via `heap.forin_keys`
    /// (allocates; frame state written first).
    ForInKeys { obj: V, ip: u32 },
    /// `ForInLive` for the list `obj` of `recv`: in place for the list of its
    /// layout, else via `heap.forin_live`, which runs no code of the program.
    ForInLive { obj: V, key: V, recv: V },
    /// `RegExpLitProbe` via `jit_regexp_lit_probe`; plain bail on decline.
    RegExpLitProbe { pattern: u32, flags: u32, ip: u32 },
    /// `RegExpMethod`: direct helper lane then `jit_call_with_this_ic`.
    RegExpMethod {
        op: crate::bytecode::RegExpMethod,
        exec_mode: RegExpExecMode,
        callee: u16,
        callee_v: V,
        this_v: u16,
        this_ssa: V,
        arg_base: u16,
        arg0_v: Option<V>,
        arg1_v: Option<V>,
        argc: u16,
        ip: u32,
        packed: u64,
    },
    /// Unary `+src` (`ToNumber`): inline Number pass-through, else pure
    /// `jit_to_num_slow` (declining objects/Symbol/BigInt to plain bail).
    /// `number`: `Number(src)`, which takes a BigInt too.
    ToNum { src: V, ip: u32, number: bool },
    /// Single-arg `String.fromCodePoint(arg)` (`is_code_point: true`) or
    /// `String.fromCharCode(arg)`: inline zero-FFI ASCII fast path (`0..=127`
    /// -> pre-interned `Value::heap(cp)`), else cold `jit_static_fn_ic` (or
    /// deopt when `inlined` / D3).
    StringFromChar {
        is_code_point: bool,
        callee: V,
        arg: V,
        ip: u32,
        inlined: bool,
    },
    /// Zero-alloc `m[k].length` from `Vm::exec_spans` (`Rep::I32` or `Rep::Tagged`).
    RegExpSpanLen { exec_v: V, k: u8 },
    /// Zero-alloc `m.length` (`ngroups + 1`) from `Vm::exec_spans` (`Rep::I32` or `Rep::Tagged`).
    RegExpSpanArrLen { exec_v: V },
    /// Zero-alloc `m.index` from `Vm::exec_spans` (`Rep::Tagged`).
    RegExpSpanIndex { exec_v: V },
    /// Zero-alloc `+m[k]` from `Vm::exec_spans` via `jit_exec_span_to_num` (`Rep::Tagged`).
    RegExpSpanNum { exec_v: V, k: u8 },
    /// Direct string capture `m[k]` from `Vm::exec_spans` via `jit_exec_span_str` (`Rep::Tagged`).
    RegExpSpanStr { exec_v: V, k: u8 },
    /// Virtual `IterToArray` pass-through for destructuring (`const [a, b] = m`)
    /// backed by `Vm::exec_spans` (`Rep::Tagged`; materializes `m` on cold bail).
    RegExpSpanIter { exec_v: V },
    /// Virtual `m.groups` token backed by `Vm::exec_spans` (`Rep::Tagged`).
    RegExpSpanGroups { exec_v: V },
    /// Zero-alloc `m.groups.<prop>.length` via `jit_exec_span_group_len`.
    RegExpSpanGroupLen {
        groups_v: V,
        packed: u64,
        by_shape: bool,
    },
    /// Zero-alloc `+m.groups.<prop>` via `jit_exec_span_group_num`.
    RegExpSpanGroupNum {
        groups_v: V,
        packed: u64,
        by_shape: bool,
    },
    /// `RegExpLitTest`: direct `jit_regexp_lit_test` then `jit_regexp_lit_test_ic`.
    RegExpLitTest {
        arg: u16,
        pattern: u32,
        flags: u32,
        ip: u32,
        packed: u64,
    },
    /// `IterToArray` probe (`ITER_PROBE`) via `jit_iter_probe` (pure).
    IterProbe,
    /// `IterToArray` (non-probe): plain-Array fast path via `jit_iter_to_array_plain`,
    /// falling back to `jit_iter_to_array_ic` on decline.
    IterToArray { src: V, ip: u32, packed: u64 },
    /// `ArrayAppend` (`[...xs]` or `[...xs, x]`): zero-`write_state` fast path
    /// via `jit_array_append_spread_plain` / `jit_array_append_plain`, falling
    /// back to `jit_array_append_ic` on decline.
    ArrayAppend { arr: V, val: V, spread: bool, ip: u32, packed: u64 },
    /// Private field read `obj.#x`: inline `PrivLane` when planned, else `jit_private_prop_ic` (op 0).
    GetPriv { obj: V, ip: u32, packed: u64 },
    /// Private field write (`SetPrivate`, op 1, `is_init: false`) or initializer
    /// (`SetProp` private, op 2, `is_init: true`): inline `PrivLane` for non-heap
    /// `val` when `!is_init` and planned, else `jit_private_prop_ic`.
    SetPriv {
        obj: V,
        val: V,
        ip: u32,
        packed: u64,
        is_init: bool,
    },
}

impl Op {
    /// Whether this constant is rematerialized at its uses (`Loc::Imm`) instead
    /// of occupying a register or stack slot from function entry.
    #[inline(always)]
    pub(crate) fn is_imm(&self) -> bool {
        matches!(self, Op::ConstI32(_) | Op::ConstBool(_) | Op::ConstTagged(_))
    }

    /// Whether the op calls native code on its hot path, clobbering caller-saved
    /// allocator registers (`r8`, `r9`, `xmm4`, `xmm5`): a value live across it
    /// needs a callee-saved register.
    ///
    /// Excluded because their hot paths never clobber `r8`/`r9`/`xmm4`/`xmm5`
    /// and their out-of-line cold fallbacks save/restore those volatile regs
    /// into the frame's fixed `vol_save` slot:
    /// `StrictEqAtom`, `TypeOfIs`, `StoreSlot`, `CellSet { checked: false }`,
    /// `TaggedTruthy`, `GetPropShape`, `GetPropPoly`, `SetPropShape`, `Length`,
    /// `GetIndex`, `SetIndex`, `AddT` (non-`safe-sandbox`), `UpvalSet`, `ModF`,
    /// `CmpT`, `ThisCheck`, `SuperCtorFetch { baked: Some(_) }`, `ToPropKey`,
    /// `ToConcatKey`, and `CharCodeAt`.
    pub(crate) fn calls(&self) -> bool {
        #[cfg(feature = "safe-sandbox")]
        if matches!(self, Op::AddT(..)) {
            return true;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if matches!(self, Op::NewFlatArray { .. }) {
            return true;
        }
        matches!(
            self,
            Op::CallOut { .. }
                | Op::SetPropAdd { .. }
                | Op::StrAppend(..)
                | Op::MathCall1(..)
                | Op::MathCall2(..)
                | Op::Hypot3(..)
                | Op::StrictEqH(..)
                | Op::StrictEqId { .. }
                | Op::NewLane { .. }
                | Op::NewEmptyColl { .. }
                | Op::NewClass { .. }
                | Op::AllocOut { .. }
                | Op::Literal { .. }
                | Op::NewInst { .. }
                | Op::NewArrayLit { .. }
                | Op::IterPure { .. }
                | Op::IterStep { .. }
                | Op::Handler { .. }
                | Op::EndFinally { .. }
                | Op::IterCloseFin { .. }
                | Op::JumpFinally { mode: JumpFinallyMode::Helper, .. }
                | Op::Throw { .. }
                | Op::ReturnFinally { must_bail: false, .. }
                | Op::LooseEq { .. }
                | Op::IsArray { .. }
                | Op::InstanceOf { .. }
                | Op::TypeOf(..)
                | Op::TypeOfSame { .. }
                | Op::LoadCallee { .. }
                | Op::LoadNewTarget { .. }
                | Op::LoadGlobalSlow { .. }
                | Op::LoadGlobalOrUndefSlow { .. }
                | Op::ConcatChain { .. }
                | Op::CellSet { checked: true, .. }
                | Op::MakeCell { .. }
                | Op::MakeClosure { .. }
                | Op::SuperCtorFetch { baked: None, .. }
                | Op::SuperCtorDirect { .. }
                | Op::InitDataPropDyn { .. }
                | Op::MakeFunc { .. }
                | Op::NewObject { .. }
                | Op::NewPlannedObject { .. }
                | Op::AppendDataProp { .. }
                | Op::ObjectKeys { .. }
                | Op::HasProp { .. }
                | Op::TryArrSearch { .. }
                | Op::LenOf { .. }
                | Op::ArgsList { .. }
                | Op::ForInKeys { .. }
                | Op::RegExpLitProbe { .. }
                | Op::RegExpMethod { .. }
                | Op::ToNum { .. }
                | Op::StringFromChar { inlined: false, .. }
                | Op::RegExpSpanNum { .. }
                | Op::RegExpSpanStr { .. }
                | Op::RegExpSpanGroupLen { .. }
                | Op::RegExpSpanGroupNum { .. }
                | Op::RegExpLitTest { .. }
                | Op::IterProbe
                | Op::IterToArray { .. }
                | Op::ArrayAppend { .. }
                | Op::GetPriv { .. }
                | Op::SetPriv { .. }
        )
    }

    /// Whether the op may run user code, allocate/GC, or mutate an object's
    /// shape/properties (beyond in-place `StoreSlot`), so shape/const-obj/global
    /// caches must be invalidated. Independent of `Op::calls()` so cold-only
    /// mutating ops stay soundly tracked even when their hot paths preserve
    /// volatile registers.
    pub(crate) fn may_reshape(&self) -> bool {
        #[cfg(not(feature = "safe-sandbox"))]
        if matches!(self, Op::NewFlatArray { .. }) {
            return true;
        }
        matches!(
            self,
            Op::CallOut { .. }
                | Op::SetPropShape { .. }
                | Op::StoreSlotOrSlow { .. }
                | Op::SetPropPoly { .. }
                | Op::SetPropAdd { .. }
                | Op::AddRun { .. }
                | Op::AddT(..)
                | Op::AddStrPure(..)
                | Op::StrAppend(..)
                | Op::GetPropShape { slow: PropSlow::Top { .. }, .. }
                | Op::LoadSlotOrSlow { slow: PropSlow::Top { .. }, .. }
                | Op::GetPropPoly { slow: PropSlow::Top { .. }, .. }
                | Op::StrCase { inlined: false, .. }
                | Op::Length { pure_deopt: false, .. }
                | Op::GetIndex { inlined: false, .. }
                | Op::SetIndex { .. }
                | Op::NewLane { .. }
                | Op::NewEmptyColl { .. }
                | Op::NewClass { .. }
                | Op::AllocOut { .. }
                | Op::Literal { .. }
                | Op::InitInst { .. }
                | Op::NewInst { .. }
                | Op::NewArrayLit { .. }
                | Op::IterPure { .. }
                | Op::IterStep { .. }
                | Op::Handler { .. }
                | Op::EndFinally { .. }
                | Op::IterCloseFin { .. }
                | Op::JumpFinally { .. }
                | Op::Throw { .. }
                | Op::ReturnFinally { .. }
                | Op::InstanceOf { .. }
                | Op::TypeOf(..)
                | Op::ConcatChain { .. }
                | Op::MakeCell { .. }
                | Op::MakeClosure { .. }
                | Op::SuperCtorDirect { .. }
                | Op::ToPropKey { .. }
                | Op::ToConcatKey { .. }
                | Op::InitDataPropDyn { .. }
                | Op::MakeFunc { .. }
                | Op::NewObject { .. }
                | Op::NewPlannedObject { .. }
                | Op::AppendDataProp { .. }
                | Op::ObjectKeys { .. }
                | Op::ForInKeys { .. }
                | Op::ForInLive { .. }
                | Op::RegExpMethod { .. }
                | Op::StringFromChar { inlined: false, .. }
                | Op::RegExpLitTest { .. }
                | Op::IterToArray { .. }
                | Op::ArrayAppend { .. }
                | Op::GetPriv { .. }
                | Op::SetPriv { .. }
        ) || (!super::opt_local_closure_sroa_enabled() && matches!(self, Op::GetIndex { .. }))
            || (!super::opt_upval_no_reshape_enabled() && matches!(self, Op::UpvalSet(..)))
    }

    /// Whether the op writes its frame state after a hot-path native call (a
    /// pure helper first, then the call-out or a deopt): the state's values
    /// must live through that call in callee-saved registers.
    pub(crate) fn state_after_call(&self) -> bool {
        matches!(
            self,
            Op::IterPure { .. }
                // The iterator's own `next` or the collections' stub first.
                | Op::IterStep { .. }
                | Op::SetPropAdd { .. }
                | Op::CallOut {
                    lane: CallLane::Prop { .. } | CallLane::SetProp { .. },
                    ..
                }
        ) || matches!(
            self,
            Op::CallOut {
                lane: CallLane::Plain { d3_probe: true, .. }
                    | CallLane::Method { d3_probe: true, .. },
                ..
            }
        ) || matches!(
            self,
            Op::CallOut {
                lane: CallLane::Method { intr: Some(m), .. },
                ..
            } if m.is_pure_no_gc()
        ) || matches!(
            self,
            Op::LooseEq { .. }
                | Op::IsArray { .. }
                | Op::InstanceOf { .. }
                | Op::LoadCallee { .. }
                | Op::LoadNewTarget { .. }
                | Op::LoadGlobalSlow { .. }
                | Op::LoadGlobalOrUndefSlow { .. }
                | Op::CellSet { checked: true, .. }
                | Op::MakeCell { .. }
                | Op::MakeClosure { .. }
                | Op::MakeFunc { .. }
                | Op::HasProp { .. }
                | Op::RegExpLitProbe { .. }
                | Op::RegExpMethod { .. }
                | Op::ToNum { .. }
                | Op::StringFromChar { inlined: false, .. }
                | Op::RegExpSpanNum { .. }
                | Op::RegExpSpanStr { .. }
                | Op::RegExpSpanGroupLen { .. }
                | Op::RegExpSpanGroupNum { .. }
                | Op::IterToArray { .. }
                | Op::ArrayAppend { .. }
                | Op::ReturnFinally { .. }
        )
    }
}

impl Op {
    /// Visit each value this op reads without allocating (phi inputs are not
    /// visited: they are read at the end of each predecessor).
    #[inline]
    pub(crate) fn for_each_operand(&self, mut f: impl FnMut(V)) {
        match *self {
            Op::ConstI32(_)
            | Op::ConstF64(_)
            | Op::ConstBool(_)
            | Op::ConstTagged(_)
            | Op::Param(_)
            | Op::Phi(_)
            | Op::LoadGlobal(_)
            | Op::LoadGlobalOrUndef(_)
            | Op::LoadGlobalSlow { .. }
            | Op::LoadGlobalOrUndefSlow { .. }
            | Op::LoadCallee { .. }
            | Op::LoadNewTarget { .. }
            | Op::TailCallGuard { .. }
            | Op::BailOnly { .. }
            | Op::MakeFunc { .. }
            | Op::NewObject { .. }
            | Op::NewPlannedObject { .. }
            | Op::SuperCtorFetch { .. }
            | Op::SuperCtorDirect { .. }
            | Op::RegExpLitProbe { .. }
            | Op::RegExpLitTest { .. }
            | Op::IterProbe
            | Op::ReadD3EvictGen
            | Op::CallOut {
                lane: CallLane::None | CallLane::Computed { .. } | CallLane::Spread { .. },
                ..
            }
            | Op::NewLane { .. }
            | Op::NewClass { .. }
            | Op::ClassConst { .. }
            | Op::LoadProtoSlot { .. }
            | Op::AllocOut { .. }
            | Op::IterStep { .. }
            | Op::WindowLoad(_)
            | Op::Handler { .. }
            | Op::EndFinally { .. }
            | Op::IterCloseFin { .. }
            | Op::JumpFinally { .. }
            | Op::UpvalGet(_)
            | Op::GuardSuper { .. }
            | Op::DvIntrinsic { .. }
            | Op::Random
            | Op::RouteGuard
            | Op::PrivOnce { .. }
            | Op::MathGuard { recv: None, .. } => {}
            Op::Unmade | Op::GuardGlobalSet(_) | Op::GuardArrIter | Op::GuardArrayFn(_) | Op::GuardNew { callee: None, .. } => {}
            Op::GuardNew { callee: Some(a), .. } => f(a),
            Op::InitInst { obj, ref vals } => {
                f(obj);
                vals.iter().copied().for_each(f);
            }
            Op::Literal { ref vals, .. } | Op::NewArrayLit { ref vals, .. } | Op::NewInst { ref vals, .. } => {
                for &u in vals {
                    f(u);
                }
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::NewFlatArray { ref vals, .. } => {
                for &u in vals {
                    f(u);
                }
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::GuardArrPush { .. } | Op::FlatArrayDead { .. } => {}
            #[cfg(not(feature = "safe-sandbox"))]
            Op::ArrPopFlat { arr, .. } => f(arr),
            #[cfg(not(feature = "safe-sandbox"))]
            Op::ArrPushFlat { arr, ref vals, .. } => {
                f(arr);
                for &u in vals {
                    f(u);
                }
            }
            Op::AddRun { obj, ref vals, .. } => {
                f(obj);
                for &u in vals {
                    f(u);
                }
            }
            Op::CallOut {
                lane: CallLane::Plain {
                    callee_v,
                    this_v,
                    args_v,
                    d3_cached,
                    ..
                },
                ..
            } => {
                f(callee_v);
                if let Some(t) = this_v {
                    f(t);
                }
                for a in args_v.into_iter().flatten() {
                    f(a);
                }
                if let Some((tgt_v, gen_v)) = d3_cached {
                    f(tgt_v);
                    f(gen_v);
                }
            }
            Op::CallOut {
                lane: CallLane::InlineTail { callee_v, this_v, args_v, .. },
                ..
            } => {
                f(callee_v);
                f(this_v);
                for a in args_v.into_iter().flatten() {
                    f(a);
                }
            }
            Op::CallOut {
                lane: CallLane::Method { obj_v, args_v, .. },
                ..
            } => {
                f(obj_v);
                for a in args_v.into_iter().flatten() {
                    f(a);
                }
            }
            Op::RegExpMethod {
                callee_v,
                this_ssa,
                arg0_v,
                arg1_v,
                ..
            } => {
                f(callee_v);
                f(this_ssa);
                if let Some(a0) = arg0_v {
                    f(a0);
                }
                if let Some(a1) = arg1_v {
                    f(a1);
                }
            }
            Op::MakeCell { init, .. } => {
                if let Some(iv) = init {
                    f(iv);
                }
            }
            Op::MakeClosure { ref captures, .. } => {
                for &(_, u) in captures {
                    f(u);
                }
            }
            Op::CallOut {
                lane: CallLane::Prop { obj_v: a, .. },
                ..
            }
            | Op::StrictEqBits(_, a, _)
            | Op::IsAtomOrPrim(a)
            | Op::PrivIn { obj: a, .. }
            | Op::IsIdentityVal(a)
            | Op::IsNullish { a, .. }
            | Op::MathGuard { recv: Some(a), .. }
            | Op::StoreGlobal(_, a)
            | Op::GuardCallee { v: a, .. }
            | Op::GuardBits { v: a, .. }
            | Op::MathF1(_, a)
            | Op::Clz32(a)
            | Op::NumIs(a, _)
            | Op::MathCall1(_, a)
            | Op::BitNotI(a)
            | Op::TypeOf(a)
            | Op::TypeOfIs { a, .. }
            | Op::CheckCoercible { src: a, .. }
            | Op::ThisCheck { src: a, .. }
            | Op::ToConcatKey { src: a, .. }
            | Op::CellGet { cell: a, .. }
            | Op::LenOf { obj: a }
            | Op::CbStart { arr: a, .. }
            | Op::CbTake { n: a }
            | Op::ArgsList { f: a, .. }
            | Op::GuardArgsKey(a)
            | Op::ForInKeys { obj: a, .. }
            | Op::UpvalSet(_, a)
            | Op::IterDone(a)
            | Op::I32ToF64(a)
            | Op::TaggedToF64(a)
            | Op::F64ToI32(a)
            | Op::TaggedToI32(a)
            | Op::TaggedToI32Exact(a)
            | Op::UshrI(a, _)
            | Op::AddIK(a, _, _)
            | Op::Box(a)
            | Op::TaggedTruthy(a)
            | Op::F64Truthy(a)
            | Op::I32Truthy(a)
            | Op::InRangeI(a, _, _)
            | Op::InBitmaskI(a, _, _)
            | Op::NegF(a)
            | Op::NotB(a)
            | Op::GetPropShape { obj: a, .. }
            | Op::ShapeVals { obj: a, .. }
            | Op::ShapeValsAny { obj: a, .. }
            | Op::TryShapeVals { obj: a, .. }
            | Op::TryD3Target(a)
            | Op::HotVals(a)
            | Op::IterPure { src: a, .. }
            | Op::Throw { v: a, .. }
            | Op::LoadSlot { vals: a, .. }
            | Op::GetPropPoly { obj: a, .. }
            | Op::InlineMegaGetProp { obj: a, .. }
            | Op::StrCase { obj: a, .. }
            | Op::CharCodeStr(a)
            | Op::GuardCharCodeStr(a)
            | Op::GuardStrFn(a, _)
            | Op::DvBase(a)
            | Op::TaBase { obj: a, .. }
            | Op::ArrBase(a)
            | Op::GuardArrProto(a)
            | Op::GuardArr(a)
            | Op::ArrPop(a)
            | Op::IterToArray { src: a, .. }
            | Op::GetPriv { obj: a, .. }
            | Op::Length { obj: a, .. }
            | Op::GuardFid { v: a, .. }
            | Op::IsFid { v: a, .. }
            | Op::CalleeUpvalGet { callee: a, .. }
            | Op::CalleeThis { callee: a }
            | Op::GuardConstObj { obj: a, .. }
            | Op::StaticVals { obj: a, .. }
            | Op::GuardClass { obj: a, .. }
            | Op::TruthyShape { obj: a, .. }
            | Op::IsClassPoly { obj: a, .. }
            | Op::IsProtoPoly { obj: a, .. }
            | Op::NewEmptyColl { callee: a, .. }
            | Op::ToNum { src: a, .. }
            | Op::BigFromRaw { raw: a, .. }
            | Op::BigRawBit { raw: a, .. }
            | Op::BigToF64(a)
            | Op::BigFromNum(a)
            | Op::BigRawToF64 { raw: a, .. }
            | Op::BigLow64(a)
            | Op::RegExpSpanLen { exec_v: a, .. }
            | Op::RegExpSpanArrLen { exec_v: a }
            | Op::RegExpSpanIndex { exec_v: a }
            | Op::RegExpSpanNum { exec_v: a, .. }
            | Op::RegExpSpanStr { exec_v: a, .. }
            | Op::RegExpSpanIter { exec_v: a }
            | Op::RegExpSpanGroups { exec_v: a }
            | Op::RegExpSpanGroupLen { groups_v: a, .. }
            | Op::RegExpSpanGroupNum { groups_v: a, .. } => f(a),
            Op::CallOut {
                lane: CallLane::SetProp { obj_v: a, val_v: b, .. },
                ..
            }
            | Op::TruthyVals { obj: a, vals: b }
            | Op::StrictEqAtom { a, atom_ok: b, .. }
            | Op::SetPropShape { obj: a, val: b, .. }
            | Op::LoadSlotOrSlow { vals: a, obj: b, .. }
            | Op::SetPropPoly { obj: a, val: b, .. }
            | Op::SetPropAdd { obj: a, val: b, .. }
            | Op::CalleeUpvalSet { callee: a, val: b, .. }
            | Op::MathCall2(_, a, b)
            | Op::MinMaxF(_, a, b)
            | Op::MinMaxI(_, a, b)
            | Op::ImulI(a, b)
            | Op::ModF(a, b)
            | Op::AddT(a, b)
            | Op::AddStrPure(a, b, _)
            | Op::StrAppend(a, b, _)
            | Op::StrictEqH(_, a, b)
            | Op::LooseEq { a, b, .. }
            | Op::InstanceOf { val: a, ctor: b, .. }
            | Op::TypeOfSame { a, b, .. }
            | Op::ConcatChain { a, b, .. }
            | Op::CellSet { cell: a, src: b, .. }
            | Op::AppendDataProp { obj: a, val: b, .. }
            | Op::ToPropKey { obj: a, src: b, .. }
            | Op::HasProp { key: a, obj: b, .. }
            | Op::TryArrSearch { arr: a, needle: b, .. }
            | Op::GetIndex { obj: a, key: b, .. }
            | Op::ArrayAppend { arr: a, val: b, .. }
            | Op::SetPriv { obj: a, val: b, .. }
            | Op::StringFromChar { callee: a, arg: b, .. }
            | Op::AddF(a, b)
            | Op::SubF(a, b)
            | Op::AddI(a, b, _)
            | Op::SubI(a, b, _)
            | Op::ModI(a, b)
            | Op::MulF(a, b)
            | Op::DivF(a, b)
            | Op::Bit(_, a, b)
            | Op::UshrF(a, b)
            | Op::CmpF(_, a, b)
            | Op::CmpI(_, a, b)
            | Op::CmpT(_, a, b)
            | Op::BigBin(_, a, b)
            | Op::BigCmp(_, a, b)
            | Op::CmpB(_, a, b)
            | Op::StrictEqT(_, a, b) => {
                f(a);
                f(b);
            }
            Op::Hypot3(a, b, c)
            | Op::IsArray { val: a, callee: b, this_v: c, .. }
            | Op::ObjectKeys { obj: a, callee: b, this_v: c, .. }
            | Op::StoreSlot { vals: a, obj: b, val: c, .. }
            | Op::StoreSlotOrSlow { vals: a, obj: b, val: c, .. }
            | Op::InitDataPropDyn { obj: a, key: b, val: c, .. }
            | Op::SetIndex { obj: a, key: b, val: c, .. }
            | Op::ForInLive { obj: a, key: b, recv: c }
            | Op::StrictEqId { a, b, b_id: c, .. }
            | Op::CharCodeAt { ptr: a, obj: b, idx: c } => {
                f(a);
                f(b);
                f(c);
            }
            Op::StrHas { ptr, obj, at, .. } => {
                f(ptr);
                f(obj);
                if let Some(at) = at {
                    f(at);
                }
            }
            Op::TaGet { obj: a, base: b, len: c, key: d, .. } | Op::ArrGet { obj: a, base: b, len: c, key: d, .. } => {
                for u in [a, b, c, d] {
                    f(u);
                }
            }
            Op::TaSet { obj: a, base: b, len: c, key: d, val: e, .. } | Op::ArrSet { obj: a, base: b, len: c, key: d, val: e } => {
                for u in [a, b, c, d, e] {
                    f(u);
                }
            }
            Op::DvLen { obj: a, base: b }
            | Op::TaLen { obj: a, base: b, .. }
            | Op::ArrLen { obj: a, base: b }
            | Op::CbPut { at: a, val: b }
            | Op::GuardNotSame(a, b) => {
                f(a);
                f(b);
            }
            Op::ArrPut { obj, key, val } => {
                f(obj);
                f(key);
                f(val);
            }
            Op::ArrPush { obj, ref vals } => {
                f(obj);
                for &u in vals {
                    f(u);
                }
            }
            Op::DvGet { obj: a, base: b, len: c, pos: d, le: e, .. } => {
                for u in [a, b, c, d, e] {
                    f(u);
                }
            }
            Op::DvSet { obj: a, base: b, len: c, pos: d, val: x, le: e, .. } => {
                for u in [a, b, c, d, x, e] {
                    f(u);
                }
            }
            Op::ReturnFinally { v, ref lazy_iters, .. } => {
                f(v);
                for &u in lazy_iters {
                    f(u);
                }
            }
        }
    }

    /// Rewrite every SSA operand (including `Op::Phi` inputs) through `f`.
    pub(crate) fn map_operands(&mut self, mut f: impl FnMut(V) -> V) {
        match self {
            Op::ConstI32(_)
            | Op::ConstF64(_)
            | Op::ConstBool(_)
            | Op::ConstTagged(_)
            | Op::Param(_)
            | Op::LoadGlobal(_)
            | Op::LoadGlobalOrUndef(_)
            | Op::LoadGlobalSlow { .. }
            | Op::LoadGlobalOrUndefSlow { .. }
            | Op::LoadCallee { .. }
            | Op::LoadNewTarget { .. }
            | Op::TailCallGuard { .. }
            | Op::BailOnly { .. }
            | Op::MakeFunc { .. }
            | Op::NewObject { .. }
            | Op::NewPlannedObject { .. }
            | Op::SuperCtorFetch { .. }
            | Op::SuperCtorDirect { .. }
            | Op::RegExpLitProbe { .. }
            | Op::RegExpLitTest { .. }
            | Op::IterProbe
            | Op::ReadD3EvictGen
            | Op::CallOut {
                lane: CallLane::None | CallLane::Computed { .. } | CallLane::Spread { .. },
                ..
            }
            | Op::NewLane { .. }
            | Op::NewClass { .. }
            | Op::ClassConst { .. }
            | Op::LoadProtoSlot { .. }
            | Op::AllocOut { .. }
            | Op::IterStep { .. }
            | Op::WindowLoad(_)
            | Op::Handler { .. }
            | Op::EndFinally { .. }
            | Op::IterCloseFin { .. }
            | Op::JumpFinally { .. }
            | Op::UpvalGet(_)
            | Op::GuardSuper { .. }
            | Op::DvIntrinsic { .. }
            | Op::Random
            | Op::RouteGuard
            | Op::PrivOnce { .. }
            | Op::MathGuard { recv: None, .. } => {}
            Op::Unmade | Op::GuardGlobalSet(_) | Op::GuardArrIter | Op::GuardArrayFn(_) | Op::GuardNew { callee: None, .. } => {}
            Op::GuardNew { callee: Some(a), .. } => *a = f(*a),
            Op::InitInst { obj, vals } => {
                *obj = f(*obj);
                for v in vals {
                    *v = f(*v);
                }
            }
            Op::Literal { vals, .. } | Op::NewArrayLit { vals, .. } | Op::NewInst { vals, .. } => {
                for u in vals.iter_mut() {
                    *u = f(*u);
                }
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::NewFlatArray { vals, .. } => {
                for u in vals.iter_mut() {
                    *u = f(*u);
                }
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::GuardArrPush { .. } | Op::FlatArrayDead { .. } => {}
            #[cfg(not(feature = "safe-sandbox"))]
            Op::ArrPopFlat { arr, .. } => *arr = f(*arr),
            #[cfg(not(feature = "safe-sandbox"))]
            Op::ArrPushFlat { arr, vals, .. } => {
                *arr = f(*arr);
                for u in vals.iter_mut() {
                    *u = f(*u);
                }
            }
            Op::AddRun { obj, vals, .. } => {
                *obj = f(*obj);
                for u in vals.iter_mut() {
                    *u = f(*u);
                }
            }
            Op::Phi(ins) => {
                for u in ins.iter_mut() {
                    *u = f(*u);
                }
            }
            Op::CallOut {
                lane: CallLane::Plain {
                    callee_v,
                    this_v,
                    args_v,
                    d3_cached,
                    ..
                },
                ..
            } => {
                *callee_v = f(*callee_v);
                if let Some(t) = this_v {
                    *t = f(*t);
                }
                for a in args_v.iter_mut().flatten() {
                    *a = f(*a);
                }
                if let Some((tgt_v, gen_v)) = d3_cached {
                    *tgt_v = f(*tgt_v);
                    *gen_v = f(*gen_v);
                }
            }
            Op::CallOut {
                lane: CallLane::InlineTail { callee_v, this_v, args_v, .. },
                ..
            } => {
                *callee_v = f(*callee_v);
                *this_v = f(*this_v);
                for a in args_v.iter_mut().flatten() {
                    *a = f(*a);
                }
            }
            Op::CallOut {
                lane: CallLane::Method { obj_v, args_v, .. },
                ..
            } => {
                *obj_v = f(*obj_v);
                for a in args_v.iter_mut().flatten() {
                    *a = f(*a);
                }
            }
            Op::RegExpMethod {
                callee_v,
                this_ssa,
                arg0_v,
                arg1_v,
                ..
            } => {
                *callee_v = f(*callee_v);
                *this_ssa = f(*this_ssa);
                if let Some(a0) = arg0_v {
                    *a0 = f(*a0);
                }
                if let Some(a1) = arg1_v {
                    *a1 = f(*a1);
                }
            }
            Op::MakeCell { init, .. } => {
                if let Some(iv) = init {
                    *iv = f(*iv);
                }
            }
            Op::MakeClosure { captures, .. } => {
                for (_, u) in captures.iter_mut() {
                    *u = f(*u);
                }
            }
            Op::CallOut {
                lane: CallLane::Prop { obj_v: a, .. },
                ..
            }
            | Op::StrictEqBits(_, a, _)
            | Op::IsAtomOrPrim(a)
            | Op::PrivIn { obj: a, .. }
            | Op::IsIdentityVal(a)
            | Op::IsNullish { a, .. }
            | Op::MathGuard { recv: Some(a), .. }
            | Op::StoreGlobal(_, a)
            | Op::GuardCallee { v: a, .. }
            | Op::GuardBits { v: a, .. }
            | Op::MathF1(_, a)
            | Op::Clz32(a)
            | Op::NumIs(a, _)
            | Op::MathCall1(_, a)
            | Op::BitNotI(a)
            | Op::TypeOf(a)
            | Op::TypeOfIs { a, .. }
            | Op::CheckCoercible { src: a, .. }
            | Op::ThisCheck { src: a, .. }
            | Op::ToConcatKey { src: a, .. }
            | Op::CellGet { cell: a, .. }
            | Op::LenOf { obj: a }
            | Op::CbStart { arr: a, .. }
            | Op::CbTake { n: a }
            | Op::ArgsList { f: a, .. }
            | Op::GuardArgsKey(a)
            | Op::ForInKeys { obj: a, .. }
            | Op::UpvalSet(_, a)
            | Op::IterDone(a)
            | Op::I32ToF64(a)
            | Op::TaggedToF64(a)
            | Op::F64ToI32(a)
            | Op::TaggedToI32(a)
            | Op::TaggedToI32Exact(a)
            | Op::UshrI(a, _)
            | Op::AddIK(a, _, _)
            | Op::Box(a)
            | Op::TaggedTruthy(a)
            | Op::F64Truthy(a)
            | Op::I32Truthy(a)
            | Op::InRangeI(a, _, _)
            | Op::InBitmaskI(a, _, _)
            | Op::NegF(a)
            | Op::NotB(a)
            | Op::GetPropShape { obj: a, .. }
            | Op::ShapeVals { obj: a, .. }
            | Op::ShapeValsAny { obj: a, .. }
            | Op::TryShapeVals { obj: a, .. }
            | Op::TryD3Target(a)
            | Op::HotVals(a)
            | Op::IterPure { src: a, .. }
            | Op::Throw { v: a, .. }
            | Op::LoadSlot { vals: a, .. }
            | Op::GetPropPoly { obj: a, .. }
            | Op::InlineMegaGetProp { obj: a, .. }
            | Op::StrCase { obj: a, .. }
            | Op::CharCodeStr(a)
            | Op::GuardCharCodeStr(a)
            | Op::GuardStrFn(a, _)
            | Op::DvBase(a)
            | Op::TaBase { obj: a, .. }
            | Op::ArrBase(a)
            | Op::GuardArrProto(a)
            | Op::GuardArr(a)
            | Op::ArrPop(a)
            | Op::IterToArray { src: a, .. }
            | Op::GetPriv { obj: a, .. }
            | Op::Length { obj: a, .. }
            | Op::GuardFid { v: a, .. }
            | Op::IsFid { v: a, .. }
            | Op::CalleeUpvalGet { callee: a, .. }
            | Op::CalleeThis { callee: a }
            | Op::GuardConstObj { obj: a, .. }
            | Op::StaticVals { obj: a, .. }
            | Op::GuardClass { obj: a, .. }
            | Op::TruthyShape { obj: a, .. }
            | Op::IsClassPoly { obj: a, .. }
            | Op::IsProtoPoly { obj: a, .. }
            | Op::NewEmptyColl { callee: a, .. }
            | Op::ToNum { src: a, .. }
            | Op::BigFromRaw { raw: a, .. }
            | Op::BigRawBit { raw: a, .. }
            | Op::BigToF64(a)
            | Op::BigFromNum(a)
            | Op::BigRawToF64 { raw: a, .. }
            | Op::BigLow64(a)
            | Op::RegExpSpanLen { exec_v: a, .. }
            | Op::RegExpSpanArrLen { exec_v: a }
            | Op::RegExpSpanIndex { exec_v: a }
            | Op::RegExpSpanNum { exec_v: a, .. }
            | Op::RegExpSpanStr { exec_v: a, .. }
            | Op::RegExpSpanIter { exec_v: a }
            | Op::RegExpSpanGroups { exec_v: a }
            | Op::RegExpSpanGroupLen { groups_v: a, .. }
            | Op::RegExpSpanGroupNum { groups_v: a, .. } => {
                *a = f(*a);
            }
            Op::CallOut {
                lane: CallLane::SetProp { obj_v: a, val_v: b, .. },
                ..
            }
            | Op::TruthyVals { obj: a, vals: b }
            | Op::StrictEqAtom { a, atom_ok: b, .. }
            | Op::SetPropShape { obj: a, val: b, .. }
            | Op::LoadSlotOrSlow { vals: a, obj: b, .. }
            | Op::SetPropPoly { obj: a, val: b, .. }
            | Op::SetPropAdd { obj: a, val: b, .. }
            | Op::CalleeUpvalSet { callee: a, val: b, .. }
            | Op::MathCall2(_, a, b)
            | Op::MinMaxF(_, a, b)
            | Op::MinMaxI(_, a, b)
            | Op::ImulI(a, b)
            | Op::ModF(a, b)
            | Op::AddT(a, b)
            | Op::AddStrPure(a, b, _)
            | Op::StrAppend(a, b, _)
            | Op::StrictEqH(_, a, b)
            | Op::LooseEq { a, b, .. }
            | Op::InstanceOf { val: a, ctor: b, .. }
            | Op::TypeOfSame { a, b, .. }
            | Op::ConcatChain { a, b, .. }
            | Op::CellSet { cell: a, src: b, .. }
            | Op::AppendDataProp { obj: a, val: b, .. }
            | Op::ToPropKey { obj: a, src: b, .. }
            | Op::HasProp { key: a, obj: b, .. }
            | Op::TryArrSearch { arr: a, needle: b, .. }
            | Op::GetIndex { obj: a, key: b, .. }
            | Op::ArrayAppend { arr: a, val: b, .. }
            | Op::SetPriv { obj: a, val: b, .. }
            | Op::StringFromChar { callee: a, arg: b, .. }
            | Op::AddF(a, b)
            | Op::SubF(a, b)
            | Op::AddI(a, b, _)
            | Op::SubI(a, b, _)
            | Op::ModI(a, b)
            | Op::MulF(a, b)
            | Op::DivF(a, b)
            | Op::Bit(_, a, b)
            | Op::UshrF(a, b)
            | Op::CmpF(_, a, b)
            | Op::CmpI(_, a, b)
            | Op::CmpT(_, a, b)
            | Op::BigBin(_, a, b)
            | Op::BigCmp(_, a, b)
            | Op::CmpB(_, a, b)
            | Op::StrictEqT(_, a, b) => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::Hypot3(a, b, c)
            | Op::IsArray { val: a, callee: b, this_v: c, .. }
            | Op::ObjectKeys { obj: a, callee: b, this_v: c, .. }
            | Op::StoreSlot { vals: a, obj: b, val: c, .. }
            | Op::StoreSlotOrSlow { vals: a, obj: b, val: c, .. }
            | Op::InitDataPropDyn { obj: a, key: b, val: c, .. }
            | Op::SetIndex { obj: a, key: b, val: c, .. }
            | Op::ForInLive { obj: a, key: b, recv: c }
            | Op::StrictEqId { a, b, b_id: c, .. }
            | Op::CharCodeAt { ptr: a, obj: b, idx: c } => {
                *a = f(*a);
                *b = f(*b);
                *c = f(*c);
            }
            Op::StrHas { ptr, obj, at, .. } => {
                *ptr = f(*ptr);
                *obj = f(*obj);
                if let Some(at) = at {
                    *at = f(*at);
                }
            }
            Op::TaGet { obj: a, base: b, len: c, key: d, .. } | Op::ArrGet { obj: a, base: b, len: c, key: d, .. } => {
                for u in [a, b, c, d] {
                    *u = f(*u);
                }
            }
            Op::TaSet { obj: a, base: b, len: c, key: d, val: e, .. } | Op::ArrSet { obj: a, base: b, len: c, key: d, val: e } => {
                for u in [a, b, c, d, e] {
                    *u = f(*u);
                }
            }
            Op::DvLen { obj: a, base: b }
            | Op::TaLen { obj: a, base: b, .. }
            | Op::ArrLen { obj: a, base: b }
            | Op::CbPut { at: a, val: b }
            | Op::GuardNotSame(a, b) => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::ArrPut { obj, key, val } => {
                *obj = f(*obj);
                *key = f(*key);
                *val = f(*val);
            }
            Op::ArrPush { obj, vals } => {
                *obj = f(*obj);
                for u in vals {
                    *u = f(*u);
                }
            }
            Op::DvGet { obj: a, base: b, len: c, pos: d, le: e, .. } => {
                for u in [a, b, c, d, e] {
                    *u = f(*u);
                }
            }
            Op::DvSet { obj: a, base: b, len: c, pos: d, val: x, le: e, .. } => {
                for u in [a, b, c, d, x, e] {
                    *u = f(*u);
                }
            }
            Op::ReturnFinally { v, lazy_iters, .. } => {
                *v = f(*v);
                for u in lazy_iters.iter_mut() {
                    *u = f(*u);
                }
            }
        }
    }
}

/// How `Op::JumpFinally` handles brackets left by a `break`/`continue` jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JumpFinallyMode {
    /// Call `jit_jump_finally_opt` to unwind non-lazy handlers on `vm.frames`.
    Helper,
    /// A left lazy bracket is a real user `finally`: bail at `ip` through
    /// `exit_for_ip(ip)` so the interpreter pushes lazy handlers and runs it.
    LazyBail { ip: u32 },
}

pub(crate) struct Inst {
    pub(crate) op: Op,
    pub(crate) rep: Rep,
    /// The frame state a failed guard of this op deopts with (a call-out's:
    /// the one written before the call).
    pub(crate) fs: Option<u32>,
    pub(crate) block: B,
}

pub(crate) enum Term {
    Jump(B),
    /// On a Bool: `t` when true.
    Branch { cond: V, t: B, f: B },
    /// Constant-enum integer jump table: dispatches `val` against `min_val..=min_val+span`.
    Switch {
        val: V,
        min_val: i32,
        targets: Vec<Option<B>>,
        default: B,
    },
    /// A boxed value.
    Return(V),
    /// The block's last op left the body (`JumpFinally`, `Throw`).
    Exit,
}

/// Most blocks have at most two successors. Keep those edges inline during
/// liveness and reachability walks, including repeated fixed-point passes.
pub(crate) enum Successors {
    Inline(Option<B>, Option<B>),
    Switch(std::vec::IntoIter<B>),
}

impl Iterator for Successors {
    type Item = B;

    #[inline]
    fn next(&mut self) -> Option<B> {
        match self {
            Self::Inline(first, second) => first.take().or_else(|| second.take()),
            Self::Switch(targets) => targets.next(),
        }
    }
}

impl Successors {
    #[inline(never)]
    fn switch(targets: &[Option<B>], default: B) -> Self {
        let mut out = Vec::with_capacity(targets.len() + 1);
        out.push(default);
        for &target in targets.iter().flatten() {
            if !out.contains(&target) {
                out.push(target);
            }
        }
        Self::Switch(out.into_iter())
    }

    pub(crate) fn contains(&self, target: &B) -> bool {
        match self {
            Self::Inline(a, b) => *a == Some(*target) || *b == Some(*target),
            Self::Switch(targets) => targets.as_slice().contains(target),
        }
    }
}

impl Term {
    #[inline]
    pub(crate) fn succs(&self) -> Successors {
        match *self {
            Term::Jump(s) => Successors::Inline(Some(s), None),
            Term::Branch { t, f, .. } => Successors::Inline(Some(t), (t != f).then_some(f)),
            Term::Switch { ref targets, default, .. } => Successors::switch(targets, default),
            Term::Return(_) | Term::Exit => Successors::Inline(None, None),
        }
    }
}

/// The operators of [`Op::BigBin`]; `>>>` has none on BigInts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum BigArith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

pub(crate) struct Block {
    /// The phis, then the block's other values, in order.
    pub(crate) insts: Vec<V>,
    pub(crate) term: Term,
    pub(crate) preds: Vec<B>,
    /// Entry `(ip, live_regs)` for loop headers, used by LICM to synthesize
    /// preheader `FrameState`s for hoisted guards.
    pub(crate) entry_state: Option<(u32, Vec<(u16, V)>)>,
}

/// What a failed guard writes back: the position to resume at and, for
/// each VM register live there, the value it holds.
#[derive(Clone)]
pub(crate) struct FrameState {
    pub(crate) ip: u32,
    /// The site a deopt here blames (`Jit::note_opt_deopt`): the op's
    /// position, an inlined body's call, or `ENTRY_SITE`.
    pub(crate) why: u32,
    pub(crate) regs: Vec<(u16, V)>,
    /// Scalar-replaced local `MakeCell`s live at this bail point: `(cell_reg, live_val)`.
    pub(crate) virt_cells: Vec<(u16, V)>,
    /// Scalar-replaced local `MakeClosure`/`MakeArrow`/`MakeFunc`s live at this
    /// bail point: `(clos_reg, make_ip, non_cell_captures)`.
    pub(crate) virt_closures: Vec<(u16, u32, Vec<(u16, V)>)>,
    /// The objects live here that were never made
    /// (`hoist::scalarize_local_objects`): a bail makes them.
    pub(crate) virt_objs: Vec<VirtObj>,
}

/// An object whose fields are kept as values of their own.
#[derive(Clone, PartialEq)]
pub(crate) struct VirtObj {
    /// The registers it is in.
    pub(crate) regs: Vec<u16>,
    pub(crate) make: VirtMake,
    /// What its fields hold, in slot order.
    pub(crate) vals: Vec<V>,
    /// The fields that hold one of the state's others instead, which is before
    /// it: the slot, and which.
    pub(crate) inner: Vec<(u8, u16)>,
}

/// How to make a [`VirtObj`].
#[derive(Clone, Copy)]
pub(crate) enum VirtMake {
    /// `Op::Literal`'s plan and shape.
    Literal { plan_ptr: u64, shape: u32 },
    /// `Op::NewInst`'s.
    Inst(&'static super::super::NewLanePlan),
    /// An Array of this many elements (`Op::NewArrayLit`).
    Array(usize),
}

impl VirtMake {
    /// Its layout; no op tests an Array for one.
    pub(crate) fn shape(self) -> u32 {
        match self {
            VirtMake::Literal { shape, .. } => shape,
            VirtMake::Inst(plan) => plan.shape,
            VirtMake::Array(_) => u32::MAX,
        }
    }
}

/// Whether both make objects no program can tell apart (two literals of one
/// shape may have plans of their own).
impl PartialEq for VirtMake {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (VirtMake::Literal { shape: a, .. }, VirtMake::Literal { shape: b, .. }) => a == b,
            (VirtMake::Array(a), VirtMake::Array(b)) => a == b,
            (VirtMake::Inst(a), VirtMake::Inst(b)) => {
                a.shape == b.shape && a.class == b.class && a.proto == b.proto && a.keys == b.keys
            }
            _ => false,
        }
    }
}

impl FrameState {
    /// Whether a bail here makes something first.
    pub(crate) fn has_virtuals(&self) -> bool {
        !self.virt_cells.is_empty() || !self.virt_closures.is_empty() || !self.virt_objs.is_empty()
    }

    #[inline]
    pub(crate) fn for_each_val(&self, mut f: impl FnMut(V)) {
        for &(_, v) in &self.regs {
            f(v);
        }
        for &(_, v) in &self.virt_cells {
            f(v);
        }
        for (_, _, caps) in &self.virt_closures {
            for &(_, v) in caps {
                f(v);
            }
        }
        for &v in self.virt_objs.iter().flat_map(|o| &o.vals) {
            f(v);
        }
    }

    #[inline]
    pub(crate) fn for_each_val_mut(&mut self, mut f: impl FnMut(&mut V)) {
        for (_, v) in &mut self.regs {
            f(v);
        }
        for (_, v) in &mut self.virt_cells {
            f(v);
        }
        for (_, _, caps) in &mut self.virt_closures {
            for (_, v) in caps {
                f(v);
            }
        }
        for v in self.virt_objs.iter_mut().flat_map(|o| &mut o.vals) {
            f(v);
        }
    }
}

env_off_switch! {
    /// A parameter that holds an int32 when its function is compiled is taken
    /// for one (`Inputs::param_ints`).
    fn param_int_enabled() = "ZIPP_NO_OPT_PARAM_INT"
}

/// The deopt site of the parameters unboxed at entry.
pub(crate) const ENTRY_SITE: u32 = u32::MAX;
/// In `Inputs::generic`: every site is generic (`Jit::note_opt_deopt`).
pub(crate) const ALL_SITES: u32 = u32::MAX - 1;
/// `ENTRY_SITE` where one of them is taken for an int32 (`Inputs::param_ints`):
/// the next body takes them for Numbers.
pub(crate) const ENTRY_INT_SITE: u32 = u32::MAX - 2;
/// Bit set in `FrameState::why` on a monomorphic `Site::Call` `Op::GuardFid`
/// so `Jit::note_opt_deopt` distinguishes a callee-identity mismatch (which
/// downgrades to a non-deopting 1-arm `InlinePlan::Poly`) from an internal
/// guard deopt inside the inlined callee (which disables re-inlining at `ip`
/// without triggering a round-2 eviction into `ALL_SITES`).
pub(crate) const GUARD_FID_BIT: u32 = 1 << 30;
/// Bit set in `FrameState::why` on exact-int32 arithmetic/compare speculation
/// (`Op::TaggedToI32Exact` / `AddI` / `SubI` / `AddIK`) so a double deopt
/// downgrades ONLY the int32 speculation to `f64` (`AddF`/`SubF`/`CmpF`)
/// without marking the site fully `generic` (`AddT`/`CmpT`).
pub(crate) const SPEC_I32_BIT: u32 = 1 << 29;
/// Bit set in `FrameState::why` on a read that takes what it has always met
/// for granted: an element that is a Number (`ELEM_NUMS`; one that is an int32
/// has `SPEC_I32_BIT`), an object of the one shape (`hoist::guard_loop_reads`).
/// A deopt takes that back, and leaves the site the rest it knows.
pub(crate) const SPEC_ANY_BIT: u32 = 1 << 28;
/// Bit set in `FrameState::why` on an element access compiled for the one kind
/// of array it had met (`ta_kind_at`): the next body reads any kind there.
pub(crate) const ELEM_KIND_BIT: u32 = 1 << 27;
/// Bit set in `FrameState::why` on a private-name access compiled for the
/// layouts it had met (`Fn::priv_site`): the interpreter's next step there
/// adds the one it met now, or finds the site unfit for them (`Vm::priv_unfit`).
pub(crate) const PRIV_LAYOUT_BIT: u32 = 1 << 26;
/// In `Inputs::generic`: no private-name access is compiled for its layouts.
pub(crate) const ALL_PRIV_LAYOUTS: u32 = u32::MAX - 4;
/// In `Inputs::generic`: no element access is compiled for one kind.
pub(crate) const ALL_ELEM_KINDS: u32 = u32::MAX - 3;

/// The op the site `why` is of, whatever its bits say of the guard; one that
/// stands for no op is itself.
pub(crate) fn site_ip(why: u32) -> u32 {
    if why >> 31 != 0 {
        return why;
    }
    why & !(GUARD_FID_BIT | SPEC_I32_BIT | SPEC_ANY_BIT | ELEM_KIND_BIT | PRIV_LAYOUT_BIT)
}

/// Whether the site `why` only has one of those to give up.
pub(crate) fn widens(why: u32) -> bool {
    why == ENTRY_INT_SITE
        || why < GUARD_FID_BIT && why & (SPEC_I32_BIT | SPEC_ANY_BIT | ELEM_KIND_BIT | PRIV_LAYOUT_BIT) != 0
}

/// Whether it is only a private-name access that met another layout.
pub(crate) fn priv_layout_site(why: u32) -> bool {
    why < SPEC_ANY_BIT && why & (ELEM_KIND_BIT | PRIV_LAYOUT_BIT) == PRIV_LAYOUT_BIT
}

/// Whether it is only an element access that met another kind of array.
pub(crate) fn elem_kind_site(why: u32) -> bool {
    why < GUARD_FID_BIT && why & ELEM_KIND_BIT != 0
}

/// Whether `generic` (`Inputs::generic`) makes the site `ip` generic.
fn is_generic(generic: Option<&rustc_hash::FxHashSet<u32>>, ip: u32) -> bool {
    generic.is_some_and(|g| g.contains(&ip) || g.contains(&ALL_SITES))
}

/// Whether exact-int32 speculation is disabled at `ip` (either fully generic
/// or previously deopted on a double/overflow via `SPEC_I32_BIT`).
fn is_i32_spec_off(generic: Option<&rustc_hash::FxHashSet<u32>>, ip: u32) -> bool {
    generic.is_some_and(|g| g.contains(&ip) || g.contains(&(ip | SPEC_I32_BIT)) || g.contains(&ALL_SITES))
}

/// Metadata for a scalarized non-escaping LIFO array of homogeneous fixed-shape
/// `Op::Literal`s (`Step 27B`, `Func::virt_obj_stacks`).
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Clone, Copy)]
pub(crate) struct VirtObjStack {
    pub(crate) plan_ptr: u64,
    pub(crate) shape: u32,
    pub(crate) count: u16,
}

pub(crate) struct Func {
    pub(crate) func_id: u32,
    /// Built for one loop (`OsrEntry`).
    pub(crate) osr: bool,
    /// The handlers a loop's entry takes off the frame (`LazyTry::chain`).
    pub(crate) osr_handlers: Vec<(u64, bool)>,
    pub(crate) insts: Vec<Inst>,
    pub(crate) blocks: Vec<Block>,
    pub(crate) states: Vec<FrameState>,
    /// Calls inlined, for the log.
    pub(crate) inlined: u32,
    /// The intrinsic `Math` the `MathGuard`s prove.
    pub(crate) math: Option<MathIntrinsicGuard>,
    /// The nursery barrier may test generation bytes (`emit_heap_store_barrier`).
    pub(crate) gen_lane: bool,
    /// This body's number among the function's Tier O bodies, which its
    /// deopts report: a parked one still running (an array builtin's
    /// callback) must not count against its successor (`Jit::opt_gen`).
    pub(crate) body_gen: u32,
    /// Typed-array records in the frame, Tier C's (`emit_ta_cache_get`):
    /// one per receiver register of the most element accesses, at most
    /// `MAX_TA_RECORDS`.
    pub(crate) ta_records: u8,
    /// The call sites with Tier C's emitted cross-call lanes (`CallLane`),
    /// the helpers they call, and the function's register count.
    pub(crate) cross: FxHashMap<u32, super::super::CrossCallSitePlan>,
    pub(crate) tail_calls: FxHashMap<(u32, u16), super::super::SameProtoCross3Plan>,
    pub(crate) heap: Option<super::super::HeapHelpers>,
    pub(crate) reg_count: u16,
    /// The `CallWithThis` sites whose callee may be an intrinsic Tier C
    /// calls directly (`captured_builtin_lane`): Map / Set lookups and
    /// writes, `push`, `charCodeAt` and the string methods.
    pub(crate) captured: FxHashMap<u32, super::super::inline::CapturedLane>,
    /// The method calls that `vm/engine/native_ask.rs` may answer.
    pub(crate) asks: FxHashMap<u32, Ask>,
    /// The other `CallWithThis` sites whose callee may be a callback method
    /// of `Array.prototype`: its `arr_callback_name` id and its intrinsic.
    pub(crate) captured_callbacks: FxHashMap<u32, (u8, u64)>,
    /// Each `GetProp`'s inline cache site, as Tier C numbers them (the k-th
    /// `GetProp` / `SetProp` of the body takes the k-th reserved site), and
    /// whether its ways are shape-keyed (`opt::ic_identity_keyed`).
    pub(crate) ic_sites: FxHashMap<u32, (u32, bool)>,
    /// Class-method inline read guards (`ClassReadPlan`), keyed by `ip`.
    pub(crate) class_read: FxHashMap<u32, super::super::ClassReadLane>,
    pub(crate) local_class_versions: rustc_hash::FxHashSet<(u32, u32)>,
    /// Per-bytecode-register flag: true for `0..=param_count` never written in
    /// the function, so `Op::Param(r)` can spill to `Loc::Param(r)` (`[rbx+8*r]`).
    pub(crate) readonly_param: Vec<bool>,
    /// Exact callee function IDs actually inlined into this body.
    pub(crate) inlined_callees: Vec<u32>,
    /// Statically proven plain closure plans (`ReadyClosures`), keyed by `ip`.
    pub(crate) plain_closures: FxHashMap<u32, super::super::PlainClosurePlan>,
    /// Remapped plain `Upvals::Vals` closure plans created inside inlined callees,
    /// indexed by `Op::MakeClosure::inlined_plan`.
    pub(crate) inlined_closures: Vec<super::super::PlainClosurePlan>,
    /// Statically proven plain function plans (`ReadyFuncs`), keyed by `ip`.
    pub(crate) plain_makefunc: FxHashMap<u32, u32>,
    /// Function header metadata for D3 direct register-call emission and inline upvals.
    pub(crate) param_count: u16,
    pub(crate) upval_count: u16,
    pub(crate) upval_vals: bool,
    pub(crate) is_strict: bool,
    pub(crate) lexical_this: bool,
    /// Made by `hoist::iter_results`: only its direct entry is used, through
    /// `Jit::iter_table`.
    pub(crate) iter_result: bool,
    pub(crate) d3_proto_ok: bool,
    pub(crate) d3_mut_callees: rustc_hash::FxHashSet<u32>,
    /// Class-method callee `fid`s proven to return `undefined` on all paths
    /// (for zero-frame void commit-tail jumps in `d3-mut` callers, Step 39D).
    pub(crate) d3_void_callees: rustc_hash::FxHashSet<u32>,
    pub(crate) route_epoch: u32,
    /// Whole-function-entry lazy handler plan (`proto_mem::lazy_tries_opt`).
    pub(crate) lazy_plan: super::super::proto_mem::LazyPlan,
    /// Whether this body may run frame-free (`proto_mem::lazy_frame_free_opt`).
    pub(crate) lazy_ff: bool,
    /// Whether cold `<stub:mega_prop>` hits may harvest `(shape, slot)` ways.
    pub(crate) harvest_poly: bool,
    /// Verified `func_id`s for folded immutable module functions (`Value bits -> fid`).
    pub(crate) const_global_fids: FxHashMap<u64, u32>,
    /// Folded constant heap values with pure bit-identity `===` semantics.
    pub(crate) const_identity_bits: rustc_hash::FxHashSet<u64>,
    /// The `IterStep`s of a `for (m of s.matchAll(re))` whose body reads `m`
    /// through `vm.exec_spans` (`hoist::optimize_regexp_exec`), with the
    /// `req_masks` their step (`jit_matchall_step_spans`) takes.
    pub(crate) iter_spans: FxHashMap<V, u64>,
    /// The `obj.push(...)` and `obj.pop()` calls, and the reads of `push`
    /// before one, that `hoist::lower_array_fns` may take for an Array's
    /// (`array_fn_sites`).
    pub(crate) array_fn_sites: FxHashSet<u32>,
    /// The `WindowLoad`s of such a step's value register: `true` there is the
    /// match in `vm.exec_spans`, and a frame state naming one writes the
    /// Array it stands for (`store_state_reg`).
    pub(crate) span_vals: rustc_hash::FxHashSet<V>,
    /// Inline shape/class IC plans indexed by `Op::HasProp::plan`.
    pub(crate) has_prop_plans: Vec<super::HasPropPlan>,
    /// Polymorphic ES5 prototype guard plans indexed by `Op::IsProtoPoly::plan`.
    pub(crate) proto_poly_plans: Vec<super::super::ProtoPolyLane>,
    pub(crate) super_lanes: Vec<super::super::SuperLane>,
    /// Scalarized non-escaping stack-of-literals descriptors (Step 27B).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) virt_obj_stacks: Vec<VirtObjStack>,
    /// The frame state of each `ArrPushFlat` and the push: writing that state
    /// makes the push's suppressed literal, whichever exit is taken.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) flat_push_states: FxHashMap<u32, V>,
    /// Elided single-use inline regex literals keyed by consuming SSA `V`
    /// (`pack_rx_lit(func_id, pat_const, flg_const)`, Step 37A).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) rx_lit_arg0: FxHashMap<V, u64>,
    /// Bytecode IPs whose `arg0` was elided into `rx_lit_arg0` (excluded from D3).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) rx_lit_ips: rustc_hash::FxHashSet<u32>,
    /// Top-level `str.split(sep[, limit])` call IPs eligible for the direct
    /// zero-`write_state` register-arg lane (`jit_str_split_direct_reg`, Step 37B).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) split_sites: rustc_hash::FxHashSet<u32>,
    /// These nonescaping split calls produce (count, tail string index)
    /// instead of a JS value. Only length and last-element reads consume it.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) split_summary: rustc_hash::FxHashSet<V>,
    /// A deopt state stores the original subject in this register until
    /// materialization reconstructs the split array without repeating JS.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) split_materialize: FxHashMap<u32, u16>,
}

impl Func {
    pub(crate) fn plain_closure_plan(
        &self,
        ip: u32,
        inlined_plan: Option<u32>,
    ) -> Option<&super::super::PlainClosurePlan> {
        match inlined_plan {
            Some(idx) => self.inlined_closures.get(idx as usize),
            None => self.plain_closures.get(&ip),
        }
    }
}

/// The element kind the typed-array access at `ip` is compiled for
/// (`Op::TaGet`, `Op::TaSet`; `Op::ArrGet` and `Op::ArrSet` for
/// `ELEM_INTS..=ELEM_ARRAY`), if it is; `kinds` as `Jit::ta_site_kinds`.
fn ta_kind_at(kinds: &[u8], generic: Option<&rustc_hash::FxHashSet<u32>>, ip: usize) -> Option<u8> {
    let k = kinds.get(ip)?.checked_sub(1).filter(|&k| k != ELEM_PUT)?;
    let widened = |bit: u32| generic.is_some_and(|g| g.contains(&(ip as u32 | bit)));
    if widened(ELEM_KIND_BIT) || generic.is_some_and(|g| g.contains(&ALL_ELEM_KINDS)) {
        return None;
    }
    let k = if k == ELEM_INTS && widened(SPEC_I32_BIT) { ELEM_NUMS } else { k };
    let k = if k == ELEM_NUMS && widened(SPEC_ANY_BIT) { ELEM_ARRAY } else { k };
    (!is_generic(generic, ip as u32)).then_some(k)
}

/// Whether the store at `ip` may be one that adds an element to an Array
/// (`Op::ArrPut`): it was seen to be, or a body made for elements that are
/// there gave up at it.
fn appends_at(kinds: &[u8], generic: Option<&rustc_hash::FxHashSet<u32>>, ip: usize) -> bool {
    let gave_up = || generic.is_some_and(|g| g.contains(&(ip as u32 | ELEM_KIND_BIT)));
    kinds
        .get(ip)
        .is_some_and(|&k| k == ELEM_PUT + 1 || (ELEM_INTS + 1..=ELEM_ARRAY + 1).contains(&k) && gave_up())
        && !is_generic(generic, ip as u32)
        && super::opt_array_fns_enabled()
        && crate::heap::array_layout().is_some()
}

/// The `for...of` steps to compile as reads of an Array by index: by
/// position, one more than the kind of its elements, 0 for the others. Any
/// loop no other iterable was seen at, until a guard of its step fails.
fn iter_array_kinds(
    code: &[Instr],
    kinds: &[u8],
    generic: Option<&rustc_hash::FxHashSet<u32>>,
    one_way: impl core::ops::Fn(usize) -> bool,
    live_at: impl core::ops::Fn(usize, u16) -> bool,
) -> Vec<u8> {
    let mut found = vec![0; code.len()];
    if !super::opt_iter_array_enabled() {
        return found;
    }
    for (ip, ins) in code.iter().enumerate() {
        let Instr::IterNext { value_dst, done_dst, iter, idx, .. } = *ins else { continue };
        // The step ends its block: its result is the branch after it, and the
        // element is read where the loop's body starts.
        let Some(&Instr::JumpIfTrue { cond, target }) = code.get(ip + 1) else { continue };
        let regs = [value_dst, done_dst, iter, idx];
        if cond != done_dst
            || (0..4).any(|k| regs[..k].contains(&regs[k]))
            || !one_way(ip)
            || live_at(target as usize, value_dst)
        {
            continue;
        }
        let prime = (0..ip).rev().find(|&k| matches!(code[k], Instr::IterPrime { iter: i, .. } if i == iter));
        if prime.and_then(|k| kinds.get(k)).is_some_and(|&k| k != 0) {
            continue;
        }
        let bits = |bit: u32| generic.is_some_and(|g| g.contains(&(ip as u32 | bit)));
        if is_generic(generic, ip as u32)
            || bits(ELEM_KIND_BIT)
            || generic.is_some_and(|g| g.contains(&ALL_ELEM_KINDS))
            || prime.is_some_and(|k| is_generic(generic, k as u32))
        {
            continue;
        }
        let kind = match kinds.get(ip) {
            Some(&k) if k > ELEM_INTS => k - 1,
            _ => ELEM_ARRAY,
        };
        let kind = if kind == ELEM_INTS && bits(SPEC_I32_BIT) { ELEM_NUMS } else { kind };
        let kind = if kind == ELEM_NUMS && bits(SPEC_ANY_BIT) { ELEM_ARRAY } else { kind };
        found[ip] = kind + 1;
    }
    found
}

/// A `for...of` step whose element is yet to be read, at the start of the
/// loop's body (`iter_array_kinds`).
struct IterElem {
    /// Where the body starts.
    at: usize,
    regs: [u16; 3],
    arr: V,
    base: V,
    len: V,
    key: V,
    kind: u8,
    /// The state of the step, for its check of the element.
    state: u32,
}

/// What an element of `kind` is read as.
fn ta_rep(kind: u8) -> Rep {
    match kind {
        0..=5 | ELEM_INTS => Rep::I32,
        ELEM_ARRAY => Rep::Tagged,
        _ => Rep::F64,
    }
}

/// The typed-array records a body keeps, as Tier C's `ta_cache_regs`.
const MAX_TA_RECORDS: usize = 12;

/// The registers whose typed arrays a body keeps a record of: the receivers
/// of its element accesses, the most used first.
fn ta_regs(code: &[Instr], kinds: &[u8], generic: Option<&rustc_hash::FxHashSet<u32>>) -> Vec<u16> {
    let mut counts: Vec<(u16, u32)> = Vec::new();
    for (ip, i) in code.iter().enumerate() {
        if ta_kind_at(kinds, generic, ip).is_some() {
            continue;
        }
        if let Instr::GetIndex { obj, .. } | Instr::SetIndex { obj, .. } = *i {
            match counts.iter_mut().find(|(r, _)| *r == obj) {
                Some((_, n)) => *n += 1,
                None => counts.push((obj, 1)),
            }
        }
    }
    crate::cold_sort::sort_by(&mut counts, |a, b| b.1.cmp(&a.1));
    counts.into_iter().take(MAX_TA_RECORDS).map(|(r, _)| r).collect()
}

/// Bodies larger than this are not worth the compile (and keep the bitsets
/// small).
const MAX_OPS: usize = 4096;
const MAX_REGS: usize = 1024;
/// The largest callee inlined.
const MAX_INLINE_OPS: usize = 64;

/// What decides the ops a function admits: its plans, and (`top`) the
/// top-level function's call sites and string constants. An inlined callee
/// has no `top`: no call, no helper that reads the window, no effect.
struct Admit<'a> {
    p: &'a FuncProto,
    plan: &'a PropShapePlan,
    top: Option<&'a FxHashMap<usize, Site>>,
    /// Rooted string constants for this function (top-level or inlined callee).
    strs: &'a FxHashMap<u32, u64>,
    /// Polymorphic own-data ways for `GetProp` sites in this function.
    poly: &'a FxHashMap<usize, Vec<(u32, u32)>>,
    /// Constant own-data primitive properties on `const_watched_objs`.
    const_props: &'a FxHashMap<usize, (u32, u32, u64)>,
    /// `super.name` reads found to be a plain method (a callee's).
    supers: Option<&'a super::super::SuperPlan>,
    /// Monomorphic `Call`/`CallWithThis`/`CallMethod` sites admitted for depth-2
    /// inlining inside a callee.
    callee_sites: Option<&'a FxHashMap<usize, Site>>,
    /// True when an inlined callee receives its live callable object (`callee_v`),
    /// enabling `Op::CalleeUpvalGet` and `Op::CalleeThis`.
    callee_has_obj: bool,
    /// The intrinsic `Math`, when known (`Inputs::math`).
    math: Option<&'a MathIntrinsicGuard>,
    /// `Math.<op>` reads that feed a `MathOp`, by position (`math_reads`).
    math_reads: &'a FxHashMap<usize, MathFn>,
    /// All local registers converted to capture cells in `p.code`; kept live
    /// into every `MakeClosure` / `MakeArrow` so `write_state` flushes them
    /// before `jit_make_closure` reads `ParentLocal` sources from the window.
    cell_regs: &'a [u16],
    /// Whether the boot `Boolean` global intrinsic bits are available for
    /// inline `Op::GuardBits` + truthy lowering (enables inlining callees that
    /// call `Boolean(x)`).
    has_bool_fn: bool,
    /// Whether boot `String.fromCodePoint`/`fromCharCode` intrinsic bits are
    /// available for inline `Op::StringFromChar` lowering.
    has_str_from_char: bool,
    /// Plain `Upvals::Vals` closure plans for an inlined callee (`None` at top level).
    plain_closures: Option<&'a FxHashMap<usize, super::super::PlainClosurePlan>>,
    /// An inlined callee whose class values and constructions are known
    /// (`OptCallee::news`).
    news: Option<&'a super::OptCallee<'a>>,
    /// The static members it names, where it may write one.
    statics: Option<&'a FxHashMap<usize, super::super::StaticSite>>,
    /// An inlined callee's private-name sites (`OptCallee::priv_lanes`).
    priv_lanes: Option<&'a FxHashMap<usize, super::super::PrivLane>>,
    /// Whether an inlined callee may make object and array literals.
    lits: bool,
    /// `OptCallee::array_fns`, where it may push and pop.
    array_fns: bool,
}

fn collect_cell_regs(p: &FuncProto) -> Vec<u16> {
    let mut regs = Vec::new();
    for i in &p.code {
        if let Instr::MakeCell { reg } | Instr::MakeCellTdz { reg } | Instr::MakeCellFnName { reg } = *i {
            if !regs.contains(&reg) {
                regs.push(reg);
            }
        }
    }
    for &reg in p.val_capture_regs.iter() {
        if !regs.contains(&reg) {
            regs.push(reg);
        }
    }
    regs
}

/// The `GetProp`s of `code` that read a `Math` method only for a `MathOp`
/// later in the same straight run (its callee and receiver registers
/// untouched between): the read's position, and the op.
fn math_reads(code: &[Instr]) -> FxHashMap<usize, MathFn> {
    let mut out = FxHashMap::default();
    for (ip, i) in code.iter().enumerate() {
        let Instr::MathOp {
            op, callee, this_v, ..
        } = *i
        else {
            continue;
        };
        if callee == crate::bytecode::NO_REG {
            continue;
        }
        for back in (0..ip).rev() {
            let j = &code[back];
            if let Instr::GetProp { dst, obj, .. } = *j {
                if dst == callee && obj == this_v {
                    out.insert(back, op);
                    break;
                }
            }
            if flow(j, back).1.is_some() || dst_of(j).is_some_and(|d| d == callee || d == this_v) {
                break;
            }
        }
    }
    out
}

/// `math_reads` kept to the methods the intrinsic guard can prove (`math`).
fn math_reads_known(code: &[Instr], math: Option<&MathIntrinsicGuard>) -> FxHashMap<usize, MathFn> {
    let Some(g) = math else {
        return FxHashMap::default();
    };
    let mut r = math_reads(code);
    r.retain(|_, op| g.op_callee_bits[*op as usize] != 0 && g.op_slot[*op as usize] != u32::MAX);
    r
}

/// The registers `i` at `ip` reads and the one it writes, for the ops Tier O
/// admits; `None` for any other op.
fn uses_def(i: &Instr, ip: usize, a: &Admit) -> Option<(Vec<u16>, Option<u16>)> {
    let args = |first: u16, base: u16, argc: u16| -> Vec<u16> {
        std::iter::once(first).chain(base..base + argc).collect()
    };
    let p = a.p;
    let top = a.top.is_some();
    Some(match *i {
        Instr::LoadInt { dst, .. } | Instr::LoadBool { dst, .. } | Instr::LoadNull { dst } | Instr::LoadUndefined { dst } => {
            (vec![], Some(dst))
        }
        Instr::LoadConst { dst, idx } => {
            let num = p.constants.get(idx as usize).is_some_and(|c| c.is_number());
            if !num && !a.strs.contains_key(&(idx as u32)) {
                return None;
            }
            (vec![], Some(dst))
        }
        // A BigInt literal: an immediate, or one the VM roots for its life.
        Instr::LoadBigInt { dst, value } if top && super::opt_bigint_enabled() => {
            if Value::small_bigint(value.get()).is_none() && !a.strs.contains_key(&(BIG_LIT_BIT | ip as u32)) {
                return None;
            }
            (vec![], Some(dst))
        }
        Instr::LoadBigIntBig { dst, .. }
            if top && super::opt_bigint_enabled() && a.strs.contains_key(&(BIG_LIT_BIT | ip as u32)) => {
            (vec![], Some(dst))
        }
        Instr::LoadGlobal { dst, .. } => (vec![], Some(dst)),
        Instr::LoadGlobalOrUndefined { dst, .. } => (vec![], Some(dst)),
        Instr::LoadCallee { dst } if top => (vec![], Some(dst)),
        Instr::LoadNewTarget { dst } if top && super::super::jit_new_target_enabled() => {
            (vec![], Some(dst))
        }
        Instr::UpvalGet { dst, idx } if top || (a.callee_has_obj && (idx as usize) < p.upvalues.len()) => {
            (vec![], Some(dst))
        }
        Instr::UpvalSet { idx, src }
            if top || (a.callee_has_obj && !p.upvalues_are_vals() && (idx as usize) < p.upvalues.len()) =>
        {
            (vec![src], None)
        }
        Instr::MakeCell { reg } | Instr::MakeCellFnName { reg } if top => (vec![reg], Some(reg)),
        Instr::MakeCellTdz { reg } if top => (vec![], Some(reg)),
        Instr::MarkCellConst { reg } if top => (vec![reg], None),
        Instr::MakeFunc { dst, .. } if top => (vec![], Some(dst)),
        Instr::MakeClosure { dst, .. } if top => (a.cell_regs.to_vec(), Some(dst)),
        Instr::MakeClosure { dst, .. } if !top && super::opt_closure_inline_enabled() => {
            let plan = a.plain_closures.and_then(|m| m.get(&ip))?;
            if !(plan.is_vals
                && plan.this_reg.is_none()
                && plan.upvalues.len() <= crate::heap::INLINE_VAL_UPVALS_CAP
                && crate::heap::ready_objects_enabled()
                && crate::heap::closure_layout().is_some())
            {
                return None;
            }
            let mut u = Vec::with_capacity(plan.upvalues.len());
            for src in &plan.upvalues {
                match *src {
                    crate::bytecode::UpvalSource::ParentLocalVal(r) => u.push(r),
                    crate::bytecode::UpvalSource::ParentUpvalVal(idx)
                        if a.callee_has_obj
                            && a.p.upvalues_are_vals()
                            && (idx as usize) < a.p.upvalues.len() => {}
                    _ => return None,
                }
            }
            (u, Some(dst))
        }
        Instr::MakeArrow { dst, this_reg, .. } if top => {
            let mut u = a.cell_regs.to_vec();
            u.push(this_reg);
            (u, Some(dst))
        }
        Instr::MakeArrow { dst, this_reg, .. } if !top && super::opt_closure_inline_enabled() => {
            let plan = a.plain_closures.and_then(|m| m.get(&ip))?;
            if !((plan.is_vals || plan.upvalues.is_empty())
                && plan.this_reg == Some(this_reg)
                && plan.upvalues.len() <= crate::heap::INLINE_VAL_UPVALS_CAP
                && crate::heap::ready_objects_enabled()
                && crate::heap::closure_layout().is_some())
            {
                return None;
            }
            let mut u = Vec::with_capacity(plan.upvalues.len() + 1);
            for src in &plan.upvalues {
                match *src {
                    crate::bytecode::UpvalSource::ParentLocalVal(r) => u.push(r),
                    crate::bytecode::UpvalSource::ParentUpvalVal(idx)
                        if a.callee_has_obj
                            && a.p.upvalues_are_vals()
                            && (idx as usize) < a.p.upvalues.len() => {}
                    _ => return None,
                }
            }
            u.push(this_reg);
            (u, Some(dst))
        }
        Instr::CellGet { dst, cell } if top => (vec![cell], Some(dst)),
        Instr::CellSet { cell, src } | Instr::CellSetChecked { cell, src } if top => (vec![cell, src], None),
        Instr::GetIndex { dst, obj, key } => (vec![obj, key], Some(dst)),
        // A `try`'s handler stack, on the activation's own frame (a body with
        // handler ops is entered frame-backed only).
        Instr::PushFinally { .. } | Instr::PopFinally | Instr::PushHandler { .. } | Instr::PopHandler if top => {
            (vec![], None)
        }
        Instr::EndFinally { kind_reg, val_reg } if top => (vec![kind_reg, val_reg], None),
        Instr::IterCloseFinally { iter, kind_reg } if top => (vec![iter, kind_reg], None),
        Instr::JumpFinally { .. } if top => (vec![], None),
        // A `break`'s close of the iterator (its `return()` is user code).
        Instr::IterClose { iter } | Instr::IterCloseQuiet { iter } if top => (vec![iter], Some(iter)),
        Instr::Throw { src } if top => (vec![src], None),
        Instr::GetIterator { dst, src } if top => (vec![src], Some(dst)),
        Instr::IterPrime { dst, iter } if top => (vec![iter], Some(dst)),
        // Its other two writes (done, the cursor) count as reads too: they
        // stay live a little longer, which only widens the frame states.
        Instr::IterNext {
            value_dst,
            done_dst,
            iter,
            idx,
            next,
            ..
        } if top => {
            let mut u = vec![iter, idx, done_dst];
            if next != u16::MAX {
                u.push(next);
            }
            (u, Some(value_dst))
        }
        Instr::NewArray { dst, arg_base, argc } if top || (a.lits && callee_literals_enabled() && inlined_array_ok(argc)) => {
            ((arg_base..arg_base + argc).collect(), Some(dst))
        }
        Instr::ArrayCtor {
            dst,
            callee,
            arg_base,
            argc,
            ..
        } if top => {
            let mut u: Vec<u16> = (arg_base..arg_base + argc).collect();
            if let Some(c) = callee {
                u.push(c);
            }
            (u, Some(dst))
        }
        Instr::NewObject { dst, .. } | Instr::NewPlannedObject { dst, .. } if top => (vec![], Some(dst)),
        Instr::AppendDataProp { obj, val, .. } if top => (vec![obj, val], None),
        Instr::InitDataProp { obj, val, name } if top && name <= 0xFF_FFFF => (vec![obj, val], Some(obj)),
        Instr::ObjectSpread { target, src } if top => (vec![target, src], Some(target)),
        Instr::ObjectRest { dst, src, .. } if top => (vec![src], Some(dst)),
        Instr::ArrayAppend { arr, val, .. } if top => (vec![arr, val], Some(arr)),
        Instr::IterToArray { dst, src, count } if top => {
            if count & !0x7FFF == crate::bytecode::ITER_PROBE {
                (vec![], Some(dst))
            } else {
                (vec![src], Some(dst))
            }
        }
        Instr::FinalizeObject {
            dst, plan, val_base, count,
        } if top || (a.lits && inlined_literal_ok(p, plan, val_base, count)) => {
            ((val_base..val_base + count).collect(), Some(dst))
        }
        Instr::FinalizeObjectKeyed {
            dst, key_base, count, ..
        } if top => ((key_base..key_base + count.saturating_mul(2)).collect(), Some(dst)),
        Instr::SetIndex { obj, key, val } if top => (vec![obj, key, val], None),
        Instr::StoreGlobal { src, .. }
        | Instr::StoreGlobalStrict { src, .. }
        | Instr::StoreGlobalResolved { src, .. }
            if top => (vec![src], None),
        Instr::SetProp { obj, val, name, .. } if top && (!is_private(p, name) || is_priv_hash(p, name)) => {
            (vec![obj, val], None)
        }
        Instr::SetPrivate { obj, name, val } if top && name <= 0xFF_FFFF => (vec![obj, val], None),
        Instr::LooseEq { dst, a: x, b: y } | Instr::LooseNe { dst, a: x, b: y } => (vec![x, y], Some(dst)),
        Instr::IsArray {
            dst,
            a: x,
            callee,
            this_v,
        } => (vec![x, callee, this_v], Some(dst)),
        Instr::InstanceOfDyn { dst, val, ctor } if top => (vec![val, ctor], Some(dst)),
        Instr::BitNot { dst, a: x } => (vec![x], Some(dst)),
        Instr::TypeOf { dst, a: x } if top => (vec![x], Some(dst)),
        Instr::TypeOfIs { dst, a: x, .. } => (vec![x], Some(dst)),
        Instr::TypeOfSame { dst, a: x, b: y, .. } => (vec![x, y], Some(dst)),
        Instr::StrConcatChain { dst, a: x, b: y } if top => (vec![x, y], Some(dst)),
        Instr::StrAppendInPlace { dst, a: x, b: y } if top => (vec![x, y], Some(dst)),
        Instr::ToStr { dst, a: x } if top => (vec![x], Some(dst)),
        Instr::ToNum { dst, a: x } if top => (vec![x], Some(dst)),
        Instr::CheckCoercible { src } => (vec![src], None),
        Instr::TailCall {
            callee,
            arg_base,
            argc,
        } if top
            || (super::opt_closure_inline_enabled()
                && a.callee_sites
                    .is_some_and(|s| matches!(s.get(&(ip + 1)), Some(Site::Call { .. })))
                && matches!(
                    a.p.code.get(ip + 1),
                    Some(Instr::Call {
                        callee: c2,
                        arg_base: ab2,
                        argc: n2,
                        ..
                    }) if *c2 == callee && *ab2 == arg_base && *n2 == argc
                )) =>
        {
            (args(callee, arg_base, argc), None)
        }
        Instr::StaticFn { dst, .. } | Instr::GlobalFn { dst, .. }
            if a.has_bool_fn && super::opt_num_tests_enabled() && num_test_call(i).is_some() =>
        {
            let c = num_test_call(i)?;
            (vec![c.callee, c.arg], Some(dst))
        }
        Instr::StaticFn {
            dst,
            op: crate::bytecode::StaticFn::StringFromCodePoint
                | crate::bytecode::StaticFn::StringFromCharCode,
            callee,
            this_v,
            arg_base,
            argc: 1,
        } if top || a.has_str_from_char => {
            let mut u = args(callee, arg_base, 1);
            u.push(this_v);
            (u, Some(dst))
        }
        Instr::StaticFn {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } if top => {
            let mut u = args(callee, arg_base, argc);
            u.push(this_v);
            (u, Some(dst))
        }
        Instr::GlobalFn {
            dst,
            op: crate::bytecode::GlobalFn::Boolean,
            callee,
            arg_base,
            argc,
        } if argc <= 1 && a.has_bool_fn => (args(callee, arg_base, argc), Some(dst)),
        Instr::GlobalFn {
            dst,
            callee,
            arg_base,
            argc,
            ..
        } if top => (args(callee, arg_base, argc), Some(dst)),
        Instr::ObjectKeys {
            dst,
            obj,
            callee,
            this_v,
        }
        | Instr::ObjectValues {
            dst,
            obj,
            callee,
            this_v,
        }
        | Instr::ObjectEntries {
            dst,
            obj,
            callee,
            this_v,
        } if top => (vec![obj, callee, this_v], Some(dst)),
        Instr::HasProp { dst, key, obj, brand } if top || !brand || priv_shaped(a.priv_lanes, ip) => {
            (vec![key, obj], Some(dst))
        }
        Instr::LenOf { dst, obj } => (vec![obj], Some(dst)),
        // The list stays what it is, or the interpreter goes on.
        Instr::ArgsObject { args, f, .. } if top => (vec![args, f], None),
        Instr::ForInKeys { dst, obj } if top => (vec![obj], Some(dst)),
        Instr::ForInLive { dst, obj, key, recv } if top => (vec![obj, key, recv], Some(dst)),
        Instr::SuperGet { dst, .. } if top || a.supers.is_some_and(|m| m.get(&ip).is_some_and(|l| l.kind == SuperKind::Method)) => {
            (vec![0], Some(dst))
        }
        Instr::ThisCheck { src } if top => (vec![src], Some(src)),
        Instr::SuperCtorFetch { dst, .. } if top => (vec![], Some(dst)),
        Instr::SuperCtor {
            ctor,
            arg_base,
            argc,
            ..
        } if top => {
            let mut u = args(ctor, arg_base, argc);
            u.push(0);
            (u, Some(0))
        }
        Instr::SuperCtorSpread { ctor, args: a_reg, .. } if top => (vec![0, ctor, a_reg], Some(0)),
        Instr::ToPropKey { dst, obj, src } if top => (vec![obj, src], Some(dst)),
        Instr::ToConcatKey { dst, src } if top => (vec![src], Some(dst)),
        Instr::InitDataPropDyn { obj, key, val } if top => (vec![obj, key, val], Some(obj)),
        Instr::ArrayRest { dst, src, .. } if top => (vec![src], Some(dst)),
        Instr::GetIndexConcat { dst, obj, key, .. } if top => (vec![obj, key], Some(dst)),
        Instr::NewRegExp {
            dst, pattern, flags, ..
        } if top => (vec![pattern, flags], Some(dst)),
        Instr::RegExpLitProbe { dst, .. } if top => (vec![], Some(dst)),
        Instr::RegExpLitTest { dst, arg, .. } if top => (vec![arg], Some(dst)),
        Instr::RegExpMethod {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } if top => {
            let mut u = args(callee, arg_base, argc);
            u.push(this_v);
            (u, Some(dst))
        }
        Instr::CallMethodComputed {
            dst,
            obj,
            key,
            arg_base,
            argc,
        } if top => {
            let mut u = args(obj, arg_base, argc);
            u.push(key);
            (u, Some(dst))
        }
        // Cold bail-only ops (hand off cleanly to interpreter without deopt count).
        Instr::DeleteProp { dst, obj, .. } if top => (vec![obj], Some(dst)),
        Instr::DeleteIndex { dst, obj, key, .. } if top => (vec![obj, key], Some(dst)),
        Instr::JsonStringify {
            dst,
            val,
            space,
            callee,
            this_v,
        } if top => (vec![val, space, callee, this_v], Some(dst)),
        Instr::JsonParse {
            dst,
            a: x,
            callee,
            this_v,
        } if top => (vec![x, callee, this_v], Some(dst)),
        Instr::CallWithThisSpread {
            dst,
            callee,
            this_v,
            args: a_reg,
        } if top => (vec![callee, this_v, a_reg], Some(dst)),
        Instr::MathSpread {
            dst,
            callee,
            this_v,
            args: a_reg,
            ..
        } if top => (vec![callee, this_v, a_reg], Some(dst)),
        Instr::NewMap { dst, src } | Instr::NewSet { dst, src } if top => {
            (src.into_iter().collect(), Some(dst))
        }
        Instr::CallMethodSpread {
            dst,
            obj,
            args: a_reg,
            ..
        } if top => (vec![obj, a_reg], Some(dst)),
        Instr::NewSpread {
            dst,
            callee,
            args: a_reg,
        }
        | Instr::CallSpread {
            dst,
            callee,
            args: a_reg,
        } if top => (vec![callee, a_reg], Some(dst)),
        Instr::ArrayFrom {
            dst,
            src,
            mapfn,
            callee,
            this_v,
            ..
        } if top => (vec![src, mapfn, callee, this_v], Some(dst)),
        Instr::Pow { dst, a: x, b: y } if top => (vec![x, y], Some(dst)),
        Instr::New {
            dst,
            callee,
            arg_base,
            argc,
        } if top
            || a.news.is_some_and(|c| {
                c.new_empty_colls.contains_key(&ip) || c.news.get(&ip).is_some_and(|n| !n.off.get())
            }) =>
        {
            (args(callee, arg_base, argc), Some(dst))
        }
        Instr::LoadClassValue { dst, .. } if top || a.news.is_some_and(|c| c.classes_known) => (vec![], Some(dst)),
        Instr::Mod { dst, a: x, b: y } => (vec![x, y], Some(dst)),
        Instr::MathOp {
            dst,
            op,
            callee,
            this_v,
            arg_base,
            argc,
        } if a
            .math
            .is_some_and(|g| g.op_callee_bits[op as usize] != 0 && g.op_slot[op as usize] != u32::MAX)
            && !math_called(op, argc)
            && (callee != crate::bytecode::NO_REG || this_v < crate::bytecode::BARE_MATH_BY_NAME) =>
        {
            let mut u: Vec<u16> = (arg_base..arg_base + argc).collect();
            if callee != crate::bytecode::NO_REG {
                u.push(callee);
                u.push(this_v);
            }
            (u, Some(dst))
        }
        Instr::MathOp { dst, op, callee, this_v, arg_base, argc } if top && math_called(op, argc) => {
            let mut u: Vec<u16> = (arg_base..arg_base + argc).collect();
            if callee != crate::bytecode::NO_REG {
                u.push(callee);
                u.push(this_v);
            }
            (u, Some(dst))
        }
        Instr::SetProp { obj, val, .. } | Instr::SetPrivate { obj, val, .. }
            if a.statics.is_some_and(|m| m.contains_key(&ip)) =>
        {
            (vec![obj, val], None)
        }
        Instr::Move { dst, src } => (vec![src], Some(dst)),
        Instr::Add { dst, a, b }
        | Instr::Sub { dst, a, b }
        | Instr::Mul { dst, a, b }
        | Instr::Div { dst, a, b }
        | Instr::Lt { dst, a, b }
        | Instr::Le { dst, a, b }
        | Instr::Gt { dst, a, b }
        | Instr::Ge { dst, a, b }
        | Instr::Eq { dst, a, b }
        | Instr::Ne { dst, a, b }
        | Instr::Bitwise { dst, a, b, .. } => (vec![a, b], Some(dst)),
        Instr::AddInt { dst, a, .. } | Instr::Neg { dst, a } | Instr::Not { dst, a } => (vec![a], Some(dst)),
        Instr::GetProp { dst, obj, name } => {
            // Constant watched prop, receiver's shape, poly ways, a `Math` method's
            // guard, `.length`, private `#field` (top-level), or megamorphic lookup.
            let fused = a.math_reads.contains_key(&ip);
            if !a.const_props.contains_key(&ip)
                && !a.plan.contains_key(&ip)
                && !a.poly.contains_key(&ip)
                && !fused
                && is_private(p, name)
                && !a.statics.is_some_and(|m| m.contains_key(&ip))
                && !(is_priv_hash(p, name) && (top || priv_shaped(a.priv_lanes, ip)))
            {
                return None;
            }
            (vec![obj], Some(dst))
        }
        Instr::Call {
            dst,
            callee,
            arg_base,
            argc,
        } if top || a.callee_sites.is_some_and(|s| matches!(s.get(&ip), Some(Site::Call { .. }))) => {
            (args(callee, arg_base, argc), Some(dst))
        }
        Instr::CallWithThis {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } if top || a.callee_sites.is_some_and(|s| matches!(s.get(&ip), Some(Site::Call { .. }))) => {
            let mut u = args(callee, arg_base, argc);
            u.push(this_v);
            (u, Some(dst))
        }
        Instr::CallMethod {
            dst,
            obj,
            name,
            arg_base,
            argc,
        } if top
            || (argc == 1
                && p.string_constants
                    .get(name as usize)
                    .is_some_and(|k| k == "charCodeAt"))
            || (argc == 0
                && p.string_constants
                    .get(name as usize)
                    .is_some_and(|k| StrFold::by_name(k).is_some()))
            || str_lit_call(p, ip).is_some()
            || (a.array_fns && p.string_constants.get(name as usize).is_some_and(|k| ArrayFn::by_name(k, argc).is_some()))
            || a.callee_sites
                .is_some_and(|s| matches!(s.get(&ip), Some(Site::Method { .. } | Site::ClassMethod { .. }))) =>
        {
            (args(obj, arg_base, argc), Some(dst))
        }
        Instr::Jump { .. } | Instr::ReturnUndefined => (vec![], None),
        Instr::JumpIfFalse { cond, .. } | Instr::JumpIfTrue { cond, .. } => (vec![cond], None),
        Instr::JumpIfNotLt { a, b, .. } | Instr::JumpIfNotLe { a, b, .. } => (vec![a, b], None),
        Instr::Return { src } => (vec![src], None),
        _ => return None,
    })
}

/// Whether `Math.<op>(x)` is one instruction (`emit`'s `MathF1`), as Tier
/// C's `emit_math_unary_inline` makes it.
fn math_f1_inline(op: MathFn) -> bool {
    crate::codegen::math_inline_enabled()
        && match op {
            MathFn::Sqrt | MathFn::Abs | MathFn::Fround | MathFn::Sign => true,
            MathFn::Floor | MathFn::Ceil | MathFn::Trunc | MathFn::Round => crate::codegen::x86_has!("sse4.1"),
            _ => false,
        }
}

/// Whether `Math.<op>` of `argc` arguments is the interpreter's own arm, as
/// a call: `hypot` of more than three, no arguments, too many.
fn math_called(op: MathFn, argc: u16) -> bool {
    !super::super::emit_misc::math_op_emittable(op, argc) || (matches!(op, MathFn::Hypot) && argc > 3)
}

/// Whether `**` is of Numbers: one operand is, and the other then is one or
/// throws.
fn pow_of_numbers(a: Rep, b: Rep) -> bool {
    let num = |r| matches!(r, Rep::I32 | Rep::F64);
    (num(a) && (num(b) || b == Rep::Tagged)) || (num(b) && a == Rep::Tagged)
}

/// `Math.<op>` of an integer that is that integer.
fn math_keeps_int(op: MathFn) -> bool {
    matches!(op, MathFn::Floor | MathFn::Ceil | MathFn::Round | MathFn::Trunc)
}

fn is_private(p: &FuncProto, name: u32) -> bool {
    p.string_constants
        .get(name as usize)
        .is_none_or(|k| crate::vm::is_private_key(k))
}

/// Whether the private-name site at `ip` of an inlined callee has met only
/// receivers that hold the field in their own maps (`PrivLane::shapes`).
fn priv_shaped(lanes: Option<&FxHashMap<usize, super::super::PrivLane>>, ip: usize) -> bool {
    lanes.and_then(|m| m.get(&ip)).is_some_and(|l| l.ways > 0)
}

fn is_priv_hash(p: &FuncProto, name: u32) -> bool {
    name <= 0xFF_FFFF
        && p.string_constants
            .get(name as usize)
            .is_some_and(|k| crate::vm::is_private_key(k))
}

/// Where control goes after `i` at `ip`: its fall-through (if any) and its
/// jump target (if any).
fn flow(i: &Instr, ip: usize) -> (Option<usize>, Option<usize>) {
    match *i {
        Instr::Jump { target } => (None, Some(target as usize)),
        Instr::JumpIfFalse { target, .. }
        | Instr::JumpIfTrue { target, .. }
        | Instr::JumpIfNotLt { target, .. }
        | Instr::JumpIfNotLe { target, .. } => (Some(ip + 1), Some(target as usize)),
        // Bodies leave at these for the interpreter (`Flow::Exit`).
        Instr::Return { .. } | Instr::ReturnUndefined | Instr::Throw { .. } => (None, None),
        Instr::JumpFinally { target, .. } => (None, Some(target as usize)),
        _ => (Some(ip + 1), None),
    }
}

/// Where the interpreter may resume a body with handler ops, besides its
/// own control flow: every `finally` and `catch` (a throw, a return routed
/// through one) and every `break` target a `finally` routes on to. Liveness
/// makes them successors of every op, so every frame state holds what they
/// read.
fn resume_points(code: &[Instr]) -> Vec<usize> {
    let mut v: Vec<usize> = code
        .iter()
        .filter_map(|i| match *i {
            Instr::PushFinally { target, .. } | Instr::JumpFinally { target, .. } => Some(target as usize),
            Instr::PushHandler { catch_target, .. } => Some(catch_target as usize),
            _ => None,
        })
        .filter(|&t| t < code.len())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The representation `i` makes its destination, given the registers'
/// (`reps`); a call's is `call` (an inlined callee's result, else boxed).
/// `over`: the representation the op's site was given (`addt`, `ushr_i`).
fn result_rep(i: &Instr, reps: &[Rep], p: &FuncProto, call: Rep, over: Option<Rep>) -> Option<Rep> {
    if let Some(r) = over {
        return Some(r);
    }
    Some(match *i {
        Instr::LoadInt { .. } | Instr::BitNot { .. } => Rep::I32,
        Instr::ToPropKey { src, .. } if reps[src as usize] == Rep::I32 => Rep::I32,
        Instr::LoadConst { idx, .. } => {
            let c = p.constants[idx as usize];
            if c.is_int() {
                Rep::I32
            } else if c.is_number() {
                Rep::F64
            } else {
                Rep::Tagged
            }
        }
        Instr::UpvalGet { .. }
        | Instr::LoadBigInt { .. }
        | Instr::LoadBigIntBig { .. }
        | Instr::New { .. }
        | Instr::LoadClassValue { .. }
        | Instr::GetIndex { .. }
        | Instr::NewArray { .. }
        | Instr::ArrayCtor { .. }
        | Instr::NewObject { .. }
        | Instr::NewPlannedObject { .. }
        | Instr::InitDataProp { .. }
        | Instr::ObjectSpread { .. }
        | Instr::ObjectRest { .. }
        | Instr::ArrayAppend { .. }
        | Instr::IterToArray { .. }
        | Instr::FinalizeObject { .. }
        | Instr::FinalizeObjectKeyed { .. }
        | Instr::GetIterator { .. }
        | Instr::IterPrime { .. }
        | Instr::IterNext { .. }
        | Instr::IterClose { .. }
        | Instr::IterCloseQuiet { .. }
        | Instr::MakeCell { .. }
        | Instr::MakeCellTdz { .. }
        | Instr::MakeCellFnName { .. }
        | Instr::MakeFunc { .. }
        | Instr::MakeClosure { .. }
        | Instr::MakeArrow { .. }
        | Instr::CellGet { .. }
        | Instr::LoadCallee { .. }
        | Instr::LoadNewTarget { .. }
        | Instr::TypeOf { .. }
        | Instr::StrConcatChain { .. }
        | Instr::StrAppendInPlace { .. }
        | Instr::ToStr { .. }
        | Instr::InstanceOfDyn { .. }
        | Instr::StaticFn { .. }
        | Instr::GlobalFn { .. }
        | Instr::ObjectKeys { .. }
        | Instr::ObjectValues { .. }
        | Instr::ObjectEntries { .. }
        | Instr::HasProp { brand: true, .. }
        | Instr::LenOf { .. }
        | Instr::ForInKeys { .. }
        | Instr::SuperGet { .. }
        | Instr::ThisCheck { .. }
        | Instr::SuperCtorFetch { .. }
        | Instr::SuperCtor { .. }
        | Instr::SuperCtorSpread { .. }
        | Instr::ToPropKey { .. }
        | Instr::ToConcatKey { .. }
        | Instr::InitDataPropDyn { .. }
        | Instr::ArrayRest { .. }
        | Instr::GetIndexConcat { .. }
        | Instr::NewRegExp { .. }
        | Instr::RegExpLitProbe { .. }
        | Instr::RegExpLitTest { .. }
        | Instr::RegExpMethod { .. }
        | Instr::CallMethodComputed { .. }
        | Instr::DeleteProp { .. }
        | Instr::DeleteIndex { .. }
        | Instr::JsonStringify { .. }
        | Instr::JsonParse { .. }
        | Instr::CallWithThisSpread { .. }
        | Instr::MathSpread { .. }
        | Instr::NewMap { .. }
        | Instr::NewSet { .. }
        | Instr::CallMethodSpread { .. }
        | Instr::NewSpread { .. }
        | Instr::CallSpread { .. }
        | Instr::ArrayFrom { .. } => Rep::Tagged,
        Instr::Mod { .. } => Rep::F64,
        Instr::Pow { a, b, .. } if pow_of_numbers(reps[a as usize], reps[b as usize]) => Rep::F64,
        Instr::Pow { .. } => Rep::Tagged,
        Instr::MathOp { op, arg_base, argc, .. } => {
            let int = || (arg_base..arg_base + argc).all(|r| reps[r as usize] == Rep::I32);
            if math_called(op, argc) {
                Rep::Tagged
            } else if matches!(op, MathFn::Imul | MathFn::Clz32)
                || ((matches!(op, MathFn::Min | MathFn::Max) || math_keeps_int(op)) && int())
            {
                Rep::I32
            } else {
                Rep::F64
            }
        }
        Instr::LoadBool { .. }
        | Instr::Lt { .. }
        | Instr::Le { .. }
        | Instr::Gt { .. }
        | Instr::Ge { .. }
        | Instr::Eq { .. }
        | Instr::Ne { .. }
        | Instr::LooseEq { .. }
        | Instr::LooseNe { .. }
        | Instr::IsArray { .. }
        | Instr::TypeOfIs { .. }
        | Instr::TypeOfSame { .. }
        | Instr::HasProp { brand: false, .. }
        | Instr::ForInLive { .. }
        | Instr::Not { .. } => Rep::Bool,
        Instr::LoadNull { .. }
        | Instr::LoadUndefined { .. }
        | Instr::LoadGlobal { .. }
        | Instr::LoadGlobalOrUndefined { .. } => Rep::Tagged,
        // A getter inlined returns its body's.
        Instr::GetProp { .. } => call,
        Instr::Move { src, .. } => reps[src as usize],
        Instr::ToNum { a, .. } => match reps[a as usize] {
            Rep::I32 | Rep::Bool => Rep::I32,
            Rep::F64 => Rep::F64,
            _ => Rep::Tagged,
        },
        // Two i32s add and subtract as an i32 behind an overflow guard
        // (`AddI`), a Bool among them as 0 or 1; a site that overflowed
        // before is given `F64` (`over`).
        Instr::Add { a, b, .. } | Instr::Sub { a, b, .. }
            if matches!(reps[a as usize], Rep::I32 | Rep::Bool) && matches!(reps[b as usize], Rep::I32 | Rep::Bool) =>
        {
            Rep::I32
        }
        Instr::AddInt { a, .. } if reps[a as usize] == Rep::I32 => Rep::I32,
        Instr::Add { .. } | Instr::Sub { .. } | Instr::Mul { .. } | Instr::Div { .. } | Instr::AddInt { .. } | Instr::Neg { .. } => {
            Rep::F64
        }
        Instr::Bitwise { op, .. } => {
            if matches!(op, BitwiseOp::Ushr) {
                Rep::F64
            } else {
                Rep::I32
            }
        }
        Instr::Call { .. } | Instr::CallMethod { .. } | Instr::CallWithThis { .. } => call,
        _ => return None,
    })
}

/// Representation of a constant primitive folded from a `const_watched_objs` property.
#[inline]
fn const_prop_rep(bits: u64) -> Rep {
    let v = Value::from_bits(bits);
    if v.is_int() {
        Rep::I32
    } else if v.is_number() {
        Rep::F64
    } else if v.is_bool() {
        Rep::Bool
    } else {
        Rep::Tagged
    }
}

/// A callee Tier O inlines at a call site: pure forward-DAG code it admits
/// (no backward jump/loop, no write/effect; captured upvalue reads via
/// `Op::CalleeUpvalGet`, lexical arrow `this` via `Op::CalleeThis`, megamorphic
/// `GetProp` via `Op::InlineMegaGetProp`, and up to depth-2 nested pure
/// `Call`/`CallWithThis`/`CallMethod`s).
/// Returns `Some(total_ops)` including transitive nested callees when admissible.
#[allow(clippy::too_many_arguments)]
fn inlinable_ops(
    callee: &super::OptCallee,
    fid: u32,
    method: bool,
    callee_has_obj: bool,
    math: Option<&MathIntrinsicGuard>,
    has_bool_fn: bool,
    has_str_from_char: bool,
    callees: &FxHashMap<u32, super::OptCallee>,
    depth: u8,
    stack: &mut Vec<u32>,
) -> Option<usize> {
    if stack.contains(&fid) {
        return None;
    }
    let c = callee.proto;
    let reads = math_reads_known(&c.code, math);
    let allow_nested = (depth == 0
        || (depth == 1 && c.code.len() <= 16 && super::opt_closure_inline_enabled()))
        && !callee.sites.is_empty();
    let admit = Admit {
        lits: true,
        p: c,
        array_fns: callee.array_fns,
        plan: &callee.prop_shape,
        top: None,
        strs: &callee.const_strs,
        poly: &callee.poly,
        const_props: &callee.const_props,
        supers: Some(&callee.supers),
        callee_sites: allow_nested.then_some(&callee.sites),
        callee_has_obj,
        math,
        math_reads: &reads,
        cell_regs: &[],
        has_bool_fn,
        has_str_from_char,
        plain_closures: Some(&callee.plain_closures),
        news: Some(callee),
        statics: Some(&callee.statics),
        priv_lanes: Some(&callee.priv_lanes),
    };
    let n = c.code.len();
    if n == 0
        || c.is_generator
        || c.is_async
        || c.rest_reg.is_some()
        || c.arguments_reg.is_some()
        || !c.eval_sites.is_empty()
        || n > MAX_INLINE_OPS
        || c.reg_count as usize > MAX_INLINE_OPS
        || (c.param_count as usize) >= (c.reg_count as usize).max(1)
        || !matches!(c.code[n - 1], Instr::Return { .. } | Instr::ReturnUndefined)
    {
        return None;
    }
    stack.push(fid);
    let mut total_ops = n;
    let mut reads_this = false;
    let mut saw_upval_set = false;
    let mut ok = true;
    for (ip, i) in c.code.iter().enumerate() {
        // `super.name` that calls a getter: its body in place of the read.
        if let (Instr::SuperGet { dst, .. }, Some(l)) =
            (i, callee.supers.get(&ip).filter(|l| l.kind == SuperKind::Getter))
        {
            let sub = callees.get(&l.fid).filter(|_| depth <= 1).and_then(|g| {
                inlinable_ops(g, l.fid, true, true, math, has_bool_fn, has_str_from_char, callees, depth + 1, stack)
            });
            match sub {
                Some(k) if *dst < c.reg_count && total_ops + k <= MAX_INLINE_OPS * 2 => {
                    total_ops += k;
                    reads_this = true;
                    continue;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        let Some((uses, def)) = uses_def(i, ip, &admit) else {
            ok = false;
            break;
        };
        let array_fn = ArrayFn::in_callee(callee, ip, i).is_some();
        if array_fn || matches!(*i, Instr::UpvalSet { .. } | Instr::SetProp { .. }) {
            // Commit-tail soundness: only directly-inlined (`depth == 0`)
            // callees with at most one write whose post-write suffix is
            // strictly pure and non-deopting (so a later guard can never roll
            // back to `call_fs` after the cell write already committed).
            if depth != 0 || saw_upval_set {
                ok = false;
                break;
            }
            saw_upval_set = true;
            let mut seen = vec![false; n];
            let mut work = Vec::new();
            if ip + 1 < n {
                seen[ip + 1] = true;
                work.push(ip + 1);
            }
            while let Some(cur) = work.pop() {
                match c.code[cur] {
                    Instr::Return { .. } | Instr::ReturnUndefined => {}
                    Instr::LoadUndefined { .. }
                    | Instr::LoadInt { .. }
                    | Instr::LoadBool { .. }
                    | Instr::LoadNull { .. }
                    | Instr::Move { .. } => {
                        if cur + 1 < n && !seen[cur + 1] {
                            seen[cur + 1] = true;
                            work.push(cur + 1);
                        }
                    }
                    Instr::Jump { target } => {
                        let t = target as usize;
                        if t <= cur || t >= n {
                            ok = false;
                            break;
                        }
                        if !seen[t] {
                            seen[t] = true;
                            work.push(t);
                        }
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                break;
            }
        }
        // A resolved JS method wins over the string intrinsic in translate.
        // Even a method called toLowerCase can have observable writes.
        let is_inline_str_case = !callee.sites.contains_key(&ip) && (matches!(
            *i,
            Instr::CallMethod { name, argc: 0, .. }
                if c.string_constants
                    .get(name as usize)
                    .is_some_and(|k| StrFold::by_name(k).is_some())
        ) || (matches!(*i, Instr::CallMethod { .. }) && str_lit_call(c, ip).is_some()));
        if !is_inline_str_case
            && !array_fn
            && matches!(*i, Instr::Call { .. } | Instr::CallWithThis { .. } | Instr::CallMethod { .. })
        {
            let nested_ops = callee
                .sites
                .get(&ip)
                .and_then(|sub_site| {
                    let sub_fid = sub_site.single_fid()?;
                    let sub_callee = callees.get(&sub_fid)?;
                    inlinable_ops(
                        sub_callee,
                        sub_fid,
                        sub_site.method(),
                        true,
                        math,
                        has_bool_fn,
                        has_str_from_char,
                        callees,
                        depth + 1,
                        stack,
                    )
                });
            if let Some(sub_ops) = nested_ops {
                total_ops += sub_ops;
            } else {
                ok = false;
                break;
            }
            if total_ops > MAX_INLINE_OPS * 2 {
                ok = false;
                break;
            }
        }
        // A construction built in line inside this one (`Builder::inline_new`).
        if matches!(*i, Instr::New { .. }) && !callee.new_empty_colls.contains_key(&ip) {
            let made = callee.news.get(&ip).filter(|_| depth <= 1).and_then(|n| {
                new_ops(n.plan, false, math, has_bool_fn, has_str_from_char, callees, depth + 1, stack)
            });
            match made {
                Some(k) if total_ops + k <= MAX_INLINE_OPS * 2 => total_ops += k,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        // Forward-only DAG: every branch target strictly after `ip` and in bounds.
        let fwd = match *i {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => {
                let t = target as usize;
                t > ip && t < n
            }
            _ => true,
        };
        if !fwd || uses.iter().chain(def.iter()).any(|&r| r >= c.reg_count) {
            ok = false;
            break;
        }
        reads_this |= uses.contains(&0);
    }
    stack.pop();
    if ok
        && (!reads_this
            || (c.lexical_this && callee_has_obj)
            || (!c.lexical_this && (method || c.is_strict)))
    {
        Some(total_ops)
    } else {
        None
    }
}

/// For each position of `code`, whether it only leads to a `throw`: the
/// straight run that ends at one. A construction built in line leaves there
/// for the call, which throws.
fn throw_runs(code: &[Instr]) -> Vec<bool> {
    let mut out = vec![false; code.len()];
    if !code.iter().any(|i| matches!(i, Instr::Throw { .. })) {
        return out;
    }
    let mut leader = vec![false; code.len()];
    for (ip, i) in code.iter().enumerate() {
        let (next, target) = flow(i, ip);
        if let Some(l) = target.and_then(|t| leader.get_mut(t)) {
            *l = true;
        }
        if target.is_some() || next.is_none() {
            if let Some(l) = leader.get_mut(ip + 1) {
                *l = true;
            }
        }
    }
    for ip in (0..code.len()).rev() {
        out[ip] = matches!(code[ip], Instr::Throw { .. })
            || (out.get(ip + 1) == Some(&true) && !leader[ip + 1]);
    }
    out
}

/// The ops of the construction `plan` written in line, when its bodies hold
/// only what they may there (`translate_virt`). `depth`: of the function with
/// the `New`. `top`: it is the compiled function, or a construction it makes.
#[allow(clippy::too_many_arguments)]
fn new_ops(
    plan: &super::super::CtorInline,
    top: bool,
    math: Option<&MathIntrinsicGuard>,
    has_bool_fn: bool,
    has_str_from_char: bool,
    callees: &FxHashMap<u32, super::OptCallee>,
    depth: u8,
    stack: &mut Vec<u32>,
) -> Option<usize> {
    let mut total = plan.lane.names.len() + 1;
    let ctors = plan.levels.iter().flat_map(|l| [(l.body, l.written, l.derived), (l.fields, false, false)]);
    let methods = plan.methods.iter().map(|(_, m)| (Some(*m), false, false));
    for (body, written, derived) in ctors.chain(methods) {
        let Some(body) = body else { continue };
        let kind = CtorKind { plan, written, derived, top };
        total += ctor_body_ops(
            callees.get(&body.fid)?, body.fid, kind, math, has_bool_fn, has_str_from_char, callees, depth, stack,
        )?;
        if total > MAX_INLINE_OPS * 2 {
            return None;
        }
    }
    Some(total)
}

/// Whether a body of the construction hands `this` on as a value.
fn construction_keeps_this(plan: &super::super::CtorInline, callees: &FxHashMap<u32, super::OptCallee>) -> bool {
    let bodies = plan.levels.iter().flat_map(|l| l.body.iter().chain(&l.fields));
    bodies.chain(plan.methods.iter().map(|(_, m)| m)).any(|b| {
        callees.get(&b.fid).is_some_and(|c| {
            c.proto.code.iter().any(|i| {
                matches!(
                    i,
                    Instr::Move { src: 0, .. }
                        | Instr::MakeArrow { this_reg: 0, .. }
                        | Instr::SetProp { val: 0, .. }
                        | Instr::StoreGlobal { src: 0, .. }
                        | Instr::StoreGlobalStrict { src: 0, .. }
                        | Instr::StoreGlobalResolved { src: 0, .. }
                )
            })
        })
    })
}

/// What a body of a construction is, for [`ctor_body_ops`].
#[derive(Clone, Copy)]
struct CtorKind<'a> {
    plan: &'a super::super::CtorInline,
    written: bool,
    derived: bool,
    /// It may write a global (`Virt::stores`).
    top: bool,
}

/// One body of [`new_ops`]: what an inlined callee may hold (`uses_def`),
/// reads and stores of `this`, calls of its methods, and what allocates.
#[allow(clippy::too_many_arguments)]
fn ctor_body_ops(
    callee: &super::OptCallee,
    fid: u32,
    kind: CtorKind,
    math: Option<&MathIntrinsicGuard>,
    has_bool_fn: bool,
    has_str_from_char: bool,
    callees: &FxHashMap<u32, super::OptCallee>,
    depth: u8,
    stack: &mut Vec<u32>,
) -> Option<usize> {
    let c = callee.proto;
    let n = c.code.len();
    if n == 0
        || stack.contains(&fid)
        || c.is_generator
        || c.is_async
        || c.lexical_this
        || c.rest_reg.is_some()
        || c.arguments_reg.is_some()
        || !c.eval_sites.is_empty()
        || n > MAX_INLINE_OPS
        || c.reg_count as usize > MAX_INLINE_OPS
        || (c.param_count as usize) >= (c.reg_count as usize).max(1)
        || !matches!(c.code[n - 1], Instr::Return { .. } | Instr::ReturnUndefined)
    {
        return None;
    }
    let reads = math_reads_known(&c.code, math);
    let admit = Admit {
        lits: false,
        p: c,
        array_fns: false,
        plan: &callee.prop_shape,
        top: None,
        strs: &callee.const_strs,
        poly: &callee.poly,
        const_props: &callee.const_props,
        supers: None,
        callee_sites: (depth == 0 && !callee.sites.is_empty()).then_some(&callee.sites),
        callee_has_obj: true,
        math,
        math_reads: &reads,
        cell_regs: &[],
        has_bool_fn,
        has_str_from_char,
        plain_closures: Some(&callee.plain_closures),
        news: Some(callee),
        statics: Some(&callee.statics),
        priv_lanes: Some(&callee.priv_lanes),
    };
    let throws = throw_runs(&c.code);
    let text = |name: u32| c.string_constants.get(name as usize);
    let regs = |rs: &[u16]| rs.iter().all(|&r| r < c.reg_count);
    stack.push(fid);
    let mut total = n;
    let mut ok = true;
    for (ip, i) in c.code.iter().enumerate() {
        if throws[ip] {
            continue;
        }
        let cost = match *i {
            Instr::SetProp { obj: 0, name, val, .. }
            | Instr::DefineField { obj: 0, name, val }
            | Instr::SetPrivate { obj: 0, name, val } => {
                ((!is_private(c, name) || text(name).is_some_and(|k| kind.plan.priv_key(fid, k).is_some()))
                    && regs(&[val]))
                .then_some(0)
            }
            Instr::GetProp { dst, obj: 0, name } if is_priv_hash(c, name) => (text(name)
                .is_some_and(|k| kind.plan.priv_key(fid, k).is_some())
                && dst != 0
                && regs(&[dst]))
            .then_some(0),
            Instr::ThisCheck { src: 0 } => Some(0),
            Instr::SuperCtorFetch { dst, .. } if kind.derived => regs(&[dst]).then_some(0),
            Instr::SuperCtor { arg_base, argc, .. } if kind.derived => {
                (arg_base != 0 && arg_base as u32 + argc as u32 <= c.reg_count as u32).then_some(0)
            }
            Instr::LoadNewTarget { dst } if kind.written => (dst != 0 && regs(&[dst])).then_some(0),
            Instr::CallMethod { obj: 0, name, arg_base, argc, dst } => {
                let known = text(name).is_some_and(|k| kind.plan.methods.iter().any(|(m, _)| m == k));
                (known
                    && dst != 0
                    && arg_base != 0
                    && regs(&[dst])
                    && arg_base as u32 + argc as u32 <= c.reg_count as u32)
                    .then_some(0)
            }
            Instr::NewArray { dst, arg_base, argc } => (dst != 0
                && regs(&[dst])
                && inlined_array_ok(argc)
                && (argc == 0 || arg_base != 0)
                && arg_base as u32 + argc as u32 <= c.reg_count as u32)
                .then_some(0),
            Instr::NewObject { dst, hint } => (dst != 0 && regs(&[dst]) && inlined_object_ok(hint)).then_some(0),
            Instr::FinalizeObject { dst, plan, val_base, count } => (dst != 0
                && regs(&[dst])
                && val_base != 0
                && val_base as u32 + count as u32 <= c.reg_count as u32
                && c.static_key_plans.get(plan as usize).is_some_and(|pl| {
                    pl.runtime_valid()
                        && !pl.has_element_key()
                        && pl.len() == count as usize
                        && (count as usize) < crate::heap::PROP_INDEX_THRESHOLD
                })
                && inlined_object_ok(count))
            .then_some(0),
            Instr::StoreGlobal { src, .. } | Instr::StoreGlobalStrict { src, .. } | Instr::StoreGlobalResolved { src, .. } => {
                (kind.top && regs(&[src])).then_some(0)
            }
            Instr::SetProp { obj, val, .. } | Instr::SetPrivate { obj, val, .. } if callee.statics.contains_key(&ip) => {
                (kind.top && regs(&[obj, val])).then_some(0)
            }
            Instr::UpvalSet { .. } | Instr::Return { .. } => None,
            _ => uses_def(i, ip, &admit).and_then(|(uses, def)| {
                // `this` itself may only be read through or moved.
                let on_this = matches!(*i, Instr::Move { .. } | Instr::GetProp { .. } | Instr::MakeArrow { .. });
                if !regs(&uses) || def.is_some_and(|d| d == 0 || d >= c.reg_count) || (uses.contains(&0) && !on_this) {
                    return None;
                }
                let (_, target) = flow(i, ip);
                if target.is_some_and(|t| t <= ip || t >= n) {
                    return None;
                }
                match *i {
                    Instr::New { .. } if callee.new_empty_colls.contains_key(&ip) => Some(0),
                    Instr::New { .. } => {
                        let site = callee.news.get(&ip).filter(|_| depth <= 1)?;
                        new_ops(site.plan, kind.top, math, has_bool_fn, has_str_from_char, callees, depth + 1, stack)
                    }
                    Instr::Call { .. } | Instr::CallWithThis { .. } | Instr::CallMethod { .. }
                        if callee.sites.contains_key(&ip) =>
                    {
                        let site = callee.sites[&ip];
                        let sub = site.single_fid()?;
                        inlinable_ops(
                            callees.get(&sub)?, sub, site.method(), true, math, has_bool_fn, has_str_from_char,
                            callees, depth + 1, stack,
                        )
                    }
                    Instr::Call { .. } | Instr::CallWithThis { .. } => None,
                    _ => Some(0),
                }
            }),
        };
        match cost {
            Some(k) => total += k,
            None => {
                if crate::jitlog_enabled() {
                    eprintln!("[new] fn{fid}@{ip} not built in line: {i:?}");
                }
                ok = false;
                break;
            }
        }
    }
    stack.pop();
    ok.then_some(total)
}

/// Whether an array of `argc` elements comes from the ready ones.
fn inlined_array_ok(argc: u16) -> bool {
    argc as usize <= crate::heap::READY_ARRAY_CAP
        && crate::heap::ready_objects_enabled()
        && crate::heap::array_layout().is_some()
}

/// Whether the literal of `plan` in a callee's body is `Op::Literal`, from
/// the ready objects.
fn inlined_literal_ok(p: &FuncProto, plan: u16, val_base: u16, count: u16) -> bool {
    callee_literals_enabled()
        && count != 0
        && inlined_object_ok(count)
        && super::super::finalize_baked_enabled()
        && crate::heap::thin_alloc_enabled()
        && crate::bytecode::plan_borrow_enabled()
        && val_base as u32 + count as u32 <= p.reg_count as u32
        && p.static_key_plans.get(plan as usize).is_some_and(|pl| {
            let data = crate::shape::attr_bits(true, true, true, false);
            pl.runtime_valid()
                && !pl.has_element_key()
                && pl.len() == count as usize
                && (count as usize) < crate::heap::PROP_INDEX_THRESHOLD
                && pl.keys().iter().fold(crate::shape::EMPTY, |s, key| crate::shape::add(s, key, data))
                    != crate::shape::DICT
        })
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CALLEE_LITERALS=1`: a function that makes an object or
    /// array literal is called, not built into its callers.
    fn callee_literals_enabled() = "ZIPP_NO_OPT_CALLEE_LITERALS"
}

/// Whether `{}` with room for `hint` values comes from the ready objects.
fn inlined_object_ok(hint: u16) -> bool {
    crate::heap::ready_objects_enabled() && crate::heap::val_slab_class((hint as usize).max(1)).is_some()
}

/// Where the store at `ip` of an inlined body puts its value in a receiver
/// of `shape`, when its cache has met that shape.
fn store_slot(
    plan: &PropShapePlan,
    poly: Option<&FxHashMap<usize, Vec<(u32, u32)>>>,
    ip: usize,
    shape: u32,
) -> Option<u32> {
    let ways = poly.and_then(|m| m.get(&ip)).into_iter().flatten().chain(plan.get(&ip));
    ways.into_iter().find(|w| w.0 == shape).map(|w| w.1)
}

/// The ops of a setter that can be inlined for receivers of `shape`: one
/// path of what an inlined body may hold, then one store to `this` (or
/// `super.name = v` of a setter that can be), then the return. No guard
/// follows the store, so an exit restarts the write with nothing done.
fn setter_ops(
    callee: &super::OptCallee,
    fid: u32,
    shape: u32,
    math: Option<&MathIntrinsicGuard>,
    callees: &FxHashMap<u32, super::OptCallee>,
    stack: &mut Vec<u32>,
) -> Option<usize> {
    let c = callee.proto;
    if cfg!(feature = "safe-sandbox")
        || stack.contains(&fid)
        || stack.len() > 3
        || c.is_generator
        || c.is_async
        || c.lexical_this
        || !c.is_strict
        || c.rest_reg.is_some()
        || c.arguments_reg.is_some()
        || !c.eval_sites.is_empty()
        || c.param_count != 1
        || c.code.len() > MAX_INLINE_OPS
        || !(2..=MAX_INLINE_OPS).contains(&(c.reg_count as usize))
    {
        return None;
    }
    let reads = math_reads_known(&c.code, math);
    let admit = Admit {
        lits: false,
        p: c,
        array_fns: false,
        plan: &callee.prop_shape,
        top: None,
        strs: &callee.const_strs,
        poly: &callee.poly,
        const_props: &callee.const_props,
        supers: Some(&callee.supers),
        callee_sites: None,
        callee_has_obj: true,
        math,
        math_reads: &reads,
        cell_regs: &[],
        has_bool_fn: false,
        has_str_from_char: false,
        plain_closures: None,
        news: None,
        statics: None,
        priv_lanes: Some(&callee.priv_lanes),
    };
    let regs = |rs: &[u16]| rs.iter().all(|&r| r < c.reg_count);
    let mut ops = 0;
    let mut stored = false;
    for (ip, i) in c.code.iter().enumerate() {
        ops += 1;
        match *i {
            Instr::Return { .. } | Instr::ReturnUndefined => return stored.then_some(ops),
            Instr::LoadInt { dst, .. } | Instr::LoadBool { dst, .. } | Instr::LoadNull { dst } | Instr::LoadUndefined { dst }
                if stored && dst != 0 && regs(&[dst]) => {}
            _ if stored => return None,
            Instr::SetProp { obj: 0, name, val, .. } if !is_private(c, name) && regs(&[val]) => {
                store_slot(&callee.prop_shape, Some(&callee.poly), ip, shape)?;
                stored = true;
            }
            Instr::SuperBase { dst, .. } if dst != 0 && regs(&[dst]) => {}
            Instr::SuperSet { val, .. } if regs(&[val]) => {
                let l = callee.supers.get(&ip).filter(|l| l.kind == SuperKind::Setter)?;
                let sub = callees.get(&l.fid)?;
                stack.push(fid);
                let k = setter_ops(sub, l.fid, shape, math, callees, stack);
                stack.pop();
                ops += k?;
                stored = true;
            }
            Instr::Call { .. }
            | Instr::CallWithThis { .. }
            | Instr::CallMethod { .. }
            | Instr::MakeClosure { .. }
            | Instr::MakeArrow { .. }
            | Instr::UpvalSet { .. } => return None,
            _ => {
                let (uses, def) = uses_def(i, ip, &admit)?;
                let (_, target) = flow(i, ip);
                if target.is_some() || def == Some(0) || !regs(&uses) || !def.iter().all(|&d| d < c.reg_count) {
                    return None;
                }
            }
        }
    }
    None
}

/// The block a partially inlined callee's edges to its cold blocks name
/// until the block that makes the call exists (`Builder::patch_cold_exits`).
const COLD_EXIT: B = B::MAX - 1;

/// A child partial inline shares its outermost call's frame state and
/// fallback block. Index children by the call IP in *this* callee.
#[derive(Clone)]
struct PartialPlan {
    cold: Vec<bool>,
    children: Vec<(usize, PartialPlan)>,
    defer_stores: bool,
    // A nested void tail call with no inlinable return. The parent can
    // still forward the computed arguments to the guarded callee.
    forward_leaf: bool,
}

type PartialSite<'a> = (&'a PartialPlan, &'a mut Vec<B>);

env_off_switch! {
    fn predicate_getter_enabled() = "ZIPP_NO_OPT_PREDICATE_GETTER"
}

/// A getter can call a predicate before picking its result. Only the first
/// call may use a non-void partial plan. Both cold paths restart the getter,
/// so check the entire emitted hot path before accepting the inline.
fn predicate_getter(callee: &super::OptCallee) -> bool {
    predicate_getter_enabled()
        && matches!(callee.sites.get(&0), Some(Site::ClassMethod { .. }))
        && matches!(callee.proto.code.as_slice(), [
            Instr::CallMethod { obj: 0, argc: 0, dst, .. },
            Instr::JumpIfFalse { cond, .. } | Instr::JumpIfTrue { cond, .. }, ..
        ] if dst == cond)
}

/// Unwrap a 1-hop ES5 forwarding getter (`get nodeName() { return this.tagName; }`)
/// directly to its inner getter when both share `chain_epoch`, intersecting their
/// inline `(recv_shapes, first_protos)` and preserving dual O(1) memo keys.
fn unwrap_proto_getter<'a>(
    outer_lane: &super::super::ProtoPolyLane,
    outer_callee: &'a super::OptCallee<'a>,
    outer_fid: u32,
    callees: &'a FxHashMap<u32, super::OptCallee<'a>>,
) -> (super::super::ProtoPolyLane, &'a super::OptCallee<'a>, u32) {
    let mut lane = outer_lane.clone();
    let mut target_fid = outer_fid;
    let mut callee = outer_callee;
    if matches!(
        callee.proto.code.as_slice(),
        [Instr::GetProp { dst, obj: 0, .. }, Instr::Return { src }]
        | [Instr::GetProp { dst, obj: 0, .. }, Instr::Return { src }, Instr::ReturnUndefined]
            if dst == src
    ) {
        if let Some(inner_lane) = callee.proto_getters.get(&0) {
            if inner_lane.chain_epoch == lane.chain_epoch
                && lane.check_slot_addr == 0
                && inner_lane.check_slot_addr == 0
            {
                if let Some(inner_callee) = callees.get(&inner_lane.fid) {
                    let mut shapes: Vec<u32> = lane
                        .recv_shapes
                        .iter()
                        .copied()
                        .filter(|s| inner_lane.recv_shapes.contains(s))
                        .collect();
                    let mut protos: Vec<u64> = lane
                        .first_protos
                        .iter()
                        .copied()
                        .filter(|p| inner_lane.first_protos.contains(p))
                        .collect();
                    let both_memo = lane.key_id != 0
                        && inner_lane.key_id != 0
                        && lane.holder_vals_ptr != 0
                        && inner_lane.holder_vals_ptr != 0;
                    if both_memo {
                        shapes.truncate(4);
                        protos.truncate(4);
                    }
                    if both_memo || (!shapes.is_empty() && !protos.is_empty()) {
                        lane.recv_shapes = shapes;
                        lane.first_protos = protos;
                        if both_memo {
                            lane.inner_key_id = inner_lane.key_id;
                            lane.inner_holder_vals_ptr = inner_lane.holder_vals_ptr;
                            lane.inner_holder_slot = inner_lane.holder_slot;
                        } else {
                            lane.key_id = 0;
                            lane.inner_key_id = 0;
                        }
                        lane.value = inner_lane.value;
                        lane.fid = inner_lane.fid;
                        target_fid = inner_lane.fid;
                        callee = inner_callee;
                    }
                }
            }
        }
    }
    (lane, callee, target_fid)
}

fn guard_pure_getter(insts: &mut [Inst]) -> Option<()> {
    for inst in insts {
        match &mut inst.op {
            // A miss must leave before an accessor can run. The guard's
            // frame state is the original GetProp, shared by both callees.
            // `PropSlow::InlineMega { allow_getter: false, .. }` only reads
            // pure data slots and deopts before any accessor, Proxy, or GC runs.
            Op::GetPropShape { slow, .. } | Op::GetPropPoly { slow, .. } => match slow {
                PropSlow::InlineMega { allow_getter, .. } => *allow_getter = false,
                _ => *slow = PropSlow::Deopt,
            },
            Op::GuardClass { .. } | Op::GuardConstObj { .. } | Op::GuardSuper { .. } | Op::CalleeUpvalGet { .. }
            | Op::IsProtoPoly { .. } | Op::LoadProtoSlot { .. }
            | Op::ShapeVals { .. } | Op::ShapeValsAny { .. } | Op::LoadSlot { .. } | Op::Box(_) | Op::Phi(_)
            | Op::ConstTagged(_) | Op::ConstI32(_) | Op::ConstBool(_) | Op::ConstF64(_)
            | Op::StrictEqBits(..) | Op::StrictEqH(..) | Op::TaggedTruthy(_) | Op::NotB(_) => {}
            _ => return None,
        }
    }
    Some(())
}

/// After a nested partial inline we can have committed a terminal slot
/// write. No enclosing guard, cold edge or second call may replay it.
pub(super) fn void_tail(code: &[Instr], ip: usize) -> bool {
    match code.get(ip + 1) {
        Some(Instr::ReturnUndefined) => true,
        Some(Instr::Jump { target }) if (*target as usize) > ip + 1 => {
            matches!(code.get(*target as usize), Some(Instr::ReturnUndefined))
        }
        _ => false,
    }
}

/// A short straight-line method assigning a new data record. There is no
/// callee window for an allocation helper. A pool miss must resume the outer
/// call, so only plain guarded reads may precede the literal and its store.
#[cfg(not(feature = "safe-sandbox"))]
fn record_store_path(callee: &super::OptCallee, shape: u32) -> Option<(usize, PartialPlan)> {
    use Instr::*;
    let c = callee.proto;
    let [prefix @ .., FinalizeObject { dst, plan, val_base, count },
        SetProp { obj: 0, name, val, .. }, ReturnUndefined] = c.code.as_slice() else {
        return None;
    };
    if !super::opt_record_store_enabled() || !super::super::finalize_baked_enabled()
        || !crate::heap::thin_alloc_enabled() || !crate::heap::ready_objects_enabled()
        || !crate::bytecode::plan_borrow_enabled() || !c.is_strict || c.lexical_this
        || c.is_generator || c.is_async || c.rest_reg.is_some() || c.arguments_reg.is_some()
        || !c.eval_sites.is_empty() || c.param_count >= c.reg_count || c.reg_count > 64
        || !(1..=6).contains(count) || prefix.len() != *count as usize
        || crate::heap::val_slab_class(*count as usize).is_none()
        || *val_base <= c.param_count || val_base.checked_add(*count)? > c.reg_count
        || *dst == 0 || *dst >= c.reg_count || dst != val || is_private(c, *name)
        || !callee.poly.is_empty() || callee.prop_shape.get(&(prefix.len() + 1))?.0 != shape
    {
        return None;
    }
    let keys = c.static_key_plans.get(*plan as usize)?;
    if !keys.runtime_valid() || keys.len() != *count as usize || keys.has_element_key() {
        return None;
    }
    for (ip, ins) in prefix.iter().enumerate() {
        let reg = *val_base + ip as u16;
        match *ins {
            Move { dst, src } if dst == reg && src <= c.param_count => {}
            GetProp { obj: 0, dst, name } if dst == reg && !is_private(c, name)
                && callee.prop_shape.get(&ip)?.0 == shape && !callee.sites.contains_key(&ip) => {}
            _ => return None,
        }
    }
    Some((c.code.len(), PartialPlan {
        cold: vec![false], children: Vec::new(), defer_stores: false, forward_leaf: false,
    }))
}

/// Look for `if (value) value.field` or the equivalent repeated receiver
/// read in `if (this.value) this.value.field`. Feedback is a prediction
/// only. The guard checks the actual value, and GVN must independently
/// prove that any later read uses that same object.
fn inline_truthy_shape(callee: &super::OptCallee, branch: usize, yes: usize) -> Option<u32> {
    use Instr::*;
    let code = &callee.proto.code;
    let (JumpIfTrue { cond, .. } | JumpIfFalse { cond, .. }) = code[branch] else {
        return None;
    };
    let site = match code.get(yes..)? {
        [GetProp { obj, .. }, ..] if *obj == cond => yes,
        [GetProp { obj: 0, name, dst }, GetProp { obj, .. }, ..]
            if dst == obj && branch > 0 && matches!(code[branch - 1],
                GetProp { obj: 0, name: prev, dst: r } if prev == *name && r == cond) => yes + 1,
        _ => return None,
    };
    let &(shape, _) = callee.prop_shape.get(&site)?;
    (shape != crate::shape::EMPTY && shape != crate::shape::DICT
        && !callee.poly.contains_key(&site)).then_some(shape)
}

/// The first test of a large switch and the void method call it selects.
/// Inspect only this prefix, leaving other states to the original method.
struct DispatchArm {
    branch: usize,
    call: usize,
    ret: usize,
}

fn dispatch_arm(c: &FuncProto) -> Option<DispatchArm> {
    use Instr::*;
    if !(MAX_INLINE_OPS + 1..=1024).contains(&c.code.len())
        || !(2..=512).contains(&c.reg_count)
        || !c.is_strict || c.param_count != 1 || c.lexical_this
        || c.is_generator || c.is_async || c.rest_reg.is_some()
        || c.arguments_reg.is_some() || !c.eval_sites.is_empty()
    {
        return None;
    }
    let [GetProp { obj: 0, name, dst: state }, rest @ ..] = c.code.as_slice() else {
        return None;
    };
    let temp = |r: u16| (2..c.reg_count).contains(&r);
    if !temp(*state) || is_private(c, *name) {
        return None;
    }
    let (branch, key) = match rest {
        [LoadGlobal { dst, .. }, GetProp { dst: key, obj, name }, ..]
            if dst == obj && temp(*dst) && dst != state && !is_private(c, *name) => (4, *key),
        [LoadInt { dst, .. }, ..] => (3, *dst),
        _ => return None,
    };
    let [Eq { a, b, dst }, JumpIfTrue { cond, target }] = &c.code[branch - 1..=branch] else {
        return None;
    };
    if a != state || *b != key || !temp(key) || key == *state || dst != cond || !temp(*cond) {
        return None;
    }
    let first = *target as usize;
    if first <= branch + 1 {
        return None;
    }
    let [Move { src: 1, dst: arg }, CallMethod { obj: 0, name, dst, arg_base, argc: 1 }, tail, ..]
        = c.code.get(first..)? else { return None };
    if arg != arg_base || !temp(*arg) || !temp(*dst) || is_private(c, *name) {
        return None;
    }
    let ret = match *tail {
        ReturnUndefined => first + 2,
        Jump { target } if target as usize > first + 2
            && matches!(c.code.get(target as usize), Some(ReturnUndefined)) => target as usize,
        _ => return None,
    };
    Some(DispatchArm { branch, call: first + 1, ret })
}

pub(super) fn dispatch_site(c: &FuncProto) -> Option<usize> {
    dispatch_arm(c).map(|arm| arm.call)
}

/// Keep the receiver and enum guards, then splice in the first handler's
/// existing inline plan. A different state is an ordinary call, not a
/// deoptimization. Only a void tail can follow a handler that commits writes.
fn dispatch_path(
    callee: &super::OptCallee,
    shape: u32,
    inputs: &Inputs,
    caller: u32,
    has_bool_fn: bool,
    has_str_from_char: bool,
) -> Option<(usize, PartialPlan)> {
    let c = callee.proto;
    let arm = dispatch_arm(c)?;
    if callee.fid == caller || callee.prop_shape.get(&0)?.0 != shape
        || callee.poly.contains_key(&0)
        || (arm.branch == 4 && !Value::from_bits(callee.const_props.get(&2)?.2).is_int())
    {
        return None;
    }
    let Site::ClassMethod { recv_shape, fid, .. } = *callee.sites.get(&arm.call)? else {
        return None;
    };
    if recv_shape != shape || fid == caller || fid == callee.fid {
        return None;
    }
    let handler = inputs.callees.get(&fid)?;
    let mut stack = vec![caller];
    let mut children = Vec::new();
    let cost = inlinable_ops(
        handler, fid, true, true, inputs.math.as_ref(), has_bool_fn,
        has_str_from_char, inputs.callees, 0, &mut stack,
    ).or_else(|| {
        let (cost, plan) = partial_inline_cold(
            handler, fid, true, true, false, inputs.math.as_ref(), has_bool_fn,
            has_str_from_char, inputs.callees, &mut stack,
        )?;
        children.push((arm.call, plan));
        Some(cost)
    })?;
    // Use the same block numbering as inline_cfg. Ignore entries reachable
    // only through the cold switch arms, including a possible throwing default.
    let n = c.code.len();
    let mut leader = vec![false; n];
    leader[0] = true;
    for (ip, ins) in c.code.iter().enumerate() {
        let (ft, t) = flow(ins, ip);
        if let Some(target) = t {
            if target <= ip || target >= n {
                return None;
            }
            leader[target] = true;
        }
        if ft.is_some_and(|next| next >= n) {
            return None;
        }
        if (ft.is_none() || t.is_some()) && ip + 1 < n {
            leader[ip + 1] = true;
        }
    }
    let cold = (0..n).filter(|&ip| leader[ip]).map(|ip| {
        ip > arm.branch && !(arm.call - 1..=arm.call + 1).contains(&ip) && ip != arm.ret
    }).collect();
    Some((cost + arm.branch + 5, PartialPlan { cold, children, defer_stores: false, forward_leaf: false }))
}


/// A zero-argument method that starts with an update to an own field.
/// Bound the extra feedback collected even for a body with many cold arms.
pub(super) fn counter_candidate(c: &FuncProto) -> bool {
    c.param_count == 0
        && !c.lexical_this
        && c.code.len() <= 112
        && (1..=128).contains(&c.reg_count)
        && matches!(c.code.as_slice(), [
            Instr::GetProp { obj: 0, dst: old, name, .. },
            Instr::AddInt { a, dst, upd: true, .. },
            Instr::SetProp { obj: 0, name: field, val, .. }, ..
        ] if old == a && name == field && dst == val)
}

/// Follow the forward jumps over exceptional arms of a counter method.
/// Only the selected path is emitted. Keep plain field writes in SSA until
/// the path returns, so any guard or cold branch can restart the whole call.
/// A second method can participate only as a tail call on a different shape.
/// No indirect read may observe a buffered property, even via an alias.
#[cfg(not(feature = "safe-sandbox"))]
fn counter_path(
    callee: &super::OptCallee,
    shape: u32,
    parent: Option<&str>,
    inputs: &Inputs,
    caller: u32,
) -> Option<(usize, PartialPlan)> {
    use Instr::*;
    let c = callee.proto;
    if !counter_candidate(c) || callee.fid == caller || !c.is_strict
        || c.is_generator || c.is_async || c.rest_reg.is_some()
        || c.arguments_reg.is_some() || !c.eval_sites.is_empty()
        || matches!(shape, crate::shape::DICT | crate::shape::EMPTY)
    {
        return None;
    }
    // Check register ranges even for the operations lowered directly here.
    // The whitelist below restricts the ordinary top-level operand forms.
    let reads = FxHashMap::default();
    let admit = Admit {
        lits: false,
        p: c,
        array_fns: false,
        plan: &callee.prop_shape,
        top: Some(&callee.sites),
        strs: &callee.const_strs,
        poly: &callee.poly,
        const_props: &callee.const_props,
        supers: Some(&callee.supers),
        callee_sites: Some(&callee.sites),
        callee_has_obj: true,
        math: None,
        math_reads: &reads,
        cell_regs: &[],
        has_bool_fn: false,
        has_str_from_char: false,
        plain_closures: None,
        news: None,
        statics: None,
        priv_lanes: Some(&callee.priv_lanes),
    };
    let mut leader = vec![false; c.code.len()];
    leader[0] = true;
    for (ip, i) in c.code.iter().enumerate() {
        let (ft, t) = flow(i, ip);
        if let Some(t) = t {
            if t <= ip || t >= c.code.len() {
                return None;
            }
            leader[t] = true;
        }
        if (ft.is_none() || t.is_some()) && ip + 1 < c.code.len() {
            leader[ip + 1] = true;
        }
    }
    let mut hot = vec![false; c.code.len()];
    let mut writes = Vec::new();
    let mut children = Vec::new();
    let mut cost = 0;
    let mut ip = 0;
    let mut has_exit = false;
    loop {
        let instr = c.code.get(ip)?;
        let (uses, def) = uses_def(instr, ip, &admit)?;
        if def == Some(0) || uses.iter().chain(def.iter()).any(|&r| r >= c.reg_count) {
            return None;
        }
        hot[ip] = true;
        cost += 1;
        let key = |idx: u32| c.string_constants.get(idx as usize).map(String::as_str);
        match *instr {
            GetProp { obj, name, .. } => {
                let k = key(name)?;
                if is_private(c, name) || parent.is_some_and(|field| k == field)
                    || callee.poly.contains_key(&ip) || callee.sites.contains_key(&ip)
                    || callee.const_props.get(&ip).is_some_and(|&(_, _, bits)| {
                        inputs.const_global_fids.contains_key(&bits)
                            && !inputs.const_rooted_fns.contains(&bits)
                    })
                {
                    return None;
                }
                if obj == 0 {
                    if callee.prop_shape.get(&ip)?.0 != shape {
                        return None;
                    }
                } else if writes.contains(&k)
                    || !(callee.prop_shape.contains_key(&ip)
                        || callee.const_props.contains_key(&ip)
                        || k == "length"
                        || (k == "charCodeAt" && inputs.heap.char_code_at_intrinsic_bits != 0))
                {
                    return None;
                }
            }
            SetProp { obj: 0, name, .. } if !is_private(c, name) => {
                if writes.len() >= 2 || callee.prop_shape.get(&ip)?.0 != shape
                    || callee.poly.contains_key(&ip)
                {
                    return None;
                }
                writes.push(key(name)?);
            }
            JumpIfTrue { target, .. } | JumpIfFalse { target, .. } => {
                has_exit |= target as usize > ip + 1;
                ip = target as usize;
                continue;
            }
            CallWithThis { name, argc: 1, .. }
                if key(name)? == "charCodeAt" && !callee.sites.contains_key(&ip)
                    && inputs.heap.char_code_at_intrinsic_bits != 0 => {}
            Call { .. } => {
                // A numeric predicate can neither inspect the receiver nor
                // observe its aliases. Its ordinary identity guard still runs.
                let Site::Call { fid } = *callee.sites.get(&ip)? else { return None };
                let sub = inputs.callees.get(&fid)?;
                if !sub.proto.code.iter().all(|i| matches!(i,
                    LoadInt { .. } | Ge { .. } | Gt { .. } | Lt { .. } | Le { .. }
                    | JumpIfFalse { .. } | JumpIfTrue { .. } | Return { .. } | ReturnUndefined
                )) {
                    return None;
                }
                cost += inlinable_ops(sub, fid, false, true, None, false, false,
                    inputs.callees, 2, &mut vec![caller, callee.fid])?;
            }
            CallMethod { dst, argc: 0, name, .. }
                if parent.is_none() && writes.len() == 1 && !writes.contains(&key(name)?)
                    && matches!(c.code.get(ip + 1), Some(Return { src }) if *src == dst) =>
            {
                let Site::ClassMethod { recv_shape, fid, .. } = *callee.sites.get(&ip)? else {
                    return None;
                };
                if recv_shape == shape || fid == callee.fid {
                    return None;
                }
                let (n, plan) = counter_path(
                    inputs.callees.get(&fid)?, recv_shape, Some(writes[0]), inputs, caller,
                )?;
                children.push((ip, plan));
                cost += n;
                has_exit = true;
            }
            AddInt { .. } | LoadGlobal { .. } | LoadBool { .. } | LoadNull { .. }
            | LoadInt { .. } | Move { .. } | Eq { .. } | Ge { .. } | Gt { .. }
            | Lt { .. } | Le { .. } | Not { .. } => {}
            Return { .. } => break,
            _ => return None,
        }
        ip += 1;
    }
    if !has_exit || cost > MAX_INLINE_OPS {
        return None;
    }
    let cold = (0..leader.len()).filter(|&i| leader[i]).map(|i| !hot[i]).collect();
    Some((cost, PartialPlan { cold, children, defer_stores: true, forward_leaf: false }))
}

/// For a callee `inlinable_ops` turns down: which of its basic blocks (in
/// `inline_cfg`'s numbering) are left to the call, and how many ops the
/// others hold. `stateText(c) { if (c === Lt) { ...calls and stores... } }`
/// is two compares for every character that is not `<`, and a call was made
/// for each of them because of what the other branch holds.
///
/// A block is cold when it holds an op an inlined body may not (a store, a
/// call that is not itself inlined, an allocation, a backward jump). The
/// blocks reached from the entry through the others are inlined, and an
/// edge into a cold block goes to the site's ordinary call of the callee,
/// which runs it from its first op. That is sound for the reason a guard of
/// an inlined body may resume the interpreter at the call: what an inlined
/// body does before an exit has no effect anyone can see. A guarded slot
/// write can commit only on a path that goes straight to a return through
/// all enclosing inlined bodies. Captured-variable writes remain cold.
///
/// Keep a prefix when it reaches both a return and a cold edge. A loop
/// beyond the prefix stays in the original call. A guarded leaf in void
/// tail position can also be called directly when all paths are cold.
fn partial_inline_cold(
    callee: &super::OptCallee,
    fid: u32,
    method: bool,
    allow_terminal_set: bool,
    predicate_getter: bool,
    math: Option<&MathIntrinsicGuard>,
    has_bool_fn: bool,
    has_str_from_char: bool,
    callees: &FxHashMap<u32, super::OptCallee>,
    stack: &mut Vec<u32>,
) -> Option<(usize, PartialPlan)> {
    #[cfg(feature = "safe-sandbox")]
    let _ = allow_terminal_set;
    if !super::opt_partial_inline_enabled() || stack.contains(&fid) {
        return None;
    }
    let c = callee.proto;
    let n = c.code.len();
    if n == 0
        || c.is_generator
        || c.is_async
        || c.rest_reg.is_some()
        || c.arguments_reg.is_some()
        || !c.eval_sites.is_empty()
        || n > MAX_INLINE_OPS
        || c.reg_count as usize > MAX_INLINE_OPS
        || (c.param_count as usize) >= (c.reg_count as usize).max(1)
        || !matches!(c.code[n - 1], Instr::Return { .. } | Instr::ReturnUndefined)
    {
        return None;
    }
    let reads = math_reads_known(&c.code, math);
    let admit = Admit {
        lits: false,
        p: c,
        array_fns: false,
        plan: &callee.prop_shape,
        top: None,
        strs: &callee.const_strs,
        poly: &callee.poly,
        const_props: &callee.const_props,
        supers: Some(&callee.supers),
        callee_sites: (!callee.sites.is_empty()).then_some(&callee.sites),
        callee_has_obj: true,
        math,
        math_reads: &reads,
        cell_regs: &[],
        has_bool_fn,
        has_str_from_char,
        plain_closures: Some(&callee.plain_closures),
        news: None,
        statics: None,
        priv_lanes: Some(&callee.priv_lanes),
    };
    // The blocks, as `inline_cfg` cuts them.
    let mut leader = vec![false; n];
    leader[0] = true;
    for (ip, i) in c.code.iter().enumerate() {
        let (ft, t) = flow(i, ip);
        if let Some(t) = t {
            // A loop can follow an early return. The block scan below
            // rejects the backedge source, keeping the emitted CFG acyclic.
            if t >= n || (t <= ip && !super::opt_inline_returns_enabled()) {
                return None;
            }
            leader[t] = true;
            if ip + 1 < n {
                leader[ip + 1] = true;
            }
        }
        if ft.is_none() && ip + 1 < n {
            leader[ip + 1] = true;
        }
    }
    let starts: Vec<usize> = (0..n).filter(|&ip| leader[ip]).collect();
    let nb = starts.len();
    let end_of = |b: usize| if b + 1 < nb { starts[b + 1] } else { n };
    let block_of = |ip: usize| starts.partition_point(|&s| s <= ip) - 1;
    stack.push(fid);
    let mut cold = vec![false; nb];
    let mut children = Vec::new();
    // The stack starts with the caller. Bound partial inlining to three
    // nested bodies, including the direct callee.
    let depth = stack.len() - 2;
    let mut ops = vec![0usize; nb];
    let mut reads_this = vec![false; nb];
    // The op that made each cold block cold, for the log.
    let mut cold_at = vec![usize::MAX; nb];
    for b in 0..nb {
        for ip in starts[b]..end_of(b) {
            let i = &c.code[ip];
            cold_at[b] = ip;
            let (uses, def) = match uses_def(i, ip, &admit) {
                Some(ud) => ud,
                None => {
                    #[cfg(not(feature = "safe-sandbox"))]
                    let terminal_set =
                        if allow_terminal_set && crate::vm::opt_partial_inline_setprop_enabled() {
                        if let Instr::SetProp { obj, name, val, .. } = *i {
                            let bend = end_of(b);
                            let ok = !is_private(c, name)
                                && callee.prop_shape.contains_key(&ip)
                                && !callee.poly.contains_key(&ip)
                                && ip + 1 < bend
                                && matches!(
                                    c.code[bend - 1],
                                    Instr::ReturnUndefined | Instr::Return { .. }
                                )
                                && c.code[ip + 1..bend - 1].iter().all(|tail_i| {
                                    matches!(
                                        tail_i,
                                        Instr::LoadInt { .. }
                                            | Instr::LoadBool { .. }
                                            | Instr::LoadNull { .. }
                                            | Instr::LoadUndefined { .. }
                                            | Instr::Move { .. }
                                    )
                                });
                            ok.then(|| (vec![obj, val], None))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    #[cfg(feature = "safe-sandbox")]
                    let terminal_set: Option<(Vec<u16>, Option<u16>)> = None;
                    let Some(ud) = terminal_set else {
                        cold[b] = true;
                        break;
                    };
                    ud
                }
            };
            if matches!(*i, Instr::UpvalSet { .. }) || uses.iter().chain(def.iter()).any(|&r| r >= c.reg_count) {
                cold[b] = true;
                break;
            }
            let (_, target) = flow(i, ip);
            if target.is_some_and(|t| t <= ip) {
                cold[b] = true;
                break;
            }
            let is_inline_str_case = !callee.sites.contains_key(&ip) && (matches!(
                *i,
                Instr::CallMethod { name, argc: 0, .. }
                    if c.string_constants
                        .get(name as usize)
                        .is_some_and(|k| StrFold::by_name(k).is_some())
            ) || (matches!(*i, Instr::CallMethod { .. }) && str_lit_call(c, ip).is_some()));
            if !is_inline_str_case
                && matches!(*i, Instr::Call { .. } | Instr::CallWithThis { .. } | Instr::CallMethod { .. })
            {
                let nested = callee.sites.get(&ip).and_then(|sub_site| {
                    let sub_fid = sub_site.single_fid()?;
                    let sub_callee = callees.get(&sub_fid)?;
                    inlinable_ops(
                        sub_callee,
                        sub_fid,
                        sub_site.method(),
                        true,
                        math,
                        has_bool_fn,
                        has_str_from_char,
                        callees,
                        (depth + 1) as u8,
                        stack,
                    )
                    .or_else(|| {
                        if depth >= 2
                            || !matches!(i, Instr::CallMethod { .. } | Instr::CallWithThis { .. })
                            || !(void_tail(&c.code, ip) || (predicate_getter && ip == 0))
                            || !super::opt_nested_partial_inline_enabled()
                        {
                            return None;
                        }
                        let (cost, plan) = partial_inline_cold(
                            sub_callee,
                            sub_fid,
                            sub_site.method(),
                            allow_terminal_set,
                            false,
                            math,
                            has_bool_fn,
                            has_str_from_char,
                            callees,
                            stack,
                        )?;
                        if plan.forward_leaf && !matches!(i,
                            Instr::CallMethod { argc: 1..=3, .. } | Instr::CallWithThis { argc: 1..=3, .. })
                        {
                            return None;
                        }
                        children.push((ip, plan));
                        Some(cost)
                    })
                });
                match nested {
                    Some(k) => ops[b] += k,
                    None => {
                        cold[b] = true;
                        break;
                    }
                }
            }
            ops[b] += 1;
            reads_this[b] |= uses.contains(&0);
        }
    }
    stack.pop();
    if super::opt_inline_returns_enabled() && !cold[0] {
        // Don't repeat a chain of checks whose every exit restarts the
        // original call. Backedges already end in cold blocks, so a
        // reverse walk visits all remaining successors before their uses.
        for b in (0..nb).rev() {
            let last = end_of(b) - 1;
            if cold[b] || matches!(c.code[last], Instr::Return { .. } | Instr::ReturnUndefined) {
                continue;
            }
            let (ft, target) = flow(&c.code[last], last);
            cold[b] = [ft, target].into_iter().flatten()
                .all(|s| s >= n || cold[block_of(s)]);
        }
        if cold[0] && depth == 2 && allow_terminal_set && c.is_strict && !c.lexical_this
            && (1..=3).contains(&c.param_count) && nb > 1
            && super::opt_inline_tail_enabled() && super::opt_forward_leaf_enabled()
        {
            return Some((1, PartialPlan {
                cold, children: Vec::new(), defer_stores: false, forward_leaf: true,
            }));
        }
    }
    let log = |verdict: &str, hot_ops: usize| {
        if crate::jitlog_enabled() {
            let at: Vec<String> = (0..nb)
                .filter(|&b| cold[b])
                .take(4)
                .map(|b| format!("{}:{:?}", cold_at[b], c.code[cold_at[b]]))
                .collect();
            eprintln!(
                "[opt] partial inline of fn{fid} ({n} ops): {verdict}; {} of {nb} blocks cold, {hot_ops} hot ops; cold at {}",
                cold.iter().filter(|&&x| x).count(),
                at.join(", ")
            );
        }
    };
    if cold[0] {
        log("no (the entry is cold)", 0);
        return None;
    }
    let mut reach = vec![false; nb];
    reach[0] = true;
    let mut hot_ops = 0usize;
    let mut hot_return = false;
    let mut cold_edge = false;
    let mut this_read = false;
    for b in 0..nb {
        if !reach[b] || cold[b] {
            continue;
        }
        hot_ops += ops[b];
        this_read |= reads_this[b];
        let last = end_of(b) - 1;
        if matches!(c.code[last], Instr::Return { .. } | Instr::ReturnUndefined) {
            hot_return = true;
        }
        let (ft, t) = flow(&c.code[last], last);
        for s in [ft, t].into_iter().flatten() {
            if s >= n {
                return None;
            }
            let sb = block_of(s);
            if sb <= b {
                return None;
            }
            if cold[sb] {
                cold_edge = true;
            } else {
                reach[sb] = true;
            }
        }
    }
    children.retain(|(ip, _)| {
        let b = block_of(*ip);
        reach[b] && !cold[b]
    });
    // A wrapper can be entirely hot itself while its child still needs
    // the fallback. Charge the whole chain to the caller's inline budget.
    cold_edge |= !children.is_empty();
    let limit = if children.is_empty() {
        MAX_INLINE_OPS
    } else {
        MAX_INLINE_OPS * 2
    };
    if !hot_return || !cold_edge || hot_ops > limit {
        log(
            if !hot_return {
                "no (no return without a cold block)"
            } else if !cold_edge {
                "no (no cold block is reached)"
            } else {
                "no (too many hot ops)"
            },
            hot_ops,
        );
        return None;
    }
    if this_read && !c.lexical_this && !(method || c.is_strict) {
        log("no (sloppy `this`)", hot_ops);
        return None;
    }
    log("yes", hot_ops);
    Some((hot_ops, PartialPlan { cold, children, defer_stores: false, forward_leaf: false }))
}

/// Whether `callee` reads register `0` (`this`) anywhere in its bytecode.
fn callee_reads_this(callee: &super::OptCallee, math: Option<&MathIntrinsicGuard>) -> bool {
    let c = callee.proto;
    let reads = math_reads_known(&c.code, math);
    let admit = Admit {
        lits: false,
        p: c,
        array_fns: callee.array_fns,
        plan: &callee.prop_shape,
        top: None,
        strs: &callee.const_strs,
        poly: &callee.poly,
        const_props: &callee.const_props,
        supers: Some(&callee.supers),
        callee_sites: (!callee.sites.is_empty()).then_some(&callee.sites),
        callee_has_obj: true,
        math,
        math_reads: &reads,
        cell_regs: &[],
        has_bool_fn: true,
        has_str_from_char: true,
        plain_closures: Some(&callee.plain_closures),
        news: None,
        statics: None,
        priv_lanes: Some(&callee.priv_lanes),
    };
    c.code
        .iter()
        .enumerate()
        .any(|(ip, i)| uses_def(i, ip, &admit).is_some_and(|(u, _)| u.contains(&0)))
}

/// Keep both inline simulations in sync with translation. In particular,
/// an Add lowered as string concatenation must stay tagged at a later join.
fn inline_result_rep(
    callee: &super::OptCallee,
    ip: usize,
    reps: &[Rep],
    call: Rep,
    const_globals: &FxHashMap<u32, u64>,
) -> Option<Rep> {
    let i = &callee.proto.code[ip];
    let over = match *i {
        Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. } => {
            const_globals.get(&idx).map(|&bits| const_prop_rep(bits))
        }
        Instr::GetProp { .. } => callee.const_props.get(&ip).map(|&(_, _, bits)| const_prop_rep(bits)),
        Instr::GetIndex { .. } => ta_kind_at(&callee.ta_kinds, None, ip).map(ta_rep),
        #[cfg(not(feature = "safe-sandbox"))]
        Instr::Add { .. } if callee.addt.contains(&ip) && crate::vm::opt_partial_inline_setprop_enabled() => {
            Some(Rep::Tagged)
        }
        Instr::GlobalFn { op: crate::bytecode::GlobalFn::Boolean, argc, .. } if argc <= 1 => Some(Rep::Bool),
        _ if super::opt_num_tests_enabled() && num_test_call(i).is_some() => Some(Rep::Bool),
        _ => None,
    };
    result_rep(i, reps, callee.proto, call, over)
}

/// Forward lattice pass over an `inlinable` forward-DAG callee to compute
/// the joined return `Rep` across all reachable `Return` paths.
fn inline_cfg_ret_rep(
    callee: &super::OptCallee,
    entry_reps: Vec<Rep>,
    callees: &FxHashMap<u32, super::OptCallee>,
    const_globals: &FxHashMap<u32, u64>,
    depth: u8,
) -> Option<Rep> {
    let c = callee.proto;
    let n = c.code.len();
    let nregs = entry_reps.len();
    let mut state: Vec<Option<Vec<Rep>>> = vec![None; n];
    state[0] = Some(entry_reps);
    let mut ret: Option<Rep> = None;
    let merge = |state: &mut [Option<Vec<Rep>>], dst: usize, src: &[Rep]| {
        match &mut state[dst] {
            None => state[dst] = Some(src.to_vec()),
            Some(cur) => {
                for r in 0..nregs {
                    cur[r] = Rep::join(cur[r], src[r]);
                }
            }
        }
    };
    for ip in 0..n {
        let Some(mut reps) = state[ip].take() else {
            continue;
        };
        let i = &c.code[ip];
        match *i {
            Instr::Return { src } => {
                let r = reps[src as usize];
                ret = Some(ret.map_or(r, |a| Rep::join(a, r)));
            }
            Instr::ReturnUndefined => {
                ret = Some(Rep::Tagged);
            }
            Instr::Jump { target } => {
                merge(&mut state, target as usize, &reps);
            }
            Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => {
                merge(&mut state, target as usize, &reps);
                if ip + 1 < n {
                    merge(&mut state, ip + 1, &reps);
                }
            }
            _ => {
                let call = if let Instr::Call { arg_base, argc, .. }
                | Instr::CallWithThis { arg_base, argc, .. }
                | Instr::CallMethod { arg_base, argc, .. } = *i
                {
                    if depth == 0
                        || (depth == 1 && c.code.len() <= 16 && super::opt_closure_inline_enabled())
                    {
                        if let Some(sub) = callee
                            .sites
                            .get(&ip)
                            .and_then(|s| s.single_fid())
                            .and_then(|fid| callees.get(&fid))
                        {
                            let mut sub_reps = vec![Rep::Tagged; sub.proto.reg_count as usize];
                            for k in 0..(argc as usize).min(sub.proto.param_count as usize) {
                                sub_reps[1 + k] = reps[arg_base as usize + k];
                            }
                            inline_sim(sub, sub_reps.clone(), argc as usize, const_globals)
                                .map(|(r, _)| r)
                                .or_else(|| inline_cfg_ret_rep(sub, sub_reps, callees, const_globals, depth + 1))
                                .unwrap_or(Rep::Tagged)
                        } else {
                            Rep::Tagged
                        }
                    } else {
                        Rep::Tagged
                    }
                } else {
                    Rep::Tagged
                };
                if let (Some(r), Some(d)) = (inline_result_rep(callee, ip, &reps, call, const_globals), dst_of(i)) {
                    reps[d as usize] = r;
                }
                if ip + 1 < n {
                    merge(&mut state, ip + 1, &reps);
                }
            }
        }
    }
    ret
}

/// What `inline_sim` knows of a callee register beyond its representation.
#[derive(Clone, Copy, PartialEq)]
enum Known {
    Unknown,
    Num,
    Undef,
    Null,
    Bool(bool),
}

/// The way an inlined callee `c` goes, its registers entering with `reps`
/// and `argc` arguments passed: every branch on it decided by what the
/// arguments are (a default parameter's `x === undefined` of a Number, or
/// of an argument not passed), the ops built in order, the last a return,
/// and the representation it returns. `None`: a branch or nested call the
/// straight-line path does not decide, so `inline_cfg` handles it.
fn inline_sim(
    callee: &super::OptCallee,
    mut reps: Vec<Rep>,
    argc: usize,
    const_globals: &FxHashMap<u32, u64>,
) -> Option<(Rep, Vec<usize>)> {
    let c = callee.proto;
    let n = c.code.len();
    let mut known = vec![Known::Unknown; reps.len()];
    for r in 1..=(c.param_count as usize).min(reps.len().saturating_sub(1)) {
        known[r] = if r > argc {
            Known::Undef
        } else {
            match reps[r] {
                Rep::I32 | Rep::F64 => Known::Num,
                _ => Known::Unknown,
            }
        };
    }
    let mut path = Vec::new();
    let mut ip = 0;
    while ip < n {
        let i = &c.code[ip];
        match *i {
            Instr::Return { src } => {
                path.push(ip);
                return Some((reps[src as usize], path));
            }
            Instr::ReturnUndefined => {
                path.push(ip);
                return Some((Rep::Tagged, path));
            }
            Instr::Call { .. } | Instr::CallWithThis { .. } | Instr::CallMethod { .. } | Instr::Throw { .. } => return None,
            Instr::Jump { target } => {
                if target as usize <= ip {
                    return None;
                }
                ip = target as usize;
                continue;
            }
            Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
                let Known::Bool(v) = known[cond as usize] else {
                    return None;
                };
                if target as usize <= ip {
                    return None;
                }
                let on = matches!(*i, Instr::JumpIfTrue { .. });
                ip = if v == on { target as usize } else { ip + 1 };
                continue;
            }
            Instr::JumpIfNotLt { .. } | Instr::JumpIfNotLe { .. } => return None,
            _ => {}
        }
        path.push(ip);
        let r = inline_result_rep(callee, ip, &reps, Rep::Tagged, const_globals);
        let k = match *i {
            Instr::LoadUndefined { .. } => Known::Undef,
            Instr::LoadNull { .. } => Known::Null,
            Instr::LoadBool { val, .. } => Known::Bool(val),
            Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. }
                if const_globals.contains_key(&idx) =>
            {
                let val = Value::from_bits(const_globals[&idx]);
                if val.is_undefined() {
                    Known::Undef
                } else if val.is_null() {
                    Known::Null
                } else if val.is_bool() {
                    Known::Bool(val.as_bool())
                } else if val.is_number() {
                    Known::Num
                } else {
                    Known::Unknown
                }
            }
            Instr::Move { src, .. } => known[src as usize],
            Instr::Eq { a, b, .. } | Instr::Ne { a, b, .. } => {
                let eq = matches!(*i, Instr::Eq { .. });
                let nullish = |k: Known| matches!(k, Known::Undef | Known::Null);
                match (known[a as usize], known[b as usize]) {
                    (Known::Num, k) | (k, Known::Num) if nullish(k) => Known::Bool(!eq),
                    (x, y) if nullish(x) && nullish(y) => Known::Bool((x == y) == eq),
                    _ => Known::Unknown,
                }
            }
            _ => match r {
                Some(Rep::I32 | Rep::F64) => Known::Num,
                _ => Known::Unknown,
            },
        };
        if let (Some(r), Some(d)) = (r, dst_of(i)) {
            reps[d as usize] = r;
            known[d as usize] = k;
        }
        ip += 1;
    }
    None
}

/// Find bytecode registers whose sole writer in `proto.code` is a local
/// `MakeClosure`, `MakeArrow`, or `MakeFunc` (excluding `self_fid`, params,
/// `rest_reg`, and `arguments_reg`). Used by `plan_sites` so cold call sites of
/// local helper closures (e.g. UTF-8 branches in `crcUpdate`) are discovered and
/// inlined alongside hot IC-observed sites.
pub(crate) fn local_callable_defs(proto: &FuncProto, self_fid: u32) -> FxHashMap<u16, u32> {
    let nregs = proto.reg_count as usize;
    let mut writes = vec![0u32; nregs];
    let mut cand: FxHashMap<u16, u32> = FxHashMap::default();
    let mut bump = |r: u16| {
        if let Some(c) = writes.get_mut(r as usize) {
            *c = c.saturating_add(1);
        }
    };
    for ins in &proto.code {
        if let Some(r) = dst_of(ins) {
            bump(r);
        }
        if let Instr::IterNext { done_dst, idx, .. } = *ins {
            bump(done_dst);
            bump(idx);
        }
        match *ins {
            Instr::MakeClosure { dst, func_id, .. }
            | Instr::MakeArrow { dst, func_id, .. }
            | Instr::MakeFunc { dst, func_id }
                if func_id != self_fid
                    && dst > proto.param_count
                    && Some(dst) != proto.rest_reg
                    && Some(dst) != proto.arguments_reg =>
            {
                cand.insert(dst, func_id);
            }
            _ => {}
        }
    }
    cand.retain(|&r, _| writes.get(r as usize) == Some(&1));
    cand
}

/// The register `i` leaves its result in, whatever tiers take `i`: for a walk
/// over any bytecode that tracks what registers hold. (`writes_reg` lists only
/// the ops the register tiers model, `dst_of` those Tier O builds.) The ops
/// with more than one result (`IterNext` and the like) name their first.
pub(crate) fn result_reg(i: &Instr) -> Option<u16> {
    super::super::writes_reg(i).or_else(|| dst_of(i)).or(match *i {
        Instr::LoadHole { dst, .. }
        | Instr::LoadGlobalDyn { dst, .. }
        | Instr::LoadGlobalOrUndefinedDyn { dst, .. }
        | Instr::ObjectRestDyn { dst, .. }
        | Instr::MakeClass { dst, .. }
        | Instr::Yield { dst, .. }
        | Instr::Await { dst, .. }
        | Instr::GetIteratorObj { dst, .. }
        | Instr::GetAsyncIterator { dst, .. }
        | Instr::ForAwaitNext { dst, .. }
        | Instr::SuperBase { dst, .. }
        | Instr::SuperMethod { dst, .. }
        | Instr::SuperMethodComputed { dst, .. }
        | Instr::SuperMethodObj { dst, .. }
        | Instr::SuperMethodObjComputed { dst, .. }
        | Instr::SuperMethodSpread { dst, .. }
        | Instr::SuperMethodComputedSpread { dst, .. }
        | Instr::SuperGetComputed { dst, .. }
        | Instr::SuperGetRef { dst, .. }
        | Instr::SuperGetRefComputed { dst, .. }
        | Instr::SuperGetObj { dst, .. }
        | Instr::SuperGetObjComputed { dst, .. }
        | Instr::CallMethodComputedSpread { dst, .. }
        | Instr::NewWeakMap { dst, .. }
        | Instr::NewWeakSet { dst, .. }
        | Instr::NewWeakRef { dst, .. }
        | Instr::NewBox { dst, .. }
        | Instr::NewPromise { dst, .. }
        | Instr::NewError { dst, .. }
        | Instr::NewSpill { dst, .. }
        | Instr::LoadSpill { dst, .. }
        | Instr::LoadUpvalDyn { dst, .. }
        | Instr::ToObject { dst, .. }
        | Instr::MakeSymbol { dst, .. }
        | Instr::BigIntFrom { dst, .. }
        | Instr::ImportCall { dst, .. }
        | Instr::ImportMeta { dst, .. }
        | Instr::DirectEval { dst, .. }
        | Instr::DeleteGlobal { dst, .. }
        | Instr::TemplateGetCached { dst, .. }
        | Instr::DateNew { dst, .. }
        | Instr::DateUTC { dst, .. }
        | Instr::DateParse { dst, .. } => Some(dst),
        _ => None,
    })
}

fn dst_of(i: &Instr) -> Option<u16> {
    match *i {
        Instr::LoadInt { dst, .. }
        | Instr::LoadBool { dst, .. }
        | Instr::LoadNull { dst }
        | Instr::LoadUndefined { dst }
        | Instr::LoadConst { dst, .. }
        | Instr::LoadBigInt { dst, .. }
        | Instr::LoadBigIntBig { dst, .. }
        | Instr::LoadGlobal { dst, .. }
        | Instr::LoadGlobalOrUndefined { dst, .. }
        | Instr::LoadCallee { dst }
        | Instr::LoadNewTarget { dst }
        | Instr::Move { dst, .. }
        | Instr::Add { dst, .. }
        | Instr::Sub { dst, .. }
        | Instr::Mul { dst, .. }
        | Instr::Div { dst, .. }
        | Instr::Lt { dst, .. }
        | Instr::Le { dst, .. }
        | Instr::Gt { dst, .. }
        | Instr::Ge { dst, .. }
        | Instr::Eq { dst, .. }
        | Instr::Ne { dst, .. }
        | Instr::LooseEq { dst, .. }
        | Instr::LooseNe { dst, .. }
        | Instr::IsArray { dst, .. }
        | Instr::InstanceOfDyn { dst, .. }
        | Instr::Bitwise { dst, .. }
        | Instr::BitNot { dst, .. }
        | Instr::AddInt { dst, .. }
        | Instr::Neg { dst, .. }
        | Instr::Not { dst, .. }
        | Instr::TypeOf { dst, .. }
        | Instr::TypeOfIs { dst, .. }
        | Instr::TypeOfSame { dst, .. }
        | Instr::StrConcatChain { dst, .. }
        | Instr::StrAppendInPlace { dst, .. }
        | Instr::ToStr { dst, .. }
        | Instr::ToNum { dst, .. }
        | Instr::GetProp { dst, .. }
        | Instr::Call { dst, .. }
        | Instr::CallMethod { dst, .. }
        | Instr::CallMethodComputed { dst, .. }
        | Instr::CallWithThis { dst, .. }
        | Instr::StaticFn { dst, .. }
        | Instr::GlobalFn { dst, .. }
        | Instr::UpvalGet { dst, .. }
        | Instr::MakeCell { reg: dst }
        | Instr::MakeCellTdz { reg: dst }
        | Instr::MakeCellFnName { reg: dst }
        | Instr::MakeFunc { dst, .. }
        | Instr::MakeClosure { dst, .. }
        | Instr::MakeArrow { dst, .. }
        | Instr::CellGet { dst, .. }
        | Instr::New { dst, .. }
        | Instr::LoadClassValue { dst, .. }
        | Instr::Mod { dst, .. }
        | Instr::MathOp { dst, .. }
        | Instr::GetIndex { dst, .. }
        | Instr::NewArray { dst, .. }
        | Instr::ArrayCtor { dst, .. }
        | Instr::NewObject { dst, .. }
        | Instr::NewPlannedObject { dst, .. }
        | Instr::InitDataProp { obj: dst, .. }
        | Instr::ObjectSpread { target: dst, .. }
        | Instr::ObjectRest { dst, .. }
        | Instr::ArrayAppend { arr: dst, .. }
        | Instr::IterToArray { dst, .. }
        | Instr::FinalizeObject { dst, .. }
        | Instr::FinalizeObjectKeyed { dst, .. }
        | Instr::GetIterator { dst, .. }
        | Instr::IterPrime { dst, .. }
        | Instr::IterNext { value_dst: dst, .. }
        | Instr::IterClose { iter: dst }
        | Instr::IterCloseQuiet { iter: dst }
        | Instr::ObjectKeys { dst, .. }
        | Instr::ObjectValues { dst, .. }
        | Instr::ObjectEntries { dst, .. }
        | Instr::HasProp { dst, .. }
        | Instr::LenOf { dst, .. }
        | Instr::ForInKeys { dst, .. }
        | Instr::ForInLive { dst, .. }
        | Instr::SuperGet { dst, .. }
        | Instr::ThisCheck { src: dst }
        | Instr::SuperCtorFetch { dst, .. }
        | Instr::ToPropKey { dst, .. }
        | Instr::ToConcatKey { dst, .. }
        | Instr::InitDataPropDyn { obj: dst, .. }
        | Instr::ArrayRest { dst, .. }
        | Instr::GetIndexConcat { dst, .. }
        | Instr::NewRegExp { dst, .. }
        | Instr::RegExpLitProbe { dst, .. }
        | Instr::RegExpLitTest { dst, .. }
        | Instr::RegExpMethod { dst, .. }
        | Instr::DeleteProp { dst, .. }
        | Instr::DeleteIndex { dst, .. }
        | Instr::JsonStringify { dst, .. }
        | Instr::JsonParse { dst, .. }
        | Instr::CallWithThisSpread { dst, .. }
        | Instr::MathSpread { dst, .. }
        | Instr::NewMap { dst, .. }
        | Instr::NewSet { dst, .. }
        | Instr::CallMethodSpread { dst, .. }
        | Instr::NewSpread { dst, .. }
        | Instr::CallSpread { dst, .. }
        | Instr::ArrayFrom { dst, .. }
        | Instr::Pow { dst, .. } => Some(dst),
        Instr::SuperCtor { .. } | Instr::SuperCtorSpread { .. } => Some(0),
        _ => None,
    }
}

/// A fixed-width register set.
#[derive(Clone, PartialEq, Eq)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64).max(1)])
    }
    fn clear_all(&mut self) {
        self.0.fill(0);
    }
    fn get(&self, r: usize) -> bool {
        self.0[r / 64] >> (r % 64) & 1 != 0
    }
    fn set(&mut self, r: usize) {
        self.0[r / 64] |= 1 << (r % 64);
    }
    fn clear(&mut self, r: usize) {
        self.0[r / 64] &= !(1 << (r % 64));
    }
    fn union(&mut self, o: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            let n = *a | *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }
    #[inline]
    fn for_each_set(&self, mut f: impl FnMut(usize)) {
        for (wi, &w) in self.0.iter().enumerate() {
            let mut m = w;
            let base = wi * 64;
            while m != 0 {
                let tz = m.trailing_zeros() as usize;
                f(base + tz);
                m &= m - 1;
            }
        }
    }
}

/// Where one op sends control (`translate`).
enum Flow {
    Next,
    Jump(usize),
    /// On a Bool, to positions.
    Branch {
        cond: V,
        t: usize,
        f: usize,
    },
    /// The value returned, in its own representation.
    Ret(V),
    /// The op left the body for the interpreter (`Term::Exit`).
    Exit,
}

/// The function a translation reads its constants and plans from.
struct Fn<'a> {
    p: &'a FuncProto,
    /// True for the top-level function being compiled; false for an inlined callee.
    is_top: bool,
    /// Its function id (the top level's; an inlined callee makes no op that
    /// names it).
    func_id: u64,
    /// `trunc_only_arith_ips`: the adds whose result is observed only
    /// through ToInt32, which wrap.
    trunc: Vec<bool>,
    /// The body has handler ops (`proto_has_handler_ops`): a return may
    /// route through a `finally` (`Op::ReturnFinally`).
    handlers: bool,
    /// Top-level lazy handler plan (`proto_mem::lazy_tries_opt`), None for inlined callees.
    lazy_plan: Option<&'a super::super::proto_mem::LazyPlan>,
    plan: &'a PropShapePlan,
    /// The top level's string constants (`Inputs::const_strs`).
    strs: Option<&'a FxHashMap<u32, u64>>,
    math: Option<&'a MathIntrinsicGuard>,
    /// `math_reads_known`.
    math_reads: FxHashMap<usize, MathFn>,
    /// The top level's deopted sites (`Inputs::generic`) and full `+`s.
    generic: Option<&'a rustc_hash::FxHashSet<u32>>,
    addt: Option<&'a rustc_hash::FxHashSet<usize>>,
    /// `bigint_sites` of the top level.
    big: Option<&'a rustc_hash::FxHashSet<usize>>,
    ushr_i: Option<&'a rustc_hash::FxHashSet<usize>>,
    new_lanes: Option<&'a FxHashMap<usize, &'static super::super::NewLanePlan>>,
    /// `ta_regs` of the top level.
    ta_regs: &'a [u16],
    /// `Jit::ta_site_kinds`.
    ta_kinds: &'a [u8],
    /// `iter_array_kinds`, and 1 for the `GetIterator`s, `IterPrime`s and
    /// `IterClose`s of such loops (none in a callee).
    iter_arrays: &'a [u8],
    /// `Inputs::class_values` and `super_parents` (none in a callee).
    class_values: Option<&'a FxHashMap<u32, (u64, ClassStamp)>>,
    super_parents: Option<&'a FxHashMap<u32, (u32, u64, ClassStamp)>>,
    /// `Inputs::poly` (none in a callee).
    poly: Option<&'a FxHashMap<usize, Vec<(u32, u32)>>>,
    /// The private-name sites' lanes.
    priv_lanes: Option<&'a FxHashMap<usize, super::super::PrivLane>>,
    /// Constant own-data primitive properties on `const_watched_objs`.
    const_props: Option<&'a FxHashMap<usize, (u32, u32, u64)>>,
    /// `super.name` reads found to be a plain method.
    supers: Option<&'a super::super::SuperPlan>,
    /// Constant-key shaped `GetIndex` plans (`ip -> KeyedGetPlan`).
    keyed_get: Option<&'a FxHashMap<usize, super::KeyedGetPlan>>,
    /// Constant-key shaped writable `SetIndex` plans (`ip -> KeyedGetPlan`).
    keyed_set: Option<&'a FxHashMap<usize, super::KeyedGetPlan>>,
    /// Constant-string `HasProp` inline shape IC plans (`ip -> HasPropPlan`).
    has_prop: Option<&'a FxHashMap<usize, super::HasPropPlan>>,
    /// Polymorphic ES5 prototype inherited-data plans (`ip -> ProtoPolyLane`, top-level only).
    proto_data: Option<&'a super::super::ProtoPolyPlan>,
    /// Polymorphic ES5 prototype getter plans for depth-1 inlined callees (`ip -> ProtoPolyLane`).
    proto_getters: Option<&'a super::super::ProtoPolyPlan>,
    /// Zero-arg `new Map()` / `new Set()` sites (`ip -> (ctor_bits, is_set)`).
    new_empty_colls: Option<&'a FxHashMap<usize, (u64, bool)>>,
    /// The constructions to build in line.
    news: &'a FxHashMap<usize, super::NewSite>,
    /// The static members of classes it names.
    statics: &'a FxHashMap<usize, super::super::StaticSite>,
    /// Which level of `Builder::virts`' entry this body constructs, for a
    /// constructor: (the entry, the level).
    ctor: Option<(usize, usize)>,
    /// Native-to-native `SuperCtor` plans (`ip -> &'static SuperCtorPlan`).
    super_ctors: Option<&'a FxHashMap<usize, &'static super::super::SuperCtorPlan>>,
    /// Pure property-append (`AddWay`) `SetProp` sites (top-level only).
    add_sets: Option<&'a rustc_hash::FxHashSet<usize>>,
    /// Global slots routed through pure slow helpers (none in a callee).
    slow_global_loads: Option<&'a rustc_hash::FxHashSet<u32>>,
    /// Nested inlining map for depth-1 callees (`ip -> Site`).
    callee_sites: Option<&'a FxHashMap<usize, Site>>,
    /// Live callable SSA value for an inlined callee (`Op::CalleeUpvalGet` / `Op::CalleeThis`).
    callee_v: Option<V>,
    /// Canonical VM-wide property key IDs for an inlined callee (`Op::InlineMegaGetProp`).
    prop_key_ids: &'a [u32],
    /// All inlinable callee bodies (for depth-2 nested inlining).
    callees: &'a FxHashMap<u32, super::OptCallee<'a>>,
    /// Current inline nesting depth (0 = top-level, 1 = depth-1 callee, 2 = leaf).
    inline_depth: u8,
    // A getter could observe a counter update still buffered in SSA.
    allow_inline_getter: bool,
    /// Tier C arithmetic type feedback (none in a callee).
    arith_fb: Option<&'a [u8]>,
    /// Statically proven plain closure plans (none in a callee).
    plain_closures: Option<&'a FxHashMap<usize, super::super::PlainClosurePlan>>,
    /// Per-ip flag: true when the shaped `GetProp`/`SetProp` at `ip` shares
    /// its receiver & shape with another shaped access in the same block (so
    /// `ShapeVals` CSE pays off; single-use sites emit non-deopting `GetPropShape`/
    /// `SetPropShape` instead). Also marks the intervening class method
    /// read of a split callback, which must be guarded for this reuse.
    multi_prop: &'a [bool],
    /// Helper addresses + compile-time `atoms` snapshot.
    heap: &'a super::super::HeapHelpers,
    atoms: &'a super::super::AtomSet,
    lit_shapes: &'a super::super::LitShapes,
    /// Cross-call / class-read plans & proven non-D3 fids (top-level only).
    cross_plan: Option<&'a super::CrossCallPlan>,
    class_read: Option<&'a super::ClassReadPlan>,
    /// `dv_sites` of the top-level function (none in a callee).
    dv_sites: Option<&'a FxHashMap<usize, u8>>,
    /// `array_fn_sites` of the top-level function (none in a callee).
    array_fn_sites: Option<&'a FxHashSet<u32>>,
    /// The callee that is built, whose own `push` and `pop` sites count
    /// (`ArrayFn::in_callee`).
    array_fn_callee: Option<&'a super::OptCallee<'a>>,
    opt_non_d3: Option<&'a rustc_hash::FxHashSet<u32>>,
    /// Immutable evaluated ES module `const` global values (`gidx -> Value bits`).
    const_globals: &'a FxHashMap<u32, u64>,
    /// Verified `func_id`s for folded `const_globals` holding user functions/closures.
    const_global_fids: &'a FxHashMap<u64, u32>,
    /// Folded `const_props` function `Value` bits rooted in `Vm::jit_const_strings`.
    const_rooted_fns: &'a rustc_hash::FxHashSet<u64>,
    /// `Inputs::const_key_texts` and `keyed_lits` (none in a callee).
    const_key_texts: Option<&'a FxHashMap<u64, Box<str>>>,
    keyed_lits: Option<&'a FxHashMap<usize, Vec<(u32, u64)>>>,
    /// Exact-int32 speculation blame key (`caller_ip | SPEC_I32_BIT`) propagated
    /// into inlined callees (`None` at top level or once `SPEC_I32_BIT` fired).
    i32_spec_blame: Option<u32>,
    /// Exact bytecode liveness before each instruction (top-level only).
    live_before: Option<&'a [Option<Bits>]>,
}

impl Fn<'_> {
    /// Whether the top level's op at `ip` deopted in an earlier body.
    fn generic(&self, ip: usize) -> bool {
        is_generic(self.generic, ip as u32)
    }

    /// The call at `ip` as an `Op::StrHas`: the method, its literal and the
    /// String that is one.
    fn str_has_at(&self, b: &Builder, ip: usize, defs: &[V]) -> Option<(StrFn, StrLit, u64)> {
        if self.is_top && self.generic(ip) {
            return None;
        }
        let (which, lit) = str_lit_call(self.p, ip)?;
        let (Instr::CallMethod { arg_base, .. } | Instr::CallWithThis { arg_base, .. }) = self.p.code[ip] else {
            return None;
        };
        let Op::ConstTagged(bits) = b.insts[defs[arg_base as usize] as usize].op else { return None };
        (!self.is_top || which.ready(&self.heap)).then_some((which, lit, bits))
    }

    /// The method that the top level's `GetProp` at `ip` into `dst` reads for
    /// a call that is an `Op::StrHas`.
    fn str_fn_read(&self, ip: usize, dst: u16, name: impl Into<u32>) -> Option<StrFn> {
        if !self.is_top || self.generic(ip) || self.class_read.is_some_and(|m| m.contains_key(&ip)) {
            return None;
        }
        let text = self.p.string_constants.get(name.into() as usize)?;
        StrFn::by_name(text, 1)?;
        let call = (ip + 1..self.p.code.len().min(ip + 13))
            .find(|&k| {
                matches!(self.p.code[k], Instr::CallWithThis { callee, .. } if callee == dst)
                    || dst_of(&self.p.code[k]).is_none_or(|d| d == dst)
            })?;
        let Instr::CallWithThis { callee, name: called, .. } = self.p.code[call] else { return None };
        if callee != dst || self.p.string_constants.get(called as usize) != Some(text) || self.generic(call) {
            return None;
        }
        str_lit_call(self.p, call).map(|(which, _)| which).filter(|w| w.ready(&self.heap))
    }

    /// The private-name site at `ip`, where its receivers hold the field in
    /// their own maps. A guard of it that failed added a layout to it
    /// (`PRIV_LAYOUT_BIT`).
    fn priv_site(&self, ip: usize) -> Option<&super::super::PrivLane> {
        let all = |g: &rustc_hash::FxHashSet<u32>| g.contains(&ALL_PRIV_LAYOUTS);
        self.priv_lanes?.get(&ip).filter(|l| l.ways > 0 && (!self.is_top || !self.generic.is_some_and(all)))
    }

    /// The static member the op at `ip` names, while no guard of it failed.
    fn static_site(&self, ip: usize) -> Option<&super::super::StaticSite> {
        self.statics.get(&ip).filter(|_| !self.is_top || !self.generic(ip))
    }

    /// [`Self::static_site`] for a read of `obj`: a constant (`new.target` in
    /// a constructor built in line) says itself which class that is.
    fn static_site_of(&self, ip: usize, b: &Builder, obj: V) -> Option<&super::super::StaticSite> {
        let site = self.static_site(ip)?;
        let Op::ConstTagged(bits) = b.insts[obj as usize].op else { return Some(site) };
        std::iter::once(site).chain(&site.others).find(|s| Value::heap(s.class).bits() == bits)
    }

    /// Whether exact-int32 speculation is disabled at `ip`.
    fn i32_spec_off(&self, ip: usize) -> bool {
        is_i32_spec_off(self.generic, ip as u32)
    }

    /// Exact-int32 speculation blame key for arithmetic/comparison at `ip`:
    /// enabled at top-level sites and inside inlined callees unless
    /// `SPEC_I32_BIT` (or Tier C float feedback at top level) has fired.
    fn i32_spec_why(&self, ip: usize) -> Option<u32> {
        if self.is_top {
            (!self.i32_spec_off(ip) && !self.arith_double(ip)).then_some(ip as u32 | SPEC_I32_BIT)
        } else {
            self.i32_spec_blame
        }
    }

    /// Blame key to propagate into an inlined callee at `ip`.
    fn i32_spec_for_inline(&self, ip: usize) -> Option<u32> {
        if self.is_top {
            (!self.i32_spec_off(ip)).then_some(ip as u32 | SPEC_I32_BIT)
        } else {
            self.i32_spec_blame
        }
    }

    /// Whether Tier C's arithmetic feedback saw a double at `ip`.
    fn arith_double(&self, ip: usize) -> bool {
        self.arith_fb
            .and_then(|fb| fb.get(ip).copied())
            .is_some_and(|b| b & super::super::ARITH_FB_DOUBLE != 0)
    }
}

/// The `TA_KINDS` index of each numeric DataView accessor, by its
/// `DV_PROTO_METHODS` entry modulo 10.
const DV_KINDS: [u8; 10] = [0, 1, 3, 4, 5, 6, 7, 8, 9, 10];

/// What the DataView accessor `slot` answers; `spec`: a Uint32 is taken for
/// an i32 behind a guard.
fn dv_result_rep(slot: u8, spec: bool) -> Rep {
    match slot {
        5 if !spec => Rep::F64,
        6 | 7 => Rep::F64,
        0..=5 => Rep::I32,
        _ => Rep::Tagged,
    }
}

/// The sites of `p` compiled as numeric DataView accessors, by the name
/// they call: a call (`view.getUint8(pos)`), or the read and the call of the
/// split form. A site with other feedback (a class's own `getUint8`), or one
/// that deopted, is not among them.
fn dv_sites(p: &FuncProto, inputs: &Inputs, inlined: &FxHashMap<usize, InlinePlan>) -> FxHashMap<usize, u8> {
    let mut m = FxHashMap::default();
    if inputs.heap.dv.proto == 0 || !super::opt_dv_lane_enabled() {
        return m;
    }
    for (ip, ins) in p.code.iter().enumerate() {
        let (name, argc) = match *ins {
            Instr::GetProp { name, .. } => (name, None),
            Instr::CallMethod { name, argc, .. } | Instr::CallWithThis { name, argc, .. } => (name, Some(argc)),
            _ => continue,
        };
        let Some(slot) = p.string_constants.get(name as usize).and_then(|k| crate::vm::typedarray::dataview_proto_slot(k))
        else {
            continue;
        };
        let ok = match slot {
            8 | 9 | 18 | 19 if !super::opt_bigint_enabled() => false,
            0..=9 => argc.is_none_or(|n| (1..=2).contains(&n)),
            10..=19 => argc.is_none_or(|n| (2..=3).contains(&n)),
            _ => false,
        };
        if ok
            && inputs.heap.dv.bits[slot] != 0
            && !is_generic(inputs.generic, ip as u32)
            && !inlined.contains_key(&ip)
            && !inputs.class_read.contains_key(&ip)
            && !inputs.poly_methods.contains_key(&ip)
            && !inputs.poly.contains_key(&ip)
            && !inputs.prop_shape.contains_key(&ip)
            && !inputs.const_props.contains_key(&ip)
            && inputs.cross_plan.get(&ip).is_none_or(|site| site.cross3.is_empty())
        {
            m.insert(ip, slot as u8);
        }
    }
    m
}

/// A question about a Number that `Op::NumIs` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumTest {
    NaN,
    Finite,
    Integer,
    Safe,
}

/// `Number.isNaN(x)` and its kin, and the global `isNaN(x)`, `isFinite(x)`.
struct NumTestCall {
    test: NumTest,
    /// The place of the function in `HeapHelperAddrs::num_test_bits`.
    at: usize,
    /// Of what `x` converts to (the global two), not of `x` itself.
    converts: bool,
    callee: u16,
    arg: u16,
}

fn num_test_call(i: &Instr) -> Option<NumTestCall> {
    use crate::bytecode::{GlobalFn as G, StaticFn as S};
    let (test, at, converts, callee, arg) = match *i {
        Instr::StaticFn { op, callee, arg_base, argc: 1, .. } => {
            let (test, at) = match op {
                S::NumberIsNaN => (NumTest::NaN, 0),
                S::NumberIsFinite => (NumTest::Finite, 1),
                S::NumberIsInteger => (NumTest::Integer, 2),
                S::NumberIsSafeInteger => (NumTest::Safe, 3),
                _ => return None,
            };
            (test, at, false, callee, arg_base)
        }
        Instr::GlobalFn { op: G::IsNaN, callee, arg_base, argc: 1, .. } => (NumTest::NaN, 4, true, callee, arg_base),
        Instr::GlobalFn { op: G::IsFinite, callee, arg_base, argc: 1, .. } => (NumTest::Finite, 5, true, callee, arg_base),
        _ => return None,
    };
    Some(NumTestCall { test, at, converts, callee, arg })
}

/// Whether Tier O does `Boolean(x)` and the calls of [`num_test_call`]: the
/// functions are as they were made.
fn plain_tests_ready(heap: &super::super::HeapHelpers) -> bool {
    heap.boolean_fn_bits != 0
        && (heap.num_test_bits[0] != 0 && math_f1_inline(MathFn::Trunc) || !super::opt_num_tests_enabled())
}

/// What `Op::StrCase` makes of a String: often the String itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StrFold {
    Lower,
    Upper,
    Trim,
}

impl StrFold {
    fn by_name(name: &str) -> Option<Self> {
        match name {
            "toLowerCase" => Some(StrFold::Lower),
            "toUpperCase" => Some(StrFold::Upper),
            "trim" if super::opt_str_has_enabled() => Some(StrFold::Trim),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            StrFold::Lower => "toLowerCase",
            StrFold::Upper => "toUpperCase",
            StrFold::Trim => "trim",
        }
    }
}

/// A function of `String.prototype` that Tier O does in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StrFn {
    StartsWith,
    EndsWith,
}

impl StrFn {
    /// The one that `name`, called with `argc` arguments, is taken for.
    fn by_name(name: &str, argc: u16) -> Option<Self> {
        match (name, argc) {
            ("startsWith", 1 | 2) => Some(StrFn::StartsWith),
            ("endsWith", 1) => Some(StrFn::EndsWith),
            _ => None,
        }
    }

    /// Its bits, and the address of the property that holds them.
    pub(crate) fn facts(self, heap: &super::super::HeapHelpers) -> (u64, u64) {
        let name = match self {
            StrFn::StartsWith => "startsWith",
            StrFn::EndsWith => "endsWith",
        };
        super::super::emit_misc::str_proto_fast_index(name)
            .map_or((0, 0), |k| (heap.str_proto_fast_bits[k], heap.str_proto_slot_ptrs[k]))
    }

    /// Whether `Op::GuardStrFn` can be emitted for it.
    fn ready(self, heap: &super::super::HeapHelpers) -> bool {
        let (bits, slot) = self.facts(heap);
        heap.str_proto_ver != u32::MAX && bits != 0 && slot != 0
    }
}

/// A short ASCII text that compiled code compares with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StrLit {
    bytes: [u8; StrLit::MOST],
    len: u8,
}

impl StrLit {
    const MOST: usize = 16;

    fn new(text: &str) -> Option<Self> {
        let n = text.len();
        if !text.is_ascii() || n == 0 || n > Self::MOST {
            return None;
        }
        let mut bytes = [0; Self::MOST];
        bytes[..n].copy_from_slice(text.as_bytes());
        Some(Self { bytes, len: n as u8 })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

/// The text of constant `idx` of `p`, where it is a string `StrLit` can hold.
fn const_lit(p: &FuncProto, idx: usize) -> Option<StrLit> {
    let c = p.constants.get(idx).filter(|c| c.is_heap())?.heap_index();
    let k = c.checked_sub(crate::vm::STRING_CONST_BIT)?;
    StrLit::new(p.string_constants.get(k as usize)?)
}

/// The call at `ip` of a method Tier O does in place on a String (`StrFn`)
/// with a short literal: which method, and the literal. The literal is loaded
/// in the call's own block, so its register holds a constant there.
fn str_lit_call(p: &FuncProto, ip: usize) -> Option<(StrFn, StrLit)> {
    if !super::opt_str_has_enabled() {
        return None;
    }
    let (name, arg_base, argc) = match *p.code.get(ip)? {
        Instr::CallMethod { name, arg_base, argc, .. } => (name as u32, arg_base, argc),
        Instr::CallWithThis { name, arg_base, argc, .. } => (name as u32, arg_base, argc),
        _ => return None,
    };
    let which = StrFn::by_name(p.string_constants.get(name as usize)?, argc)?;
    // Back over what the other arguments load, to the literal's own load.
    let at = (ip.saturating_sub(12)..ip)
        .rev()
        .map_while(|k| dst_of(&p.code[k]).map(|dst| (k, dst)))
        .find(|&(_, dst)| dst == arg_base)?
        .0;
    let Instr::LoadConst { idx, .. } = p.code[at] else { return None };
    let lit = const_lit(p, idx as usize)?;
    let enters = |(k, i): (usize, &Instr)| flow(i, k).1.is_some_and(|t| t > at && t <= ip);
    (!p.code.iter().enumerate().any(enters)).then_some((which, lit))
}
/// A function of `Array.prototype` that Tier O does in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArrayFn {
    /// With one to three arguments (`Op::ArrPush`).
    Push,
    /// `Op::ArrPop`.
    Pop,
}

impl ArrayFn {
    /// The one that `name`, called with `argc` arguments, is taken for.
    fn by_name(name: &str, argc: u16) -> Option<Self> {
        match (name, argc) {
            ("push", 1..=3) => Some(ArrayFn::Push),
            ("pop", 0) => Some(ArrayFn::Pop),
            _ => None,
        }
    }

    /// Its bits, and the address of the property that holds them.
    pub(crate) fn facts(self, heap: &super::super::HeapHelpers) -> (u64, u64) {
        let (name, bits) = match self {
            ArrayFn::Push => ("push", heap.push_intrinsic_bits),
            ArrayFn::Pop => ("pop", heap.pop_intrinsic_bits),
        };
        let slot = super::super::emit_misc::arr_proto_fast_index(name).map_or(0, |k| heap.arr_proto_slot_ptrs[k]);
        (bits, slot)
    }

    /// Whether `Op::GuardArrayFn` and its op can be emitted for it.
    fn ready(self, heap: &super::super::HeapHelpers) -> bool {
        let (bits, slot) = self.facts(heap);
        super::opt_array_fns_enabled()
            && bits != 0
            && slot != 0
            && heap.arr_proto_ver != u32::MAX
            && crate::heap::array_layout().is_some()
    }

    /// The one the call `i` of a callee to be inlined is taken for, where
    /// nothing else is known of it.
    fn in_callee(callee: &super::OptCallee, ip: usize, i: &Instr) -> Option<Self> {
        let Instr::CallMethod { name, argc, .. } = *i else { return None };
        if !callee.array_fns || callee.sites.contains_key(&ip) {
            return None;
        }
        Self::by_name(callee.proto.string_constants.get(name as usize)?, argc)
    }
}

/// The sites of `p` at which `push` or `pop` is taken for the Arrays', by the
/// name alone, as `dv_sites` does: a call, or the read and the call of the
/// split form.
fn array_fn_sites(p: &FuncProto, inputs: &Inputs, inlined: &FxHashMap<usize, InlinePlan>) -> FxHashSet<u32> {
    let mut m = FxHashSet::default();
    for (ip, ins) in p.code.iter().enumerate() {
        let (name, argc) = match *ins {
            Instr::GetProp { name, .. } => (name, 1),
            Instr::CallMethod { name, argc, .. } | Instr::CallWithThis { name, argc, .. } => (name, argc),
            _ => continue,
        };
        if p.string_constants
            .get(name as usize)
            .and_then(|k| ArrayFn::by_name(k, argc))
            .is_some_and(|k| k.ready(inputs.heap))
            && !is_generic(inputs.generic, ip as u32)
            && !inlined.contains_key(&ip)
            && !inputs.class_read.contains_key(&ip)
            && !inputs.poly_methods.contains_key(&ip)
            && !inputs.poly.contains_key(&ip)
            && !inputs.prop_shape.contains_key(&ip)
            && !inputs.const_props.contains_key(&ip)
            && inputs.cross_plan.get(&ip).is_none_or(|site| {
                site.cross3.is_empty() && site.cross3m.is_none() && !site.class_method && site.proto_read.is_none()
            })
        {
            m.insert(ip as u32);
        }
    }
    m
}

/// Where the callback given to an array method comes from.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CallbackFrom {
    /// Made for the call, of this function.
    Made(u32),
    /// Read from this global, a function of the program's or not.
    Global(u32),
}

/// The array method (`arr_memo_id`) that the call at `ip` of `p` names, and
/// where its callback comes from: the instruction that puts it in place is
/// among the last few before the call. (Reading a global can fail, so
/// `list.map(name)` reads `map` first and is a `CallWithThis`.)
pub(crate) fn callback_at(p: &FuncProto, ip: usize) -> Option<(u8, CallbackFrom)> {
    const FOR_EACH: u8 = 9;
    const BACK: usize = 6;
    let (name, arg_base, argc) = match *p.code.get(ip)? {
        Instr::CallMethod { name, arg_base, argc, .. } => (name, arg_base, argc),
        Instr::CallWithThis { name, arg_base, argc, .. } if name != crate::bytecode::NO_NAME && super::opt_named_callback_enabled() => {
            (name, arg_base, argc)
        }
        _ => return None,
    };
    let memo = crate::vm::arr_callback_memo(p.string_constants.get(name as usize)?, argc)?;
    // A `forEach` that changes nothing is for nothing; any other second
    // argument but `reduce`'s seed is the callback's `this`.
    if memo == FOR_EACH || (argc != 1 && memo != ArrayLoop::REDUCE) {
        return None;
    }
    let from = (ip.saturating_sub(BACK)..ip).rev().find_map(|k| match p.code[k] {
        Instr::MakeFunc { dst, .. } | Instr::MakeClosure { dst, .. } | Instr::MakeArrow { dst, .. } if dst == arg_base => {
            made_at(&p.code, k).map(CallbackFrom::Made)
        }
        Instr::LoadGlobal { dst, idx } if dst == arg_base && super::opt_named_callback_enabled() => Some(CallbackFrom::Global(idx)),
        _ => None,
    })?;
    Some((memo, from))
}

/// The function that the instruction at `ip` makes a closure of.
fn made_at(code: &[Instr], ip: usize) -> Option<u32> {
    match *code.get(ip)? {
        Instr::MakeFunc { func_id, .. } | Instr::MakeClosure { func_id, .. } | Instr::MakeArrow { func_id, .. } => Some(func_id),
        _ => None,
    }
}

/// Whether `i` only puts a value in a register.
fn loads_only(i: &Instr) -> bool {
    matches!(
        i,
        Instr::LoadInt { .. }
            | Instr::LoadConst { .. }
            | Instr::LoadBool { .. }
            | Instr::LoadNull { .. }
            | Instr::LoadUndefined { .. }
            | Instr::Move { .. }
    )
}

/// Whether `callee` computes with its parameter `r` as with an int32, and
/// has not been seen to join it to a string.
fn int_param(callee: &super::OptCallee, r: u16) -> bool {
    #[cfg(not(feature = "safe-sandbox"))]
    let joined = |ip: usize| callee.addt.contains(&ip);
    #[cfg(feature = "safe-sandbox")]
    let joined = |_: usize| false;
    let mut int = false;
    for (ip, i) in callee.proto.code.iter().enumerate() {
        let (a, b) = match *i {
            Instr::Add { a, b, .. }
            | Instr::Sub { a, b, .. }
            | Instr::Mod { a, b, .. }
            | Instr::Lt { a, b, .. }
            | Instr::Le { a, b, .. }
            | Instr::Gt { a, b, .. }
            | Instr::Ge { a, b, .. }
            | Instr::Bitwise { a, b, .. }
            | Instr::JumpIfNotLt { a, b, .. }
            | Instr::JumpIfNotLe { a, b, .. } => (a, b),
            Instr::AddInt { a, .. } => (a, a),
            _ => continue,
        };
        if a == r || b == r {
            if joined(ip) {
                return false;
            }
            int = true;
        }
    }
    int
}

/// What an inlined `callee` given `args` returns.
fn callback_rep(
    callee: &super::OptCallee,
    args: &[Rep],
    callees: &FxHashMap<u32, super::OptCallee>,
    const_globals: &FxHashMap<u32, u64>,
) -> Rep {
    let c = callee.proto;
    let mut reps = vec![Rep::Tagged; c.reg_count as usize];
    for (k, &rep) in args.iter().take(c.param_count as usize).enumerate() {
        reps[1 + k] = rep;
    }
    inline_sim(callee, reps.clone(), args.len(), const_globals)
        .map(|(rep, _)| rep)
        .or_else(|| inline_cfg_ret_rep(callee, reps, callees, const_globals, 0))
        .unwrap_or(Rep::Tagged)
}

/// A call of an array method whose callback runs in line.
struct CallbackSite<'a> {
    callee: &'a super::OptCallee<'a>,
    fid: u32,
    memo: u8,
    /// The calling function's code, and where in it the call is.
    code: &'a [Instr],
    ip: usize,
    const_globals: &'a FxHashMap<u32, u64>,
    /// What of the callback is left to the call.
    cold: Option<&'a PartialPlan>,
    /// The method, where it was read before the arguments.
    method: Option<V>,
}

/// What a loop with the callback in it does with each result.
#[derive(Clone, Copy, PartialEq)]
enum ArrayLoop {
    Map,
    Filter,
    Reduce,
    /// Ends at the first element the callback answers `stop` for.
    Until { stop: bool, answer: ArrayAnswer },
}

/// What a search answers with, at the element it ends at and past the last.
#[derive(Clone, Copy, PartialEq)]
enum ArrayAnswer {
    True,
    False,
    Element,
    Index,
}

impl ArrayLoop {
    const REDUCE: u8 = 11;

    fn of(memo: u8) -> Option<Self> {
        use ArrayAnswer as A;
        Some(match memo {
            8 => ArrayLoop::Map,
            10 => ArrayLoop::Filter,
            Self::REDUCE => ArrayLoop::Reduce,
            12 => ArrayLoop::Until { stop: true, answer: A::True },
            13 => ArrayLoop::Until { stop: false, answer: A::False },
            14 => ArrayLoop::Until { stop: true, answer: A::Element },
            15 => ArrayLoop::Until { stop: true, answer: A::Index },
            _ => return None,
        })
    }
}

/// Whether `callee`, which can be inlined (`inlinable_ops`), writes nothing
/// that outlives it: that lets one write through, as the last thing done.
///
/// What is left of one inlined in part (`partial_inline_cold`, with no write
/// let through) needs no such question.
fn changes_nothing(callee: &super::OptCallee) -> bool {
    callee.proto.code.iter().enumerate().all(|(ip, i)| {
        !matches!(i, Instr::UpvalSet { .. } | Instr::SetProp { .. }) && ArrayFn::in_callee(callee, ip, i).is_none()
    })
}

/// Whether every `ArrayFn` may be done in place.
pub(crate) fn array_fns_ready(heap: &super::super::HeapHelpers) -> bool {
    ArrayFn::Push.ready(heap) && ArrayFn::Pop.ready(heap)
}

/// Whether Tier O builds a body of `p`'s kind and size at all.
fn body_ok(p: &FuncProto) -> bool {
    let (n, nregs) = (p.code.len(), p.reg_count as usize);
    let rest_ok = p.rest_reg.is_none()
        || super::super::proto_mem::proto_rest_apply_only(p)
        || (p.rest_reg == Some(p.param_count.saturating_add(1)) && super::super::rest_array_entry_enabled());
    !(n == 0
        || n > MAX_OPS
        || nregs > MAX_REGS
        || p.is_generator
        || p.is_async
        || !rest_ok
        || (p.arguments_reg.is_some() && !(p.args_count_only && super::super::args_count_entry_enabled()))
        || !p.eval_sites.is_empty()
        || (p.param_count as usize) >= nregs.max(1))
}

/// Whether Tier O builds the loop `o` of `p` at all. Its function's size
/// matters for the analyses only.
fn osr_ok(p: &FuncProto, o: &OsrEntry) -> bool {
    let (head, end) = (o.head as usize, o.end as usize);
    head <= end && end < p.code.len() && end - head < MAX_OPS && osr_fn_ok(p)
}

/// `osr_ok`'s questions of the function.
pub(crate) fn osr_fn_ok(p: &FuncProto) -> bool {
    p.code.len() <= 8 * MAX_OPS
        && (p.reg_count as usize) <= MAX_REGS
        && !p.is_generator
        && !p.is_async
        && p.rest_reg.is_none()
        && p.arguments_reg.is_none()
        && p.eval_sites.is_empty()
}

/// Whether Tier O admits every op of `p` without plans (which only widen
/// it): a Tier C body counts its entries toward Tier O only then
/// (`Jit::opt_tier_up`); one Tier O would decline is left be.
pub(crate) fn admits(p: &FuncProto, const_strs: &FxHashMap<u32, u64>, math: Option<&MathIntrinsicGuard>) -> bool {
    if !body_ok(p) {
        return false;
    }
    let reads = math_reads_known(&p.code, math);
    let cell_regs = collect_cell_regs(p);
    let (plan, sites, empty_poly, empty_const) = (
        PropShapePlan::default(),
        FxHashMap::default(),
        FxHashMap::default(),
        FxHashMap::default(),
    );
    let admit = Admit {
        lits: false,
        p,
        array_fns: false,
        plan: &plan,
        top: Some(&sites),
        strs: const_strs,
        poly: &empty_poly,
        const_props: &empty_const,
        supers: None,
        callee_sites: None,
        callee_has_obj: false,
        math,
        math_reads: &reads,
        cell_regs: &cell_regs,
        has_bool_fn: false,
        has_str_from_char: false,
        plain_closures: None,
        news: None,
        statics: None,
        priv_lanes: None,
    };
    let nregs = p.reg_count as usize;
    p.code.iter().enumerate().all(|(ip, i)| {
        uses_def(i, ip, &admit).is_some_and(|(u, d)| u.iter().chain(d.iter()).all(|&r| (r as usize) < nregs))
    })
}

/// A split method call whose argument can share a guard with an earlier
/// field read or with the method receiver. Stay within one basic block.
fn field_callback(code: &[Instr], ip: usize, inputs: &Inputs, seen: &[(u16, u32, usize)]) -> bool {
    let [
        Instr::GetProp { obj, dst, .. },
        Instr::GetProp { obj: owner, dst: arg, .. },
        Instr::CallWithThis { callee, this_v, arg_base, argc: 1, .. },
        ..
    ] = code else {
        return false;
    };
    let Some(&(shape, _)) = inputs.prop_shape.get(&(ip + 1)) else {
        return false;
    };
    callee == dst && this_v == obj && arg_base == arg
        && owner != dst && arg != dst && arg != obj && obj != dst
        && !is_generic(inputs.generic, ip as u32)
        && !is_generic(inputs.generic, (ip + 1) as u32)
        && !inputs.poly.contains_key(&(ip + 1))
        && (owner == obj || seen.iter().any(|&(r, sh, _)| r == *owner && sh == shape))
}

/// Whether the method the `GetProp` at `ip` reads (`code` starts there) is
/// only for a call in this block that is built in line.
fn inlined_method_read(code: &[Instr], ip: usize, inputs: &Inputs) -> bool {
    let Some(&Instr::GetProp { obj, dst, .. }) = code.first() else { return false };
    if !callee_literals_enabled() || is_generic(inputs.generic, ip as u32) {
        return false;
    }
    let call = code.iter().take(16).position(|i| {
        matches!(*i, Instr::CallWithThis { callee, this_v, .. } if callee == dst && this_v == obj)
    });
    call.is_some_and(|k| inputs.sites.contains_key(&(ip + k)) && !is_generic(inputs.generic, (ip + k) as u32))
}

/// The IR of `proto`, or `None` when Tier O does not admit it.
#[cold]
pub(crate) fn build(p: &FuncProto, func_id: u32, inputs: &Inputs) -> Option<Func> {
    // A partially inlined callee is new ground for the builder: should a
    // body with one decline, it is built again as it was before them.
    // So is a construction in line: one that cannot be built is turned off
    // (`NewSite::off`), and after a few, all of them.
    let turned_off = || {
        let all = inputs.news.values().chain(inputs.callees.values().flat_map(|c| c.news.values()));
        all.filter(|n| n.off.get()).count()
    };
    let mut off = turned_off();
    let mut tries = 0;
    loop {
        let partial_used = std::cell::Cell::new(false);
        let news = tries < 4;
        let built = build_with(p, func_id, inputs, Some(&partial_used), news);
        if built.is_some() {
            return built;
        }
        let now = turned_off();
        if now == off {
            return if partial_used.get() { build_with(p, func_id, inputs, None, news) } else { None };
        }
        off = now;
        tries += 1;
        if tries == 4 {
            let all = inputs.news.values().chain(inputs.callees.values().flat_map(|c| c.news.values()));
            all.for_each(|n| n.off.set(true));
            off = turned_off();
        }
    }
}

/// [`build`], making partial inline plans when `partial` is given (set when
/// one was made).
fn build_with(
    p: &FuncProto,
    func_id: u32,
    inputs: &Inputs,
    partial: Option<&std::cell::Cell<bool>>,
    news: bool,
) -> Option<Func> {
    let code = &p.code;
    let n = code.len();
    let nregs = p.reg_count as usize;
    let osr = inputs.osr;
    if !osr.map_or_else(|| body_ok(p), |o| osr_ok(p, o)) {
        return None;
    }
    let entry_ip = osr.map_or(0, |o| o.head as usize);
    // The positions of the loop, or of the function.
    let span = osr.map_or(0..n, |o| o.head as usize..o.end as usize + 1);
    let math = inputs.math.as_ref();
    let top_reads = math_reads_known(code, math);
    let cell_regs = collect_cell_regs(p);
    let has_bool_fn = plain_tests_ready(&inputs.heap);
    let has_str_from_char = super::opt_str_from_char_enabled()
        && inputs.heap.str_from_code_point_bits != 0
        && inputs.heap.str_from_char_code_bits != 0;
    let admit = Admit {
        lits: false,
        p,
        array_fns: false,
        plan: inputs.prop_shape,
        top: Some(inputs.sites),
        strs: inputs.const_strs,
        poly: inputs.poly,
        const_props: inputs.const_props,
        supers: None,
        callee_sites: None,
        callee_has_obj: false,
        math,
        math_reads: &top_reads,
        cell_regs: &cell_regs,
        has_bool_fn,
        has_str_from_char,
        plain_closures: None,
        news: None,
        statics: None,
        priv_lanes: None,
    };
    let mut ud = Vec::with_capacity(n);
    // The ops of a loop's function this tier does not build: the loop leaves
    // before them. What they read still counts as live there.
    let mut unbuilt = vec![false; if osr.is_some() { n } else { 0 }];
    for (ip, i) in code.iter().enumerate() {
        let Some((uses, def)) = uses_def(i, ip, &admit) else {
            if osr.is_some() {
                unbuilt[ip] = true;
                let mut uses = super::super::instr_uses(i);
                uses.extend_from_slice(&cell_regs);
                uses.retain(|&r| (r as usize) < nregs);
                ud.push((uses, None));
                continue;
            }
            if crate::jitlog_enabled() {
                eprintln!("[jit] Tier O fn{func_id} declines at ip {ip}: {i:?}");
            }
            return None;
        };
        if uses.iter().chain(def.iter()).any(|&r| r as usize >= nregs) {
            return None;
        }
        ud.push((uses, def));
    }
    // Every path ends at a return.
    if osr.is_none() && !matches!(code[n - 1], Instr::Return { .. } | Instr::ReturnUndefined) {
        return None;
    }
    for (ip, i) in code.iter().enumerate() {
        let (_, t) = flow(i, ip);
        if t.is_some_and(|t| t >= n) {
            return None;
        }
    }
    // The call sites inlined: deterministic ip order with a total inline budget
    // so representation dataflow and SSA translation always agree.
    let mut site_ips: Vec<(usize, Site)> =
        inputs.sites.iter().filter(|(ip, _)| span.contains(ip)).map(|(&ip, &s)| (ip, s)).collect();
    // `x.apply(self, rest)` is called, never inlined: `rest` may still be the
    // token, and only the call's lane makes it the Array a method of the
    // program's own must see.
    if let Some(rreg) = p.rest_reg.filter(|_| super::super::proto_mem::proto_rest_apply_only(p)) {
        site_ips.retain(|&(ip, _)| !super::super::proto_mem::rest_apply_site(code, ip, rreg));
    }
    site_ips.sort_unstable_by_key(|&(ip, _)| ip);
    let mut inline_at: FxHashMap<usize, InlinePlan> = FxHashMap::default();
    let mut inline_budget: usize = 0;
    const MAX_INLINE_BUDGET: usize = 384;
    let mut inline_stack = vec![func_id];
    // The sites whose callee is inlined in part: its cold blocks.
    let mut partial_at: FxHashMap<usize, PartialPlan> = FxHashMap::default();
    let all_generic = inputs.generic.is_some_and(|g| g.contains(&ALL_SITES));
    // Avoid demoting pure acyclic D3 callers to `no-d3(StoreSlot(pre-deopt))`
    // by admitting terminal-`SetProp` partial inlines only at caller tail sites
    // or in callers that already carry loops/mutations/non-D3 features (Step 39B).
    let caller_allows_mid_set = p.param_count > 3
        || p.rest_reg.is_some()
        || p.arguments_reg.is_some()
        || p.is_generator
        || p.is_async
        || code.iter().enumerate().any(|(cip, ins)| {
            let (_, tgt) = flow(ins, cip);
            tgt.is_some_and(|t| t <= cip)
                || matches!(
                    ins,
                    Instr::SetProp { .. }
                        | Instr::SetIndex { .. }
                        | Instr::MakeClosure { .. }
                        | Instr::MakeArrow { .. }
                )
        });
    let allow_tset = |cip: usize| -> bool {
        if caller_allows_mid_set {
            return true;
        }
        let mut k = cip + 1;
        while let Some(ins) = code.get(k) {
            match *ins {
                Instr::LoadInt { .. }
                | Instr::LoadBool { .. }
                | Instr::LoadNull { .. }
                | Instr::LoadUndefined { .. } => k += 1,
                Instr::Jump { target } => {
                    return matches!(code.get(target as usize), Some(Instr::ReturnUndefined));
                }
                Instr::ReturnUndefined => return true,
                Instr::Return { src } => return ud[cip].1 == Some(src),
                _ => return false,
            }
        }
        false
    };
    // The constructions built in line, from the same budget.
    let mut new_at = rustc_hash::FxHashSet::default();
    if news && !all_generic {
        let mut sites: Vec<(usize, &super::NewSite)> =
            inputs.news.iter().filter(|(ip, _)| span.contains(ip)).map(|(&ip, n)| (ip, n)).collect();
        sites.sort_unstable_by_key(|&(ip, _)| ip);
        for (ip, n) in sites {
            if n.off.get() || is_generic(inputs.generic, ip as u32) {
                continue;
            }
            let cost = new_ops(n.plan, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack);
            if let Some(cost) = cost.filter(|c| inline_budget + c <= MAX_INLINE_BUDGET) {
                inline_budget += cost;
                new_at.insert(ip);
            }
        }
    }
    if super::opt_callback_inline_enabled() && !all_generic {
        for ip in span.clone() {
            let Some(&(memo, fid)) = inputs.callbacks.get(&ip).filter(|_| !is_generic(inputs.generic, ip as u32)) else {
                continue;
            };
            let Some(callee) = inputs.callees.get(&fid) else {
                continue;
            };
            let room = MAX_INLINE_BUDGET - inline_budget;
            let whole = inlinable_ops(callee, fid, false, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack);
            if let Some(cost) = whole.filter(|&c| c <= room && changes_nothing(callee)) {
                inline_budget += cost;
                inline_at.insert(ip, InlinePlan::Callback { callee, fid, memo });
            } else if let (Some(used), true) = (partial, whole.is_none() && super::opt_named_callback_enabled()) {
                // An element the rest of it is needed for makes the call.
                let part = partial_inline_cold(callee, fid, false, false, false, math, has_bool_fn, has_str_from_char, inputs.callees, &mut inline_stack);
                if let Some((cost, cold)) = part.filter(|&(c, _)| c <= room) {
                    inline_budget += cost;
                    inline_at.insert(ip, InlinePlan::Callback { callee, fid, memo });
                    partial_at.insert(ip, cold);
                    used.set(true);
                }
            }
        }
    }
    for (ip, site) in site_ips {
        let deopted = is_generic(inputs.generic, ip as u32);
        let deopted_fid = inputs
            .generic
            .is_some_and(|g| g.contains(&(ip as u32 | GUARD_FID_BIT)));
        let mut site = site;
        if matches!(site, Site::ClassArms { .. }) {
            let is_getter = matches!(code.get(ip), Some(Instr::GetProp { .. }));
            let is_setter = matches!(code.get(ip), Some(Instr::SetProp { .. }));
            if deopted || all_generic || !(is_getter || is_setter || matches!(code.get(ip), Some(Instr::CallMethod { .. }))) {
                continue;
            }
            let mut arms = Vec::new();
            for lane in inputs.class_arms.get(&ip).into_iter().flatten().take(MAX_POLY_INLINE_ARMS) {
                let Some(callee) = inputs.callees.get(&lane.fid) else {
                    continue;
                };
                let cost = if is_setter {
                    setter_ops(callee, lane.fid, lane.ways[0].0, math, inputs.callees, &mut inline_stack)
                } else {
                    inlinable_ops(callee, lane.fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack)
                };
                if let Some(cost) = cost {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        arms.push((callee, lane));
                    }
                }
            }
            if arms.len() >= 2 || (is_setter && !arms.is_empty()) {
                inline_at.insert(ip, InlinePlan::ClassArms { arms, is_getter });
                continue;
            }
            if is_setter {
                continue;
            }
            // At most one function fits: the one most receivers find, alone.
            let known = if is_getter { inputs.poly_getters } else { inputs.poly_methods };
            let Some(lane) = known.get(&ip) else {
                continue;
            };
            let (epoch, fid, value) = (lane.epoch, lane.fid, lane.value);
            site = if is_getter {
                Site::ClassGetterPoly { epoch, fid, value }
            } else {
                Site::ClassMethodPoly { epoch, fid, value }
            };
        }
        match site {
            Site::ClassArms { .. } => unreachable!("planned above"),
            Site::Call { fid } => {
                if !matches!(code.get(ip), Some(Instr::Call { .. } | Instr::CallWithThis { .. })) {
                    continue;
                }
                if deopted || all_generic {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, false, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        if deopted_fid {
                            // Previously deopted on an alternate callee: re-inline as a
                            // non-deopting 1-arm `IsFid` + `CallOut` fallback.
                            inline_at.insert(ip, InlinePlan::Poly(vec![(callee, fid)]));
                        } else {
                            inline_at.insert(ip, InlinePlan::Single(callee, site));
                        }
                    }
                } else if let (Some(used), false) = (partial, deopted_fid) {
                    if let Some((cost, cold)) =
                        partial_inline_cold(callee, fid, false, allow_tset(ip), false, math, has_bool_fn, has_str_from_char, inputs.callees, &mut inline_stack)
                    {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            inline_at.insert(ip, InlinePlan::Poly(vec![(callee, fid)]));
                            partial_at.insert(ip, cold);
                            used.set(true);
                        }
                    }
                }
            }
            Site::PolyCall { fids, len } => {
                if !matches!(code.get(ip), Some(Instr::Call { .. } | Instr::CallWithThis { .. })) {
                    continue;
                }
                // `PolyCall` never deopts on unseen callees, so only disable if an
                // internal guard inside one of its inlined arms deopted (`deopted`)
                // or `ALL_SITES` is triggered.
                if deopted || all_generic {
                    continue;
                }
                let mut arms: Vec<(&super::OptCallee, u32)> = Vec::new();
                for &fid in &fids[..usize::from(len)] {
                    let Some(callee) = inputs.callees.get(&fid) else {
                        continue;
                    };
                    if let Some(cost) =
                        inlinable_ops(callee, fid, false, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack)
                    {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            arms.push((callee, fid));
                        }
                    }
                }
                if !arms.is_empty() {
                    inline_at.insert(ip, InlinePlan::Poly(arms));
                }
            }
            Site::Method { fid, .. } => {
                if deopted || !matches!(code.get(ip), Some(Instr::CallMethod { .. })) {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        inline_at.insert(ip, InlinePlan::Single(callee, site));
                    }
                }
            }
            Site::ClassMethod {
                recv_shape,
                class,
                ver,
                epoch,
                fid,
                value,
            } => {
                if deopted || all_generic || !matches!(code.get(ip), Some(Instr::CallMethod { .. })) {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        if deopted_fid {
                            inline_at.insert(
                                ip,
                                InlinePlan::ClassPoly {
                                    callee,
                                    fid,
                                    value,
                                    epoch,
                                    ways: vec![(recv_shape, class, ver)],
                                    is_getter: false,
                                },
                            );
                        } else {
                            inline_at.insert(ip, InlinePlan::Single(callee, site));
                        }
                    }
                } else if let Some(used) = partial {
                    let plan = partial_inline_cold(
                        callee, fid, true, allow_tset(ip), false, math, has_bool_fn, has_str_from_char,
                        inputs.callees, &mut inline_stack,
                    );
                    #[cfg(not(feature = "safe-sandbox"))]
                    let plan = plan.or_else(|| {
                        if allow_tset(ip) && super::opt_counter_candidate(callee.proto)
                            && crate::vm::opt_partial_inline_setprop_enabled()
                        {
                            counter_path(callee, recv_shape, None, inputs, func_id)
                        } else {
                            None
                        }
                    });
                    #[cfg(not(feature = "safe-sandbox"))]
                    let plan = plan.or_else(|| {
                        if allow_tset(ip) && crate::vm::opt_partial_inline_setprop_enabled() {
                            record_store_path(callee, recv_shape)
                        } else {
                            None
                        }
                    });
                    let plan = plan.or_else(|| {
                        if !allow_tset(ip) || super::opt_dispatch_site(callee.proto).is_none() {
                            return None;
                        }
                        dispatch_path(callee, recv_shape, inputs, func_id, has_bool_fn, has_str_from_char)
                    });
                    if let Some((cost, cold)) = plan {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            inline_at.insert(
                                ip,
                                InlinePlan::ClassPoly {
                                    callee,
                                    fid,
                                    value,
                                    epoch,
                                    ways: vec![(recv_shape, class, ver)],
                                    is_getter: false,
                                },
                            );
                            partial_at.insert(ip, cold);
                            used.set(true);
                        }
                    }
                }
            }
            Site::ClassMethodPoly { epoch, fid, value } => {
                if deopted || all_generic || !matches!(code.get(ip), Some(Instr::CallMethod { .. })) {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                let Some(lane) = inputs.poly_methods.get(&ip) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        inline_at.insert(
                            ip,
                            InlinePlan::ClassPoly {
                                callee,
                                fid,
                                value,
                                epoch,
                                ways: lane.ways.clone(),
                                is_getter: false,
                            },
                        );
                    }
                } else if let Some(used) = partial {
                    if let Some((cost, cold)) =
                        partial_inline_cold(callee, fid, true, allow_tset(ip), false, math, has_bool_fn, has_str_from_char, inputs.callees, &mut inline_stack)
                    {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            inline_at.insert(
                                ip,
                                InlinePlan::ClassPoly {
                                    callee,
                                    fid,
                                    value,
                                    epoch,
                                    ways: lane.ways.clone(),
                                    is_getter: false,
                                },
                            );
                            partial_at.insert(ip, cold);
                            used.set(true);
                        }
                    }
                }
            }
            Site::ClassGetter {
                recv_shape,
                class,
                ver,
                epoch,
                fid,
                value,
            } => {
                if deopted || all_generic || !matches!(code.get(ip), Some(Instr::GetProp { .. })) {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        if deopted_fid {
                            inline_at.insert(
                                ip,
                                InlinePlan::ClassPoly {
                                    callee,
                                    fid,
                                    value,
                                    epoch,
                                    ways: vec![(recv_shape, class, ver)],
                                    is_getter: true,
                                },
                            );
                        } else {
                            inline_at.insert(ip, InlinePlan::Single(callee, site));
                        }
                    }
                } else if let Some(used) = partial.filter(|_| predicate_getter(callee)) {
                    if let Some((cost, cold)) = partial_inline_cold(
                        callee, fid, true, false, true, math, has_bool_fn, has_str_from_char,
                        inputs.callees, &mut inline_stack,
                    ) {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            inline_at.insert(ip, InlinePlan::ClassPoly {
                                callee, fid, value, epoch,
                                ways: vec![(recv_shape, class, ver)],
                                is_getter: true,
                            });
                            partial_at.insert(ip, cold);
                            used.set(true);
                        }
                    }
                }
            }
            Site::ClassGetterPoly { epoch, fid, value } => {
                if deopted || all_generic || !matches!(code.get(ip), Some(Instr::GetProp { .. })) {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                let Some(lane) = inputs.poly_getters.get(&ip) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        inline_at.insert(
                            ip,
                            InlinePlan::ClassPoly {
                                callee,
                                fid,
                                value,
                                epoch,
                                ways: lane.ways.clone(),
                                is_getter: true,
                            },
                        );
                    }
                }
            }
            Site::ProtoGetterPoly { fid, .. } => {
                if deopted || all_generic || !matches!(code.get(ip), Some(Instr::GetProp { .. })) {
                    continue;
                }
                let Some(outer_callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                let Some(outer_lane) = inputs.proto_getters.get(&ip) else {
                    continue;
                };
                let (lane, callee, target_fid) =
                    unwrap_proto_getter(outer_lane, outer_callee, fid, inputs.callees);
                if let Some(cost) = inlinable_ops(callee, target_fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        inline_at.insert(
                            ip,
                            InlinePlan::ProtoPoly {
                                callee,
                                lane,
                                is_getter: true,
                            },
                        );
                    }
                } else if let Some(used) = partial {
                    if let Some((cost, cold)) = partial_inline_cold(
                        callee, target_fid, true, false, true, math, has_bool_fn, has_str_from_char,
                        inputs.callees, &mut inline_stack,
                    ) {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            inline_at.insert(
                                ip,
                                InlinePlan::ProtoPoly {
                                    callee,
                                    lane,
                                    is_getter: true,
                                },
                            );
                            partial_at.insert(ip, cold);
                            used.set(true);
                        }
                    }
                }
            }
            Site::ProtoMethodPoly { fid, .. } => {
                if deopted || all_generic || !matches!(code.get(ip), Some(Instr::CallMethod { .. })) {
                    continue;
                }
                let Some(callee) = inputs.callees.get(&fid) else {
                    continue;
                };
                let Some(lane) = inputs.proto_methods.get(&ip) else {
                    continue;
                };
                if let Some(cost) = inlinable_ops(callee, fid, true, true, math, has_bool_fn, has_str_from_char, inputs.callees, 0, &mut inline_stack) {
                    if inline_budget + cost <= MAX_INLINE_BUDGET {
                        inline_budget += cost;
                        inline_at.insert(
                            ip,
                            InlinePlan::ProtoPoly {
                                callee,
                                lane: lane.clone(),
                                is_getter: false,
                            },
                        );
                    }
                } else if let Some(used) = partial {
                    if let Some((cost, cold)) = partial_inline_cold(
                        callee, fid, true, allow_tset(ip), false, math, has_bool_fn, has_str_from_char,
                        inputs.callees, &mut inline_stack,
                    ) {
                        if inline_budget + cost <= MAX_INLINE_BUDGET {
                            inline_budget += cost;
                            inline_at.insert(
                                ip,
                                InlinePlan::ProtoPoly {
                                    callee,
                                    lane: lane.clone(),
                                    is_getter: false,
                                },
                            );
                            partial_at.insert(ip, cold);
                            used.set(true);
                        }
                    }
                }
            }
        }
    }

    let generic = |ip: usize| is_generic(inputs.generic, ip as u32);
    let rpoints = resume_points(code);
    // Helper: build basic blocks, RPO order, predecessors, and liveness given
    // any active enum-switch jump tables (`switches`).
    #[allow(clippy::type_complexity)]
    let build_cfg = |switches: &FxHashMap<usize, &super::super::EnumSwitchPlan>,
                     ud_cur: &[(Vec<u16>, Option<u16>)]|
     -> (
        Vec<bool>,
        Vec<usize>,
        Vec<Vec<usize>>,
        Vec<usize>,
        Vec<usize>,
        Vec<Vec<usize>>,
        Vec<Bits>,
        Vec<Option<Bits>>,
        Vec<bool>,
    ) {
        let mut leader = vec![false; n];
        leader[0] = true;
        leader[entry_ip] = true;
        for (ip, i) in code.iter().enumerate() {
            if let Some(&plan) = switches.get(&ip) {
                let end_ip = ip + 4 * plan.n_cases;
                if end_ip < n {
                    leader[end_ip] = true;
                }
                for &tgt in plan.targets.iter().flatten() {
                    leader[tgt as usize] = true;
                }
                if ip + 1 < n {
                    leader[ip + 1] = true;
                }
                continue;
            }
            let (ft, t) = flow(i, ip);
            if let Some(t) = t {
                leader[t] = true;
                if ip + 1 < n {
                    leader[ip + 1] = true;
                }
            }
            if ft.is_none() && ip + 1 < n {
                leader[ip + 1] = true;
            }
        }
        for &t in &rpoints {
            leader[t] = true;
        }
        let starts: Vec<usize> = (0..n).filter(|&ip| leader[ip]).collect();
        let nb = starts.len();
        let block_of_ip = |ip: usize| starts.partition_point(|&s| s <= ip) - 1;
        let end_of = |b: usize| if b + 1 < nb { starts[b + 1] } else { n };
        let all_succs: Vec<Vec<usize>> = (0..nb)
            .map(|b| {
                let last = end_of(b) - 1;
                if let Some(&plan) = switches.get(&last) {
                    let mut s = Vec::with_capacity(plan.targets.len() + 1);
                    s.push(block_of_ip(last + 4 * plan.n_cases));
                    for &tgt in plan.targets.iter().flatten() {
                        let tb = block_of_ip(tgt as usize);
                        if !s.contains(&tb) {
                            s.push(tb);
                        }
                    }
                    return s;
                }
                let (ft, t) = flow(&code[last], last);
                let mut s = Vec::new();
                if let Some(f) = ft {
                    if f < n {
                        s.push(block_of_ip(f));
                    }
                }
                if let Some(t) = t {
                    let tb = block_of_ip(t);
                    if !s.contains(&tb) {
                        s.push(tb);
                    }
                }
                s
            })
            .collect();
        // A loop's body is the blocks that can come back to its head; any
        // other block one of them reaches is where it leaves.
        let entry = block_of_ip(entry_ip);
        let mut leaves = vec![false; nb];
        let bsuccs: Vec<Vec<usize>> = if osr.is_some() {
            let built = |b: usize| {
                span.contains(&starts[b]) && !(starts[b]..end_of(b)).any(|ip| unbuilt[ip])
            };
            let mut back = vec![false; nb];
            let mut grew = true;
            while grew {
                grew = false;
                for b in (0..nb).rev() {
                    if !back[b] && built(b) && all_succs[b].iter().any(|&s| s == entry || back[s]) {
                        back[b] = true;
                        grew = true;
                    }
                }
            }
            (0..nb)
                .map(|b| {
                    leaves[b] = !back[b];
                    if back[b] { all_succs[b].clone() } else { Vec::new() }
                })
                .collect()
        } else {
            all_succs.clone()
        };
        let mut order = Vec::new();
        let mut seen = vec![false; nb];
        let mut stack: Vec<(usize, usize)> = vec![(entry, 0)];
        seen[entry] = true;
        while let Some(&mut (b, ref mut k)) = stack.last_mut() {
            if *k < bsuccs[b].len() {
                let s = bsuccs[b][*k];
                *k += 1;
                if !seen[s] {
                    seen[s] = true;
                    stack.push((s, 0));
                }
            } else {
                order.push(b);
                stack.pop();
            }
        }
        order.reverse();
        let mut rpo_index = vec![usize::MAX; nb];
        for (k, &b) in order.iter().enumerate() {
            rpo_index[b] = k;
        }
        let mut bpreds: Vec<Vec<usize>> = vec![Vec::new(); nb];
        for &b in &order {
            for &s in &bsuccs[b] {
                bpreds[s].push(b);
            }
        }
        let resume_blocks: Vec<usize> = rpoints.iter().map(|&t| block_of_ip(t)).collect();
        let resume_live = |live_in: &[Bits]| -> Bits {
            let mut l = Bits::new(nregs);
            for &rb in &resume_blocks {
                l.union(&live_in[rb]);
            }
            l
        };
        let all_blocks: Vec<usize> = if resume_blocks.is_empty() && osr.is_none() {
            order.clone()
        } else {
            (0..nb).collect()
        };
        let mut live_in: Vec<Bits> = vec![Bits::new(nregs); nb];
        let mut live_scratch = Bits::new(nregs);
        let has_resume = !resume_blocks.is_empty();
        let mut changed = true;
        while changed {
            changed = false;
            for &b in all_blocks.iter().rev() {
                let extra = has_resume.then(|| resume_live(&live_in));
                live_scratch.clear_all();
                for &s in &all_succs[b] {
                    live_scratch.union(&live_in[s]);
                }
                for ip in (starts[b]..end_of(b)).rev() {
                    let (uses, def) = &ud_cur[ip];
                    if let Some(d) = def {
                        live_scratch.clear(*d as usize);
                    }
                    for &u in uses {
                        live_scratch.set(u as usize);
                    }
                    if let Some(ref ex) = extra {
                        live_scratch.union(ex);
                    }
                }
                if live_scratch != live_in[b] {
                    live_in[b].0.copy_from_slice(&live_scratch.0);
                    changed = true;
                }
            }
        }
        let extra = has_resume.then(|| resume_live(&live_in));
        let mut live_before: Vec<Option<Bits>> = vec![None; n];
        for &b in &order {
            live_scratch.clear_all();
            for &s in &all_succs[b] {
                live_scratch.union(&live_in[s]);
            }
            for ip in (starts[b]..end_of(b)).rev() {
                let (uses, def) = &ud_cur[ip];
                if let Some(d) = def {
                    live_scratch.clear(*d as usize);
                }
                for &u in uses {
                    live_scratch.set(u as usize);
                }
                if let Some(ref ex) = extra {
                    live_scratch.union(ex);
                }
                live_before[ip] = Some(live_scratch.clone());
            }
        }
        (leader, starts, bsuccs, order, rpo_index, bpreds, live_in, live_before, leaves)
    };

    let empty_switches: FxHashMap<usize, &super::super::EnumSwitchPlan> = FxHashMap::default();
    let (mut leader, mut starts, mut bsuccs, mut order, mut rpo_index, mut bpreds, mut live_in, mut live_before, mut leaves) =
        build_cfg(&empty_switches, &ud);

    // Filter eligible constant-enum switches whose intermediate temp registers
    // (`u_reg`, `c_reg`, `t_reg`) are dead at every case target and default.
    let mut active_switches: FxHashMap<usize, &super::super::EnumSwitchPlan> = FxHashMap::default();
    if !inputs.enum_switches.is_empty() {
        let orig_block_of = |ip: usize| starts.partition_point(|&s| s <= ip) - 1;
        let mut ext_targeted = vec![false; n];
        for (ip, i) in code.iter().enumerate() {
            if let Some(t) = flow(i, ip).1 {
                if t < n {
                    ext_targeted[t] = true;
                }
            }
        }
        for (&start_ip, plan) in inputs.enum_switches {
            let end_ip = start_ip + 4 * plan.n_cases;
            if end_ip >= n
                || !span.contains(&start_ip)
                || generic(start_ip)
                || (plan.upval_idx.is_none() && inputs.slow_global_loads.contains(&plan.global_idx))
                || rpo_index[orig_block_of(start_ip)] == usize::MAX
                || rpoints.iter().any(|&r| r > start_ip && r < end_ip)
                || (start_ip + 1..end_ip).any(|ip| ext_targeted[ip])
            {
                continue;
            }
            let temps_dead_at = |tgt_ip: usize| -> bool {
                let li = &live_in[orig_block_of(tgt_ip)];
                !li.get(plan.c_reg as usize)
                    && !li.get(plan.t_reg as usize)
                    && plan.u_reg.is_none_or(|u| !li.get(u as usize))
            };
            if temps_dead_at(end_ip) && plan.targets.iter().flatten().all(|&t| temps_dead_at(t as usize)) {
                active_switches.insert(start_ip, plan);
            }
        }
        if !active_switches.is_empty() {
            for (&start_ip, &plan) in &active_switches {
                ud[start_ip] = (vec![plan.x], None);
            }
            (leader, starts, bsuccs, order, rpo_index, bpreds, live_in, live_before, leaves) =
                build_cfg(&active_switches, &ud);
        }
    }
    let _ = &rpo_index;

    let block_end = |k: usize| starts.get(k + 1).copied().unwrap_or(n);
    let big = bigint_sites(p, inputs, &ud, &starts, &block_end, &bpreds);
    // The `Add`s built as the full `+` (`AddT`, a boxed result): a site that
    // deopted before (`generic`), or one whose operand the same block made a
    // string, a string constant or another such `Add`.
    let mut addt: rustc_hash::FxHashSet<usize> = rustc_hash::FxHashSet::default();
    for (ip, i) in code.iter().enumerate() {
        let Instr::Add { a, b: c, .. } = *i else {
            continue;
        };
        let stringy = |r: u16| {
            for back in (0..ip).rev() {
                let j = &code[back];
                if ud[back].1 == Some(r) {
                    return match *j {
                        Instr::LoadConst { idx, .. } => inputs.const_strs.contains_key(&(idx as u32)),
                        Instr::Add { .. } => addt.contains(&back),
                        _ => false,
                    };
                }
                if leader[back] {
                    return false;
                }
            }
            false
        };
        let fb_other = inputs
            .arith_fb
            .and_then(|fb| fb.get(ip).copied())
            .is_some_and(|b| b & super::super::ARITH_FB_OTHER != 0);
        // `count += x > y`: what the site has met that is no Number is the
        // Bool, which adds as 0 or 1.
        let boolish = |r: u16| {
            (0..ip).rev().take_while(|&back| !leader[back + 1]).find(|&back| ud[back].1 == Some(r)).is_some_and(|back| {
                matches!(
                    code[back],
                    Instr::LoadBool { .. }
                        | Instr::Lt { .. }
                        | Instr::Le { .. }
                        | Instr::Gt { .. }
                        | Instr::Ge { .. }
                        | Instr::Eq { .. }
                        | Instr::Ne { .. }
                        | Instr::LooseEq { .. }
                        | Instr::LooseNe { .. }
                        | Instr::TypeOfIs { .. }
                        | Instr::Not { .. }
                )
            })
        };
        let fb_other = fb_other && !boolish(a) && !boolish(c);
        if (generic(ip) || fb_other || stringy(a) || stringy(c)) && !big.contains(&ip) {
            addt.insert(ip);
        }
    }
    // The `>>>`s by a constant 1..=31 the same block loads: an i32.
    let mut ushr_i: rustc_hash::FxHashSet<usize> = rustc_hash::FxHashSet::default();
    for (ip, i) in code.iter().enumerate() {
        let Instr::Bitwise {
            op: BitwiseOp::Ushr,
            b: c,
            ..
        } = *i
        else {
            continue;
        };
        for back in (0..ip).rev() {
            if ud[back].1 == Some(c) {
                let k = match code[back] {
                    Instr::LoadInt { val, .. } => Some(val),
                    Instr::LoadConst { idx, .. } if p.constants[idx as usize].is_int() => {
                        Some(p.constants[idx as usize].as_int())
                    }
                    _ => None,
                };
                if k.is_some_and(|k| k & 31 != 0) {
                    ushr_i.insert(ip);
                }
                break;
            }
            if leader[back] {
                break;
            }
        }
    }
    let block_of_ip = |ip: usize| starts.partition_point(|&s| s <= ip) - 1;
    let nb = starts.len();
    let end_of = |b: usize| if b + 1 < nb { starts[b + 1] } else { n };
    let entry_block = block_of_ip(entry_ip);
    if osr.is_some() && leaves[entry_block] {
        if crate::jitlog_enabled() {
            let at = span.clone().find(|&ip| unbuilt[ip]).unwrap_or(n - 1);
            eprintln!("[jit] Tier O fn{func_id} loop at {entry_ip} declines at ip {at}: {:?}", code[at]);
        }
        return None;
    }

    // Parameters (including `r == 0`, `this`) that are never written anywhere
    // in the function already live boxed in `[rbx + 8*r]` for the entire
    // activation: excluding them from `FrameState::regs` eliminates redundant
    // window spills at every call-out and frees callee-saved GPRs.
    // (A loop's: every register it never writes.)
    let mut written = vec![false; nregs];
    for (ip, ins) in code.iter().enumerate() {
        if osr.is_some() && leaves[block_of_ip(ip)] {
            continue;
        }
        if let Some(d) = ud[ip].1 {
            written[d as usize] = true;
        }
        match *ins {
            Instr::IterNext { done_dst, idx, .. } => {
                written[done_dst as usize] = true;
                written[idx as usize] = true;
            }
            Instr::PushHandler { catch_reg, .. } => {
                written[catch_reg as usize] = true;
            }
            Instr::PushFinally { kind_reg, val_reg, .. } => {
                written[kind_reg as usize] = true;
                written[val_reg as usize] = true;
            }
            _ => {}
        }
    }
    let rest_apply_reg = super::super::proto_mem::proto_rest_apply_only(p).then(|| p.rest_reg.unwrap());
    let mut readonly_param = vec![false; nregs];
    let held = if osr.is_some() { nregs } else { p.param_count as usize + 1 };
    for r in 0..held.min(nregs) {
        if !written[r] {
            readonly_param[r] = true;
        }
    }
    if let Some(rreg) = rest_apply_reg {
        readonly_param[rreg as usize] = true;
    }

    // ── parameter speculation ── a parameter the body only computes with
    // (read by a Number op, never as an object or call operand, never moved,
    // written only with Numbers) is unboxed once at entry, behind a guard
    // that resumes the call at its first op. Unboxed at each use instead, a
    // loop paid the guard every iteration, and a loop variable seeded with
    // it merged a box with Numbers at its phi and was reboxed every
    // iteration.
    // As an int32, if it holds one at the call that brought this compile and
    // no arithmetic on it has met a double.
    let mut spec = vec![Rep::Tagged; nregs];
    let int_params = !is_generic(inputs.generic, ENTRY_INT_SITE) && param_int_enabled();
    let params = if osr.is_some() { 0 } else { p.param_count as usize };
    for r in 1..=params.min(nregs.saturating_sub(1)) {
        let r16 = r as u16;
        let mut numeric_read = false;
        let mut int_read = false;
        let mut double = false;
        let mut ok = true;
        for (ip, i) in code.iter().enumerate() {
            if ud[ip].0.contains(&r16) {
                double |= inputs.arith_fb.and_then(|fb| fb.get(ip)).is_some_and(|b| b & super::super::ARITH_FB_DOUBLE != 0);
                int_read |= matches!(
                    i,
                    Instr::Add { .. }
                        | Instr::Sub { .. }
                        | Instr::Mod { .. }
                        | Instr::AddInt { .. }
                        | Instr::Lt { .. }
                        | Instr::Le { .. }
                        | Instr::Gt { .. }
                        | Instr::Ge { .. }
                        | Instr::Eq { .. }
                        | Instr::Ne { .. }
                        | Instr::Bitwise { .. }
                        | Instr::JumpIfNotLt { .. }
                        | Instr::JumpIfNotLe { .. }
                        | Instr::MathOp { op: crate::bytecode::MathFn::Imul | crate::bytecode::MathFn::Clz32, .. }
                );
                match *i {
                    Instr::Add { .. } if addt.contains(&ip) => ok = false,
                    _ if big.contains(&ip) => ok = false,
                    Instr::Add { .. }
                    | Instr::Sub { .. }
                    | Instr::Mul { .. }
                    | Instr::Div { .. }
                    | Instr::Mod { .. }
                    | Instr::Lt { .. }
                    | Instr::Le { .. }
                    | Instr::Gt { .. }
                    | Instr::Ge { .. }
                    | Instr::Bitwise { .. }
                    | Instr::JumpIfNotLt { .. }
                    | Instr::JumpIfNotLe { .. }
                    | Instr::AddInt { .. }
                    | Instr::Neg { .. } => numeric_read = true,
                    Instr::MathOp { callee, this_v, .. }
                        if callee != r16 && (callee == crate::bytecode::NO_REG || this_v != r16) =>
                    {
                        numeric_read = true
                    }
                    // Any representation: a boxed copy, a truthiness, `===`.
                    Instr::Eq { .. }
                    | Instr::Ne { .. }
                    | Instr::Not { .. }
                    | Instr::JumpIfFalse { .. }
                    | Instr::JumpIfTrue { .. }
                    | Instr::Return { .. }
                    | Instr::StoreGlobal { .. }
                    | Instr::StoreGlobalStrict { .. }
                    | Instr::UpvalSet { .. } => {}
                    Instr::SetProp { obj, .. } if obj != r16 => {}
                    Instr::GetIndex { obj, .. } | Instr::SetIndex { obj, .. } if obj != r16 => {}
                    // An object, a callee, a move, an argument.
                    _ => ok = false,
                }
            }
            if let Some(d) = ud[ip].1 {
                let numeric_write = match *i {
                    Instr::LoadConst { idx, .. } => p.constants[idx as usize].is_number(),
                    _ => matches!(
                        i,
                        Instr::Add { .. }
                            | Instr::Sub { .. }
                            | Instr::Mul { .. }
                            | Instr::Div { .. }
                            | Instr::Mod { .. }
                            | Instr::AddInt { .. }
                            | Instr::Neg { .. }
                            | Instr::Bitwise { .. }
                            | Instr::LoadInt { .. }
                            | Instr::MathOp { .. }
                    ),
                };
                if d == r16 && !numeric_write {
                    ok = false;
                }
            }
        }
        if ok
            && numeric_read
            && !is_generic(inputs.generic, ENTRY_SITE)
            && live_before[0].as_ref().is_some_and(|l| l.get(r))
        {
            let int = int_params && int_read && !double && r < 64 && inputs.param_ints >> r & 1 != 0;
            spec[r] = if int { Rep::I32 } else { Rep::F64 };
        }
    }

    // ── representations ── each live register's at each block entry. An
    // inlined call's is its callee's result's, given its arguments'.
    let dv_sites = dv_sites(p, inputs, &inline_at);
    let array_fn_sites = array_fn_sites(p, inputs, &inline_at);
    let call_rep = |ip: usize, reps: &[Rep]| -> Rep {
        let Some(InlinePlan::Single(callee, site)) = inline_at.get(&ip) else {
            return Rep::Tagged;
        };
        let c = callee.proto;
        // The inlined body's `this` is boxed (the receiver, or undefined).
        let (arg_base, argc) = match &code[ip] {
            Instr::CallMethod { arg_base, argc, .. } if site.method() => (*arg_base, *argc),
            Instr::Call { arg_base, argc, .. } | Instr::CallWithThis { arg_base, argc, .. } if !site.method() => (*arg_base, *argc),
            Instr::GetProp { .. } => (0, 0),
            _ => return Rep::Tagged,
        };
        let mut creps = vec![Rep::Tagged; c.reg_count as usize];
        for k in 0..(argc as usize).min(c.param_count as usize) {
            creps[1 + k] = reps[arg_base as usize + k];
        }
        if let Some((r, _)) = inline_sim(callee, creps.clone(), argc as usize, inputs.const_globals) {
            r
        } else {
            inline_cfg_ret_rep(callee, creps, inputs.callees, inputs.const_globals, 0).unwrap_or(Rep::Tagged)
        }
    };
    let mut iter_arrays = iter_array_kinds(
        code,
        inputs.ta_kinds,
        inputs.generic,
        |ip| {
            let b = block_of_ip(ip + 2);
            end_of(block_of_ip(ip)) == ip + 2 && starts[b] == ip + 2 && bpreds[b].len() == 1 && !leaves[b]
        },
        |ip, r| live_in[block_of_ip(ip)].get(r as usize),
    );
    // The start of such a loop checks that the Array iterates as built in.
    for step in 0..n {
        let Instr::IterNext { iter, .. } = code[step] else { continue };
        let prime = (0..step).rev().find(|&k| matches!(code[k], Instr::IterPrime { iter: i, .. } if i == iter));
        if let Some(prime) = prime.filter(|&k| iter_arrays[step] != 0 && k > 0 && !leader[k] && !generic(k - 1)) {
            if matches!(code[prime - 1], Instr::GetIterator { dst, .. } if dst == iter)
                && inputs.heap.arr_iter_witness.is_some()
            {
                iter_arrays[prime] = 1;
                iter_arrays[prime - 1] = 1;
            }
        }
    }
    // Closing the iterator of such a loop is nothing: marked where every way
    // there comes from a step of it.
    for close in 0..n {
        let (Instr::IterClose { iter } | Instr::IterCloseQuiet { iter }) = code[close] else { continue };
        let mut seen = vec![false; nb];
        let mut work = vec![(block_of_ip(close), close)];
        let mut stepped = !order.is_empty();
        while let (true, Some((b, end))) = (stepped, work.pop()) {
            let from = (starts[b]..end).rev().find(|&ip| {
                matches!(code[ip], Instr::IterNext { iter: i, .. } if i == iter) || ud[ip].1 == Some(iter)
            });
            stepped = match from {
                Some(ip) => matches!(code[ip], Instr::IterNext { .. }) && iter_arrays[ip] != 0,
                None => b != entry_block && !bpreds[b].is_empty(),
            };
            for &p in bpreds[b].iter().filter(|_| from.is_none()) {
                if !std::mem::replace(&mut seen[p], true) {
                    work.push((p, end_of(p)));
                }
            }
        }
        iter_arrays[close] = u8::from(stepped);
    }
    // Such a step makes its `done`, which elsewhere goes through the window,
    // and the branch after it does not read that.
    if iter_arrays.iter().any(|&k| k != 0) {
        for (ip, i) in code.iter().enumerate().filter(|&(ip, _)| iter_arrays[ip] != 0) {
            if let Instr::IterNext { done_dst, .. } = *i {
                ud[ip].0.retain(|&r| r != done_dst);
                ud[ip + 1].0.clear();
            }
        }
        (_, _, _, _, _, _, live_in, live_before, _) = build_cfg(&active_switches, &ud);
    }
    // `None`: not yet reached.
    let mut in_rep: Vec<Option<Vec<Rep>>> = vec![None; nb];
    in_rep[entry_block] = Some(match osr {
        Some(o) => (0..nregs)
            .map(|r| match o.kinds.get(r).filter(|_| live_in[entry_block].get(r)) {
                Some(OsrKind::Int) => Rep::I32,
                Some(OsrKind::Double) => Rep::F64,
                _ => Rep::Tagged,
            })
            .collect(),
        None => spec.clone(),
    });
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order {
            if leaves[b] {
                continue;
            }
            let Some(mut reps) = in_rep[b].clone() else {
                continue;
            };
            for ip in starts[b]..end_of(b) {
                if active_switches.contains_key(&ip) {
                    break;
                }
                let call = call_rep(ip, &reps);
                let fb_dbl = inputs
                    .arith_fb
                    .and_then(|fb| fb.get(ip).copied())
                    .is_some_and(|b| b & super::super::ARITH_FB_DOUBLE != 0);
                let i32_off = is_i32_spec_off(inputs.generic, ip as u32);
                let element = matches!(code[ip], Instr::GetIndex { .. })
                    .then(|| ta_kind_at(inputs.ta_kinds, inputs.generic, ip))
                    .flatten()
                    .or_else(|| {
                        let step = matches!(code[ip], Instr::IterNext { .. });
                        iter_arrays[ip].checked_sub(1).filter(|_| step)
                    });
                let over = if addt.contains(&ip) || (big.contains(&ip) && big_operands(&code[ip]).is_some()) {
                    Some(Rep::Tagged)
                } else if matches!(code[ip], Instr::Pow { .. }) && !generic(ip) {
                    Some(Rep::F64)
                } else if let Some(kind) = element {
                    Some(ta_rep(kind))
                } else if ushr_i.contains(&ip) {
                    Some(Rep::I32)
                } else if let Some(&bits) = match code[ip] {
                    Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. } => {
                        inputs.const_globals.get(&idx)
                    }
                    _ => None,
                } {
                    Some(const_prop_rep(bits))
                } else if !generic(ip)
                    && matches!(code[ip], Instr::GetProp { .. })
                    && inputs.const_props.contains_key(&ip)
                {
                    Some(const_prop_rep(inputs.const_props[&ip].2))
                } else if !generic(ip)
                    && !inline_at.contains_key(&ip)
                    && !top_reads.contains_key(&ip)
                    && !inputs.const_props.contains_key(&ip)
                    && !(inputs.prop_shape.contains_key(&ip) && !inputs.poly.contains_key(&ip))
                    && matches!(
                        code[ip],
                        Instr::GetProp { name, .. }
                            if p.string_constants.get(name as usize).is_some_and(|k| k == "length")
                    )
                {
                    Some(Rep::I32)
                } else if !generic(ip)
                    && !inline_at.contains_key(&ip)
                    && matches!(
                        code[ip],
                        Instr::CallMethod { name, argc: 1, .. }
                            if p.string_constants.get(name as usize).is_some_and(|k| k == "charCodeAt")
                    )
                {
                    Some(Rep::I32)
                } else if let (Some(&slot), Instr::CallMethod { .. }) = (dv_sites.get(&ip), &code[ip]) {
                    Some(dv_result_rep(slot, !i32_off && !fb_dbl))
                } else if (i32_off || fb_dbl)
                    && matches!(code[ip], Instr::Add { .. } | Instr::Sub { .. } | Instr::AddInt { .. })
                {
                    Some(Rep::F64)
                } else if !i32_off
                    && !fb_dbl
                    && match code[ip] {
                        Instr::Sub { a, b, .. } | Instr::Mod { a, b, .. } => {
                            matches!(reps[a as usize], Rep::I32 | Rep::Tagged)
                                && matches!(reps[b as usize], Rep::I32 | Rep::Tagged)
                        }
                        Instr::Add { a, b, .. } => {
                            (reps[a as usize] == Rep::I32 && matches!(reps[b as usize], Rep::I32 | Rep::Tagged))
                                || (reps[b as usize] == Rep::I32
                                    && matches!(reps[a as usize], Rep::I32 | Rep::Tagged))
                        }
                        Instr::AddInt { a, .. } => matches!(reps[a as usize], Rep::I32 | Rep::Tagged),
                        _ => false,
                    }
                {
                    Some(Rep::I32)
                } else if has_bool_fn
                    && (matches!(
                        code[ip],
                        Instr::GlobalFn {
                            op: crate::bytecode::GlobalFn::Boolean,
                            argc,
                            ..
                        } if argc <= 1
                    ) || super::opt_num_tests_enabled() && num_test_call(&code[ip]).is_some())
                {
                    Some(Rep::Bool)
                } else if !generic(ip)
                    && !inline_at.contains_key(&ip)
                    && matches!(code[ip], Instr::CallMethod { .. })
                    && str_lit_call(p, ip).is_some_and(|(which, _)| which.ready(&inputs.heap))
                {
                    Some(Rep::Bool)
                } else {
                    None
                };
                if let (Some(r), (_, Some(d))) = (result_rep(&code[ip], &reps, p, call, over), &ud[ip]) {
                    reps[*d as usize] = r;
                }
                // `IterNext`'s other writes come back boxed from the window.
                if let Instr::IterNext { done_dst, idx, .. } = code[ip] {
                    reps[done_dst as usize] = Rep::Tagged;
                    reps[idx as usize] = if iter_arrays[ip] != 0 { Rep::I32 } else { Rep::Tagged };
                }
            }
            for &s in &bsuccs[b] {
                match &mut in_rep[s] {
                    None => {
                        in_rep[s] = Some(reps.clone());
                        changed = true;
                    }
                    Some(cur) => {
                        for r in 0..nregs {
                            if live_in[s].get(r) {
                                let j = Rep::join(cur[r], reps[r]);
                                if j != cur[r] {
                                    cur[r] = j;
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // ── SSA ──
    let mut b = Builder {
        insts: Vec::new(),
        states: Vec::new(),
        blocks: Vec::with_capacity(order.len() + 2),
        cur_block: 0,
        cur_preds: Vec::new(),
        memo: Vec::new(),
        out: Vec::new(),
        consts: Vec::new(),
        inlined: 0,
        inlined_callees: Vec::new(),
        partial_at,
        partial_cold: None,
        math: inputs.math,
        heap: *inputs.heap,
        atoms: inputs.atoms,
        lit_shapes: inputs.lit_shapes,
        shape_memo: Vec::new(),
        atom_memo: Vec::new(),
        const_obj_memo: Vec::new(),
        priv_memo: Vec::new(),
        global_memo: Vec::new(),
        ta_count: 0,
        inlined_ta: FxHashMap::default(),
        iter_elems: Vec::new(),
        iter_more: None,
        const_globals: inputs.const_globals,
        folded_globals: inputs.folded_globals,
        const_global_fids: inputs.const_global_fids,
        const_rooted_fns: inputs.const_rooted_fns,
        inlined_closures: Vec::new(),
        has_prop_plans: Vec::new(),
        proto_poly_plans: Vec::new(),
        super_lanes: Vec::new(),
        recv_shape: None,
        class_values: inputs.class_values,
        new_at,
        virts: Vec::new(),
        ctor_next: None,
        new_failed: false,
    };
    // Identify shaped GetProp/SetProp sites that share `(obj, shape)` with at
    // least one other shaped access in the same basic block before a call/reshape
    // or overwrite of `obj`. Only those sites use deopting `ShapeVals` CSE;
    // isolated sites emit non-deopting `GetPropShape`/`SetPropShape`.
    let mut multi_prop = vec![false; n];
    for &bb in &order {
        if leaves[bb] {
            continue;
        }
        let mut seen: Vec<(u16, u32, usize)> = Vec::new();
        let mut cca_regs: Vec<u16> = Vec::new();
        for ip in starts[bb]..end_of(bb) {
            let mut pushed_cca = false;
            match code[ip] {
                Instr::GetProp { dst, obj, name }
                    if !inputs.poly.contains_key(&ip)
                        && !top_reads.contains_key(&ip)
                        && !inputs.const_props.contains_key(&ip) =>
                {
                    cca_regs.retain(|&r| r != dst);
                    if let Some(&(shape, _)) = inputs.prop_shape.get(&ip) {
                        if let Some(&(_, _, first)) = seen.iter().find(|&&(r, sh, _)| r == obj && sh == shape) {
                            multi_prop[first] = true;
                            multi_prop[ip] = true;
                        } else {
                            seen.push((obj, shape, ip));
                        }
                    } else if inputs.class_read.contains_key(&ip)
                        && super::opt_field_callback_enabled()
                        && field_callback(&code[ip..end_of(bb)], ip, inputs, &seen)
                    {
                        // owner.handler.method(owner.data) or obj.method(obj.data).
                        // A guarded class read cannot run JS. Keep the earlier
                        // field proof and let the argument read share it.
                        multi_prop[ip] = true;
                        multi_prop[ip + 1] = true;
                    } else if inputs.class_read.contains_key(&ip)
                        && inlined_method_read(&code[ip..end_of(bb)], ip, inputs)
                    {
                        // The call this method is read for is built in line,
                        // on the same evidence.
                        multi_prop[ip] = true;
                    } else if !is_generic(inputs.generic, ip as u32)
                        && p.string_constants.get(name as usize).is_some_and(|k| k == "length")
                    {
                        // Pure `Op::Length { pure_deopt: true }` never reshapes.
                    } else if !is_generic(inputs.generic, ip as u32)
                        && inputs.heap.char_code_at_intrinsic_bits != 0
                        && !inputs.class_read.contains_key(&ip)
                        && p.string_constants.get(name as usize).is_some_and(|k| k == "charCodeAt")
                    {
                        // Pure `Op::GuardCharCodeStr` never reshapes.
                        cca_regs.push(dst);
                        pushed_cca = true;
                    } else if dv_sites.contains_key(&ip) {
                        // Nor do `Op::DvIntrinsic` and `Op::DvBase`.
                    } else {
                        seen.clear();
                    }
                }
                Instr::SetProp { obj, .. } if !inputs.poly.contains_key(&ip) => {
                    if let Some(&(shape, _)) = inputs.prop_shape.get(&ip) {
                        if let Some(&(_, _, first)) = seen.iter().find(|&&(r, sh, _)| r == obj && sh == shape) {
                            multi_prop[first] = true;
                            multi_prop[ip] = true;
                        } else {
                            seen.push((obj, shape, ip));
                        }
                    } else {
                        seen.clear();
                    }
                }
                Instr::CallMethod { dst, name, argc: 1, .. }
                    if !is_generic(inputs.generic, ip as u32)
                        && !inputs.class_read.contains_key(&ip)
                        && !inputs.poly_methods.contains_key(&ip)
                        && p.string_constants.get(name as usize).is_some_and(|k| k == "charCodeAt") =>
                {
                    // Pure `Op::CharCodeStr` + `Op::CharCodeAt` never reshapes.
                    cca_regs.retain(|&r| r != dst);
                }
                // Pure `Op::GuardStrFn` + `Op::StrHas`.
                Instr::CallMethod { dst, .. }
                    if !is_generic(inputs.generic, ip as u32)
                        && !inputs.class_read.contains_key(&ip)
                        && !inputs.poly_methods.contains_key(&ip)
                        && str_lit_call(p, ip).is_some_and(|(which, _)| which.ready(&inputs.heap)) =>
                {
                    cca_regs.retain(|&r| r != dst);
                }
                // `Op::DvGet` and `Op::DvSet`: no property is touched.
                Instr::CallMethod { dst, .. } | Instr::CallWithThis { dst, .. } if dv_sites.contains_key(&ip) => {
                    cca_regs.retain(|&r| r != dst);
                }
                Instr::CallWithThis { dst, callee, argc: 1, .. }
                    if !is_generic(inputs.generic, ip as u32)
                        && inputs.heap.char_code_at_intrinsic_bits != 0
                        && cca_regs.contains(&callee) =>
                {
                    // Lowered to pure `Op::CharCodeStr` + `Op::CharCodeAt`.
                    cca_regs.retain(|&r| r != dst);
                }
                Instr::Call { .. }
                | Instr::CallMethod { .. }
                | Instr::CallWithThis { .. }
                | Instr::CallMethodComputed { .. }
                | Instr::New { .. }
                | Instr::StaticFn { .. }
                | Instr::IterNext { .. }
                | Instr::NewObject { .. }
                | Instr::NewArray { .. }
                | Instr::ArrayCtor { .. }
                | Instr::FinalizeObject { .. }
                | Instr::FinalizeObjectKeyed { .. }
                | Instr::MakeClosure { .. }
                | Instr::MakeArrow { .. }
                | Instr::MakeFunc { .. }
                | Instr::MakeCell { .. }
                | Instr::MakeCellTdz { .. }
                | Instr::MakeCellFnName { .. }
                | Instr::SetIndex { .. }
                | Instr::GetIndex { .. }
                | Instr::StrAppendInPlace { .. } => {
                    seen.clear();
                    cca_regs.clear();
                }
                Instr::GlobalFn {
                    op: crate::bytecode::GlobalFn::Boolean,
                    argc,
                    ..
                } if argc <= 1 && has_bool_fn => {}
                Instr::GlobalFn { .. } => {
                    seen.clear();
                    cca_regs.clear();
                }
                _ => {}
            }
            if let Some(d) = ud[ip].1 {
                seen.retain(|&(r, _, _)| r != d);
                if !pushed_cca {
                    cca_regs.retain(|&r| r != d);
                }
            }
        }
    }
    let top_ta = ta_regs(code, inputs.ta_kinds, inputs.generic);
    b.ta_count = top_ta.len() as u8;
    let top_handlers = super::super::proto_has_handler_ops(p);
    let lazy_plan = if top_handlers {
        super::super::proto_mem::lazy_tries_opt(code)
    } else {
        super::super::proto_mem::LazyPlan::empty()
    };
    let lazy_ff = top_handlers && super::super::proto_mem::lazy_frame_free_opt(p);
    let mut osr_handlers = Vec::new();
    if osr.is_some() {
        // The frame's handlers are the ones pushed up to the head: a lazy
        // bracket's is taken off at the entry, and pushed again at an exit.
        let inner = lazy_plan.tries.iter().filter(|t| t.push < entry_ip && entry_ip <= t.pop).max_by_key(|t| t.push);
        if let Some(t) = inner {
            osr_handlers.clone_from(&t.chain);
        }
        // Between a bracket's first pop and its last an exit would push a
        // handler that is gone.
        let after_pop = |ip: usize| lazy_plan.tries.iter().any(|t| ip < t.pop && t.pops.iter().any(|&q| q + 1 == ip));
        if after_pop(entry_ip) || order.iter().any(|&b| leaves[b] && after_pop(starts[b])) {
            return None;
        }
    }
    let top = Fn {
        p,
        is_top: true,
        func_id: func_id as u64,
        trunc: super::super::emit_misc::trunc_only_arith_ips(p),
        handlers: top_handlers,
        lazy_plan: Some(&lazy_plan),
        plan: inputs.prop_shape,
        priv_lanes: inputs.heap.priv_lanes.map(|p| &p.lanes),
        strs: Some(inputs.const_strs),
        math,
        math_reads: top_reads.clone(),
        generic: inputs.generic,
        addt: Some(&addt),
        big: (!big.is_empty()).then_some(&big),
        ushr_i: Some(&ushr_i),
        new_lanes: Some(inputs.new_lanes),
        ta_regs: &top_ta,
        ta_kinds: inputs.ta_kinds,
        iter_arrays: &iter_arrays,
        class_values: Some(inputs.class_values),
        super_parents: Some(inputs.super_parents),
        poly: Some(inputs.poly),
        const_props: Some(inputs.const_props),
        supers: Some(inputs.supers),
        keyed_get: Some(inputs.keyed_get),
        keyed_set: Some(inputs.keyed_set),
        has_prop: Some(inputs.has_prop),
        proto_data: Some(inputs.proto_data),
        proto_getters: None,
        new_empty_colls: Some(inputs.new_empty_colls),
        news: inputs.news,
        statics: inputs.statics,
        ctor: None,
        super_ctors: Some(inputs.super_ctors),
        add_sets: Some(inputs.add_sets),
        slow_global_loads: Some(inputs.slow_global_loads),
        callee_sites: None,
        callee_v: None,
        prop_key_ids: &[],
        callees: inputs.callees,
        inline_depth: 0,
        allow_inline_getter: true,
        arith_fb: inputs.arith_fb,
        plain_closures: Some(inputs.plain_closures),
        multi_prop: &multi_prop,
        heap: inputs.heap,
        atoms: inputs.atoms,
        lit_shapes: inputs.lit_shapes,
        cross_plan: Some(inputs.cross_plan),
        class_read: Some(inputs.class_read),
        dv_sites: Some(&dv_sites),
        array_fn_sites: Some(&array_fn_sites),
        array_fn_callee: None,
        opt_non_d3: Some(inputs.opt_non_d3),
        const_globals: inputs.const_globals,
        const_global_fids: inputs.const_global_fids,
        const_rooted_fns: inputs.const_rooted_fns,
        const_key_texts: Some(inputs.const_key_texts),
        keyed_lits: Some(inputs.keyed_lits),
        i32_spec_blame: None,
        live_before: Some(&live_before),
    };
    // A loop may jump back to bytecode ip 0. In that case the bytecode
    // entry is a loop header, not a unique predecessor-free entry block.
    // Split out a synthetic SSA preheader so its first invocation and its
    // back-edges enter through distinct phi inputs.
    let entry_preheader = !bpreds[entry_block].is_empty();
    let mut bb_entry: Vec<B> = vec![B::MAX; nb];
    let mut bb_exit: Vec<B> = vec![B::MAX; nb];
    let mut exit_defs: Vec<Vec<V>> = Vec::with_capacity(order.len() + 2);
    let mut exit_shapes: Vec<Vec<(V, u32, V)>> = Vec::with_capacity(order.len() + 2);
    let mut exit_atoms: Vec<Vec<(V, V)>> = Vec::with_capacity(order.len() + 2);
    let mut exit_const_objs: Vec<Vec<(V, u32, u32)>> = Vec::with_capacity(order.len() + 2);
    let mut exit_globals: Vec<Vec<(u32, V)>> = Vec::with_capacity(order.len() + 2);
    let mut pending_top_preds: Vec<(B, Vec<usize>, bool)> = Vec::with_capacity(order.len());
    let mut entry_states: Vec<(B, (u32, Vec<(u16, V)>))> = Vec::new();
    enum TopTerm {
        Jump(usize),
        Branch { cond: V, t: usize, f: usize },
        Switch {
            val: V,
            min_val: i32,
            targets: Vec<Option<usize>>,
            default: usize,
        },
        Return(V),
        Exit,
    }
    let mut pending_top_terms: Vec<(B, TopTerm)> = Vec::with_capacity(order.len());
    // Phis to fill once every block is built: (ir_block, phi, register).
    let mut phis: Vec<(B, V, u16)> = Vec::new();
    let undefined_bits = Value::UNDEFINED.bits();
    let make_entry = |b: &mut Builder| -> (Vec<V>, Vec<V>) {
        let mut defs: Vec<V> = vec![V::MAX; nregs];
        let mut insts = Vec::new();
        let undef = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged);
        if osr.is_some() {
            // A loop finds what is live at its head in the window, which a
            // failed guard here leaves as it is.
            let live = &live_in[entry_block];
            let reps = in_rep[entry_block].as_ref().expect("the entry has representations");
            let mut state = None;
            for (r, d) in defs.iter_mut().enumerate() {
                if !live.get(r) {
                    *d = undef;
                    continue;
                }
                *d = b.push(Op::Param(r as u16), Rep::Tagged, None);
                insts.push(*d);
                let (op, rep) = match reps[r] {
                    Rep::I32 => (Op::TaggedToI32Exact(*d), Rep::I32),
                    Rep::F64 => (Op::TaggedToF64(*d), Rep::F64),
                    _ => continue,
                };
                let s = *state.get_or_insert_with(|| {
                    b.states.push(FrameState {
                        ip: entry_ip as u32,
                        why: ENTRY_SITE,
                        regs: Vec::new(),
                        virt_cells: Vec::new(),
                        virt_closures: Vec::new(),
                        virt_objs: Vec::new(),
                    });
                    b.states.len() as u32 - 1
                });
                *d = b.push(op, rep, Some(s));
                insts.push(*d);
            }
            return (defs, insts);
        }
        for (r, d) in defs.iter_mut().enumerate() {
            *d = if r <= p.param_count as usize || Some(r as u16) == p.rest_reg || Some(r as u16) == p.arguments_reg {
                let v = b.push(Op::Param(r as u16), Rep::Tagged, None);
                insts.push(v);
                v
            } else {
                undef
            };
        }
        // The speculated parameters are unboxed once at the true function
        // entry, not again when a loop returns to bytecode ip 0.
        let entry_live = live_before[0].as_ref().expect("the entry has liveness");
        let unbox: Vec<usize> = (0..nregs).filter(|&r| spec[r] != Rep::Tagged).collect();
        if !unbox.is_empty() {
            let s = b.states.len() as u32;
            b.states.push(FrameState {
                ip: 0,
                why: if spec.contains(&Rep::I32) { ENTRY_INT_SITE } else { ENTRY_SITE },
                regs: (0..nregs)
                    .filter(|&r| entry_live.get(r))
                    .map(|r| (r as u16, defs[r]))
                    .collect(),
                virt_cells: Vec::new(),
                virt_closures: Vec::new(),
                virt_objs: Vec::new(),
            });
            for r in unbox {
                let c = if spec[r] == Rep::I32 {
                    b.push(Op::TaggedToI32Exact(defs[r]), Rep::I32, Some(s))
                } else {
                    b.push(Op::TaggedToF64(defs[r]), Rep::F64, Some(s))
                };
                insts.push(c);
                defs[r] = c;
            }
        }
        (defs, insts)
    };
    if entry_preheader {
        b.cur_block = 0;
        let (defs, insts) = make_entry(&mut b);
        exit_defs.push(defs);
        exit_shapes.push(Vec::new());
        exit_atoms.push(Vec::new());
        exit_const_objs.push(Vec::new());
        exit_globals.push(Vec::new());
        b.blocks.push(Block {
            insts,
            term: Term::Jump(1),
            preds: Vec::new(),
            entry_state: None,
        });
    }
    let fuse_runs = cfg!(not(feature = "safe-sandbox"))
        && super::super::add_run_enabled()
        && crate::bytecode::plan_borrow_enabled();
    for (original_k, &bb) in order.iter().enumerate() {
        let entry_id = b.blocks.len() as B;
        bb_entry[bb] = entry_id;
        b.cur_block = entry_id;
        b.cur_preds.clear();
        b.memo.clear();
        b.shape_memo.clear();
        b.atom_memo.clear();
        b.const_obj_memo.clear();
        b.priv_memo.clear();
        b.global_memo.clear();
        let has_pre = entry_preheader && original_k == 0;
        pending_top_preds.push((entry_id, bpreds[bb].clone(), has_pre));
        let mut defs: Vec<V> = vec![V::MAX; nregs];
        let mut insts_of_block: Vec<V> = Vec::new();
        if entry_id == 0 {
            debug_assert!(bpreds[bb].is_empty() && !has_pre, "the entry has no predecessor");
            (defs, insts_of_block) = make_entry(&mut b);
        } else if !has_pre && bpreds[bb].len() == 1 && bb_exit[bpreds[bb][0]] != B::MAX {
            let pred_exit = bb_exit[bpreds[bb][0]] as usize;
            defs = exit_defs[pred_exit].clone();
            b.shape_memo = exit_shapes[pred_exit].clone();
            b.atom_memo = exit_atoms[pred_exit].clone();
            b.const_obj_memo = exit_const_objs[pred_exit].clone();
            b.priv_memo.clear();
            b.global_memo = exit_globals[pred_exit].clone();
        } else {
            let reps = in_rep[bb]
                .as_ref()
                .expect("a reachable block has entry representations");
            for r in 0..nregs {
                if live_in[bb].get(r) {
                    let phi = b.push(Op::Phi(Vec::new()), reps[r], None);
                    insts_of_block.push(phi);
                    defs[r] = phi;
                    phis.push((entry_id, phi, r as u16));
                }
            }
        }
        b.out = std::mem::take(&mut insts_of_block);
        if bpreds[bb].iter().any(|&p| rpo_index[p] >= original_k) {
            let start_ip = starts[bb];
            if let Some(live) = live_before[start_ip].as_ref() {
                let mut regs = Vec::new();
                live.for_each_set(|r| {
                    if !readonly_param[r] {
                        regs.push((r as u16, defs[r]));
                    }
                });
                entry_states.push((entry_id, (start_ip as u32, regs)));
            }
        }
        let mut term: Option<TopTerm> = None;
        if leaves[bb] {
            let ip = starts[bb] as u32;
            let live = live_before[starts[bb]].as_ref().expect("every reachable position has liveness");
            let mut fs = FsCtx { ip, live: Some(live), readonly_param: &readonly_param, id: None, to_number: false };
            let s = fs.id(&mut b, &defs);
            b.push_out(Op::BailOnly { ip }, Rep::Void, Some(s));
            term = Some(TopTerm::Exit);
        }
        for ip in if leaves[bb] { 0..0 } else { starts[bb]..end_of(bb) } {
            let live = live_before[ip].as_ref().expect("every reachable position has liveness");
            let mut fs = FsCtx {
                ip: ip as u32,
                live: Some(live),
                readonly_param: &readonly_param,
                id: None,
                to_number: to_number_operands(&code[ip]) && is_generic(inputs.generic, ip as u32),
            };
            if let Some(&plan) = active_switches.get(&ip) {
                let s = fs.id(&mut b, &defs);
                let enum_obj = if let Some(up) = plan.upval_idx {
                    b.push_out(Op::UpvalGet(up), Rep::Tagged, Some(s))
                } else {
                    b.load_global(plan.global_idx, s)
                };
                b.guard_const_obj(enum_obj, plan.enum_obj_idx, plan.enum_obj_ver, s);
                let targets: Vec<Option<usize>> = plan
                    .targets
                    .iter()
                    .map(|opt| opt.map(|t| block_of_ip(t as usize)))
                    .collect();
                term = Some(TopTerm::Switch {
                    val: defs[plan.x as usize],
                    min_val: plan.min_val,
                    targets,
                    default: block_of_ip(ip + 4 * plan.n_cases),
                });
                break;
            }
            let inline = inline_at.get(&ip);
            match translate(&mut b, &top, ip, &code[ip], &mut defs, &mut fs, inline, None)? {
                Flow::Next => {}
                Flow::Jump(t) => term = Some(TopTerm::Jump(block_of_ip(t))),
                Flow::Branch { cond, t, f } => {
                    term = Some(TopTerm::Branch {
                        cond,
                        t: block_of_ip(t),
                        f: block_of_ip(f),
                    })
                }
                Flow::Ret(v) => {
                    let v = b.tagged(v);
                    term = Some(TopTerm::Return(v));
                }
                Flow::Exit => term = Some(TopTerm::Exit),
            }
        }
        if fuse_runs {
            b.fuse_add_runs(&top.p.string_constants, inputs.const_syms);
        }
        let top_term = term.unwrap_or_else(|| TopTerm::Jump(block_of_ip(end_of(bb))));
        let exit_id = b.cur_block;
        debug_assert_eq!(exit_id as usize, b.blocks.len());
        bb_exit[bb] = exit_id;
        pending_top_terms.push((exit_id, top_term));
        b.blocks.push(Block {
            insts: std::mem::take(&mut b.out),
            term: Term::Exit,
            preds: std::mem::take(&mut b.cur_preds),
            entry_state: None,
        });
        if exit_defs.len() < b.blocks.len() {
            exit_defs.resize_with(b.blocks.len(), Vec::new);
            exit_shapes.resize_with(b.blocks.len(), Vec::new);
            exit_atoms.resize_with(b.blocks.len(), Vec::new);
            exit_const_objs.resize_with(b.blocks.len(), Vec::new);
            exit_globals.resize_with(b.blocks.len(), Vec::new);
        }
        exit_defs[exit_id as usize] = defs;
        exit_shapes[exit_id as usize] = std::mem::take(&mut b.shape_memo);
        exit_atoms[exit_id as usize] = std::mem::take(&mut b.atom_memo);
        exit_const_objs[exit_id as usize] = std::mem::take(&mut b.const_obj_memo);
        exit_globals[exit_id as usize] = std::mem::take(&mut b.global_memo);
    }
    for (entry_id, top_preds, has_pre) in pending_top_preds {
        let mut preds = Vec::with_capacity(top_preds.len() + usize::from(has_pre));
        if has_pre {
            preds.push(0);
        }
        for p in top_preds {
            preds.push(bb_exit[p]);
        }
        b.blocks[entry_id as usize].preds = preds;
    }
    for (entry_id, st) in entry_states {
        b.blocks[entry_id as usize].entry_state = Some(st);
    }
    for (exit_id, top_term) in pending_top_terms {
        b.blocks[exit_id as usize].term = match top_term {
            TopTerm::Jump(t) => Term::Jump(bb_entry[t]),
            TopTerm::Branch { cond, t, f } => Term::Branch {
                cond,
                t: bb_entry[t],
                f: bb_entry[f],
            },
            TopTerm::Switch {
                val,
                min_val,
                targets,
                default,
            } => Term::Switch {
                val,
                min_val,
                targets: targets.into_iter().map(|opt| opt.map(|t| bb_entry[t])).collect(),
                default: bb_entry[default],
            },
            TopTerm::Return(v) => Term::Return(v),
            TopTerm::Exit => Term::Exit,
        };
    }
    // ── phis ── each predecessor's value, widened to the phi's
    // representation before the predecessor's terminator.
    for (k, phi, r) in phis {
        let k = k as usize;
        let mut inputs = Vec::with_capacity(b.blocks[k].preds.len());
        for pi in 0..b.blocks[k].preds.len() {
            let pred = b.blocks[k].preds[pi] as usize;
            let v = exit_defs[pred][r as usize];
            debug_assert!(v != V::MAX, "a live register is defined on every path");
            let want = b.insts[phi as usize].rep;
            let have = b.insts[v as usize].rep;
            let v = if have == want {
                v
            } else {
                let op = match (have, want) {
                    (Rep::I32, Rep::F64) => Op::I32ToF64(v),
                    (_, Rep::Tagged) => Op::Box(v),
                    // An inline specialization can produce a wider value
                    // than predicted. Never narrow it on an unguarded edge.
                    _ => return None,
                };
                let c = b.push(op, want, None);
                b.insts[c as usize].block = pred as B;
                b.blocks[pred].insts.push(c);
                c
            };
            inputs.push(v);
        }
        b.insts[phi as usize].op = Op::Phi(inputs);
    }
    // Only non-rematerialized constants (`ConstF64`) open the entry block;
    // `ConstI32`/`ConstBool`/`ConstTagged` are rematerialized at uses (`Loc::Imm`).
    let mut entry: Vec<V> = b
        .consts
        .iter()
        .filter_map(|&(_, _, v)| (!b.insts[v as usize].op.is_imm()).then_some(v))
        .collect();
    entry.append(&mut b.blocks[0].insts);
    b.blocks[0].insts = entry;
    let plain_closures = inputs
        .plain_closures
        .iter()
        .map(|(&ip, p)| (ip as u32, p.clone()))
        .collect();
    let plain_makefunc = inputs
        .plain_makefunc
        .iter()
        .map(|(&ip, &child)| (ip as u32, child))
        .collect();
    let d3_proto_ok = osr.is_none()
        && (!top.handlers || lazy_ff)
        && func_id < 0x0100_0000
        && !p.is_generator
        && !p.is_async
        && p.rest_reg.is_none()
        && p.arguments_reg.is_none()
        && p.eval_sites.is_empty()
        && !super::super::has_py_ops(&p.code)
        && p.param_count <= 3
        && p.reg_count.max(1) <= 512
        && (1 + p.param_count as usize) <= p.reg_count.max(1) as usize;
    Some(Func {
        func_id,
        osr: inputs.osr.is_some(),
        osr_handlers,
        insts: b.insts,
        blocks: b.blocks,
        states: b.states,
        inlined: b.inlined,
        math: inputs.math,
        gen_lane: false,
        body_gen: 0,
        ta_records: b.ta_count,
        cross: FxHashMap::default(),
        tail_calls: FxHashMap::default(),
        heap: None,
        reg_count: p.reg_count.max(1),
        captured: FxHashMap::default(),
        asks: FxHashMap::default(),
        captured_callbacks: FxHashMap::default(),
        ic_sites: FxHashMap::default(),
        class_read: FxHashMap::default(),
        local_class_versions: Default::default(),
        readonly_param,
        inlined_callees: b.inlined_callees,
        plain_closures,
        inlined_closures: b.inlined_closures,
        plain_makefunc,
        param_count: p.param_count,
        upval_count: p.upvalues.len() as u16,
        upval_vals: p.upvalues_are_vals(),
        is_strict: p.is_strict,
        lexical_this: p.lexical_this,
        iter_result: false,
        d3_proto_ok,
        d3_mut_callees: rustc_hash::FxHashSet::default(),
        d3_void_callees: rustc_hash::FxHashSet::default(),
        route_epoch: 0,
        lazy_plan,
        lazy_ff,
        harvest_poly: inputs.harvest_poly,
        const_global_fids: inputs.const_global_fids.clone(),
        const_identity_bits: inputs.const_identity_bits.clone(),
        iter_spans: FxHashMap::default(),
        array_fn_sites,
        span_vals: rustc_hash::FxHashSet::default(),
        has_prop_plans: b.has_prop_plans,
        proto_poly_plans: b.proto_poly_plans,
        super_lanes: b.super_lanes,
        #[cfg(not(feature = "safe-sandbox"))]
        virt_obj_stacks: Vec::new(),
        #[cfg(not(feature = "safe-sandbox"))]
        flat_push_states: FxHashMap::default(),
        #[cfg(not(feature = "safe-sandbox"))]
        rx_lit_arg0: FxHashMap::default(),
        #[cfg(not(feature = "safe-sandbox"))]
        rx_lit_ips: rustc_hash::FxHashSet::default(),
        #[cfg(not(feature = "safe-sandbox"))]
        split_sites: rustc_hash::FxHashSet::default(),
        #[cfg(not(feature = "safe-sandbox"))]
        split_summary: rustc_hash::FxHashSet::default(),
        #[cfg(not(feature = "safe-sandbox"))]
        split_materialize: FxHashMap::default(),
    })
}

/// Chosen inlining plan for a single bytecode position in `build()`.
enum InlinePlan<'a> {
    Single(&'a super::OptCallee<'a>, Site),
    Poly(Vec<(&'a super::OptCallee<'a>, u32)>),
    ClassPoly {
        callee: &'a super::OptCallee<'a>,
        fid: u32,
        value: u64,
        epoch: u32,
        ways: Vec<(u32, u32, u32)>,
        is_getter: bool,
    },
    ClassArms {
        arms: Vec<(&'a super::OptCallee<'a>, &'a super::super::ClassPolyLane)>,
        is_getter: bool,
    },
    ProtoPoly {
        callee: &'a super::OptCallee<'a>,
        lane: super::super::ProtoPolyLane,
        is_getter: bool,
    },
    /// The callback of the array method `memo` (`callback_at`).
    Callback { callee: &'a super::OptCallee<'a>, fid: u32, memo: u8 },
}

/// Whether `v` is a constant that is already a property key: a primitive
/// (`ToPropertyKey` of it is asked for where it is used, as for any key), or
/// a symbol or flat string the VM vouched for (`Inputs::const_key_texts`).
fn const_is_prop_key(b: &Builder, f: &Fn, v: V) -> bool {
    if !f.is_top || !super::super::const_key_literal_enabled() {
        return false;
    }
    match b.insts[v as usize].op {
        Op::ConstI32(_) | Op::ConstF64(_) | Op::ConstBool(_) => true,
        Op::ConstTagged(bits) => {
            !Value::from_bits(bits).is_heap() || f.const_key_texts.is_some_and(|t| t.contains_key(&bits))
        }
        _ => false,
    }
}

/// The plan and shape of the `FinalizeObjectKeyed` at `ip` when the literal
/// can be made whole: each staged key is a constant whose text is the key a
/// shape the site has made holds at that place, and the static literal's
/// conditions hold (`Instr::FinalizeObject`'s baked form). The shape is made
/// again from the keys here and must be the one the site recorded.
fn keyed_literal_baked(b: &Builder, f: &Fn, ip: usize, defs: &[V], key_base: u16, count: u16) -> Option<(u64, u32)> {
    let n = count as usize;
    if !f.is_top
        || !super::super::const_key_literal_enabled()
        || !super::super::finalize_baked_enabled()
        || !crate::heap::thin_alloc_enabled()
        || n == 0
        || n >= crate::heap::PROP_INDEX_THRESHOLD
        || n > crate::bytecode::FINALIZE_STAGE_SLOTS
        || key_base as usize + 2 * n > f.p.reg_count as usize
    {
        return None;
    }
    let texts = f.const_key_texts?;
    let mut keys: Vec<&str> = Vec::with_capacity(n);
    for k in 0..count {
        match b.insts[defs[(key_base + k) as usize] as usize].op {
            Op::ConstTagged(bits) => keys.push(texts.get(&bits)?),
            _ => return None,
        }
    }
    for &(shape, plan_ptr) in f.keyed_lits?.get(&ip)? {
        // SAFETY: a plan the VM boxed for its own life (`Vm::keyed_literal_plans`).
        let plan = unsafe { &*(plan_ptr as *const crate::bytecode::StaticKeyPlan) };
        if !plan.runtime_valid() || plan.len() != n || plan.has_element_key() || shape == crate::shape::DICT {
            continue;
        }
        if !plan.keys().iter().zip(&keys).all(|(have, want)| have.as_str() == *want) {
            continue;
        }
        if f.lit_shapes.get(&(plan_ptr as usize)) == Some(&shape) {
            return Some((plan_ptr, shape));
        }
    }
    None
}

/// Only speculate on a read/add/write of the same monomorphic data slot.
/// AddT feedback alone also covers coercions. A failed string guard must
/// resume at the addition with the already evaluated left operand.
#[cfg(not(feature = "safe-sandbox"))]
fn field_string_append(b: &Builder, f: &Fn, ip: usize, defs: &[V], dst: u16, left: V) -> bool {
    let Some(&Instr::SetProp { obj, val, .. }) = f.p.code.get(ip + 1) else { return false };
    if val != dst || obj == dst || f.generic(ip) || f.generic(ip + 1)
        || f.poly.is_some_and(|p| p.contains_key(&(ip + 1)))
    {
        return false;
    }
    let Some(&(shape, slot)) = f.plan.get(&(ip + 1)) else { return false };
    let Op::LoadSlot { vals, slot: read } = b.insts[left as usize].op else { return false };
    read == slot && matches!(b.insts[vals as usize].op, Op::ShapeVals { obj: o, shape: sh }
        if o == defs[obj as usize] && sh == shape)
}

env_off_switch! {
    fn map_length_exit_enabled() = "ZIPP_NO_MAP_LENGTH_EXIT"
}

/// A loop starting at index one can skip its entire body, e.g.
/// `let keys = xs.map(key); for (let i = 1; i < xs.length; ++i) ...`.
/// Prove the short path in bytecode so it also holds if we leave optimized
/// code immediately after the call. The helper must check the *live* length
/// after invoking the callback before discarding the result.
fn map_length_exit(p: &FuncProto, ip: usize, defs: &[V]) -> bool {
    use Instr::*;
    let Some(&[
        CallWithThis { dst, this_v, argc: 1, name, .. },
        LoadInt { dst: start, val: 1 },
        GetProp { dst: len, obj, name: length },
        JumpIfNotLt { a, b, target },
    ]) = p.code.get(ip..ip + 4) else {
        return false;
    };
    // The receiver can have been copied into a temporary for the call.
    // Only accept the same SSA value, still intact at the length load.
    a == start && b == len && start != len && obj != start && obj != dst
        && dst > p.param_count && defs.get(obj as usize).is_some_and(|&v| {
            v != 0 && defs.get(this_v as usize) == Some(&v)
        })
        && p.string_constants.get(name as usize).is_some_and(|s| s == "map")
        && p.string_constants.get(length as usize).is_some_and(|s| s == "length")
        && target as usize > ip + 3
        && matches!(p.code.get(target as usize), Some(ReturnUndefined))
        && p.arguments_reg.is_none() && p.eval_sites.is_empty()
        && !p.is_generator && !p.is_async && map_length_exit_enabled()
}

/// The operands and operator of an arithmetic `i` as a BigInt one: a
/// register or, for `x++`, `-x` and `~x`, the literal that makes it binary.
fn big_operands(i: &Instr) -> Option<(BigArith, BigSide, BigSide)> {
    use BigSide::{Lit, Reg};
    Some(match *i {
        Instr::Add { a, b, .. } => (BigArith::Add, Reg(a), Reg(b)),
        Instr::Sub { a, b, .. } => (BigArith::Sub, Reg(a), Reg(b)),
        Instr::Mul { a, b, .. } => (BigArith::Mul, Reg(a), Reg(b)),
        Instr::Div { a, b, .. } => (BigArith::Div, Reg(a), Reg(b)),
        Instr::Mod { a, b, .. } => (BigArith::Mod, Reg(a), Reg(b)),
        Instr::Bitwise { a, b, op, .. } => {
            let op = match op {
                BitwiseOp::And => BigArith::And,
                BitwiseOp::Or => BigArith::Or,
                BitwiseOp::Xor => BigArith::Xor,
                BitwiseOp::Shl => BigArith::Shl,
                BitwiseOp::Shr => BigArith::Shr,
                BitwiseOp::Ushr => return None,
            };
            (op, Reg(a), Reg(b))
        }
        Instr::AddInt { a, imm, upd: true, .. } => (BigArith::Add, Reg(a), Lit(imm as i64)),
        Instr::Neg { a, .. } => (BigArith::Sub, Lit(0), Reg(a)),
        Instr::BitNot { a, .. } => (BigArith::Xor, Reg(a), Lit(-1)),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum BigSide {
    Reg(u16),
    Lit(i64),
}

/// The operands of a relational compare.
fn compare_operands(i: &Instr) -> Option<(u16, u16)> {
    match *i {
        Instr::Lt { a, b, .. }
        | Instr::Le { a, b, .. }
        | Instr::Gt { a, b, .. }
        | Instr::Ge { a, b, .. }
        | Instr::JumpIfNotLt { a, b, .. }
        | Instr::JumpIfNotLe { a, b, .. } => Some((a, b)),
        _ => None,
    }
}

/// Which registers `i` reads as numeric operands, for the feedback of a
/// failed conversion (`Vm::note_bigint_operands`).
pub(crate) fn numeric_operands(i: &Instr) -> Option<(u16, Option<u16>)> {
    let reg = |s: BigSide| match s {
        BigSide::Reg(r) => Some(r),
        BigSide::Lit(_) => None,
    };
    if let Some((a, b)) = compare_operands(i) {
        return Some((a, Some(b)));
    }
    let (_, a, b) = big_operands(i)?;
    match (reg(a), reg(b)) {
        (Some(a), b) => Some((a, b)),
        (None, Some(b)) => Some((b, None)),
        (None, None) => None,
    }
}

/// Whether `i` is of the kind the register-homed regions are made for:
/// arithmetic, control, elements and `Math`, with no call to other code. A
/// loop of nothing else needs no caches warmed before Tier O takes it
/// (`Vm::osr_direct_loop`).
pub(crate) fn plain_loop_op(i: &Instr) -> bool {
    numeric_operands(i).is_some()
        || super::super::control_targets(i).into_iter().flatten().next().is_some()
        || matches!(
            i,
            Instr::LoadInt { .. }
                | Instr::LoadConst { .. }
                | Instr::LoadBool { .. }
                | Instr::LoadUndefined { .. }
                | Instr::LoadGlobal { .. }
                | Instr::UpvalGet { .. }
                | Instr::Move { .. }
                | Instr::AddInt { .. }
                | Instr::Bitwise { .. }
                | Instr::Not { .. }
                | Instr::Eq { .. }
                | Instr::Ne { .. }
                | Instr::GetIndex { .. }
                | Instr::SetIndex { .. }
                | Instr::GetProp { .. }
                | Instr::MathOp { .. }
        )
}

/// The arithmetic and relational ops of `p` built on BigInts (`Op::BigBin`,
/// `Op::BigCmp`): those whose operands deopted holding one
/// (`ARITH_FB_BIGINT`), and those a BigInt may reach from a literal, a
/// conversion or another such op. A guess: the ops check their operands.
fn bigint_sites(
    p: &FuncProto,
    inputs: &Inputs,
    ud: &[(Vec<u16>, Option<u16>)],
    starts: &[usize],
    end_of: &dyn std::ops::Fn(usize) -> usize,
    preds: &[Vec<usize>],
) -> rustc_hash::FxHashSet<usize> {
    let code = &p.code;
    let mut out = rustc_hash::FxHashSet::default();
    if !super::opt_bigint_enabled() {
        return out;
    }
    let fed = |ip: usize| {
        inputs
            .arith_fb
            .and_then(|fb| fb.get(ip))
            .is_some_and(|b| b & super::super::ARITH_FB_BIGINT != 0)
            && (big_operands(&code[ip]).is_some() || compare_operands(&code[ip]).is_some())
    };
    let named = |name: u32| {
        p.string_constants
            .get(name as usize)
            .is_some_and(|s| matches!(s.as_str(), "getBigInt64" | "getBigUint64" | "asIntN" | "asUintN"))
    };
    let made = |i: &Instr| match *i {
        Instr::LoadBigInt { .. }
        | Instr::LoadBigIntBig { .. }
        | Instr::BigIntFrom { .. }
        | Instr::GlobalFn { op: crate::bytecode::GlobalFn::BigInt, .. } => true,
        Instr::CallMethod { name, .. } | Instr::CallWithThis { name, .. } => named(name as u32),
        _ => false,
    };
    if !(0..code.len()).any(|ip| made(&code[ip]) || fed(ip)) {
        return out;
    }
    let nregs = p.reg_count as usize;
    let stringy = |ip: usize, start: usize, r: u16| {
        (start..ip).rev().find(|&k| ud[k].1 == Some(r)).is_some_and(|k| {
            matches!(code[k], Instr::LoadConst { idx, .. } if inputs.const_strs.contains_key(&(idx as u32)))
                || matches!(code[k], Instr::Add { .. } | Instr::StrConcatChain { .. } | Instr::TypeOf { .. })
        })
    };
    // Ops an op that is one takes its operand from, and parameters.
    let mut forced: rustc_hash::FxHashSet<usize> = rustc_hash::FxHashSet::default();
    let mut entry = vec![false; nregs];
    let written = |r: u16| ud.iter().any(|u| u.1 == Some(r));
    // One op over the registers that may hold a BigInt; whether it is one.
    let step = |ip: usize, start: usize, regs: &mut [bool], forced: &rustc_hash::FxHashSet<usize>| -> bool {
        let i = &code[ip];
        let mut hit = false;
        let is = |r: u16, regs: &[bool]| regs.get(r as usize).copied().unwrap_or(false);
        let result = if let Instr::Move { src, .. } = *i {
            is(src, regs)
        } else if let Some((op, a, c)) = big_operands(i) {
            let one = |s: BigSide| match s {
                BigSide::Reg(r) => is(r, regs),
                BigSide::Lit(_) => false,
            };
            hit = fed(ip) || forced.contains(&ip) || one(a) || one(c);
            if let (true, BigArith::Add, BigSide::Reg(ra), BigSide::Reg(rc)) = (hit, op, a, c) {
                // `text + big` is a string.
                hit = fed(ip)
                    || (one(a) && one(c))
                    || (!is_generic(inputs.generic, ip as u32) && !stringy(ip, start, ra) && !stringy(ip, start, rc));
            }
            hit
        } else {
            if let Some((a, c)) = compare_operands(i) {
                hit = fed(ip) || is(a, regs) || is(c, regs);
            }
            made(i)
        };
        if let Some(d) = ud[ip].1 {
            if let Some(slot) = regs.get_mut(d as usize) {
                *slot = result;
            }
        }
        hit
    };
    let nb = starts.len();
    // Each round adds an op or a parameter; a few reach through any code
    // worth it.
    for _ in 0..8 {
        let mut ins = vec![vec![false; nregs]; nb];
        let mut outs = ins.clone();
        ins[0].clone_from(&entry);
        let mut again = true;
        while again {
            again = false;
            for k in 0..nb {
                let mut regs = ins[k].clone();
                for &q in &preds[k] {
                    regs.iter_mut().zip(&outs[q]).for_each(|(r, &o)| *r |= o);
                }
                ins[k].clone_from(&regs);
                for ip in starts[k]..end_of(k) {
                    step(ip, starts[k], &mut regs, &forced);
                }
                if regs != outs[k] {
                    outs[k] = regs;
                    again = true;
                }
            }
        }
        out.clear();
        let before = (forced.len(), entry.iter().filter(|&&e| e).count());
        for k in 0..nb {
            let mut regs = ins[k].clone();
            for ip in starts[k]..end_of(k) {
                let had = regs.clone();
                if !step(ip, starts[k], &mut regs, &forced) {
                    continue;
                }
                out.insert(ip);
                // Both operands of an arithmetic one are BigInts, `+` aside.
                let Some((op, a, c)) = big_operands(&code[ip]) else { continue };
                if op == BigArith::Add && !fed(ip) {
                    continue;
                }
                for s in [a, c] {
                    let BigSide::Reg(r) = s else { continue };
                    if had.get(r as usize).copied().unwrap_or(true) {
                        continue;
                    }
                    match (starts[k]..ip).rev().find(|&j| ud[j].1 == Some(r)) {
                        Some(j) if big_operands(&code[j]).is_some() => {
                            forced.insert(j);
                        }
                        None if r >= 1 && r <= p.param_count && !written(r) => {
                            entry[r as usize] = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        if before == (forced.len(), entry.iter().filter(|&&e| e).count()) {
            break;
        }
    }
    out
}

/// The key of the instance `b.virts[k]` that `f` names `name`.
fn virt_key<'a>(b: &Builder, k: usize, f: &Fn<'a>, name: u32) -> Option<&'a String> {
    let key = f.p.string_constants.get(name as usize)?;
    if is_private(f.p, name) {
        return b.virts[k].plan.priv_key(f.func_id as u32, key);
    }
    Some(key)
}

/// [`translate`] of an op on an instance under construction (`Builder::virts`),
/// or of one only a constructor holds. `None`: any other op. `Some(None)`: one
/// that cannot be built, as there.
fn translate_virt(
    b: &mut Builder,
    f: &Fn,
    ip: usize,
    ins: &Instr,
    defs: &mut [V],
    fs: &mut FsCtx,
) -> Option<Option<Flow>> {
    let virt = |b: &Builder, v: V| b.virts.iter().rposition(|x| x.this == v);
    let next = Some(Some(Flow::Next));
    match *ins {
        Instr::SetProp { obj, name, val, .. } | Instr::DefineField { obj, name, val } => {
            let Some(k) = virt(b, defs[obj as usize]) else {
                let site = f.static_site(ip).filter(|_| matches!(ins, Instr::SetProp { .. }));
                return Some(b.static_store_later(site, obj, val, defs, fs));
            };
            let Some(key) = virt_key(b, k, f, name) else {
                return Some(None);
            };
            let v = defs[val as usize];
            let fields = &mut b.virts[k].fields;
            match fields.iter_mut().find(|(have, _)| have == key) {
                Some(field) => field.1 = v,
                None => fields.push((key.clone(), v)),
            }
            next
        }
        Instr::GetProp { dst, obj, name } => {
            let Some(k) = virt(b, defs[obj as usize]) else {
                if !b.static_pending() {
                    return None;
                }
                let Some(site) = f.static_site_of(ip, b, defs[obj as usize]) else {
                    let shaped = f.plan.contains_key(&ip)
                        || f.poly.is_some_and(|m| m.contains_key(&ip))
                        || f.const_props.is_some_and(|m| m.contains_key(&ip))
                        || f.math_reads.contains_key(&ip)
                        || f.callee_sites.is_some_and(|m| m.contains_key(&ip));
                    return if shaped { None } else { Some(None) };
                };
                let v = b.pending(Dest::of(site))?;
                let s = fs.id(b, defs);
                let o = b.tagged(defs[obj as usize]);
                b.static_vals(o, site, s);
                defs[dst as usize] = v;
                return next;
            };
            let Some(key) = virt_key(b, k, f, name) else {
                return Some(None);
            };
            let Some(&(_, v)) = b.virts[k].fields.iter().find(|(have, _)| have == key) else {
                return Some(None);
            };
            defs[dst as usize] = v;
            next
        }
        // Only a field that is there can be assigned.
        Instr::SetPrivate { obj, name, val } => {
            let Some(k) = virt(b, defs[obj as usize]) else {
                return Some(b.static_store_later(f.static_site(ip), obj, val, defs, fs));
            };
            let Some(key) = virt_key(b, k, f, name) else {
                return Some(None);
            };
            let v = defs[val as usize];
            let Some(field) = b.virts[k].fields.iter_mut().find(|(have, _)| have == key) else {
                return Some(None);
            };
            field.1 = v;
            next
        }
        Instr::CallMethod { dst, obj, name, arg_base, argc } => {
            let k = virt(b, defs[obj as usize])?;
            let key = &f.p.string_constants[name as usize];
            let method = |v: &Virt| {
                let own = v.fields.iter().any(|(have, _)| have == key);
                v.plan.methods.iter().find(|(have, _)| have == key && !own).map(|m| m.1)
            };
            let Some((body, callee)) = method(&b.virts[k]).and_then(|m| Some((m, f.callees.get(&m.fid)?))) else {
                return Some(None);
            };
            let s = fs.id(b, defs);
            let args: Vec<V> = (0..argc).map(|a| defs[(arg_base + a) as usize]).collect();
            let value = b.konst(Op::ConstTagged(body.bits), Rep::Tagged);
            let blame = f.i32_spec_for_inline(ip);
            let depth = f.inline_depth + 1;
            let this = defs[obj as usize];
            match b.inline_call(callee, body.fid, Some(value), this, &args, s, blame, f.callees, depth, None) {
                Some(v) => defs[dst as usize] = v,
                None => return Some(None),
            }
            next
        }
        Instr::ThisCheck { src } if virt(b, defs[src as usize]).is_some() => next,
        Instr::SuperCtorFetch { dst, .. } if f.ctor.is_some() => {
            defs[dst as usize] = b.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
            next
        }
        Instr::SuperCtor { arg_base, argc, .. } => {
            let (k, level) = f.ctor?;
            let (this, plan) = (b.virts[k].this, b.virts[k].plan);
            // The second `super(...)` of one construction throws.
            if defs[0] != b.virts[k].unmade {
                return Some(None);
            }
            let s = fs.id(b, defs);
            let args: Vec<V> = (0..argc).map(|a| defs[(arg_base + a) as usize]).collect();
            let blame = f.i32_spec_for_inline(ip);
            let made = b.construct_level(k, level + 1, &args, s, blame, f.callees, f.inline_depth - 1).and_then(|()| {
                b.mark_level(k, level);
                let Some(fields) = plan.levels[level].fields else { return Some(()) };
                b.construct_body(k, None, fields, this, &[], s, blame, f.callees, f.inline_depth - 1)
            });
            if made.is_none() {
                return Some(None);
            }
            defs[0] = this;
            next
        }
        Instr::LoadNewTarget { dst } => {
            let (k, _) = f.ctor?;
            let bits = b.virts[k].plan.lane.callee_bits;
            defs[dst as usize] = b.konst(Op::ConstTagged(bits), Rep::Tagged);
            next
        }
        // A constructor leaves with its instance made.
        Instr::ReturnUndefined if f.ctor.is_some_and(|(k, _)| defs[0] != b.virts[k].this) => Some(None),
        Instr::Return { .. } if f.ctor.is_some() => Some(None),
        Instr::StoreGlobal { idx, src } | Instr::StoreGlobalStrict { idx, src } | Instr::StoreGlobalResolved { idx, src } => {
            if !b.virts[0].top {
                return Some(None);
            }
            let v = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            b.push_out(Op::GuardGlobalSet(idx), Rep::Void, Some(s));
            b.write_later(Dest::Global(idx), v);
            next
        }
        Instr::LoadGlobal { dst, idx } | Instr::LoadGlobalOrUndefined { dst, idx } => {
            defs[dst as usize] = b.pending(Dest::Global(idx))?;
            next
        }
        // Nothing else outside the instance is written.
        Instr::UpvalSet { .. } | Instr::SetIndex { .. } => Some(None),
        _ => None,
    }
}

/// One op of `f` at `ip` into the current block. `inline`: the call site's
/// callee(s), inlined. `None` when the op is not one Tier O builds.
fn translate(
    b: &mut Builder,
    f: &Fn,
    ip: usize,
    ins: &Instr,
    defs: &mut [V],
    fs: &mut FsCtx,
    inline: Option<&InlinePlan>,
    partial: Option<PartialSite<'_>>,
) -> Option<Flow> {
    let undefined_bits = Value::UNDEFINED.bits();
    if f.is_top {
        if let Some(k) = b.iter_elems.iter().position(|e| e.at == ip) {
            let e = b.iter_elems.swap_remove(k);
            b.iter_element(&e, defs);
        }
    }
    if f.big.is_some_and(|s| s.contains(&ip)) {
        if let (Some((op, x, y)), Some(dst)) = (big_operands(ins), dst_of(ins)) {
            let side = |b: &mut Builder, s: BigSide| match s {
                BigSide::Reg(r) => b.tagged(defs[r as usize]),
                BigSide::Lit(n) => {
                    let v = Value::small_bigint(n as i128).expect("an i32 literal");
                    b.konst(Op::ConstTagged(v.bits()), Rep::Tagged)
                }
            };
            let (x, y) = (side(b, x), side(b, y));
            if let Some(v) = b.big_raw_bit(op, x, y) {
                defs[dst as usize] = v;
                return Some(Flow::Next);
            }
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::BigBin(op, x, y), Rep::Tagged, Some(s));
            return Some(Flow::Next);
        }
    }
    if !b.virts.is_empty() {
        if let Some(flow) = translate_virt(b, f, ip, ins, defs, fs) {
            return flow;
        }
    }
    match *ins {
        Instr::LoadBigInt { dst, .. } | Instr::LoadBigIntBig { dst, .. } => {
            let bits = match *ins {
                Instr::LoadBigInt { value, .. } => Value::small_bigint(value.get()).map(Value::bits),
                _ => None,
            };
            let bits = bits.or_else(|| f.strs?.get(&(BIG_LIT_BIT | ip as u32)).copied())?;
            defs[dst as usize] = b.konst(Op::ConstTagged(bits), Rep::Tagged);
        }
        Instr::LoadInt { dst, val } => defs[dst as usize] = b.konst(Op::ConstI32(val), Rep::I32),
        Instr::LoadConst { dst, idx } => {
            let c = f.p.constants[idx as usize];
            defs[dst as usize] = if c.is_int() {
                b.konst(Op::ConstI32(c.as_int()), Rep::I32)
            } else if c.is_number() {
                b.konst(Op::ConstF64(c.as_f64()), Rep::F64)
            } else {
                // A string the VM roots for its life.
                let bits = *f.strs?.get(&(idx as u32))?;
                b.konst(Op::ConstTagged(bits), Rep::Tagged)
            };
        }
        Instr::UpvalGet { dst, idx } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = if f.is_top {
                b.push_out(Op::UpvalGet(idx), Rep::Tagged, Some(s))
            } else {
                let cv = f.callee_v?;
                b.push_out(
                    Op::CalleeUpvalGet {
                        callee: cv,
                        idx,
                        n_upvals: f.p.upvalues.len() as u16,
                        is_vals: f.p.upvalues_are_vals(),
                    },
                    Rep::Tagged,
                    Some(s),
                )
            };
        }
        Instr::StoreGlobal { idx, src }
        | Instr::StoreGlobalStrict { idx, src }
        | Instr::StoreGlobalResolved { idx, src } => {
            let x = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            b.push_out(Op::StoreGlobal(idx, x), Rep::Void, Some(s));
        }
        Instr::SetProp { obj, name, val, .. } if is_priv_hash(f.p, name) && f.static_site(ip).is_none() => {
            let o = b.tagged(defs[obj as usize]);
            let x = b.tagged(defs[val as usize]);
            let s = fs.id_priv(b, defs, f);
            if let Some((vals, slot)) = f.priv_site(ip).and_then(|l| b.priv_vals(l, o, s)) {
                b.push_out(Op::StoreSlot { vals, obj: o, val: x, slot }, Rep::Void, None);
                return Some(Flow::Next);
            }
            if !f.is_top {
                return None;
            }
            let packed = obj as u64 | (val as u64) << 16 | (name as u64) << 32 | 2u64 << 56;
            b.push_out(
                Op::SetPriv {
                    obj: o,
                    val: x,
                    ip: ip as u32,
                    packed,
                    is_init: true,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::SetPrivate { obj, name, val } if f.static_site(ip).is_none() => {
            let o = b.tagged(defs[obj as usize]);
            let x = b.tagged(defs[val as usize]);
            let s = fs.id_priv(b, defs, f);
            if let Some((vals, slot)) = f.priv_site(ip).and_then(|l| b.priv_vals(l, o, s)) {
                b.push_out(Op::StoreSlot { vals, obj: o, val: x, slot }, Rep::Void, None);
                return Some(Flow::Next);
            }
            if !f.is_top {
                return None;
            }
            let packed = obj as u64 | (val as u64) << 16 | (name as u64) << 32 | 1u64 << 56;
            b.push_out(
                Op::SetPriv {
                    obj: o,
                    val: x,
                    ip: ip as u32,
                    packed,
                    is_init: false,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::SetProp { obj, val, .. } | Instr::SetPrivate { obj, val, .. } if f.static_site(ip).is_some() => {
            let site = f.static_site(ip)?;
            let s = fs.id(b, defs);
            let o = b.tagged(defs[obj as usize]);
            let x = b.tagged(defs[val as usize]);
            let vals = b.static_vals(o, site, s);
            b.push_out(Op::StoreSlot { vals, obj: o, val: x, slot: site.slot }, Rep::Void, None);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        Instr::SetProp { obj, val, .. } if !f.is_top => {
            let s = fs.id(b, defs);
            let o = b.tagged(defs[obj as usize]);
            let (shape, slot) = match b.recv_shape {
                Some((recv, shape)) if recv == o => (shape, store_slot(f.plan, f.poly, ip, shape)?),
                _ => *f.plan.get(&ip)?,
            };
            let x = b.tagged(defs[val as usize]);
            // ShapeVals guards before StoreSlot so any mismatch/freeze deopts
            // cleanly to `call_fs` with zero mutation (Step 39B).
            let vals = b.shape_vals(o, shape, s);
            b.push_out(Op::StoreSlot { vals, obj: o, val: x, slot }, Rep::Void, None);
        }
        Instr::SetProp { obj, name, val, .. } => {
            let s = fs.id(b, defs);
            let packed = ((name as u64) << 32) | ((obj as u64) << 16) | val as u64;
            let slow = |defs: &[V]| Op::CallOut {
                helper: helper(crate::vm::jit_set_prop_slow as *const ()),
                ip: ip as u32,
                packed,
                argc: 0,
                lane: CallLane::SetProp {
                    obj,
                    obj_v: defs[obj as usize],
                    val,
                    val_v: defs[val as usize],
                    name,
                    is_last_index: f.p.string_constants.get(name as usize).is_some_and(|k| k == "lastIndex"),
                },
            };
            if let Some(InlinePlan::ClassArms { arms, .. }) = inline {
                let o = b.tagged(defs[obj as usize]);
                let x = defs[val as usize];
                b.inline_class_arms(arms, o, &[x], s, f.i32_spec_for_inline(ip), slow(defs), true, f.callees)?;
            } else if let Some(ways) = f.poly.and_then(|m| m.get(&ip)) {
                let o = b.tagged(defs[obj as usize]);
                let x = b.tagged(defs[val as usize]);
                b.push_out(
                    Op::SetPropPoly {
                        obj: o,
                        val: x,
                        ways: ways.clone(),
                        ip: ip as u32,
                        packed,
                    },
                    Rep::Void,
                    Some(s),
                );
            } else {
                match f.plan.get(&ip) {
                    Some(&(shape, slot)) => {
                        let o = b.tagged(defs[obj as usize]);
                        let x = b.tagged(defs[val as usize]);
                        if !f.generic(ip) && (f.multi_prop.get(ip).copied().unwrap_or(false) || b.has_shape_memo(o, shape)) {
                            let vals = b.shape_vals(o, shape, s);
                            b.push_out(Op::StoreSlot { vals, obj: o, val: x, slot }, Rep::Void, None);
                        } else {
                            b.push_out(
                                Op::SetPropShape {
                                    obj: o,
                                    val: x,
                                    shape,
                                    slot,
                                    ip: ip as u32,
                                    packed,
                                },
                                Rep::Void,
                                Some(s),
                            );
                        }
                    }
                    None if f.is_top && f.add_sets.is_some_and(|m| m.contains(&ip)) => {
                        let o = b.tagged(defs[obj as usize]);
                        let x = b.tagged(defs[val as usize]);
                        b.push_out(
                            Op::SetPropAdd {
                                obj: o,
                                val: x,
                                ip: ip as u32,
                                packed,
                            },
                            Rep::Void,
                            Some(s),
                        );
                    }
                    None => {
                        b.push_out(slow(defs), Rep::Void, Some(s));
                    }
                }
            }
        }
        Instr::New {
            dst,
            callee,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            let packed = ((callee as u64) << 16) | arg_base as u64;
            if let Some(site) = f.news.get(&ip).filter(|_| !f.is_top || b.new_at.contains(&ip)) {
                let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                match b.inline_new(f, ip, site.plan, defs[callee as usize], &args, s, packed) {
                    Some(v) => defs[dst as usize] = v,
                    None => {
                        // The innermost one that failed is the one to blame.
                        if !std::mem::replace(&mut b.new_failed, true) {
                            site.off.set(true);
                        }
                        return None;
                    }
                }
                return Some(Flow::Next);
            }
            let op = match f.new_lanes.and_then(|m| m.get(&ip)) {
                Some(&lane) => Op::NewLane {
                    lane,
                    callee,
                    arg_base,
                    dst,
                    ip: ip as u32,
                    packed,
                    argc,
                },
                None => match (argc == 0).then(|| f.new_empty_colls.and_then(|m| m.get(&ip)).copied()).flatten() {
                    Some((ctor_bits, is_set)) => Op::NewEmptyColl {
                        callee: b.tagged(defs[callee as usize]),
                        ctor_bits,
                        is_set,
                        inlined: !f.is_top,
                        ip: ip as u32,
                        packed,
                    },
                    None if argc <= 255 => Op::NewClass {
                        callee,
                        arg_base,
                        ip: ip as u32,
                        packed,
                        argc,
                    },
                    None => Op::CallOut {
                        helper: helper(crate::vm::jit_new_ic as *const ()),
                        ip: ip as u32,
                        packed,
                        argc,
                        lane: CallLane::None,
                    },
                },
            };
            defs[dst as usize] = b.push_out(op, Rep::Tagged, Some(s));
        }
        Instr::LoadClassValue { dst, class_id } if !f.generic(ip) && f.class_values.is_some_and(|m| m.contains_key(&class_id)) => {
            let (bits, epoch) = f.class_values.expect("checked")[&class_id];
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::ClassConst { bits, epoch }, Rep::Tagged, Some(s));
        }
        Instr::LoadClassValue { dst, class_id } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_load_class_value_ic as *const ()),
                    ip: ip as u32,
                    packed: class_id as u64 | crate::vm::LOAD_CLASS_FROM_TIER_C,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::Mod { dst, a, b: c }
            if f.is_top
                && f.i32_spec_why(ip).is_some()
                && matches!(b.rep(defs[a as usize]), Rep::I32 | Rep::Tagged)
                && matches!(b.rep(defs[c as usize]), Rep::I32 | Rep::Tagged) =>
        {
            // As `AddI`: any other remainder makes the site `ModF`.
            let why = f.i32_spec_why(ip).expect("checked");
            let x = b.i32_exact(defs[a as usize], why, fs, defs);
            let y = b.i32_exact(defs[c as usize], why, fs, defs);
            let s = fs.id_why(b, defs, why);
            defs[dst as usize] = b.push_out(Op::ModI(x, y), Rep::I32, Some(s));
        }
        Instr::Mod { dst, a, b: c } => {
            let x = b.f64(defs[a as usize], fs, defs);
            let y = b.f64(defs[c as usize], fs, defs);
            defs[dst as usize] = b.emit(Op::ModF(x, y), Rep::F64);
        }
        Instr::MathOp {
            dst,
            op,
            callee,
            this_v,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            if math_called(op, argc) {
                defs[dst as usize] = b.push_out(
                    Op::CallOut {
                        helper: helper(crate::vm::jit_cold_op_ic as *const ()),
                        ip: ip as u32,
                        packed: 0,
                        argc: crate::vm::COLD_OP_MATH as u16,
                        lane: CallLane::None,
                    },
                    Rep::Tagged,
                    Some(s),
                );
                return Some(Flow::Next);
            }
            let g = f.math?;
            if callee == crate::bytecode::NO_REG {
                b.push_out(
                    Op::MathGuard {
                        recv: None,
                        gidx: this_v as u32,
                        op: op as u8,
                    },
                    Rep::Void,
                    Some(s),
                );
            } else {
                // The callee a fused `Math.<op>` read made is proven already.
                let want = g.op_callee_bits[op as usize];
                let cv = defs[callee as usize];
                if !matches!(b.insts[cv as usize].op, Op::ConstTagged(bits) if bits == want) {
                    let cv = b.tagged(cv);
                    b.push_out(Op::GuardCallee { v: cv, op }, Rep::Void, Some(s));
                }
            }
            let x = defs[arg_base as usize];
            let args = arg_base as usize..(arg_base + argc) as usize;
            let int = defs[args.clone()].iter().all(|&v| b.rep(v) == Rep::I32);
            defs[dst as usize] = if matches!(op, MathFn::Min | MathFn::Max) {
                // Every argument is a Number before any is compared.
                let max = matches!(op, MathFn::Max);
                let nums: Vec<V> =
                    args.map(|r| if int { defs[r] } else { b.f64(defs[r], fs, defs) }).collect();
                let mut m = nums[0];
                for &y in &nums[1..] {
                    m = if int {
                        b.emit(Op::MinMaxI(max, m, y), Rep::I32)
                    } else {
                        b.emit(Op::MinMaxF(max, m, y), Rep::F64)
                    };
                }
                m
            } else if int && math_keeps_int(op) {
                x
            } else if matches!(op, MathFn::Clz32) {
                let xi = b.i32(x, fs, defs);
                b.emit(Op::Clz32(xi), Rep::I32)
            } else if argc == 3 {
                let [x, y, z] = [0, 1, 2].map(|k| b.f64(defs[arg_base as usize + k], fs, defs));
                b.emit(Op::Hypot3(x, y, z), Rep::F64)
            } else if argc == 2 {
                let y = defs[arg_base as usize + 1];
                if matches!(op, MathFn::Imul) {
                    let xi = b.i32(x, fs, defs);
                    let yi = b.i32(y, fs, defs);
                    b.emit(Op::ImulI(xi, yi), Rep::I32)
                } else {
                    let xf = b.f64(x, fs, defs);
                    let yf = b.f64(y, fs, defs);
                    if matches!(op, MathFn::Pow) {
                        b.pow(xf, yf)
                    } else {
                        b.emit(Op::MathCall2(op, xf, yf), Rep::F64)
                    }
                }
            } else {
                let xf = b.f64(x, fs, defs);
                if math_f1_inline(op) {
                    b.emit(Op::MathF1(op, xf), Rep::F64)
                } else {
                    b.emit(Op::MathCall1(op, xf), Rep::F64)
                }
            };
        }
        Instr::LoadBool { dst, val } => defs[dst as usize] = b.konst(Op::ConstBool(val), Rep::Bool),
        Instr::LoadNull { dst } => defs[dst as usize] = b.konst(Op::ConstTagged(Value::NULL.bits()), Rep::Tagged),
        Instr::LoadUndefined { dst } => defs[dst as usize] = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged),
        Instr::LoadGlobal { dst, idx } => {
            if let Some(&bits) = f.const_globals.get(&idx) {
                if b.folded_globals.contains(&idx) {
                    let s = fs.id(b, defs);
                    b.route_guard(s);
                }
                defs[dst as usize] = b.const_val(bits);
            } else {
                let s = fs.id(b, defs);
                defs[dst as usize] = if f.slow_global_loads.is_some_and(|set| set.contains(&idx)) {
                    b.push_out(Op::LoadGlobalSlow { idx, ip: ip as u32 }, Rep::Tagged, Some(s))
                } else {
                    b.load_global(idx, s)
                };
            }
        }
        Instr::Move { dst, src } => defs[dst as usize] = defs[src as usize],
        #[cfg(not(feature = "safe-sandbox"))]
        Instr::Add { dst, a, b: c }
            if !f.is_top
                && crate::vm::opt_partial_inline_setprop_enabled()
                && (f.addt.is_some_and(|set| set.contains(&ip))
                    || matches!(
                        b.insts[defs[a as usize] as usize].op,
                        Op::StringFromChar { .. } | Op::AddStrPure(..) | Op::StrCase { .. }
                    )
                    || matches!(
                        b.insts[defs[c as usize] as usize].op,
                        Op::StringFromChar { .. } | Op::AddStrPure(..) | Op::StrCase { .. }
                    )) =>
        {
            let x = b.tagged(defs[a as usize]);
            let y = b.tagged(defs[c as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::AddStrPure(x, y, StrAddMode::Inline), Rep::Tagged, Some(s));
        }
        Instr::Add { dst, a, b: c } if f.addt.is_some_and(|s| s.contains(&ip)) => {
            let x = b.tagged(defs[a as usize]);
            let y = b.tagged(defs[c as usize]);
            let s = fs.id(b, defs);
            let op = Op::AddT(x, y);
            #[cfg(not(feature = "safe-sandbox"))]
            let op = if f.is_top && super::opt_field_string_append_enabled()
                && field_string_append(b, f, ip, defs, dst, x)
            {
                Op::AddStrPure(x, y, StrAddMode::Field)
            } else {
                op
            };
            defs[dst as usize] = b.push_out(op, Rep::Tagged, Some(s));
        }
        Instr::UpvalSet { idx, src } => {
            let x = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            if f.is_top {
                b.push_out(Op::UpvalSet(idx, x), Rep::Void, Some(s));
            } else {
                let cv = f.callee_v?;
                b.push_out(
                    Op::CalleeUpvalSet {
                        callee: cv,
                        idx,
                        n_upvals: f.p.upvalues.len() as u16,
                        val: x,
                    },
                    Rep::Void,
                    Some(s),
                );
            }
        }
        Instr::GetIterator { dst, src } if f.iter_arrays.get(ip).is_some_and(|&k| k != 0) => {
            defs[dst as usize] = b.built_in_array(defs[src as usize], fs, defs);
        }
        Instr::IterPrime { dst, .. } if f.iter_arrays.get(ip).is_some_and(|&k| k != 0) => {
            defs[dst as usize] = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged);
        }
        Instr::GetIterator { dst, src } | Instr::IterPrime { dst, iter: src } => {
            let s = fs.id(b, defs);
            if f.is_top && f.generic(ip) && super::opt_iter_generic_enabled() {
                let h = if matches!(*ins, Instr::GetIterator { .. }) {
                    crate::vm::jit_get_iterator_full as *const ()
                } else {
                    crate::vm::jit_iter_prime_full as *const ()
                };
                defs[dst as usize] = b.push_out(
                    Op::CallOut {
                        helper: helper(h),
                        ip: ip as u32,
                        packed: src as u64,
                        argc: 0,
                        lane: CallLane::None,
                    },
                    Rep::Tagged,
                    Some(s),
                );
            } else {
                let x = b.tagged(defs[src as usize]);
                let h = if matches!(*ins, Instr::GetIterator { .. }) {
                    crate::vm::jit_get_iterator as *const ()
                } else {
                    crate::vm::jit_iter_prime as *const ()
                };
                defs[dst as usize] = b.push_out(
                    Op::IterPure {
                        helper: helper(h),
                        src: x,
                    },
                    Rep::Tagged,
                    Some(s),
                );
            }
        }
        Instr::IterNext {
            value_dst,
            done_dst,
            iter,
            idx,
            next,
            pair,
        } => {
            if let Some(kind) = f.iter_arrays.get(ip).and_then(|k| k.checked_sub(1)) {
                let arr = b.tagged(defs[iter as usize]);
                let key = b.i32(defs[idx as usize], fs, defs);
                let s = fs.id_elem_kind(b, defs, true);
                let value = match kind {
                    ELEM_INTS => fs.id_why(b, defs, ip as u32 | SPEC_I32_BIT),
                    ELEM_NUMS => fs.id_why(b, defs, ip as u32 | SPEC_ANY_BIT),
                    _ => s,
                };
                let base = b.push_out(Op::ArrBase(arr), Rep::Raw, Some(s));
                let len = b.push_out(Op::ArrLen { obj: arr, base }, Rep::Raw, Some(s));
                let more = b.emit(Op::CmpI(Cmp::Lt, key, len), Rep::Bool);
                b.iter_more = Some((ip + 1, more));
                b.iter_elems.push(IterElem {
                    at: ip + 2,
                    regs: [value_dst, done_dst, idx],
                    arr,
                    base,
                    len,
                    key,
                    kind,
                    state: value,
                });
                defs[idx as usize] = key;
                defs[done_dst as usize] = b.konst(Op::ConstTagged(Value::TRUE.bits()), Rep::Tagged);
                return Some(Flow::Next);
            }
            let s = fs.id(b, defs);
            let packed = (iter as u64) << 48 | (next as u64) << 32 | (value_dst as u64) << 16 | done_dst as u64;
            b.push_out(
                Op::IterStep {
                    ip: ip as u32,
                    packed,
                    value_dst,
                    done_dst,
                    iter,
                    idx,
                    pair,
                },
                Rep::Void,
                Some(s),
            );
            for r in [value_dst, done_dst, idx] {
                defs[r as usize] = b.push_out(Op::WindowLoad(r), Rep::Tagged, None);
            }
        }
        Instr::NewArray { dst, arg_base, argc } => {
            let s = fs.id(b, defs);
            let window = u64::from(f.p.reg_count.max(1));
            let a = window << 32 | (arg_base as u64) << 16 | argc as u64;
            let op = if (argc as usize) <= crate::heap::READY_ARRAY_CAP
                && (arg_base as usize + argc as usize) <= f.p.reg_count as usize
            {
                let vals: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                Op::NewArrayLit {
                    vals,
                    ip: ip as u32,
                    a,
                    b: 0,
                    inlined: !f.is_top,
                }
            } else {
                Op::AllocOut {
                    helper: helper(crate::vm::jit_new_array as *const ()),
                    ip: ip as u32,
                    a,
                    b: 0,
                }
            };
            defs[dst as usize] = b.push_out(op, Rep::Tagged, Some(s));
        }
        Instr::FinalizeObject {
            dst,
            plan,
            val_base,
            count,
        } => {
            let s = fs.id(b, defs);
            let window = u64::from(f.p.reg_count.max(1));
            // Tier C's baked form (`proto_mem`'s `FinalizeObject`): the
            // plan's keys folded into the shape it makes.
            let baked = f.p.static_key_plans.get(plan as usize).filter(|pl| {
                super::super::finalize_baked_enabled()
                    && crate::heap::thin_alloc_enabled()
                    && pl.runtime_valid()
                    && pl.len() == count as usize
                    && !pl.has_element_key()
                    && (count as usize) < crate::heap::PROP_INDEX_THRESHOLD
                    && val_base as usize + count as usize <= f.p.reg_count as usize
            });
            let baked = baked.and_then(|pl| {
                let shape = *f.lit_shapes.get(&(pl as *const crate::bytecode::StaticKeyPlan as usize))?;
                Some((pl, shape))
            });
            if let Some((pl, shape)) = baked {
                if !f.is_top && shape == crate::shape::DICT {
                    return None;
                }
                let vals: Vec<V> = (0..count).map(|k| defs[(val_base + k) as usize]).collect();
                defs[dst as usize] = b.push_out(
                    Op::Literal {
                        inlined: !f.is_top,
                        plan_ptr: pl as *const crate::bytecode::StaticKeyPlan as u64,
                        shape,
                        val_base,
                        count,
                        ip: ip as u32,
                        vals,
                    },
                    Rep::Tagged,
                    Some(s),
                );
                return Some(Flow::Next);
            }
            if !f.is_top {
                // Only the root frame owns the contiguous staging registers.
                return None;
            }
            defs[dst as usize] = b.push_out(
                Op::AllocOut {
                    helper: helper(crate::vm::jit_finalize_object as *const ()),
                    ip: ip as u32,
                    a: f.func_id << 32 | plan as u64,
                    b: window << 32 | (val_base as u64) << 16 | count as u64,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::GetIndex { dst, obj, key }
            if ta_kind_at(f.ta_kinds, f.generic, ip)
                .is_some_and(|kind| kind != ELEM_ARRAY || !b.elided_array(defs[obj as usize])) =>
        {
            let kind = ta_kind_at(f.ta_kinds, f.generic, ip)?;
            let o = b.tagged(defs[obj as usize]);
            let key = b.index_key(defs[key as usize]);
            let s = fs.id_elem_kind(b, defs, f.is_top);
            if (ELEM_INTS..=ELEM_ARRAY).contains(&kind) {
                let base = b.push_out(Op::ArrBase(o), Rep::Raw, Some(s));
                let len = b.push_out(Op::ArrLen { obj: o, base }, Rep::Raw, Some(s));
                let s = match kind {
                    // A callee's op is not known apart: its call is blamed.
                    _ if !f.is_top => s,
                    ELEM_INTS => fs.id_why(b, defs, ip as u32 | SPEC_I32_BIT),
                    ELEM_NUMS => fs.id_why(b, defs, ip as u32 | SPEC_ANY_BIT),
                    _ => s,
                };
                defs[dst as usize] = b.push_out(Op::ArrGet { obj: o, base, len, key, full: false }, ta_rep(kind), Some(s));
                return Some(Flow::Next);
            }
            let base = b.push_out(Op::TaBase { obj: o, kind }, Rep::Raw, Some(s));
            let len = b.push_out(Op::TaLen { obj: o, base, kind }, Rep::Raw, Some(s));
            let rep = if kind <= 6 { Rep::I32 } else { Rep::F64 };
            let v = b.push_out(Op::TaGet { obj: o, base, len, key, kind }, rep, Some(s));
            defs[dst as usize] = if kind == 6 {
                let zero = b.konst(Op::ConstI32(0), Rep::I32);
                b.emit(Op::UshrF(v, zero), Rep::F64)
            } else {
                v
            };
        }
        Instr::SetIndex { obj, key, val } if ta_kind_at(f.ta_kinds, f.generic, ip).is_some() => {
            let kind = ta_kind_at(f.ta_kinds, f.generic, ip)?;
            let o = b.tagged(defs[obj as usize]);
            let key = b.index_key(defs[key as usize]);
            let val = defs[val as usize];
            if (ELEM_INTS..=ELEM_ARRAY).contains(&kind) {
                let val = if b.rep(val) == Rep::F64 { val } else { b.tagged(val) };
                let s = fs.id_elem_kind(b, defs, f.is_top);
                let base = b.push_out(Op::ArrBase(o), Rep::Raw, Some(s));
                let len = b.push_out(Op::ArrLen { obj: o, base }, Rep::Raw, Some(s));
                b.push_out(Op::ArrSet { obj: o, base, len, key, val }, Rep::Void, Some(s));
                return Some(Flow::Next);
            }
            let val = match kind {
                2 if b.rep(val) != Rep::I32 => b.f64(val, fs, defs),
                0..=6 => b.i32(val, fs, defs),
                _ => b.f64(val, fs, defs),
            };
            let s = fs.id_elem_kind(b, defs, f.is_top);
            let base = b.push_out(Op::TaBase { obj: o, kind }, Rep::Raw, Some(s));
            let len = b.push_out(Op::TaLen { obj: o, base, kind }, Rep::Raw, Some(s));
            b.push_out(Op::TaSet { obj: o, base, len, key, val, kind }, Rep::Void, Some(s));
        }
        Instr::GetIndex { dst, obj, key } => {
            let o = b.tagged(defs[obj as usize]);
            let k = b.index_key(defs[key as usize]);
            let s = fs.id(b, defs);
            let ta = if f.is_top {
                f.ta_regs.iter().position(|&r| r == obj).map(|k| k as u8)
            } else if let Some(&slot) = b.inlined_ta.get(&(f.func_id, obj)) {
                Some(slot)
            } else if (b.ta_count as usize) < MAX_TA_RECORDS {
                let slot = b.ta_count;
                b.ta_count += 1;
                b.inlined_ta.insert((f.func_id, obj), slot);
                Some(slot)
            } else {
                None
            };
            defs[dst as usize] = b.push_out(
                Op::GetIndex {
                    obj: o,
                    key: k,
                    ip: ip as u32,
                    packed: obj as u64 | (key as u64) << 16,
                    ta,
                    inlined: !f.is_top,
                    f64_ok: f.is_top && !f.generic(ip),
                    keyed: f.keyed_get.and_then(|m| m.get(&ip)).cloned(),
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::SetIndex { obj, key, val } if f.is_top && appends_at(f.ta_kinds, f.generic, ip) => {
            let o = b.tagged(defs[obj as usize]);
            let key = b.index_key(defs[key as usize]);
            let val = defs[val as usize];
            let s = fs.id(b, defs);
            b.push_out(Op::ArrPut { obj: o, key, val }, Rep::Void, Some(s));
        }
        Instr::SetIndex { obj, key, val } => {
            let o = b.tagged(defs[obj as usize]);
            let k = b.index_key(defs[key as usize]);
            let ta = f.ta_regs.iter().position(|&r| r == obj).map(|k| k as u8);
            let keyed = f.keyed_set.and_then(|m| m.get(&ip)).cloned();
            let x = if ta.is_some() && keyed.is_none() && b.rep(defs[val as usize]) == Rep::F64 {
                defs[val as usize]
            } else {
                b.tagged(defs[val as usize])
            };
            let s = fs.id(b, defs);
            b.push_out(
                Op::SetIndex {
                    obj: o,
                    key: k,
                    val: x,
                    ip: ip as u32,
                    packed: obj as u64 | (key as u64) << 16 | (val as u64) << 32 | 1 << 56,
                    ta,
                    keyed,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::Add { dst, a, b: c } | Instr::Sub { dst, a, b: c }
            if f.i32_spec_why(ip).is_some()
                && ((matches!(b.rep(defs[a as usize]), Rep::I32 | Rep::Bool)
                    && matches!(b.rep(defs[c as usize]), Rep::I32 | Rep::Bool))
                    || match *ins {
                        Instr::Sub { .. } => {
                            matches!(b.rep(defs[a as usize]), Rep::I32 | Rep::Tagged)
                                && matches!(b.rep(defs[c as usize]), Rep::I32 | Rep::Tagged)
                        }
                        Instr::Add { .. } => {
                            (b.rep(defs[a as usize]) == Rep::I32
                                && matches!(b.rep(defs[c as usize]), Rep::I32 | Rep::Tagged))
                                || (b.rep(defs[c as usize]) == Rep::I32
                                    && matches!(b.rep(defs[a as usize]), Rep::I32 | Rep::Tagged))
                        }
                        _ => false,
                    }) =>
        {
            // Small-integer speculation: a non-int32 operand or overflow
            // resumes the interpreter here and sets `SPEC_I32_BIT` so the site
            // downgrades cleanly to `f64` (`AddF`/`SubF`) rather than `AddT`
            // (and preserves inlining when inside an inlined callee).
            let why = f.i32_spec_why(ip).expect("checked");
            let x = b.i32_exact(defs[a as usize], why, fs, defs);
            let y = b.i32_exact(defs[c as usize], why, fs, defs);
            let wrap = f.trunc.get(ip).copied().unwrap_or(false);
            let op = if matches!(*ins, Instr::Add { .. }) {
                Op::AddI(x, y, wrap)
            } else {
                Op::SubI(x, y, wrap)
            };
            let s = fs.id_why(b, defs, why);
            defs[dst as usize] = b.push_out(op, Rep::I32, Some(s));
        }
        Instr::AddInt { dst, a, imm, .. }
            if f.i32_spec_why(ip).is_some()
                && matches!(b.rep(defs[a as usize]), Rep::I32 | Rep::Tagged) =>
        {
            let why = f.i32_spec_why(ip).expect("checked");
            let x = b.i32_exact(defs[a as usize], why, fs, defs);
            let s = fs.id_why(b, defs, why);
            let wrap = f.trunc.get(ip).copied().unwrap_or(false);
            defs[dst as usize] = b.push_out(Op::AddIK(x, imm, wrap), Rep::I32, Some(s));
        }
        Instr::Add { dst, a, b: c } | Instr::Sub { dst, a, b: c } | Instr::Mul { dst, a, b: c } | Instr::Div { dst, a, b: c } => {
            let x = b.f64(defs[a as usize], fs, defs);
            let y = b.f64(defs[c as usize], fs, defs);
            let op = match *ins {
                Instr::Add { .. } => Op::AddF(x, y),
                Instr::Sub { .. } => Op::SubF(x, y),
                Instr::Mul { .. } => Op::MulF(x, y),
                _ => Op::DivF(x, y),
            };
            defs[dst as usize] = b.emit(op, Rep::F64);
        }
        // ToNumeric of a number is the number, `-0` included.
        Instr::AddInt { dst, a, imm: 0, upd: true } => {
            defs[dst as usize] = b.f64(defs[a as usize], fs, defs);
        }
        Instr::AddInt { dst, a, imm, .. } => {
            let x = b.f64(defs[a as usize], fs, defs);
            let y = b.konst(Op::ConstF64(imm as f64), Rep::F64);
            defs[dst as usize] = b.emit(Op::AddF(x, y), Rep::F64);
        }
        Instr::Neg { dst, a } => {
            let x = b.f64(defs[a as usize], fs, defs);
            defs[dst as usize] = b.emit(Op::NegF(x), Rep::F64);
        }
        Instr::Lt { dst, a, b: c } | Instr::Le { dst, a, b: c } | Instr::Gt { dst, a, b: c } | Instr::Ge { dst, a, b: c } => {
            let cmp = match *ins {
                Instr::Lt { .. } => Cmp::Lt,
                Instr::Le { .. } => Cmp::Le,
                Instr::Gt { .. } => Cmp::Gt,
                _ => Cmp::Ge,
            };
            defs[dst as usize] = b.compare(f, ip, cmp, defs[a as usize], defs[c as usize], fs, defs);
        }
        Instr::Eq { dst, a, b: c } | Instr::Ne { dst, a, b: c } => {
            let eq = matches!(*ins, Instr::Eq { .. });
            let (va, vc) = (defs[a as usize], defs[c as usize]);
            let (ra, rc) = (b.rep(va), b.rep(vc));
            let num = |r: Rep| matches!(r, Rep::I32 | Rep::F64);
            let primitive_const = |b: &Builder, v: V| -> Option<u64> {
                match b.insts[v as usize].op {
                    Op::ConstTagged(bits)
                        if bits == Value::UNDEFINED.bits()
                            || bits == Value::NULL.bits()
                            || bits == Value::TRUE.bits()
                            || bits == Value::FALSE.bits()
                            // An immediate is a BigInt's one form.
                            || Value::from_bits(bits).is_small_bigint() =>
                    {
                        Some(bits)
                    }
                    Op::ConstBool(flag) => Some(if flag { Value::TRUE.bits() } else { Value::FALSE.bits() }),
                    Op::ConstI32(n) => Some(Value::int(n).bits()),
                    _ => None,
                }
            };
            let atom_const = |b: &Builder, v: V| -> Option<u64> {
                match b.insts[v as usize].op {
                    Op::ConstTagged(bits) if f.atoms.has(bits) => Some(bits),
                    _ => None,
                }
            };
            defs[dst as usize] = if (num(ra) && !num(rc) && primitive_const(b, vc).is_some())
                || (num(rc) && !num(ra) && primitive_const(b, va).is_some())
                || (num(ra) && atom_const(b, vc).is_some())
                || (num(rc) && atom_const(b, va).is_some())
                || (ra == Rep::Bool && atom_const(b, vc).is_some())
                || (rc == Rep::Bool && atom_const(b, va).is_some())
            {
                // Distinct primitive/string types are never `===`.
                b.konst(Op::ConstBool(!eq), Rep::Bool)
            } else if ra == Rep::I32 && rc == Rep::I32 {
                b.emit(Op::CmpI(if eq { Cmp::Eq } else { Cmp::Ne }, va, vc), Rep::Bool)
            } else if num(ra) && num(rc) {
                let x = b.f64(va, fs, defs);
                let y = b.f64(vc, fs, defs);
                b.emit(Op::CmpF(if eq { Cmp::Eq } else { Cmp::Ne }, x, y), Rep::Bool)
            } else if ra == Rep::Bool && rc == Rep::Bool {
                b.emit(Op::CmpB(eq, va, vc), Rep::Bool)
            } else if let (Some(ba), Some(bc)) = (atom_const(b, va), atom_const(b, vc)) {
                b.konst(Op::ConstBool((ba == bc) == eq), Rep::Bool)
            } else if let Some(bits) = primitive_const(b, vc) {
                let x = b.tagged(va);
                b.emit(Op::StrictEqBits(eq, x, bits), Rep::Bool)
            } else if let Some(bits) = primitive_const(b, va) {
                let y = b.tagged(vc);
                b.emit(Op::StrictEqBits(eq, y, bits), Rep::Bool)
            } else if let Some(atom_bits) = atom_const(b, vc) {
                let x = b.tagged(va);
                let atom_ok = b.is_atom_or_prim(x);
                b.push_out(
                    Op::StrictEqAtom {
                        eq,
                        a: x,
                        atom_bits,
                        atom_ok,
                    },
                    Rep::Bool,
                    None,
                )
            } else if let Some(atom_bits) = atom_const(b, va) {
                let y = b.tagged(vc);
                let atom_ok = b.is_atom_or_prim(y);
                b.push_out(
                    Op::StrictEqAtom {
                        eq,
                        a: y,
                        atom_bits,
                        atom_ok,
                    },
                    Rep::Bool,
                    None,
                )
            } else {
                let x = b.tagged(va);
                let y = b.tagged(vc);
                // Always emit non-deopting `StrictEqH` (backed by per-function
                // `emit_strict_eq_stub` with inline bit/atom/object fast paths)
                // so string equality never triggers deopt evictions.
                b.push_out(Op::StrictEqH(eq, x, y), Rep::Bool, None)
            };
        }
        Instr::Not { dst, a } => {
            let t = b.truthy(defs[a as usize], fs, defs);
            defs[dst as usize] = b.emit(Op::NotB(t), Rep::Bool);
        }
        Instr::Bitwise { dst, a, b: c, op } => {
            let x = b.i32(defs[a as usize], fs, defs);
            let y = b.i32(defs[c as usize], fs, defs);
            let small_shift = match b.insts[y as usize].op {
                Op::ConstI32(k) if k & 31 != 0 => Some((k & 31) as u8),
                _ => None,
            };
            defs[dst as usize] = if let (true, Some(k)) = (
                matches!(op, BitwiseOp::Ushr)
                    && (f.ushr_i.is_some_and(|s| s.contains(&ip))
                        || (!f.is_top && super::opt_local_closure_sroa_enabled())),
                small_shift,
            ) {
                b.emit(Op::UshrI(x, k), Rep::I32)
            } else if matches!(op, BitwiseOp::Ushr) {
                b.emit(Op::UshrF(x, y), Rep::F64)
            } else {
                b.emit(Op::Bit(op, x, y), Rep::I32)
            };
        }
        Instr::GetProp { dst, obj, name } if is_priv_hash(f.p, name) && f.static_site(ip).is_none() => {
            let o = b.tagged(defs[obj as usize]);
            let s = fs.id_priv(b, defs, f);
            if let Some(l) = f.priv_site(ip) {
                if l.method != 0 {
                    // The layout has the brand, and with it the method.
                    b.priv_vals(l, o, s)?;
                    defs[dst as usize] = b.konst(Op::ConstTagged(l.method), Rep::Tagged);
                    return Some(Flow::Next);
                }
                if let Some((vals, slot)) = b.priv_vals(l, o, s) {
                    defs[dst as usize] = b.emit(Op::LoadSlot { vals, slot }, Rep::Tagged);
                    return Some(Flow::Next);
                }
                b.priv_once(l, s);
                let ways = l.shapes().to_vec();
                let op = Op::GetPropPoly { obj: o, ways, slow: PropSlow::Deopt };
                defs[dst as usize] = b.push_out(op, Rep::Tagged, Some(s));
                return Some(Flow::Next);
            }
            if !f.is_top {
                return None;
            }
            defs[dst as usize] = b.push_out(
                Op::GetPriv {
                    obj: o,
                    ip: ip as u32,
                    packed: obj as u64 | (name as u64) << 32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::GetProp { dst, obj, name } => {
            let s = fs.id(b, defs);
            let inline_key_id = f.prop_key_ids.get(name as usize).copied().unwrap_or(0);
            let make_top_prop_slow = |replan: bool| {
                let obj_v = defs[obj as usize];
                let prop_name = f.p.string_constants.get(name as usize).map(String::as_str);
                let is_call = prop_name == Some("call");
                let is_apply = prop_name == Some("apply");
                let is_last_index = prop_name == Some("lastIndex");
                let is_size = prop_name == Some("size");
                let is_groups = prop_name == Some("groups");
                let str_char_code_at = prop_name == Some("charCodeAt");
                let str_slot_ptr = prop_name
                    .filter(|_| !str_char_code_at && f.heap.str_proto_ver != u32::MAX)
                    .and_then(super::super::emit_misc::str_proto_fast_index)
                    .map(|k| f.heap.str_proto_slot_ptrs[k])
                    .unwrap_or(0);
                let arr_slot_ptr = prop_name
                    .filter(|_| f.heap.arr_proto_ver != u32::MAX)
                    .and_then(super::super::emit_misc::arr_proto_fast_index)
                    .map(|k| f.heap.arr_proto_slot_ptrs[k])
                    .unwrap_or(0);
                let kind_idx = prop_name
                    .and_then(super::super::emit_misc::kind_proto_fast_index)
                    .filter(|&k| {
                        super::super::emit_misc::kind_proto_has_arms(
                            k,
                            &f.heap.kind_proto_vers,
                            &f.heap.kind_proto_slot_ptrs,
                        )
                    })
                    .map(|k| k as u8);
                let slow_fn = if replan {
                    crate::vm::jit_opt_get_prop_slow as *const ()
                } else {
                    crate::vm::jit_get_prop_slow as *const ()
                };
                Op::CallOut {
                    helper: helper(slow_fn),
                    ip: ip as u32,
                    packed: ((name as u64) << 32) | obj as u64,
                    argc: 0,
                    lane: CallLane::Prop {
                        obj,
                        obj_v,
                        dst,
                        name,
                        is_call,
                        is_apply,
                        is_last_index,
                        is_size,
                        is_groups,
                        str_char_code_at,
                        str_slot_ptr,
                        arr_slot_ptr,
                        kind_idx,
                        class_proven: false,
                    },
                }
            };
            defs[dst as usize] = if let Some(&InlinePlan::Single(
                callee,
                Site::ClassGetter {
                    recv_shape,
                    class,
                    ver,
                    epoch,
                    fid,
                    value,
                },
            )) = inline
            {
                // The class's getter, inlined behind the class-method guard.
                let o = b.tagged(defs[obj as usize]);
                let s_guard = if f.is_top {
                    fs.id_why(b, defs, ip as u32 | GUARD_FID_BIT)
                } else {
                    s
                };
                b.push_out(
                    Op::GuardClass {
                        obj: o,
                        recv_shape,
                        class,
                        ver,
                        epoch,
                    },
                    Rep::Void,
                    Some(s_guard),
                );
                let cv = b.konst(Op::ConstTagged(value), Rep::Tagged);
                b.inline_call(callee, fid, Some(cv), o, &[], s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
            } else if let Some(InlinePlan::ClassPoly {
                callee,
                fid,
                value,
                epoch,
                ways,
                is_getter: true,
            }) = inline
            {
                let o = b.tagged(defs[obj as usize]);
                let fb = make_top_prop_slow(false);
                if f.is_top {
                    b.partial_cold = b.partial_at.get(&ip).cloned();
                }
                b.inline_class_poly(callee, *fid, *value, *epoch, ways, o, &[], s, f.i32_spec_for_inline(ip), fb, f.callees)?
            } else if let Some(InlinePlan::ClassArms { arms, is_getter: true }) = inline {
                let o = b.tagged(defs[obj as usize]);
                let fb = make_top_prop_slow(false);
                b.inline_class_arms(arms, o, &[], s, f.i32_spec_for_inline(ip), fb, false, f.callees)?
            } else if let Some(InlinePlan::ProtoPoly {
                callee,
                lane,
                is_getter: true,
            }) = inline
            {
                let o = b.tagged(defs[obj as usize]);
                let fb = make_top_prop_slow(false);
                if f.is_top {
                    b.partial_cold = b.partial_at.get(&ip).cloned();
                }
                b.inline_proto_poly(callee, lane, o, &[], s, f.i32_spec_for_inline(ip), fb, f.callees, f.inline_depth + 1)?
            } else if let Some((target_callee, lane, opt_cold)) = (!f.is_top
                && f.inline_depth == 1
                && f.allow_inline_getter)
                .then(|| f.proto_getters.and_then(|m| m.get(&ip)))
                .flatten()
                .and_then(|outer_lane| {
                    let outer_callee = f.callees.get(&outer_lane.fid)?;
                    let (lane, callee, target_fid) =
                        unwrap_proto_getter(outer_lane, outer_callee, outer_lane.fid, f.callees);
                    if target_fid == f.func_id as u32 {
                        return None;
                    }
                    let mut stack = vec![f.func_id as u32];
                    if inlinable_ops(
                        callee,
                        target_fid,
                        true,
                        true,
                        f.math,
                        false,
                        false,
                        f.callees,
                        1,
                        &mut stack,
                    )
                    .is_some()
                    {
                        return Some((callee, lane, None));
                    }
                    if super::opt_partial_inline_enabled() {
                        if let Some((_, cold)) = partial_inline_cold(
                            callee,
                            target_fid,
                            true,
                            false,
                            true,
                            f.math,
                            false,
                            false,
                            f.callees,
                            &mut stack,
                        ) {
                            return Some((callee, lane, Some(cold)));
                        }
                    }
                    None
                })
            {
                let o = b.tagged(defs[obj as usize]);
                let fb = Op::InlineMegaGetProp {
                    obj: o,
                    key_id: inline_key_id,
                    callee_fid: f.func_id as u32,
                    callee_ip: ip as u32,
                    name,
                    allow_getter: b.inline_getter_ok(f),
                };
                b.partial_cold = opt_cold;
                b.inline_proto_poly(
                    target_callee,
                    &lane,
                    o,
                    &[],
                    s,
                    f.i32_spec_for_inline(ip),
                    fb,
                    f.callees,
                    f.inline_depth + 1,
                )?
            } else if let Some(&super::super::ClassReadLane {
                recv_shape, class, ver, epoch, value, ..
            }) = f.class_read.and_then(|m| m.get(&ip)).filter(|_| {
                f.multi_prop.get(ip).copied().unwrap_or(false) && !f.plan.contains_key(&ip)
            }) {
                // Preserve evaluation order: a miss resumes at the method
                // read, before the argument. This covers shadowing, changed
                // prototypes and receivers with user-defined accessors.
                let o = b.tagged(defs[obj as usize]);
                b.push_out(
                    Op::GuardClass { obj: o, recv_shape, class, ver, epoch },
                    Rep::Void,
                    Some(s),
                );
                b.konst(Op::ConstTagged(value), Rep::Tagged)
            } else if let Some(&Site::ClassMethod {
                recv_shape, class, ver, epoch, value, ..
            }) = f.callee_sites.and_then(|sites| sites.get(&ip))
            {
                let o = b.tagged(defs[obj as usize]);
                b.push_out(
                    Op::GuardClass { obj: o, recv_shape, class, ver, epoch },
                    Rep::Void,
                    Some(s),
                );
                b.konst(Op::ConstTagged(value), Rep::Tagged)
            } else if let Some(site) = f.static_site_of(ip, b, defs[obj as usize]) {
                let o = b.tagged(defs[obj as usize]);
                let vals = b.static_vals(o, site, s);
                b.push_out(Op::LoadSlot { vals, slot: site.slot }, Rep::Tagged, None)
            } else if let Some(&op) = f.math_reads.get(&ip) {
                // `Math.<op>` for a `MathOp`: the receiver is the intrinsic
                // `Math` holding its intrinsic method, a constant then.
                let g = f.math?;
                let o = b.tagged(defs[obj as usize]);
                b.push_out(
                    Op::MathGuard {
                        recv: Some(o),
                        gidx: 0,
                        op: op as u8,
                    },
                    Rep::Void,
                    Some(s),
                );
                b.konst(Op::ConstTagged(g.op_callee_bits[op as usize]), Rep::Tagged)
            } else if let Some(&(oidx, ver, bits)) = f
                .const_props
                .and_then(|m| m.get(&ip))
                .filter(|_| !f.is_top || !f.generic(ip))
                .filter(|&&(_, _, bits)| {
                    if !f.const_global_fids.contains_key(&bits)
                        || f.const_rooted_fns.contains(&bits)
                    {
                        return true;
                    }
                    // For watched function/closure properties (`28C`), ensure `dst` is
                    // overwritten by or dead immediately after its consuming `CallWithThis`,
                    // so unrooted `ConstTagged(bits)` can never linger in a later frame state.
                    let lim = (ip + 8).min(f.p.code.len().saturating_sub(1));
                    for j in (ip + 1)..=lim {
                        if let Instr::CallWithThis { dst: cdst, callee, .. } = f.p.code[j] {
                            if callee != dst {
                                return false;
                            }
                            if cdst == dst {
                                return true;
                            }
                            return f.live_before.is_some_and(|lb| {
                                j + 1 >= lb.len()
                                    || !lb[j + 1]
                                        .as_ref()
                                        .is_some_and(|lv| lv.get(dst as usize))
                            });
                        }
                    }
                    false
                })
            {
                let o = b.tagged(defs[obj as usize]);
                b.guard_const_obj(o, oidx, ver, s);
                let val = Value::from_bits(bits);
                if val.is_int() {
                    b.konst(Op::ConstI32(val.as_int()), Rep::I32)
                } else if val.is_number() {
                    b.konst(Op::ConstF64(val.as_f64()), Rep::F64)
                } else if val.is_bool() {
                    b.konst(Op::ConstBool(val.as_bool()), Rep::Bool)
                } else {
                    b.konst(Op::ConstTagged(bits), Rep::Tagged)
                }
            } else if let Some(&(shape, slot)) = f
                .plan
                .get(&ip)
                // A site whose cache has met several shapes takes them all.
                .filter(|_| !f.poly.is_some_and(|m| m.contains_key(&ip)))
            {
                let o = b.tagged(defs[obj as usize]);
                let is_regexp_groups = matches!(
                    b.insts[o as usize].op,
                    Op::CallOut {
                        lane: CallLane::Prop { is_groups: true, .. },
                        ..
                    }
                );
                if !is_regexp_groups
                    && ((!f.is_top && b.has_shape_memo(o, shape))
                        || (f.is_top
                            && !f.generic(ip)
                            && (f.multi_prop.get(ip).copied().unwrap_or(false)
                                || b.has_shape_memo(o, shape))))
                {
                    let vals = b.shape_vals(o, shape, s);
                    b.emit(Op::LoadSlot { vals, slot }, Rep::Tagged)
                } else {
                    let slow = if f.is_top {
                        PropSlow::Top {
                            ip: ip as u32,
                            packed: ((name as u64) << 32) | obj as u64,
                        }
                    } else if b.static_pending() {
                        PropSlow::Deopt
                    } else {
                        PropSlow::InlineMega {
                            allow_getter: b.inline_getter_ok(f),
                            key_id: inline_key_id,
                            callee_fid: f.func_id as u32,
                            callee_ip: ip as u32,
                            name,
                        }
                    };
                    b.push_out(Op::GetPropShape { obj: o, shape, slot, slow }, Rep::Tagged, Some(s))
                }
            } else if f.p.string_constants.get(name as usize).is_some_and(|k| k == "length") {
                let o = b.tagged(defs[obj as usize]);
                let pure_deopt = !f.is_top || !f.generic(ip);
                b.push_out(
                    Op::Length {
                        obj: o,
                        ip: if f.is_top { ip as u32 } else { 0 },
                        packed: if f.is_top { ((name as u64) << 32) | obj as u64 } else { 0 },
                        pure_deopt,
                    },
                    if pure_deopt { Rep::I32 } else { Rep::Tagged },
                    Some(s),
                )
            } else if let Some(ways) = f.poly.and_then(|m| m.get(&ip)) {
                let o = b.tagged(defs[obj as usize]);
                let slow = if f.is_top {
                    PropSlow::Top {
                        ip: ip as u32,
                        packed: ((name as u64) << 32) | obj as u64,
                    }
                } else if b.static_pending() {
                    PropSlow::Deopt
                } else {
                    PropSlow::InlineMega {
                        allow_getter: b.inline_getter_ok(f),
                        key_id: inline_key_id,
                        callee_fid: f.func_id as u32,
                        callee_ip: ip as u32,
                        name,
                    }
                };
                b.push_out(
                    Op::GetPropPoly {
                        obj: o,
                        ways: ways.clone(),
                        slow,
                    },
                    Rep::Tagged,
                    Some(s),
                )
            } else if f.array_fn_sites.is_some_and(|m| m.contains(&(ip as u32))) && !b.stack_of_literals(f.p, defs[obj as usize]) {
                // The split form of `list.push(x)`, as that of a DataView
                // accessor below.
                let o = b.tagged(defs[obj as usize]);
                b.push_out(Op::GuardArr(o), Rep::Void, Some(s));
                b.push_out(Op::GuardArrProto(o), Rep::Void, Some(s));
                b.push_out(Op::GuardArrayFn(ArrayFn::Push), Rep::Void, Some(s));
                b.konst(Op::ConstTagged(f.heap.push_intrinsic_bits), Rep::Tagged)
            } else if let Some(lane) = f.proto_data.and_then(|m| m.get(&ip)).filter(|_| f.is_top && !f.generic(ip)) {
                let o = b.tagged(defs[obj as usize]);
                let fb = make_top_prop_slow(false);
                b.emit_proto_data_poly(lane, o, s, fb)?
            } else if (!f.is_top || !f.generic(ip))
                && f.heap.char_code_at_intrinsic_bits != 0
                && !f.class_read.is_some_and(|m| m.contains_key(&ip))
                && f.p
                    .string_constants
                    .get(name as usize)
                    .is_some_and(|k| k == "charCodeAt")
            {
                let o = b.tagged(defs[obj as usize]);
                let _ptr = b.push_out(Op::GuardCharCodeStr(o), Rep::Raw, Some(s));
                b.konst(
                    Op::ConstTagged(f.heap.char_code_at_intrinsic_bits),
                    Rep::Tagged,
                )
            } else if let Some(which) = f.str_fn_read(ip, dst, name) {
                // The split form of `s.startsWith("lit", at)`, as below.
                let o = b.tagged(defs[obj as usize]);
                b.push_out(Op::GuardStrFn(o, which), Rep::Raw, Some(s));
                b.konst(Op::ConstTagged(which.facts(&f.heap).0), Rep::Tagged)
            } else if let Some(&slot) = f.dv_sites.and_then(|m| m.get(&ip)) {
                // The split form of `view.getUint8(pos)`: the read answers the
                // boot accessor, and the call below knows it by its bits.
                let o = b.tagged(defs[obj as usize]);
                b.push_out(Op::DvIntrinsic { slot }, Rep::Void, Some(s));
                b.push_out(Op::DvBase(o), Rep::Raw, Some(s));
                b.konst(Op::ConstTagged(f.heap.dv.bits[slot as usize]), Rep::Tagged)
            } else if !f.is_top {
                let o = b.tagged(defs[obj as usize]);
                b.push_out(
                    Op::InlineMegaGetProp {
                        obj: o,
                        key_id: inline_key_id,
                        callee_fid: f.func_id as u32,
                        callee_ip: ip as u32,
                        name,
                        allow_getter: b.inline_getter_ok(f),
                    },
                    Rep::Tagged,
                    Some(s),
                )
            } else {
                let fb = make_top_prop_slow(true);
                b.push_out(fb, Rep::Tagged, Some(s))
            };
        }
        Instr::Call {
            dst,
            callee,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            let nested = if inline.is_none() && !f.is_top && f.callee_sites.is_some() {
                f.callee_sites.and_then(|m| m.get(&ip)).and_then(|&site| match site {
                    Site::Call { fid } => f.callees.get(&fid).map(|ci| (ci, fid)),
                    _ => None,
                })
            } else {
                None
            };
            let d3_probe = f.is_top
                && super::opt_d3_enabled()
                && argc <= 3
                && match f.cross_plan.and_then(|m| m.get(&ip)) {
                    Some(site) if !site.cross3.is_empty() => site
                        .cross3
                        .iter()
                        .any(|arm| !f.opt_non_d3.is_some_and(|nd| nd.contains(&arm.fid))),
                    _ => true,
                };
            let fallback_op = || Op::CallOut {
                helper: helper(crate::vm::jit_call_ic_cross as *const ()),
                ip: ip as u32,
                packed: ((callee as u64) << 16) | arg_base as u64,
                argc,
                lane: CallLane::Plain {
                    callee,
                    callee_v: defs[callee as usize],
                    this: None,
                    this_v: None,
                    arg_base,
                    args_v: if argc <= 3 {
                        [
                            (argc >= 1).then(|| defs[arg_base as usize]),
                            (argc >= 2).then(|| defs[(arg_base + 1) as usize]),
                            (argc >= 3).then(|| defs[(arg_base + 2) as usize]),
                        ]
                    } else {
                        [None, None, None]
                    },
                    dst,
                    d3_probe,
                    partial_fallback: false,
                    d3_cached: None,
                },
            };
            defs[dst as usize] = match inline {
                Some(&InlinePlan::Single(callee_info, Site::Call { fid })) => {
                    let cv = b.tagged(defs[callee as usize]);
                    let fid_proven = matches!(
                        b.insts[cv as usize].op,
                        Op::ConstTagged(bits) if f.const_global_fids.get(&bits) == Some(&fid)
                    );
                    if !fid_proven {
                        let s_fid = fs.id_why(b, defs, ip as u32 | GUARD_FID_BIT);
                        b.push_out(Op::GuardFid { v: cv, fid }, Rep::Void, Some(s_fid));
                    }
                    let this = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.inline_call(callee_info, fid, Some(cv), this, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                }
                Some(InlinePlan::Poly(arms)) => {
                    let cv = b.tagged(defs[callee as usize]);
                    let this = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    if f.is_top {
                        b.partial_cold = b.partial_at.get(&ip).cloned();
                    }
                    b.inline_poly_call(arms, cv, this, &args, s, f.i32_spec_for_inline(ip), fallback_op(), f.callees)?
                }
                _ if nested.is_some() => {
                    let (callee_info, fid) = nested.expect("checked");
                    let cv = b.tagged(defs[callee as usize]);
                    let fid_proven = matches!(
                        b.insts[cv as usize].op,
                        Op::ConstTagged(bits) if f.const_global_fids.get(&bits) == Some(&fid)
                    );
                    if !fid_proven {
                        b.push_out(Op::GuardFid { v: cv, fid }, Rep::Void, Some(s));
                    }
                    let this = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.inline_call(callee_info, fid, Some(cv), this, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                }
                _ => {
                    if !f.is_top {
                        return None;
                    }
                    b.push_out(fallback_op(), Rep::Tagged, Some(s))
                }
            };
        }
        Instr::CallMethod {
            dst,
            obj,
            name,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            let nested_method = if inline.is_none() && !f.is_top && f.callee_sites.is_some() {
                f.callee_sites.and_then(|m| m.get(&ip)).and_then(|&site| {
                    let fid = site.single_fid()?;
                    matches!(site, Site::Method { .. } | Site::ClassMethod { .. })
                        .then(|| f.callees.get(&fid).map(|ci| (ci, site)))
                        .flatten()
                })
            } else {
                None
            };
            let make_top_method_slow = |defs: &[V]| -> Op {
                let mut intr = f
                    .p
                    .string_constants
                    .get(name as usize)
                    .and_then(|k| method_intr(k, argc));
                if matches!(intr, Some(MethodIntr::FnApply(2))) {
                    if let Some(rreg) = f.p.rest_reg {
                        if super::super::proto_mem::proto_rest_apply_only(f.p)
                            && super::super::proto_mem::rest_apply_site(&f.p.code, ip, rreg)
                        {
                            intr = Some(MethodIntr::FnApplyRest(rreg));
                        }
                    }
                }
                let d3_probe = super::opt_d3_enabled()
                    && argc <= 3
                    && intr.is_none()
                    && {
                        let nd = f.opt_non_d3;
                        let site = f.cross_plan.and_then(|m| m.get(&ip));
                        let own_ok = site
                            .and_then(|s| s.cross3m)
                            .is_some_and(|mp| !nd.is_some_and(|n| n.contains(&mp.fid)));
                        let class_ok = f
                            .class_read
                            .and_then(|m| m.get(&ip))
                            .is_some_and(|cl| !nd.is_some_and(|n| n.contains(&cl.fid)));
                        let cm_ok = site.is_some_and(|s| {
                            (s.class_method || s.proto_read.is_some())
                                && (s.cross3.is_empty()
                                    || s.cross3
                                        .iter()
                                        .any(|arm| !nd.is_some_and(|n| n.contains(&arm.fid))))
                        });
                        own_ok || class_ok || cm_ok
                    };
                Op::CallOut {
                    helper: helper(crate::vm::jit_call_method_ic as *const ()),
                    ip: ip as u32,
                    packed: ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64,
                    argc,
                    lane: CallLane::Method {
                        obj,
                        obj_v: defs[obj as usize],
                        arg_base,
                        args_v: [
                            (argc >= 1).then(|| defs[arg_base as usize]),
                            (argc >= 2 && (argc <= 3 || matches!(intr, Some(MethodIntr::FnCall(4)))))
                                .then(|| defs[(arg_base + 1) as usize]),
                            (argc == 3 || matches!(intr, Some(MethodIntr::FnCall(4))))
                                .then(|| defs[(arg_base + 2) as usize]),
                            matches!(intr, Some(MethodIntr::FnCall(4)))
                                .then(|| defs[(arg_base + 3) as usize]),
                        ],
                        dst,
                        intr,
                        mega_ok: f.p.string_constants.get(name as usize).is_some_and(|k| {
                            let s = k.as_str();
                            !matches!(
                                s,
                                "call"
                                    | "apply"
                                    | "bind"
                                    | "hasOwnProperty"
                                    | "propertyIsEnumerable"
                                    | "isPrototypeOf"
                            ) && !crate::vm::is_private_key(s)
                        }),
                        d3_probe,
                        class_proven: false,
                    },
                }
            };
            let class_poly_method = match inline {
                Some(InlinePlan::ClassPoly {
                    callee,
                    fid,
                    value,
                    epoch,
                    ways,
                    is_getter: false,
                }) => Some((*callee, *fid, *value, *epoch, ways.as_slice())),
                _ => None,
            };
            let proto_poly_method = match inline {
                Some(InlinePlan::ProtoPoly {
                    callee,
                    lane,
                    is_getter: false,
                }) => Some((*callee, lane)),
                _ => None,
            };
            let method_target = match inline {
                Some(&InlinePlan::Single(callee_info, site @ (Site::Method { .. } | Site::ClassMethod { .. }))) => {
                    Some((callee_info, site))
                }
                _ => nested_method,
            };
            let array_fn = f.array_fn_callee.and_then(|c| ArrayFn::in_callee(c, ip, ins));
            defs[dst as usize] = if let Some(kind) = array_fn {
                let obj = b.tagged(defs[obj as usize]);
                b.push_out(Op::GuardArrayFn(kind), Rep::Void, Some(s));
                let op = match kind {
                    ArrayFn::Push => Op::ArrPush { obj, vals: (0..argc).map(|k| defs[(arg_base + k) as usize]).collect() },
                    ArrayFn::Pop => Op::ArrPop(obj),
                };
                b.push_out(op, Rep::Tagged, Some(s))
            } else if let Some(InlinePlan::ClassArms { arms, is_getter: false }) = inline {
                let o = b.tagged(defs[obj as usize]);
                let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                let fb = make_top_method_slow(defs);
                b.inline_class_arms(arms, o, &args, s, f.i32_spec_for_inline(ip), fb, false, f.callees)?
            } else if let Some((callee_info, fid, value, epoch, ways)) = class_poly_method {
                let o = b.tagged(defs[obj as usize]);
                let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                let fb = make_top_method_slow(defs);
                if f.is_top {
                    b.partial_cold = b.partial_at.get(&ip).cloned();
                }
                b.inline_class_poly(callee_info, fid, value, epoch, ways, o, &args, s, f.i32_spec_for_inline(ip), fb, f.callees)?
            } else if let Some((callee_info, lane)) = proto_poly_method {
                let o = b.tagged(defs[obj as usize]);
                let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                let fb = make_top_method_slow(defs);
                if f.is_top {
                    b.partial_cold = b.partial_at.get(&ip).cloned();
                }
                b.inline_proto_poly(callee_info, lane, o, &args, s, f.i32_spec_for_inline(ip), fb, f.callees, f.inline_depth + 1)?
            } else if let Some(&InlinePlan::Callback { callee, fid, memo }) = inline {
                let o = b.tagged(defs[obj as usize]);
                let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                let cold = b.partial_at.get(&ip).filter(|_| f.is_top).cloned();
                let site = CallbackSite { callee, fid, memo, code: &f.p.code, ip, const_globals: f.const_globals, cold: cold.as_ref(), method: None };
                b.inline_callback(&site, o, &args, s, f.i32_spec_for_inline(ip), f.callees, |b, cb, s| {
                    let mut defs = defs.to_vec();
                    defs[arg_base as usize] = cb;
                    b.push_out(make_top_method_slow(&defs), Rep::Tagged, Some(s))
                })?
            } else {
            match method_target {
                Some((callee_info, Site::Method { shape, slot, fid })) => {
                    let o = b.tagged(defs[obj as usize]);
                    let const_fn = f
                        .const_props
                        .and_then(|cp| cp.get(&ip))
                        .filter(|_| !f.is_top || !f.generic(ip))
                        .copied()
                        .filter(|&(_, _, bits)| f.const_global_fids.get(&bits) == Some(&fid));
                    if let Some((oidx, ver, bits)) = const_fn {
                        b.guard_const_obj(o, oidx, ver, s);
                        if let Some(site) = f.statics.get(&ip) {
                            b.guard_hops(&site.hops, s);
                        }
                        let m = b.konst(Op::ConstTagged(bits), Rep::Tagged);
                        let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                        b.inline_call(callee_info, fid, Some(m), o, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                    } else if shape == crate::shape::DICT {
                        if !f.is_top {
                            return None;
                        }
                        b.push_out(make_top_method_slow(defs), Rep::Tagged, Some(s))
                    } else {
                        let m = b.push_out(
                            Op::GetPropShape {
                                obj: o,
                                shape,
                                slot,
                                slow: PropSlow::Deopt,
                            },
                            Rep::Tagged,
                            Some(s),
                        );
                        b.push_out(Op::GuardFid { v: m, fid }, Rep::Void, Some(s));
                        let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                        b.inline_call(callee_info, fid, Some(m), o, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                    }
                }
                Some((
                    callee_info,
                    Site::ClassMethod {
                        recv_shape,
                        class,
                        ver,
                        epoch,
                        fid,
                        value,
                    },
                )) => {
                    let o = b.tagged(defs[obj as usize]);
                    let s_guard = if f.is_top {
                        fs.id_why(b, defs, ip as u32 | GUARD_FID_BIT)
                    } else {
                        s
                    };
                    b.push_out(
                        Op::GuardClass {
                            obj: o,
                            recv_shape,
                            class,
                            ver,
                            epoch,
                        },
                        Rep::Void,
                        Some(s_guard),
                    );
                    let cv = b.konst(Op::ConstTagged(value), Rep::Tagged);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.inline_call(callee_info, fid, Some(cv), o, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                }
                _ if argc == 0
                    && f.is_top
                    && !f.generic(ip)
                    && f.math.is_some_and(|g| {
                        let k = super::super::MATH_GUARD_RANDOM as usize;
                        g.op_callee_bits[k] != 0 && g.op_slot[k] != u32::MAX
                    })
                    && f.p.string_constants.get(name as usize).is_some_and(|k| k == "random") =>
                {
                    let o = b.tagged(defs[obj as usize]);
                    let guard = Op::MathGuard { recv: Some(o), gidx: 0, op: super::super::MATH_GUARD_RANDOM };
                    b.push_out(guard, Rep::Void, Some(s));
                    b.push_out(Op::Random, Rep::F64, Some(s))
                }
                _ if f.dv_sites.is_some_and(|m| m.contains_key(&ip)) => {
                    let slot = f.dv_sites.expect("checked")[&ip];
                    b.push_out(Op::DvIntrinsic { slot }, Rep::Void, Some(s));
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.dv_access(f, ip, slot, defs[obj as usize], &args, fs, defs)
                }
                _ if (!f.is_top || !f.generic.is_some_and(|g| g.contains(&ALL_SITES)))
                    && argc == 1
                    && f.p.string_constants.get(name as usize).is_some_and(|k| k == "charCodeAt") =>
                {
                    let o = b.tagged(defs[obj as usize]);
                    let k = b.index_key(defs[arg_base as usize]);
                    let ptr = b.emit(Op::CharCodeStr(o), Rep::Raw);
                    let rep = if f.is_top && f.generic(ip) { Rep::Tagged } else { Rep::I32 };
                    b.push_out(Op::CharCodeAt { ptr, obj: o, idx: k }, rep, Some(s))
                }
                _ if f.str_has_at(b, ip, defs).is_some() => {
                    let (which, lit, bits) = f.str_has_at(b, ip, defs).expect("checked");
                    let o = b.tagged(defs[obj as usize]);
                    let at = (argc == 2).then(|| defs[(arg_base + 1) as usize]);
                    b.str_has(which, o, lit, bits, at, s)
                }
                _ if (!f.is_top || !f.generic(ip))
                    && argc == 0
                    && f.p
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| StrFold::by_name(k).is_some()) =>
                {
                    let fold = StrFold::by_name(&f.p.string_constants[name as usize]).expect("checked");
                    let o = b.tagged(defs[obj as usize]);
                    b.push_out(
                        Op::StrCase {
                            obj: o,
                            fold,
                            ip: if f.is_top { ip as u32 } else { 0 },
                            packed: if f.is_top {
                                ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64
                            } else {
                                0
                            },
                            inlined: !f.is_top,
                        },
                        Rep::Tagged,
                        Some(s),
                    )
                }
                _ => {
                    if !f.is_top {
                        return None;
                    }
                    let fb = make_top_method_slow(defs);
                    b.push_out(fb, Rep::Tagged, Some(s))
                }
            }
            };
        }
        Instr::CallWithThis {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } => {
            let s = fs.id(b, defs);
            let nested = if inline.is_none() && !f.is_top && f.callee_sites.is_some() {
                f.callee_sites.and_then(|m| m.get(&ip)).and_then(|&site| match site {
                    Site::Call { fid } => f.callees.get(&fid).map(|ci| (ci, fid)),
                    _ => None,
                })
            } else {
                None
            };
            let d3_probe = f.is_top
                && super::opt_d3_enabled()
                && argc <= 3
                && super::super::inline::captured_builtin_lane(f.p, ip, callee, argc, f.heap).is_none()
                && match f.cross_plan.and_then(|m| m.get(&ip)) {
                    Some(site) if !site.cross3.is_empty() => site
                        .cross3
                        .iter()
                        .any(|arm| !f.opt_non_d3.is_some_and(|nd| nd.contains(&arm.fid))),
                    _ => true,
                };
            let call_helper = if f.is_top && argc == 1 && map_length_exit(f.p, ip, defs) {
                crate::vm::jit_map_length_exit as *const ()
            } else {
                crate::vm::jit_call_with_this_cross as *const ()
            };
            let call_with = |defs: &[V]| Op::CallOut {
                helper: helper(call_helper),
                ip: ip as u32,
                packed: ((this_v as u64) << 32) | ((callee as u64) << 16) | arg_base as u64,
                argc,
                lane: CallLane::Plain {
                    callee,
                    callee_v: defs[callee as usize],
                    this: Some(this_v),
                    this_v: Some(defs[this_v as usize]),
                    arg_base,
                    args_v: if argc <= 3 {
                        [
                            (argc >= 1).then(|| defs[arg_base as usize]),
                            (argc >= 2).then(|| defs[(arg_base + 1) as usize]),
                            (argc >= 3).then(|| defs[(arg_base + 2) as usize]),
                        ]
                    } else {
                        [None, None, None]
                    },
                    dst,
                    d3_probe,
                    partial_fallback: false,
                    d3_cached: None,
                },
            };
            let fallback_op = || call_with(defs);
            defs[dst as usize] = match inline {
                Some(&InlinePlan::Callback { callee: callee_info, fid, memo }) => {
                    let o = b.tagged(defs[this_v as usize]);
                    let method = b.tagged(defs[callee as usize]);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    let cold = b.partial_at.get(&ip).filter(|_| f.is_top).cloned();
                    let site = CallbackSite {
                        callee: callee_info,
                        fid,
                        memo,
                        code: &f.p.code,
                        ip,
                        const_globals: f.const_globals,
                        cold: cold.as_ref(),
                        method: Some(method),
                    };
                    b.inline_callback(&site, o, &args, s, f.i32_spec_for_inline(ip), f.callees, |b, cb, s| {
                        let mut defs = defs.to_vec();
                        defs[arg_base as usize] = cb;
                        b.push_out(call_with(&defs), Rep::Tagged, Some(s))
                    })?
                }
                Some(&InlinePlan::Single(callee_info, Site::Call { fid })) => {
                    let cv = b.tagged(defs[callee as usize]);
                    let fid_proven = matches!(
                        b.insts[cv as usize].op,
                        Op::ConstTagged(bits) if f.const_global_fids.get(&bits) == Some(&fid)
                    );
                    if !fid_proven {
                        let s_fid = fs.id_why(b, defs, ip as u32 | GUARD_FID_BIT);
                        b.push_out(Op::GuardFid { v: cv, fid }, Rep::Void, Some(s_fid));
                    }
                    let this = b.tagged(defs[this_v as usize]);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.inline_call(callee_info, fid, Some(cv), this, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                }
                Some(InlinePlan::Poly(arms)) => {
                    let cv = b.tagged(defs[callee as usize]);
                    let this = b.tagged(defs[this_v as usize]);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    if f.is_top {
                        b.partial_cold = b.partial_at.get(&ip).cloned();
                    }
                    b.inline_poly_call(arms, cv, this, &args, s, f.i32_spec_for_inline(ip), fallback_op(), f.callees)?
                }
                _ if nested.is_some() => {
                    let (callee_info, fid) = nested.expect("checked");
                    let cv = b.tagged(defs[callee as usize]);
                    let fid_proven = matches!(
                        b.insts[cv as usize].op,
                        Op::ConstTagged(bits) if f.const_global_fids.get(&bits) == Some(&fid)
                    );
                    if !fid_proven {
                        b.push_out(Op::GuardFid { v: cv, fid }, Rep::Void, Some(s));
                    }
                    let this = b.tagged(defs[this_v as usize]);
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.inline_call(callee_info, fid, Some(cv), this, &args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth + 1, partial)?
                }
                _ if f.dv_sites.and_then(|m| m.get(&ip)).is_some_and(|&slot| {
                    matches!(b.insts[defs[callee as usize] as usize].op,
                        Op::ConstTagged(bits) if bits == f.heap.dv.bits[slot as usize])
                }) =>
                {
                    let slot = f.dv_sites.expect("checked")[&ip];
                    let args: Vec<V> = (0..argc).map(|k| defs[(arg_base + k) as usize]).collect();
                    b.dv_access(f, ip, slot, defs[this_v as usize], &args, fs, defs)
                }
                _ if (!f.is_top || !f.generic.is_some_and(|g| g.contains(&ALL_SITES)))
                    && argc == 1
                    && f.heap.char_code_at_intrinsic_bits != 0
                    && matches!(
                        b.insts[defs[callee as usize] as usize].op,
                        Op::ConstTagged(bits) if bits == f.heap.char_code_at_intrinsic_bits
                    ) =>
                {
                    let o = b.tagged(defs[this_v as usize]);
                    let k = b.index_key(defs[arg_base as usize]);
                    let ptr = b.emit(Op::CharCodeStr(o), Rep::Raw);
                    let rep = if f.is_top && f.generic(ip) { Rep::Tagged } else { Rep::I32 };
                    b.push_out(Op::CharCodeAt { ptr, obj: o, idx: k }, rep, Some(s))
                }
                _ if f.str_has_at(b, ip, defs).is_some_and(|(which, ..)| {
                    matches!(b.insts[defs[callee as usize] as usize].op,
                        Op::ConstTagged(bits) if bits == which.facts(&f.heap).0)
                }) =>
                {
                    let (which, lit, bits) = f.str_has_at(b, ip, defs).expect("checked");
                    let o = b.tagged(defs[this_v as usize]);
                    let at = (argc == 2).then(|| defs[(arg_base + 1) as usize]);
                    b.str_has(which, o, lit, bits, at, s)
                }
                _ => {
                    if !f.is_top {
                        return None;
                    }
                    b.push_out(fallback_op(), Rep::Tagged, Some(s))
                }
            };
            if callee != dst
                && matches!(
                    b.insts[defs[callee as usize] as usize].op,
                    Op::ConstTagged(bits)
                        if f.const_global_fids.contains_key(&bits)
                            && !f.const_rooted_fns.contains(&bits)
                )
                && f.live_before.is_some_and(|lb| {
                    ip + 1 >= lb.len()
                        || !lb[ip + 1]
                            .as_ref()
                            .is_some_and(|lv| lv.get(callee as usize))
                })
            {
                defs[callee as usize] =
                    b.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
            }
        }
        Instr::Jump { target } => return Some(Flow::Jump(target as usize)),
        Instr::JumpIfTrue { target, .. } if b.iter_more.is_some_and(|(at, _)| f.is_top && at == ip) => {
            let (_, more) = b.iter_more.take()?;
            return Some(Flow::Branch { cond: more, t: ip + 1, f: target as usize });
        }
        Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
            let t = b.truthy(defs[cond as usize], fs, defs);
            let jump = target as usize;
            return Some(if matches!(*ins, Instr::JumpIfTrue { .. }) {
                Flow::Branch { cond: t, t: jump, f: ip + 1 }
            } else {
                Flow::Branch { cond: t, t: ip + 1, f: jump }
            });
        }
        Instr::JumpIfNotLt { a, b: c, target } | Instr::JumpIfNotLe { a, b: c, target } => {
            let cmp = if matches!(*ins, Instr::JumpIfNotLt { .. }) {
                Cmp::Lt
            } else {
                Cmp::Le
            };
            let t = b.compare(f, ip, cmp, defs[a as usize], defs[c as usize], fs, defs);
            return Some(Flow::Branch {
                cond: t,
                t: ip + 1,
                f: target as usize,
            });
        }
        Instr::Return { .. } | Instr::ReturnUndefined if f.handlers => {
            // A `finally` the return passes through runs in the interpreter,
            // except lazy `for-of` close stubs whose iterables need no close.
            let v = match *ins {
                Instr::Return { src } => b.tagged(defs[src as usize]),
                _ => b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged),
            };
            let (lazy_iters, must_bail, has_pushed) = if let Some(lp) = f.lazy_plan {
                let mut enc: Vec<_> = lp
                    .tries
                    .iter()
                    .filter(|t| t.push < ip && ip < t.pop)
                    .collect();
                enc.sort_by_key(|t| std::cmp::Reverse(t.push));
                let mut iters = Vec::new();
                let mut must_bail = false;
                for t in enc {
                    if let Some((ft, kr, vr)) = t.finally {
                        if let Some(iter_reg) =
                            crate::vm::for_of_close_iter_reg(&f.p.code, ft, kr, vr)
                        {
                            if (iter_reg as usize) < defs.len() && defs[iter_reg as usize] != V::MAX
                            {
                                iters.push(b.tagged(defs[iter_reg as usize]));
                                continue;
                            }
                        }
                        must_bail = true;
                        break;
                    }
                }
                (iters, must_bail, lp.is_pushed(ip))
            } else {
                (Vec::new(), false, true)
            };
            if !must_bail && lazy_iters.is_empty() && !has_pushed {
                return Some(Flow::Ret(v));
            }
            let s = fs.id(b, defs);
            if must_bail {
                b.push_out(
                    Op::ReturnFinally {
                        v,
                        ip: ip as u32,
                        lazy_iters: Vec::new(),
                        must_bail: true,
                        has_pushed,
                    },
                    Rep::Void,
                    Some(s),
                );
                return Some(Flow::Exit);
            }
            b.push_out(
                Op::ReturnFinally {
                    v,
                    ip: ip as u32,
                    lazy_iters,
                    must_bail: false,
                    has_pushed,
                },
                Rep::Void,
                Some(s),
            );
            return Some(Flow::Ret(v));
        }
        Instr::Return { src } => return Some(Flow::Ret(defs[src as usize])),
        Instr::ReturnUndefined => return Some(Flow::Ret(b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged))),
        Instr::PushFinally {
            target,
            kind_reg,
            val_reg,
        } => {
            if f.lazy_plan
                .is_some_and(|lp| lp.tries.iter().any(|t| t.push == ip))
            {
                return Some(Flow::Next);
            }
            let packed = (target as u64) << 32 | (kind_reg as u64) << 16 | val_reg as u64;
            b.push_out(
                Op::Handler {
                    helper: helper(crate::vm::jit_push_finally as *const ()),
                    packed,
                },
                Rep::Void,
                None,
            );
        }
        Instr::PushHandler { catch_target, catch_reg } => {
            if f.lazy_plan
                .is_some_and(|lp| lp.tries.iter().any(|t| t.push == ip))
            {
                return Some(Flow::Next);
            }
            b.push_out(
                Op::Handler {
                    helper: helper(crate::vm::jit_push_catch as *const ()),
                    packed: (catch_target as u64) << 16 | catch_reg as u64,
                },
                Rep::Void,
                None,
            );
        }
        Instr::PopFinally | Instr::PopHandler => {
            if f.lazy_plan
                .is_some_and(|lp| lp.tries.iter().any(|t| t.pops.contains(&ip)))
            {
                return Some(Flow::Next);
            }
            b.push_out(
                Op::Handler {
                    helper: helper(crate::vm::jit_pop_finally as *const ()),
                    packed: 0,
                },
                Rep::Void,
                None,
            );
        }
        Instr::EndFinally { kind_reg, val_reg } => {
            let s = fs.id(b, defs);
            b.push_out(
                Op::EndFinally {
                    kind: kind_reg,
                    val: val_reg,
                    ip: ip as u32,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::IterCloseFinally { iter, kind_reg } => {
            let s = fs.id(b, defs);
            b.push_out(
                Op::IterCloseFin {
                    iter,
                    kind: kind_reg,
                    ip: ip as u32,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::IterClose { .. } | Instr::IterCloseQuiet { .. } if f.iter_arrays.get(ip).is_some_and(|&k| k != 0) => {}
        Instr::IterClose { iter } | Instr::IterCloseQuiet { iter } => {
            // `jit_iter_op_ic`'s close (2) or quiet close (3), as Tier C's.
            let op: u64 = if matches!(*ins, Instr::IterClose { .. }) { 2 } else { 3 };
            let s = fs.id(b, defs);
            defs[iter as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_iter_op_ic as *const ()),
                    ip: ip as u32,
                    packed: iter as u64 | op << 56,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::JumpFinally { target, floor } => {
            let back = (target as usize) <= ip;
            let mut mode = JumpFinallyMode::Helper;
            if let Some(lp) = f.lazy_plan {
                if !lp.brackets.is_empty() {
                    let mut left: Vec<_> = lp
                        .brackets
                        .iter()
                        .filter(|br| {
                            br.push < ip
                                && ip < br.pop
                                && !(br.push < target as usize && target as usize <= br.pop)
                        })
                        .collect();
                    left.sort_by_key(|br| std::cmp::Reverse(br.push));
                    let mut hit_pushed = false;
                    let mut hit_real_finally = false;
                    for br in left {
                        if !br.lazy {
                            hit_pushed = true;
                            break;
                        }
                        if let Some((ft, kr, vr)) = br.finally {
                            if crate::vm::for_of_close_iter_reg(&f.p.code, ft, kr, vr).is_none() {
                                hit_real_finally = true;
                                break;
                            }
                        }
                    }
                    if hit_real_finally {
                        mode = JumpFinallyMode::LazyBail { ip: ip as u32 };
                    } else if !hit_pushed {
                        // Going back too: no other loop here asks for a
                        // collection at its end, what allocates does.
                        return Some(Flow::Jump(target as usize));
                    }
                }
            }
            let s = fs.id(b, defs);
            b.push_out(
                Op::JumpFinally {
                    target,
                    floor,
                    back,
                    mode,
                },
                Rep::Void,
                Some(s),
            );
            return Some(Flow::Jump(target as usize));
        }
        Instr::Throw { src } => {
            let v = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            b.push_out(Op::Throw { v, ip: ip as u32 }, Rep::Void, Some(s));
            return Some(Flow::Exit);
        }
        Instr::LoadGlobalOrUndefined { dst, idx } => {
            if let Some(&bits) = f.const_globals.get(&idx) {
                if b.folded_globals.contains(&idx) {
                    let s = fs.id(b, defs);
                    b.route_guard(s);
                }
                defs[dst as usize] = b.const_val(bits);
            } else {
                let s = fs.id(b, defs);
                defs[dst as usize] = if f.slow_global_loads.is_some_and(|set| set.contains(&idx)) {
                    b.push_out(Op::LoadGlobalOrUndefSlow { idx, ip: ip as u32 }, Rep::Tagged, Some(s))
                } else {
                    b.push_out(Op::LoadGlobalOrUndef(idx), Rep::Tagged, Some(s))
                };
            }
        }
        Instr::LoadCallee { dst } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::LoadCallee { ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::LoadNewTarget { dst } => {
            let s = fs.id(b, defs);
            defs[dst as usize] =
                b.push_out(Op::LoadNewTarget { ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::BitNot { dst, a } => {
            let x = b.i32(defs[a as usize], fs, defs);
            defs[dst as usize] = b.emit(Op::BitNotI(x), Rep::I32);
        }
        Instr::LooseEq { dst, a, b: c } | Instr::LooseNe { dst, a, b: c } => {
            let is_ne = matches!(*ins, Instr::LooseNe { .. });
            let (va, vc) = (defs[a as usize], defs[c as usize]);
            let is_nullish_const = |v: V| {
                matches!(
                    b.insts[v as usize].op,
                    Op::ConstTagged(bits)
                        if bits == Value::NULL.bits() || bits == Value::UNDEFINED.bits()
                )
            };
            let other_if_nullish = if is_nullish_const(vc) {
                Some(va)
            } else if is_nullish_const(va) {
                Some(vc)
            } else {
                None
            };
            defs[dst as usize] = if let Some(other) = other_if_nullish {
                if is_nullish_const(other) {
                    b.konst(Op::ConstBool(!is_ne), Rep::Bool)
                } else if matches!(b.rep(other), Rep::I32 | Rep::F64 | Rep::Bool) {
                    b.konst(Op::ConstBool(is_ne), Rep::Bool)
                } else {
                    let s = fs.id(b, defs);
                    let x = b.tagged(other);
                    b.push_out(
                        Op::IsNullish {
                            is_ne,
                            a: x,
                            ip: ip as u32,
                            inlined: !f.is_top,
                        },
                        Rep::Bool,
                        Some(s),
                    )
                }
            } else if [va, vc].iter().all(|&v| matches!(b.rep(v), Rep::I32 | Rep::F64)) {
                let cmp = if is_ne { Cmp::Ne } else { Cmp::Eq };
                if b.rep(va) == Rep::I32 && b.rep(vc) == Rep::I32 {
                    b.emit(Op::CmpI(cmp, va, vc), Rep::Bool)
                } else {
                    let x = b.f64(va, fs, defs);
                    let y = b.f64(vc, fs, defs);
                    b.emit(Op::CmpF(cmp, x, y), Rep::Bool)
                }
            } else {
                let x = b.tagged(va);
                let y = b.tagged(vc);
                let s = fs.id(b, defs);
                b.push_out(
                    Op::LooseEq {
                        is_ne,
                        a: x,
                        b: y,
                        ip: ip as u32,
                        inlined: !f.is_top,
                    },
                    Rep::Bool,
                    Some(s),
                )
            };
        }
        Instr::IsArray {
            dst,
            a,
            callee,
            this_v,
        } => {
            let val = b.tagged(defs[a as usize]);
            let cv = b.tagged(defs[callee as usize]);
            let tv = b.tagged(defs[this_v as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::IsArray {
                    val,
                    callee: cv,
                    this_v: tv,
                    ip: ip as u32,
                    inlined: !f.is_top,
                },
                Rep::Bool,
                Some(s),
            );
        }
        Instr::InstanceOfDyn { dst, val, ctor } => {
            let v_val = b.tagged(defs[val as usize]);
            let c_val = b.tagged(defs[ctor as usize]);
            let s = fs.id(b, defs);
            let packed = ((ctor as u64) << 16) | val as u64;
            defs[dst as usize] = b.push_out(
                Op::InstanceOf {
                    val: v_val,
                    ctor: c_val,
                    ip: ip as u32,
                    packed,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::TypeOf { dst, a } => {
            let x = b.tagged(defs[a as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::TypeOf(x), Rep::Tagged, Some(s));
        }
        Instr::TypeOfIs { dst, a, code, neg } => {
            let x = b.tagged(defs[a as usize]);
            defs[dst as usize] = b.emit(Op::TypeOfIs { a: x, code, neg }, Rep::Bool);
        }
        Instr::TypeOfSame { dst, a, b: c, neg } => {
            let x = b.tagged(defs[a as usize]);
            let y = b.tagged(defs[c as usize]);
            defs[dst as usize] = b.emit(Op::TypeOfSame { a: x, b: y, neg }, Rep::Bool);
        }
        Instr::StrConcatChain { dst, a, b: c } => {
            let x = b.tagged(defs[a as usize]);
            let y = b.tagged(defs[c as usize]);
            let s = fs.id(b, defs);
            let hint = super::super::region_mem::chain_capacity_hint(
                &f.p.code,
                ip,
                a,
                f.p.code.len() - 1,
            );
            let next_leaf = if crate::heap::concat_suffix_memo_enabled() {
                super::super::region_mem::chain_next_leaf(&f.p.code, ip, a)
            } else {
                None
            };
            defs[dst as usize] = b.push_out(
                Op::ConcatChain {
                    a: x,
                    b: y,
                    next_leaf,
                    hint,
                    ip: ip as u32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::TailCall { .. } => {
            if f.is_top {
                let s = fs.id(b, defs);
                b.push_out(Op::TailCallGuard { ip: ip as u32 }, Rep::Void, Some(s));
            }
        }
        Instr::CheckCoercible { src } => {
            let x = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            b.push_out(
                Op::CheckCoercible {
                    src: x,
                    ip: ip as u32,
                    inlined: !f.is_top,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::MakeCell { reg } | Instr::MakeCellTdz { reg } | Instr::MakeCellFnName { reg } => {
            let s = fs.id(b, defs);
            let tdz = matches!(*ins, Instr::MakeCellTdz { .. });
            let fn_name = matches!(*ins, Instr::MakeCellFnName { .. });
            let init = (!tdz).then(|| defs[reg as usize]);
            defs[reg as usize] = b.push_out(
                Op::MakeCell {
                    reg,
                    init,
                    tdz,
                    fn_name,
                    ip: ip as u32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::MarkCellConst { .. } => {
            let s = fs.id(b, defs);
            let fip = (f.func_id << 32) | ip as u64;
            let window = u64::from(f.p.reg_count.max(1));
            b.push_out(
                Op::AllocOut {
                    helper: helper(crate::vm::jit_make_cell as *const ()),
                    ip: ip as u32,
                    a: fip,
                    b: window,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::MakeFunc { dst, .. } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::MakeFunc { ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::MakeClosure { dst, .. } | Instr::MakeArrow { dst, .. } => {
            let s = fs.id(b, defs);
            if f.is_top {
                let mut captures = Vec::new();
                if let Some(plan) = f.plain_closures.and_then(|m| m.get(&ip)) {
                    for src in &plan.upvalues {
                        if let crate::bytecode::UpvalSource::ParentLocal(r)
                        | crate::bytecode::UpvalSource::ParentLocalVal(r) = *src
                        {
                            captures.push((r, defs[r as usize]));
                        }
                    }
                    if let Some(tr) = plan.this_reg {
                        captures.push((tr, defs[tr as usize]));
                    }
                }
                defs[dst as usize] = b.push_out(
                    Op::MakeClosure {
                        dst,
                        ip: ip as u32,
                        captures,
                        inlined_plan: None,
                    },
                    Rep::Tagged,
                    Some(s),
                );
            } else {
                let plan = f.plain_closures.and_then(|m| m.get(&ip))?;
                let mut captures = Vec::with_capacity(plan.upvalues.len() + usize::from(plan.this_reg.is_some()));
                let mut remapped_upvals = Vec::with_capacity(plan.upvalues.len());
                for (k, src) in plan.upvalues.iter().enumerate() {
                    let cap_v = match *src {
                        crate::bytecode::UpvalSource::ParentLocalVal(r) => b.tagged(defs[r as usize]),
                        crate::bytecode::UpvalSource::ParentUpvalVal(u) => {
                            let cv = f.callee_v?;
                            b.push_out(
                                Op::CalleeUpvalGet {
                                    callee: cv,
                                    idx: u,
                                    n_upvals: f.p.upvalues.len() as u16,
                                    is_vals: true,
                                },
                                Rep::Tagged,
                                Some(s),
                            )
                        }
                        _ => return None,
                    };
                    captures.push((k as u16, cap_v));
                    remapped_upvals.push(crate::bytecode::UpvalSource::ParentLocalVal(k as u16));
                }
                let remapped_this = if let Some(tr) = plan.this_reg {
                    let slot = plan.upvalues.len() as u16;
                    let tv = b.tagged(defs[tr as usize]);
                    captures.push((slot, tv));
                    Some(slot)
                } else {
                    None
                };
                let plan_idx = b.inlined_closures.len() as u32;
                b.inlined_closures.push(crate::codegen::PlainClosurePlan {
                    child: plan.child,
                    this_reg: remapped_this,
                    parent_upval_count: 0,
                    is_vals: plan.is_vals,
                    upvalues: remapped_upvals,
                });
                defs[dst as usize] = b.push_out(
                    Op::MakeClosure {
                        dst: 0,
                        ip: 0,
                        captures,
                        inlined_plan: Some(plan_idx),
                    },
                    Rep::Tagged,
                    Some(s),
                );
            }
        }
        Instr::CellGet { dst, cell } => {
            let c = b.tagged(defs[cell as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::CellGet { cell: c, ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::CellSet { cell, src } | Instr::CellSetChecked { cell, src } => {
            let c = b.tagged(defs[cell as usize]);
            let x = b.tagged(defs[src as usize]);
            let checked = matches!(*ins, Instr::CellSetChecked { .. });
            let s = checked.then(|| fs.id(b, defs));
            b.push_out(
                Op::CellSet {
                    cell: c,
                    src: x,
                    checked,
                    ip: ip as u32,
                },
                Rep::Void,
                s,
            );
        }
        Instr::NewObject { dst, hint } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::NewObject { hint, ip: ip as u32, inlined: !f.is_top }, Rep::Tagged, Some(s));
        }
        Instr::NewPlannedObject { dst, plan } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::NewPlannedObject { plan: u32::from(plan), ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::AppendDataProp { obj, name, val } => {
            let o = b.tagged(defs[obj as usize]);
            let x = b.tagged(defs[val as usize]);
            let s = fs.id(b, defs);
            b.push_out(
                Op::AppendDataProp {
                    obj: o,
                    name,
                    val: x,
                    ip: ip as u32,
                },
                Rep::Void,
                Some(s),
            );
        }
        Instr::InitDataProp { obj, name, val } => {
            let s = fs.id(b, defs);
            defs[obj as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_obj_init_ic as *const ()),
                    ip: ip as u32,
                    packed: obj as u64 | (val as u64) << 16 | (name as u64) << 32 | 1u64 << 56,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ObjectSpread { target, src } => {
            let s = fs.id(b, defs);
            defs[target as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_obj_init_ic as *const ()),
                    ip: ip as u32,
                    packed: target as u64 | (src as u64) << 16,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::FinalizeObjectKeyed {
            dst, key_base, count, ..
        } => {
            // Tier C's call (`jit_obj_init_ic` op 2): the frame state puts
            // the staged block in the window the helper reads.
            let s = fs.id(b, defs);
            if let Some((plan_ptr, shape)) = keyed_literal_baked(b, f, ip, defs, key_base, count) {
                // Every key is a constant that spells the key a shape this
                // site made has at its place: the defines would make that
                // shape again (`Vm::finalize_object_keyed` compares the same
                // texts at each run), so this is the static literal of that
                // shape's plan, its values the block's second half.
                let val_base = key_base + count;
                let vals: Vec<V> = (0..count).map(|k| defs[(val_base + k) as usize]).collect();
                defs[dst as usize] = b.push_out(
                    Op::Literal {
                        inlined: false,
                        plan_ptr,
                        shape,
                        val_base,
                        count,
                        ip: ip as u32,
                        vals,
                    },
                    Rep::Tagged,
                    Some(s),
                );
                return Some(Flow::Next);
            }
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_obj_init_ic as *const ()),
                    ip: ip as u32,
                    packed: key_base as u64 | (count as u64) << 16 | 2u64 << 56,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ObjectRest {
            dst,
            src,
            exclude_start,
            exclude_count,
        } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_cold_op_ic as *const ()),
                    ip: ip as u32,
                    packed: src as u64 | (exclude_start as u64) << 16 | (exclude_count as u64) << 32,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ArrayAppend { arr, val, spread } => {
            let a = b.tagged(defs[arr as usize]);
            let v = b.tagged(defs[val as usize]);
            let s = fs.id(b, defs);
            defs[arr as usize] = b.push_out(
                Op::ArrayAppend {
                    arr: a,
                    val: v,
                    spread,
                    ip: ip as u32,
                    packed: arr as u64 | (val as u64) << 16 | (spread as u64) << 32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::IterToArray { dst, src, count } => {
            defs[dst as usize] = if count & !0x7FFF == crate::bytecode::ITER_PROBE {
                b.emit(Op::IterProbe, Rep::Tagged)
            } else if f.is_top
                && count != crate::bytecode::ITER_LIST
                && !f.generic(ip)
                && f.heap.arr_iter_witness.is_some()
                && super::opt_iter_array_enabled()
            {
                // Destructuring an Array reads its elements where they are.
                b.built_in_array(defs[src as usize], fs, defs)
            } else {
                let a = b.tagged(defs[src as usize]);
                let s = fs.id(b, defs);
                b.push_out(
                    Op::IterToArray {
                        src: a,
                        ip: ip as u32,
                        packed: src as u64 | (count as u64) << 16,
                    },
                    Rep::Tagged,
                    Some(s),
                )
            };
        }
        Instr::StrAppendInPlace { dst, a, b: rhs } => {
            let x = b.tagged(defs[a as usize]);
            let y = b.tagged(defs[rhs as usize]);
            let s = fs.id(b, defs);
            let site = crate::vm::append_site(f.heap.func_id, dst, a);
            defs[dst as usize] = b.push_out(Op::StrAppend(x, y, site), Rep::Tagged, Some(s));
        }
        // An Int stays one (`Vm::to_concat_piece`).
        Instr::ToStr { dst, a } if b.insts[defs[a as usize] as usize].rep == Rep::I32 => {
            defs[dst as usize] = defs[a as usize];
        }
        Instr::ToStr { dst, a } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_to_str_ic as *const ()),
                    ip: ip as u32,
                    packed: a as u64,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ToNum { dst, a } => {
            let v = defs[a as usize];
            defs[dst as usize] = match b.insts[v as usize].rep {
                Rep::I32 | Rep::F64 => v,
                Rep::Bool => b.bool_i32(v),
                _ => {
                    let src = b.tagged(v);
                    let s = fs.id(b, defs);
                    b.push_out(
                        Op::ToNum {
                            src,
                            ip: ip as u32,
                            number: false,
                        },
                        Rep::Tagged,
                        Some(s),
                    )
                }
            };
        }
        Instr::StaticFn { dst, .. } | Instr::GlobalFn { dst, .. }
            if super::opt_num_tests_enabled() && plain_tests_ready(&f.heap) && num_test_call(&f.p.code[ip]).is_some() =>
        {
            let c = num_test_call(&f.p.code[ip])?;
            let s = fs.id(b, defs);
            let v = b.tagged(defs[c.callee as usize]);
            let bits = f.heap.num_test_bits[c.at];
            b.push_out(Op::GuardBits { v, bits, ip: ip as u32, inlined: !f.is_top }, Rep::Void, Some(s));
            let x = defs[c.arg as usize];
            defs[dst as usize] = match b.rep(x) {
                Rep::I32 => b.konst(Op::ConstBool(c.test != NumTest::NaN), Rep::Bool),
                Rep::F64 => b.emit(Op::NumIs(x, c.test), Rep::Bool),
                _ if !c.converts => {
                    let x = b.tagged(x);
                    b.emit(Op::NumIs(x, c.test), Rep::Bool)
                }
                // A callee in line runs no code of the program.
                _ if !f.is_top => {
                    let x = b.f64(x, fs, defs);
                    b.emit(Op::NumIs(x, c.test), Rep::Bool)
                }
                _ => {
                    let src = b.tagged(x);
                    let x = b.push_out(Op::ToNum { src, ip: ip as u32, number: false }, Rep::Tagged, Some(s));
                    b.emit(Op::NumIs(x, c.test), Rep::Bool)
                }
            };
        }
        Instr::StaticFn {
            dst,
            op: op @ (crate::bytecode::StaticFn::StringFromCodePoint
                | crate::bytecode::StaticFn::StringFromCharCode),
            callee,
            arg_base,
            argc: 1,
            ..
        } if super::opt_str_from_char_enabled()
            && if op == crate::bytecode::StaticFn::StringFromCodePoint {
                f.heap.str_from_code_point_bits != 0
            } else {
                f.heap.str_from_char_code_bits != 0
            } =>
        {
            let s = fs.id(b, defs);
            let cv = b.tagged(defs[callee as usize]);
            let av = defs[arg_base as usize];
            defs[dst as usize] = b.push_out(
                Op::StringFromChar {
                    is_code_point: op == crate::bytecode::StaticFn::StringFromCodePoint,
                    callee: cv,
                    arg: av,
                    ip: ip as u32,
                    inlined: !f.is_top,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::StaticFn { dst, .. } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_static_fn_ic as *const ()),
                    ip: ip as u32,
                    packed: 0,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::GlobalFn {
            dst,
            op: crate::bytecode::GlobalFn::Boolean,
            callee,
            arg_base,
            argc,
        } if argc <= 1 && plain_tests_ready(&f.heap) => {
            let s = fs.id(b, defs);
            let cv = b.tagged(defs[callee as usize]);
            b.push_out(
                Op::GuardBits {
                    v: cv,
                    bits: f.heap.boolean_fn_bits,
                    ip: ip as u32,
                    inlined: !f.is_top,
                },
                Rep::Void,
                Some(s),
            );
            defs[dst as usize] = if argc == 0 {
                b.konst(Op::ConstBool(false), Rep::Bool)
            } else {
                b.truthy(defs[arg_base as usize], fs, defs)
            };
        }
        Instr::GlobalFn {
            dst,
            op: crate::bytecode::GlobalFn::BigInt,
            callee,
            arg_base,
            argc: 1,
        } if f.heap.bigint_fn_bits != 0 && !f.generic(ip) && super::opt_bigint_enabled() => {
            let s = fs.id(b, defs);
            let v = b.tagged(defs[callee as usize]);
            b.push_out(Op::GuardBits { v, bits: f.heap.bigint_fn_bits, ip: ip as u32, inlined: !f.is_top }, Rep::Void, Some(s));
            let v = defs[arg_base as usize];
            let v = match b.rep(v) {
                Rep::I32 | Rep::F64 => v,
                _ => b.tagged(v),
            };
            defs[dst as usize] = b.push_out(Op::BigFromNum(v), Rep::Tagged, Some(s));
        }
        Instr::GlobalFn {
            dst,
            op: crate::bytecode::GlobalFn::Number,
            callee,
            arg_base,
            argc,
        } if argc <= 1 && f.heap.number_fn_bits != 0 => {
            let s = fs.id(b, defs);
            let cv = b.tagged(defs[callee as usize]);
            b.push_out(
                Op::GuardBits {
                    v: cv,
                    bits: f.heap.number_fn_bits,
                    ip: ip as u32,
                    inlined: !f.is_top,
                },
                Rep::Void,
                Some(s),
            );
            defs[dst as usize] = if argc == 0 {
                b.konst(Op::ConstTagged(Value::int(0).bits()), Rep::Tagged)
            } else {
                let v = defs[arg_base as usize];
                match b.insts[v as usize].rep {
                    Rep::I32 | Rep::F64 => b.tagged(v),
                    _ if b.is_big(v) => match b.insts[v as usize].op {
                        Op::BigFromRaw { raw, signed } => b.emit(Op::BigRawToF64 { raw, signed }, Rep::F64),
                        _ => b.push_out(Op::BigToF64(v), Rep::F64, Some(s)),
                    },
                    _ => {
                        let src = b.tagged(v);
                        b.push_out(
                            Op::ToNum {
                                src,
                                ip: ip as u32,
                                number: true,
                            },
                            Rep::Tagged,
                            Some(s),
                        )
                    }
                }
            };
        }
        Instr::ArrayCtor {
            dst,
            callee,
            arg_base,
            argc,
            is_construct,
        } => {
            let s = fs.id(b, defs);
            let packed = (callee.unwrap_or(0xFFFF) as u64)
                | ((arg_base as u64) << 16)
                | ((is_construct as u64) << 32);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_array_ctor_ic as *const ()),
                    ip: ip as u32,
                    packed,
                    argc,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::GlobalFn {
            dst,
            op,
            callee,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_global_fn_ic as *const ()),
                    ip: ip as u32,
                    packed: callee as u64
                        | (arg_base as u64) << 16
                        | (argc as u64) << 32
                        | (op as u8 as u64) << 48,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ObjectKeys {
            dst,
            obj,
            callee,
            this_v,
        } => {
            let o = b.tagged(defs[obj as usize]);
            let cv = b.tagged(defs[callee as usize]);
            let tv = b.tagged(defs[this_v as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::ObjectKeys {
                    obj: o,
                    callee: cv,
                    this_v: tv,
                    ip: ip as u32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ObjectValues {
            dst,
            obj,
            callee,
            this_v,
        }
        | Instr::ObjectEntries {
            dst,
            obj,
            callee,
            this_v,
        } => {
            let op: u64 = if matches!(*ins, Instr::ObjectValues { .. }) { 1 } else { 2 };
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_obj_enum_ic as *const ()),
                    ip: ip as u32,
                    packed: obj as u64 | (callee as u64) << 16 | (this_v as u64) << 32 | op << 56,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::HasProp {
            dst,
            key,
            obj,
            brand: false,
        } => {
            let k = b.tagged(defs[key as usize]);
            let o = b.tagged(defs[obj as usize]);
            let s = fs.id(b, defs);
            let plan = f.has_prop.and_then(|m| m.get(&ip)).and_then(|hp| {
                if !hp.ways.is_empty()
                    && matches!(b.insts[k as usize].op, Op::ConstTagged(kb) if kb == hp.key_bits)
                {
                    let idx = u16::try_from(b.has_prop_plans.len()).ok()?;
                    b.has_prop_plans.push(hp.clone());
                    Some(idx)
                } else {
                    None
                }
            });
            defs[dst as usize] = b.push_out(
                Op::HasProp {
                    key: k,
                    obj: o,
                    ip: ip as u32,
                    inlined: !f.is_top,
                    plan,
                },
                Rep::Bool,
                Some(s),
            );
        }
        Instr::HasProp {
            dst,
            key,
            obj,
            brand: true,
        } => {
            let s = fs.id_priv(b, defs, f);
            if let Some(l) = f.priv_site(ip) {
                let o = b.tagged(defs[obj as usize]);
                b.priv_once(l, s);
                let ways = l.shapes().to_vec();
                defs[dst as usize] = b.push_out(Op::PrivIn { obj: o, ways }, Rep::Bool, Some(s));
                return Some(Flow::Next);
            }
            if !f.is_top {
                return None;
            }
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_private_in_ic as *const ()),
                    ip: ip as u32,
                    packed: obj as u64 | (key as u64) << 16,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::LenOf { dst, obj } => {
            let o = b.tagged(defs[obj as usize]);
            defs[dst as usize] = b.emit(Op::LenOf { obj: o }, Rep::Tagged);
        }
        Instr::ArgsObject { kind, f: other, .. } => {
            let s = fs.id(b, defs);
            if kind == crate::bytecode::ARGS_KEY {
                let k = b.index_key(defs[other as usize]);
                b.push_out(Op::GuardArgsKey(k), Rep::Void, Some(s));
            } else {
                let v = if kind == crate::bytecode::ARGS_ITER {
                    b.emit(Op::IterProbe, Rep::Tagged)
                } else {
                    let o = b.tagged(defs[other as usize]);
                    b.emit(Op::ArgsList { kind, f: o }, Rep::Tagged)
                };
                let bits = Value::TRUE.bits();
                b.push_out(Op::GuardBits { v, bits, ip: ip as u32, inlined: true }, Rep::Void, Some(s));
            }
        }
        Instr::ForInKeys { dst, obj } => {
            let o = b.tagged(defs[obj as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::ForInKeys { obj: o, ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::ForInLive { dst, obj, key, recv } => {
            let o = b.tagged(defs[obj as usize]);
            let k = b.tagged(defs[key as usize]);
            let r = b.tagged(defs[recv as usize]);
            defs[dst as usize] = b.emit(Op::ForInLive { obj: o, key: k, recv: r }, Rep::Bool);
        }
        Instr::SuperGet {
            dst,
            home_class_id,
            name,
        } => {
            let s = fs.id(b, defs);
            let known = f
                .supers
                .and_then(|m| m.get(&ip))
                .filter(|l| !f.is_top || (l.kind == SuperKind::Method && !f.generic(ip)));
            if let Some(known) = known {
                let m = b.guard_super(known, s)?;
                defs[dst as usize] = if known.kind == SuperKind::Method {
                    m
                } else {
                    let g = f.callees.get(&known.fid)?;
                    let v = b.inline_call(g, known.fid, Some(m), defs[0], &[], s, f.i32_spec_blame, f.callees, f.inline_depth + 1, None)?;
                    b.tagged(v)
                };
                return Some(Flow::Next);
            }
            if !f.is_top {
                return None;
            }
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_super_get_ic as *const ()),
                    ip: ip as u32,
                    packed: home_class_id as u64 | (name as u64) << 32,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        // In an inlined setter only (`setter_ops`): the object is one the
        // write's guards walk.
        Instr::SuperBase { dst, .. } if !f.is_top => {
            defs[dst as usize] = b.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
        }
        Instr::SuperSet { val, .. } if !f.is_top => {
            let s = fs.id(b, defs);
            let known = f.supers.and_then(|m| m.get(&ip)).filter(|l| l.kind == SuperKind::Setter)?;
            let m = b.guard_super(known, s)?;
            let body = f.callees.get(&known.fid)?;
            b.inline_call(body, known.fid, Some(m), defs[0], &[defs[val as usize]], s, f.i32_spec_blame, f.callees, f.inline_depth + 1, None)?;
        }
        Instr::NewRegExp {
            dst,
            pattern,
            flags,
            is_construct,
        } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_new_regexp_ic as *const ()),
                    ip: ip as u32,
                    packed: pattern as u64 | (flags as u64) << 16 | (is_construct as u64) << 32,
                    argc: 0,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::RegExpLitProbe { dst, pattern, flags } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::RegExpLitProbe {
                    pattern,
                    flags,
                    ip: ip as u32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::RegExpLitTest {
            dst,
            arg,
            pattern,
            flags,
        } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::RegExpLitTest {
                    arg,
                    pattern,
                    flags,
                    ip: ip as u32,
                    packed: arg as u64 | (pattern as u64) << 16 | (flags as u64) << 40,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::RegExpMethod {
            dst,
            op,
            callee,
            this_v,
            arg_base,
            argc,
        } => {
            use crate::bytecode::RegExpMethod as R;
            let s = fs.id(b, defs);
            let want_a0 = (matches!(op, R::Test | R::Exec | R::Match | R::MatchAll) && argc == 1)
                || (op == R::Replace && argc == 2);
            let want_a1 = op == R::Replace && argc == 2;
            defs[dst as usize] = b.push_out(
                Op::RegExpMethod {
                    op,
                    exec_mode: RegExpExecMode::Normal,
                    callee,
                    callee_v: defs[callee as usize],
                    this_v,
                    this_ssa: defs[this_v as usize],
                    arg_base,
                    arg0_v: want_a0.then(|| defs[arg_base as usize]),
                    arg1_v: want_a1.then(|| defs[(arg_base + 1) as usize]),
                    argc,
                    ip: ip as u32,
                    packed: ((this_v as u64) << 32) | ((callee as u64) << 16) | arg_base as u64,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::CallMethodComputed {
            dst,
            obj,
            key,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_call_method_computed_dense as *const ()),
                    ip: ip as u32,
                    packed: ((obj as u64) << 32) | ((key as u64) << 16) | arg_base as u64,
                    argc,
                    lane: CallLane::Computed {
                        obj,
                        key,
                        arg_base,
                        dst,
                    },
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ThisCheck { src } => {
            // A register that holds a checked `this` holds one still: an
            // initialized `this` is never uninitialized again, and what
            // `super()` returned in its place has been put there.
            let checked = super::super::this_check_elide_enabled()
                && matches!(b.insts[defs[src as usize] as usize].op, Op::ThisCheck { .. });
            if !checked {
                let x = b.tagged(defs[src as usize]);
                let s = fs.id(b, defs);
                defs[src as usize] = b.push_out(Op::ThisCheck { src: x, ip: ip as u32 }, Rep::Tagged, Some(s));
            }
        }
        Instr::SuperCtorFetch { dst, home_class_id } => {
            let baked = f.super_parents.and_then(|m| m.get(&home_class_id).copied());
            defs[dst as usize] = b.push_out(
                Op::SuperCtorFetch {
                    home_class_id,
                    baked,
                },
                Rep::Tagged,
                None,
            );
        }
        Instr::SuperCtor {
            ctor,
            home_class_id,
            arg_base,
            argc,
        } => {
            let s = fs.id(b, defs);
            let packed = ((home_class_id as u64) << 32) | ((ctor as u64) << 16) | arg_base as u64;
            let op = match f.super_ctors.and_then(|m| m.get(&ip)).copied() {
                Some(plan) if argc <= 255 => Op::SuperCtorDirect {
                    plan,
                    ctor,
                    arg_base,
                    argc,
                    spread: None,
                    ip: ip as u32,
                    packed,
                },
                _ => Op::CallOut {
                    helper: helper(crate::vm::jit_super_ctor_ic as *const ()),
                    ip: ip as u32,
                    packed,
                    argc,
                    lane: CallLane::None,
                },
            };
            defs[0] = b.push_out(op, Rep::Tagged, Some(s));
        }
        Instr::SuperCtorSpread { ctor, args, .. } => {
            let s = fs.id(b, defs);
            let op = match f.super_ctors.and_then(|m| m.get(&ip)).copied() {
                Some(plan) => Op::SuperCtorDirect {
                    plan,
                    ctor,
                    arg_base: 0,
                    argc: 13,
                    spread: Some(args),
                    ip: ip as u32,
                    packed: 0,
                },
                None => Op::CallOut {
                    helper: helper(crate::vm::jit_cold_op_ic as *const ()),
                    ip: ip as u32,
                    packed: 0,
                    argc: 13,
                    lane: CallLane::None,
                },
            };
            defs[0] = b.push_out(op, Rep::Tagged, Some(s));
        }
        // An int is its own key, and the access throws for a base that is
        // nullish.
        Instr::ToPropKey { dst, src, .. } if b.rep(defs[src as usize]) == Rep::I32 => {
            defs[dst as usize] = defs[src as usize];
        }
        Instr::ToPropKey { dst, obj, src } => {
            // A literal's computed key (`{ [NEXT]: v }`): the base is the
            // literal's placeholder, a number, so only the key is looked at,
            // and a key that is a symbol, a flat string or a primitive is
            // its own conversion (`Vm::coerce_index_key`). When it is a
            // constant, that is known here. The op's inline path knows a
            // string by its mirror word and sent every symbol to the helper.
            if matches!(b.insts[defs[obj as usize] as usize].op, Op::ConstI32(_) | Op::ConstF64(_))
                && const_is_prop_key(b, f, defs[src as usize])
            {
                defs[dst as usize] = defs[src as usize];
                return Some(Flow::Next);
            }
            let o = b.tagged(defs[obj as usize]);
            let x = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::ToPropKey { obj: o, src: x, ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::ToConcatKey { dst, src } => {
            let x = b.tagged(defs[src as usize]);
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(Op::ToConcatKey { src: x, ip: ip as u32 }, Rep::Tagged, Some(s));
        }
        Instr::InitDataPropDyn { obj, key, val } => {
            let o = b.tagged(defs[obj as usize]);
            let k = b.tagged(defs[key as usize]);
            let x = b.tagged(defs[val as usize]);
            let s = fs.id(b, defs);
            defs[obj as usize] = b.push_out(
                Op::InitDataPropDyn {
                    obj_reg: obj,
                    obj: o,
                    key: k,
                    val: x,
                    ip: ip as u32,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::ArrayFrom { dst, .. }
        | Instr::MathSpread { dst, .. }
        | Instr::NewMap { dst, .. }
        | Instr::NewSet { dst, .. }
        | Instr::CallMethodSpread { dst, .. }
        | Instr::CallWithThisSpread { dst, .. }
        | Instr::NewSpread { dst, .. }
        | Instr::DeleteIndex { dst, .. }
        | Instr::JsonStringify { dst, .. }
        | Instr::JsonParse { dst, .. }
        | Instr::ArrayRest { dst, .. }
        | Instr::GetIndexConcat { dst, .. } => {
            let (cold_op, packed): (u16, u64) = match *ins {
                Instr::MathSpread {
                    op,
                    callee,
                    this_v,
                    args,
                    ..
                } => (
                    1,
                    callee as u64
                        | (this_v as u64) << 16
                        | (args as u64) << 32
                        | (op as u64) << 48,
                ),
                Instr::ArrayFrom { .. } => (2, 0),
                Instr::NewMap { .. } => (3, 0),
                Instr::NewSet { .. } => (4, 0),
                Instr::CallMethodSpread { .. } => (5, 0),
                Instr::CallWithThisSpread { .. } => (6, 0),
                Instr::NewSpread { .. } => (7, 0),
                Instr::DeleteIndex { .. } => (8, 0),
                Instr::JsonStringify { .. } => (9, 0),
                Instr::JsonParse { .. } => (10, 0),
                Instr::ArrayRest { .. } => (16, 0),
                Instr::GetIndexConcat { .. } => (18, 0),
                _ => unreachable!(),
            };
            let lane = match *ins {
                Instr::CallWithThisSpread { callee, this_v, args, .. } => {
                    CallLane::Spread { callee, this: Some(this_v), args, dst }
                }
                _ => CallLane::None,
            };
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_cold_op_ic as *const ()),
                    ip: ip as u32,
                    packed,
                    argc: cold_op,
                    lane,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::CallSpread { dst, callee, args } if super::opt_call_spread_cold_enabled() => {
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_call_spread_ic as *const ()),
                    ip: ip as u32,
                    packed: callee as u64 | (args as u64) << 16,
                    argc: 0,
                    lane: CallLane::Spread { callee, this: None, args, dst },
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::Pow { dst, a, b: c }
            if f.is_top && !f.generic(ip)
                || pow_of_numbers(b.rep(defs[a as usize]), b.rep(defs[c as usize])) =>
        {
            let x = b.f64(defs[a as usize], fs, defs);
            let y = b.f64(defs[c as usize], fs, defs);
            defs[dst as usize] = b.pow(x, y);
        }
        Instr::Pow { dst, .. } | Instr::DeleteProp { dst, .. }
            if super::opt_call_spread_cold_enabled() =>
        {
            let cold_op: u16 = match *ins {
                Instr::Pow { .. } => 19,
                Instr::DeleteProp { .. } => 20,
                _ => unreachable!(),
            };
            let s = fs.id(b, defs);
            defs[dst as usize] = b.push_out(
                Op::CallOut {
                    helper: helper(crate::vm::jit_cold_op_ic as *const ()),
                    ip: ip as u32,
                    packed: 0,
                    argc: cold_op,
                    lane: CallLane::None,
                },
                Rep::Tagged,
                Some(s),
            );
        }
        Instr::DeleteProp { dst, .. }
        | Instr::Pow { dst, .. }
        | Instr::CallSpread { dst, .. } => {
            let s = fs.id(b, defs);
            b.push_out(Op::BailOnly { ip: ip as u32 }, Rep::Void, Some(s));
            defs[dst as usize] = b.konst(Op::ConstTagged(undefined_bits), Rep::Tagged);
        }
        _ => return None,
    }
    Some(Flow::Next)
}

/// Whether `i` is arithmetic that converts its operands with ToNumber. An
/// `Add` may be a concatenation, and a comparison one of strings.
fn to_number_operands(i: &Instr) -> bool {
    matches!(
        i,
        Instr::Sub { .. }
            | Instr::Mul { .. }
            | Instr::Div { .. }
            | Instr::Mod { .. }
            | Instr::Pow { .. }
            | Instr::AddInt { .. }
            | Instr::Neg { .. }
            | Instr::Bitwise { .. }
            | Instr::BitNot { .. }
            | Instr::MathOp { .. }
    )
}

/// The frame state of the op being built, made on its first guard (or one
/// given: an inlined body's guards all take its call's).
struct FsCtx<'a> {
    ip: u32,
    live: Option<&'a Bits>,
    readonly_param: &'a [bool],
    id: Option<u32>,
    /// The op at `ip` is arithmetic whose operands ToNumber converts, and a
    /// body built for Numbers has left here: `Builder::f64` and `i32` convert
    /// any primitive.
    to_number: bool,
}

impl FsCtx<'_> {
    fn id(&mut self, b: &mut Builder, defs: &[V]) -> u32 {
        if let Some(id) = self.id {
            return id;
        }
        let id = b.states.len() as u32;
        let mut regs = Vec::new();
        if let Some(live) = self.live {
            live.for_each_set(|r| {
                if !self.readonly_param[r] {
                    regs.push((r as u16, defs[r]));
                }
            });
        }
        b.states.push(FrameState {
            ip: self.ip,
            why: self.ip,
            regs,
            virt_cells: Vec::new(),
            virt_closures: Vec::new(),
            virt_objs: Vec::new(),
        });
        self.id = Some(id);
        id
    }

    /// The state of an element access compiled for one kind of array: at the
    /// top level it has only that to give up.
    fn id_elem_kind(&mut self, b: &mut Builder, defs: &[V], is_top: bool) -> u32 {
        if is_top { self.id_why(b, defs, self.ip | ELEM_KIND_BIT) } else { self.id(b, defs) }
    }

    /// The state of the private-name access at this op of `f`.
    fn id_priv(&mut self, b: &mut Builder, defs: &[V], f: &Fn) -> u32 {
        let layouts = f.is_top && f.priv_site(self.ip as usize).is_some();
        if layouts { self.id_why(b, defs, self.ip | PRIV_LAYOUT_BIT) } else { self.id(b, defs) }
    }

    fn id_why(&mut self, b: &mut Builder, defs: &[V], why: u32) -> u32 {
        let base_id = self.id(b, defs);
        let base_ip = b.states[base_id as usize].ip;
        let regs = b.states[base_id as usize].regs.clone();
        let id = b.states.len() as u32;
        b.states.push(FrameState {
            ip: base_ip,
            why,
            regs,
            virt_cells: Vec::new(),
            virt_closures: Vec::new(),
            virt_objs: Vec::new(),
        });
        id
    }
}

struct Builder<'a> {
    insts: Vec<Inst>,
    states: Vec<FrameState>,
    blocks: Vec<Block>,
    cur_block: B,
    cur_preds: Vec<B>,
    /// The current block's conversions: (value, representation) -> value.
    memo: Vec<(V, Rep, V)>,
    /// The current block's values, in order.
    out: Vec<V>,
    /// The constants, made once each at the entry: (representation, bits,
    /// value). Made where the bytecode loads them, a loop's rebuilt them
    /// every iteration.
    consts: Vec<(Rep, u64, V)>,
    inlined: u32,
    inlined_callees: Vec<u32>,
    /// The top-level call sites whose callee is inlined in part, each with
    /// the callee's cold blocks (`partial_inline_cold`).
    partial_at: FxHashMap<usize, PartialPlan>,
    /// The cold blocks of the callee the next `inline_class_poly` or
    /// `inline_poly_call` inlines, which takes them.
    partial_cold: Option<PartialPlan>,
    /// The intrinsic `Math` (`Inputs::math`), for inlined callees.
    math: Option<MathIntrinsicGuard>,
    /// Helper addresses + compile-time `atoms` snapshot, for inlined callees.
    heap: super::super::HeapHelpers,
    /// The current block's shape checks: (object, shape, its values
    /// pointer), forgotten at an op that may reshape (`Op::may_reshape`).
    shape_memo: Vec<(V, u32, V)>,
    /// Dominating `IsAtomOrPrim(x)` CSE cache: `(x, atom_ok)`. An SSA value's
    /// atomicity is immutable, so entries survive calls and reshapes.
    atom_memo: Vec<(V, V)>,
    /// The current block's `GuardConstObj(obj, oidx, ver)` checks, cleared on
    /// `Op::may_reshape()`.
    const_obj_memo: Vec<(V, u32, u32)>,
    /// The flags the current block's `PrivOnce` checks read, cleared likewise
    /// and at each new block.
    priv_memo: Vec<usize>,
    /// The current block's directly-routable `LoadGlobal(idx)` CSE cache,
    /// cleared on `Op::may_reshape()` and `Op::StoreGlobal(..)`.
    global_memo: Vec<(u32, V)>,
    /// Number of stack `TA_RECORD` slots allocated across top-level and inlined `GetIndex`es.
    ta_count: u8,
    /// The `for...of` steps whose element is yet to be read.
    iter_elems: Vec<IterElem>,
    /// Of the step just built: the `JumpIfTrue` after it, and whether there
    /// is another element.
    iter_more: Option<(usize, V)>,
    /// Shared `TA_RECORD` slot per `(inlined_callee_fid, callee_obj_reg)`.
    inlined_ta: FxHashMap<(u64, u16), u8>,
    atoms: &'a super::super::AtomSet,
    lit_shapes: &'a super::super::LitShapes,
    /// Immutable evaluated ES module `const` global values (`gidx -> Value bits`).
    const_globals: &'a FxHashMap<u32, u64>,
    /// `Inputs::folded_globals`.
    folded_globals: &'a rustc_hash::FxHashSet<u32>,
    /// Verified `func_id`s for folded `const_globals` holding user functions/closures.
    const_global_fids: &'a FxHashMap<u64, u32>,
    /// Folded `const_props` function `Value` bits rooted in `Vm::jit_const_strings`.
    const_rooted_fns: &'a rustc_hash::FxHashSet<u64>,
    /// Remapped plain closure plans created inside inlined callees.
    inlined_closures: Vec<super::super::PlainClosurePlan>,
    /// Inline shape/class IC plans indexed by `Op::HasProp::plan`.
    has_prop_plans: Vec<super::HasPropPlan>,
    /// Polymorphic ES5 prototype guard plans indexed by `Op::IsProtoPoly::plan`.
    proto_poly_plans: Vec<super::super::ProtoPolyLane>,
    super_lanes: Vec<super::super::SuperLane>,
    /// The receiver of the setter being inlined and its shape.
    recv_shape: Option<(V, u32)>,
    /// `Inputs::class_values`, for inlined callees.
    class_values: &'a FxHashMap<u32, (u64, ClassStamp)>,
    /// The top level's `New`s to build in line.
    new_at: rustc_hash::FxHashSet<usize>,
    /// The instances under construction, innermost last.
    virts: Vec<Virt>,
    /// `Fn::ctor` of the next body inlined.
    ctor_next: Option<(usize, usize)>,
    /// A construction could not be built: the body is built again.
    new_failed: bool,
}

/// An instance under construction in line: no object yet, its fields values.
#[derive(Clone)]
struct Virt {
    plan: &'static super::super::CtorInline,
    /// What a register holding the instance holds: read by no op.
    this: V,
    /// What `this` is before a derived constructor's `super(...)`: likewise.
    unmade: V,
    /// The fields stored so far, in order.
    fields: Vec<(String, V)>,
    /// The `New` is the compiled function's own, not one inside a function
    /// inlined there: what follows it never runs it again.
    top: bool,
    /// What the bodies wrote elsewhere, and the values: nothing may be written
    /// until the instance is made, when no guard is left to fail. Those of
    /// the constructions inside this one are here too.
    stores: Vec<(Dest, V)>,
}

/// Where a write a construction makes outside its instance goes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Dest {
    /// A global slot.
    Global(u32),
    /// The slot of a static member `class` holds at version `ver`.
    Static { class: u32, ver: u32, vals: u64, slot: u32 },
}

impl Dest {
    /// Where a static member `site` names is held.
    fn of(site: &super::super::StaticSite) -> Dest {
        let (class, ver) = site.hops.last().copied().unwrap_or((site.class, site.ver));
        Dest::Static { class, ver, vals: site.vals, slot: site.slot }
    }
}

impl Builder<'_> {
    /// The value a construction has yet to write to `to`.
    fn pending(&self, to: Dest) -> Option<V> {
        self.virts.first()?.stores.iter().find(|(have, _)| *have == to).map(|&(_, v)| v)
    }

    fn write_later(&mut self, to: Dest, v: V) {
        let stores = &mut self.virts[0].stores;
        match stores.iter_mut().find(|(have, _)| *have == to) {
            Some(store) => store.1 = v,
            None => stores.push((to, v)),
        }
    }

    /// Whether a construction has yet to write a static member: a read that
    /// may be of any class would miss it.
    fn static_pending(&self) -> bool {
        self.virts.first().is_some_and(|v| v.stores.iter().any(|(to, _)| matches!(to, Dest::Static { .. })))
    }

    /// Whether a getter an inlined read finds may run where the builder is: it
    /// would not see what a construction has yet to write.
    fn inline_getter_ok(&self, f: &Fn) -> bool {
        f.allow_inline_getter && self.virts.first().is_none_or(|v| v.stores.is_empty())
    }

    fn const_val(&mut self, bits: u64) -> V {
        let val = Value::from_bits(bits);
        if val.is_int() {
            self.konst(Op::ConstI32(val.as_int()), Rep::I32)
        } else if val.is_number() {
            self.konst(Op::ConstF64(val.as_f64()), Rep::F64)
        } else if val.is_bool() {
            self.konst(Op::ConstBool(val.as_bool()), Rep::Bool)
        } else {
            self.konst(Op::ConstTagged(bits), Rep::Tagged)
        }
    }
    fn is_atom_or_prim(&mut self, x: V) -> V {
        if let Some(&(_, ok)) = self.atom_memo.iter().find(|&&(v, _)| v == x) {
            return ok;
        }
        let ok = self.emit(Op::IsAtomOrPrim(x), Rep::Bool);
        self.atom_memo.push((x, ok));
        ok
    }

    /// `Op::RouteGuard`, once until the next op that may run other code.
    fn route_guard(&mut self, fs: u32) {
        const ROUTES: u32 = u32::MAX;
        if !self.global_memo.iter().any(|&(i, _)| i == ROUTES) {
            let v = self.push_out(Op::RouteGuard, Rep::Void, Some(fs));
            self.global_memo.push((ROUTES, v));
        }
    }

    fn load_global(&mut self, idx: u32, fs: u32) -> V {
        if let Some(&(_, v)) = self.global_memo.iter().find(|&&(i, _)| i == idx) {
            return v;
        }
        let v = self.push_out(Op::LoadGlobal(idx), Rep::Tagged, Some(fs));
        self.global_memo.push((idx, v));
        v
    }

    /// The classes a static member is inherited through are as they were.
    fn guard_hops(&mut self, hops: &[(u32, u32)], fs: u32) {
        for &(class, ver) in hops {
            let c = self.konst(Op::ConstTagged(Value::heap(class).bits()), Rep::Tagged);
            self.guard_const_obj(c, class, ver, fs);
        }
    }

    /// A store to a static member while an instance is under construction
    /// (`Builder::virts`), which waits for it. `None`: not one that can.
    fn static_store_later(
        &mut self,
        site: Option<&super::super::StaticSite>,
        obj: u16,
        val: u16,
        defs: &[V],
        fs: &mut FsCtx,
    ) -> Option<Flow> {
        let site = site.filter(|_| self.virts[0].top)?;
        let s = fs.id(self, defs);
        let o = self.tagged(defs[obj as usize]);
        let v = self.tagged(defs[val as usize]);
        self.static_vals(o, site, s);
        self.write_later(Dest::of(site), v);
        Some(Flow::Next)
    }

    /// Where the values of `site`'s holder are, `obj` being the class it names.
    fn static_vals(&mut self, obj: V, site: &super::super::StaticSite, fs: u32) -> V {
        let (mut obj, mut class, mut ver) = (obj, site.class, site.ver);
        if let Some((&(c, v), hops)) = site.hops.split_last() {
            self.guard_const_obj(obj, class, ver, fs);
            self.guard_hops(hops, fs);
            (obj, class, ver) = (self.konst(Op::ConstTagged(Value::heap(c).bits()), Rep::Tagged), c, v);
        }
        let op = Op::StaticVals { obj, class, ver, vals: site.vals };
        self.push_out(op, Rep::Raw, Some(fs))
    }

    fn guard_const_obj(&mut self, obj: V, oidx: u32, ver: u32, fs: u32) {
        if self
            .const_obj_memo
            .iter()
            .any(|&(o, i, v)| o == obj && i == oidx && v == ver)
        {
            return;
        }
        self.push_out(Op::GuardConstObj { obj, oidx, ver }, Rep::Void, Some(fs));
        self.const_obj_memo.push((obj, oidx, ver));
    }

    fn has_shape_memo(&self, obj: V, shape: u32) -> bool {
        self.shape_memo.iter().any(|&(o, sh, _)| o == obj && sh == shape)
    }

    /// Fails once the class behind the private site `l` is evaluated again:
    /// one check per block while no other code runs.
    fn priv_once(&mut self, l: &super::super::PrivLane, fs: u32) {
        if !self.priv_memo.contains(&l.flag) {
            self.push_out(Op::PrivOnce { flag: l.flag }, Rep::Void, Some(fs));
            self.priv_memo.push(l.flag);
        }
    }

    /// The values pointer of `obj` and the slot in it of the private field
    /// the site `l` names, for a site of one layout or a receiver whose
    /// layout is known here. `None` for the others.
    fn priv_vals(&mut self, l: &super::super::PrivLane, obj: V, fs: u32) -> Option<(V, u32)> {
        // A subclass's instances have the field where the class's own do.
        if let [(_, slot), _, ..] = *l.shapes() {
            let known = l.shapes().iter().any(|&(sh, _)| self.recv_shape == Some((obj, sh)));
            if !known && l.shapes().iter().all(|&(_, at)| at == slot) {
                self.priv_once(l, fs);
                let mut set: Vec<u32> = l.shapes().iter().map(|&(sh, _)| sh).collect();
                set.sort_unstable();
                return Some((self.shape_vals_any(obj, set, fs), slot));
            }
        }
        let known = l.shapes().iter().copied().find(|&(sh, _)| {
            self.has_shape_memo(obj, sh) || self.recv_shape == Some((obj, sh))
        });
        let (shape, slot) = known.or(match *l.shapes() {
            [one] => Some(one),
            _ => None,
        })?;
        self.priv_once(l, fs);
        Some((self.shape_vals(obj, shape, fs), slot))
    }

    /// `obj`'s values pointer behind a check that it has one of the layouts
    /// in `set`, or the last such check that says as much.
    fn shape_vals_any(&mut self, obj: V, set: Vec<u32>, fs: u32) -> V {
        let says = |m: &(V, u32, V)| {
            m.0 == obj
                && match self.insts[m.2 as usize].op {
                    Op::ShapeValsAny { set: ref known, .. } => known.iter().all(|sh| set.contains(sh)),
                    _ => set.contains(&m.1),
                }
        };
        if let Some(&(_, _, v)) = self.shape_memo.iter().find(|m| says(m)) {
            return v;
        }
        let v = self.push_out(Op::ShapeValsAny { obj, set }, Rep::Raw, Some(fs));
        // No layout has this number: only the lookup above finds the entry.
        self.shape_memo.push((obj, crate::shape::DICT, v));
        v
    }

    /// `obj`'s values pointer behind its shape: one check per object and
    /// block while nothing reshapes it.
    fn shape_vals(&mut self, obj: V, shape: u32, fs: u32) -> V {
        if let Some(&(_, _, v)) = self.shape_memo.iter().find(|&&(o, sh, _)| o == obj && sh == shape) {
            return v;
        }
        let v = self.push_out(Op::ShapeVals { obj, shape }, Rep::Raw, Some(fs));
        self.shape_memo.push((obj, shape, v));
        v
    }

    /// What `v` appends, if it is a store a fused run may hold: the object,
    /// the value and the key. A named store the VM has seen append
    /// (`Op::SetPropAdd`), or a keyed store whose key is a constant symbol;
    /// to `this` only (the receiver itself, or a checked `this` after
    /// `super()`): the stores a constructor makes.
    fn add_run_store(
        &self,
        v: V,
        names: &[String],
        const_syms: &rustc_hash::FxHashSet<u64>,
    ) -> Option<(V, V, super::super::AddRunKey)> {
        use super::super::AddRunKey;
        let (obj, val, key) = match self.insts[v as usize].op {
            // Built for the body's own stores only, so the name is one of
            // the body's own (`names`).
            Op::SetPropAdd { obj, val, packed, .. } => {
                let name = names.get((packed >> 32) as usize)?;
                (obj, val, AddRunKey::Named(name.as_str().into()))
            }
            // `ta` is where the emitter looks for a typed array's record
            // and `keyed` what the site has overwritten: neither says what
            // the store means.
            Op::SetIndex { obj, key, val, .. } => match self.insts[key as usize].op {
                Op::ConstTagged(bits) if const_syms.contains(&bits) => {
                    (obj, val, AddRunKey::Symbol(Value::from_bits(bits).heap_index()))
                }
                _ => return None,
            },
            _ => return None,
        };
        let this = matches!(self.insts[obj as usize].op, Op::Param(0) | Op::ThisCheck { .. });
        (this && self.rep(val) == Rep::Tagged && self.rep(obj) == Rep::Tagged).then_some((obj, val, key))
    }

    /// Fuses each run of two or more appends to `this` in the open block
    /// (`add_run_store`s with nothing between them but conversions) into one
    /// check and one commit. The block is cut in three:
    ///
    /// ```text
    ///   check:  what came before, the conversions, `c = AddRun(obj, vals)`
    ///           branch c -> rest, stores
    ///   stores: the run's stores as they were built, each with its own
    ///           frame state; jump rest
    ///   rest:   what came after
    /// ```
    ///
    /// `AddRun` either does what the stores would have done, all of it, or
    /// changes nothing and the stores run. Nothing in it can fail half way
    /// (no call, no allocation), so it needs no frame state; the stores keep
    /// theirs. No value is made on either edge, so the rest needs no phi.
    fn fuse_add_runs(&mut self, names: &[String], const_syms: &rustc_hash::FxHashSet<u64>) {
        /// The longest run fused: the stores a constructor makes in a row.
        const MAX_RUN: usize = 24;
        let mut from = 0usize;
        loop {
            let n = self.out.len();
            let Some(first) = (from..n).find(|&k| self.add_run_store(self.out[k], names, const_syms).is_some()) else {
                return;
            };
            let (obj, _, key0) = self
                .add_run_store(self.out[first], names, const_syms)
                .expect("found above");
            let mut keys = vec![key0];
            let mut last = first;
            let mut k = first + 1;
            while k < n && keys.len() < MAX_RUN {
                let v = self.out[k];
                if let Some((o, _, key)) = self.add_run_store(v, names, const_syms) {
                    if o != obj || keys.contains(&key) {
                        break;
                    }
                    keys.push(key);
                    last = k;
                    k += 1;
                    continue;
                }
                let inst = &self.insts[v as usize];
                if inst.fs.is_none() && matches!(inst.op, Op::Box(_) | Op::I32ToF64(_)) {
                    k += 1;
                    continue;
                }
                break;
            }
            if keys.len() < 2 {
                from = first + 1;
                continue;
            }
            let rest = self.out.split_off(last + 1);
            let run = self.out.split_off(first);
            let mut stores: Vec<V> = Vec::with_capacity(keys.len());
            let mut vals: Vec<V> = Vec::with_capacity(keys.len());
            for v in run {
                match self.add_run_store(v, names, const_syms) {
                    Some((_, val, _)) => {
                        stores.push(v);
                        vals.push(val);
                    }
                    // A conversion: before the check, where both edges see it.
                    None => self.out.push(v),
                }
            }
            debug_assert_eq!(stores.len(), keys.len());
            let site = Box::leak(Box::new(super::super::AddRunSite {
                dead: core::sync::atomic::AtomicU32::new(0),
                proved: core::sync::atomic::AtomicU32::new(0),
                calls: core::sync::atomic::AtomicU32::new(0),
                keys: keys.into_boxed_slice(),
            })) as *const super::super::AddRunSite as u64;
            let check_blk = self.cur_block;
            debug_assert_eq!(check_blk as usize, self.blocks.len());
            let stores_blk = check_blk + 1;
            let rest_blk = check_blk + 2;
            // Not through `push`: the facts the builder holds are those of
            // the block's end, after the stores, and stay true.
            let cond = self.insts.len() as V;
            self.insts.push(Inst {
                op: Op::AddRun { obj, vals, site },
                rep: Rep::Bool,
                fs: None,
                block: check_blk,
            });
            self.out.push(cond);
            self.blocks.push(Block {
                insts: std::mem::take(&mut self.out),
                term: Term::Branch {
                    cond,
                    t: rest_blk,
                    f: stores_blk,
                },
                preds: std::mem::take(&mut self.cur_preds),
                entry_state: None,
            });
            for &v in &stores {
                self.insts[v as usize].block = stores_blk;
            }
            self.blocks.push(Block {
                insts: stores,
                term: Term::Jump(rest_blk),
                preds: vec![check_blk],
                entry_state: None,
            });
            for &v in &rest {
                self.insts[v as usize].block = rest_blk;
            }
            self.cur_block = rest_blk;
            self.cur_preds = vec![check_blk, stores_blk];
            self.out = rest;
            self.memo.clear();
            from = 0;
        }
    }

    fn push(&mut self, op: Op, rep: Rep, fs: Option<u32>) -> V {
        if op.may_reshape() {
            self.shape_memo.clear();
            self.const_obj_memo.clear();
            self.priv_memo.clear();
            self.global_memo.clear();
        } else if matches!(op, Op::StoreGlobal(..)) {
            self.global_memo.clear();
        }
        let v = self.insts.len() as V;
        self.insts.push(Inst {
            op,
            rep,
            fs,
            block: self.cur_block,
        });
        v
    }

    fn push_out(&mut self, op: Op, rep: Rep, fs: Option<u32>) -> V {
        let v = self.push(op, rep, fs);
        self.out.push(v);
        v
    }

    fn emit(&mut self, op: Op, rep: Rep) -> V {
        self.push_out(op, rep, None)
    }

    /// The constant `op`, made once at the entry (`consts`).
    fn konst(&mut self, op: Op, rep: Rep) -> V {
        let bits = match op {
            Op::ConstI32(c) => c as u32 as u64,
            Op::ConstF64(x) => x.to_bits(),
            Op::ConstBool(b) => u64::from(b),
            Op::ConstTagged(t) => t,
            _ => unreachable!("not a constant: {op:?}"),
        };
        if let Some(&(_, _, v)) = self.consts.iter().find(|&&(r, b, _)| r == rep && b == bits) {
            return v;
        }
        let v = self.insts.len() as V;
        self.insts.push(Inst {
            op,
            rep,
            fs: None,
            block: 0,
        });
        self.consts.push((rep, bits, v));
        v
    }

    fn rep(&self, v: V) -> Rep {
        self.insts[v as usize].rep
    }

    fn memo_get(&self, v: V, r: Rep) -> Option<V> {
        self.memo.iter().find(|&&(a, b, _)| a == v && b == r).map(|&(_, _, c)| c)
    }

    /// `v` as an `r`, for the op of `fs`. What a string was converted to for
    /// `x * 2` serves other arithmetic, but not `x + 1` or `x === 1`: those
    /// are after the Number `v` is, not one it converts to.
    fn memo_number(&self, v: V, r: Rep, fs: &FsCtx) -> Option<V> {
        let converted = |mut c: V| loop {
            c = match self.insts[c as usize].op {
                Op::F64ToI32(x) | Op::TaggedToF64(x) | Op::TaggedToI32(x) => x,
                Op::ToNum { src, .. } => return src == v,
                _ => return false,
            };
        };
        let found = |&&(a, b, c): &&(V, Rep, V)| a == v && b == r && (fs.to_number || !converted(c));
        self.memo.iter().find(found).map(|&(_, _, c)| c)
    }

    /// The straight-line callee `c` inlined into the current block (see
    /// `inlinable`): `this` and the arguments its registers start with,
    /// every guard the call's frame state `call_fs`. Its result, in its
    /// own representation.
    /// `inline_sim`'s way through `c` for these arguments (their
    /// representations), the call inlined only when there is one.
    fn inline_path(&self, callee: &super::OptCallee, args: &[V]) -> Option<Vec<usize>> {
        let c = callee.proto;
        let mut reps = vec![Rep::Tagged; c.reg_count as usize];
        for (k, &a) in args.iter().take(c.param_count as usize).enumerate() {
            reps[1 + k] = self.rep(a);
        }
        inline_sim(callee, reps, args.len(), self.const_globals).map(|(_, path)| path)
    }

    /// The construction `plan` of the `New` at `ip`, in line: the finished
    /// instance. Nothing before `Op::NewInst` can be seen from outside, so
    /// every guard takes the `New`'s frame state and runs it again as a call.
    #[allow(clippy::too_many_arguments)]
    fn inline_new(
        &mut self,
        f: &Fn,
        ip: usize,
        plan: &'static super::super::CtorInline,
        callee: V,
        args: &[V],
        s: u32,
        packed: u64,
    ) -> Option<V> {
        let lane = &plan.lane;
        let known = match self.insts[callee as usize].op {
            Op::ClassConst { bits, .. } | Op::ConstTagged(bits) => Some(bits),
            _ => None,
        };
        let callee = match known {
            Some(bits) if bits == lane.callee_bits => None,
            Some(_) => return None,
            None => Some(self.tagged(callee)),
        };
        self.push_out(Op::GuardNew { callee, plan: lane }, Rep::Void, Some(s));
        let first = self.insts.len();
        // Two values of their own that stand for the instance: never placed
        // in a block, so whatever reads one was not built for it.
        let stand_in = |b: &mut Self| b.push(Op::Unmade, Rep::Tagged, None);
        let unmade = stand_in(self);
        // An instance some value of its own holds (`new Child(this)`, an
        // arrow) is made first, and its fields filled in at the end.
        let early = construction_keeps_this(plan, f.callees);
        let made = |vals, inlined| Op::NewInst { vals, plan: lane, inlined, ip: ip as u32, packed, argc: args.len() as u16 };
        let this = if early {
            let undefined = self.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
            self.push_out(made(vec![undefined; lane.names.len()], true), Rep::Tagged, Some(s))
        } else {
            stand_in(self)
        };
        let k = self.virts.len();
        self.virts.push(Virt { plan, this, unmade, fields: Vec::new(), top: f.is_top, stores: Vec::new() });
        self.construct_level(k, 0, args, s, f.i32_spec_for_inline(ip), f.callees, f.inline_depth)?;
        debug_assert_eq!(self.virts.len(), k + 1);
        let virt = self.virts.pop()?;
        if !virt.fields.iter().map(|(key, _)| key).eq(&lane.names) {
            return None;
        }
        let vals: Vec<V> = virt.fields.iter().map(|&(_, v)| v).collect();
        let stored = || vals.iter().copied().chain(virt.stores.iter().map(|&(_, v)| v));
        if stored().any(|v| v == unmade || (!early && v == this)) || !self.construction_kept(first, this, unmade, early) {
            return None;
        }
        self.inlined += 1;
        // The last guards, before the instance is made.
        let places: Vec<Option<(V, V)>> = virt
            .stores
            .iter()
            .map(|&(to, _)| {
                let Dest::Static { class, ver, vals, .. } = to else { return None };
                let obj = self.konst(Op::ConstTagged(Value::heap(class).bits()), Rep::Tagged);
                Some((obj, self.push_out(Op::StaticVals { obj, class, ver, vals }, Rep::Raw, Some(s))))
            })
            .collect();
        let this = if early {
            self.emit(Op::InitInst { obj: this, vals }, Rep::Void);
            this
        } else {
            // With a write to come, the `New` cannot run as a call here.
            self.push_out(made(vals, !f.is_top || !virt.stores.is_empty()), Rep::Tagged, Some(s))
        };
        for ((to, val), place) in virt.stores.into_iter().zip(places) {
            let op = match (to, place) {
                (Dest::Global(idx), _) => Op::StoreGlobal(idx, val),
                (Dest::Static { slot, .. }, Some((obj, vals))) => Op::StoreSlot { vals, obj, val, slot },
                (Dest::Static { .. }, None) => unreachable!("a static member has its place"),
            };
            self.push_out(op, Rep::Void, None);
        }
        Some(this)
    }

    /// Whether nothing made since `first` read the instance under
    /// construction. `early`: it is an object already, without its values, so
    /// it may be stored in what the construction allocates, and nothing may
    /// be read from any of that.
    fn construction_kept(&self, first: usize, this: V, unmade: V, early: bool) -> bool {
        let mut held = vec![this];
        let mut ok = true;
        for (at, i) in self.insts.iter().enumerate().skip(first) {
            let stores = matches!(
                i.op,
                Op::NewInst { .. }
                    | Op::InitInst { .. }
                    | Op::Literal { .. }
                    | Op::NewArrayLit { .. }
                    | Op::MakeClosure { .. }
            );
            let mut reads = |u: V| ok &= u != unmade && (!held.contains(&u) || (early && stores));
            i.op.for_each_operand(&mut reads);
            if let Op::Phi(from) = &i.op {
                from.iter().copied().for_each(&mut reads);
            }
            if early && stores {
                held.push(at as V);
            }
        }
        ok
    }

    /// Level `at` of the construction `self.virts[k]`, and the levels it
    /// constructs.
    #[allow(clippy::too_many_arguments)]
    fn construct_level(
        &mut self,
        k: usize,
        at: usize,
        args: &[V],
        s: u32,
        blame: Option<u32>,
        callees: &FxHashMap<u32, super::OptCallee>,
        depth: u8,
    ) -> Option<()> {
        let level = self.virts[k].plan.levels.get(at)?;
        let base = at + 1 == self.virts[k].plan.levels.len();
        if !level.derived && !base {
            // No constructor written: the parent's with the same arguments,
            // then this class's fields.
            self.construct_level(k, at + 1, args, s, blame, callees, depth)?;
        }
        if !level.derived {
            self.mark_level(k, at);
        }
        let Some(body) = level.body else {
            return Some(());
        };
        let this = if level.derived { self.virts[k].unmade } else { self.virts[k].this };
        let args = if level.written { args } else { &[] };
        let ctor = level.written.then_some((k, at));
        self.construct_body(k, ctor, body, this, args, s, blame, callees, depth)
    }

    /// The mark a class with private methods puts on the instance
    /// (`CtorLevel::mark`), at its place among the fields.
    fn mark_level(&mut self, k: usize, at: usize) {
        if let Some(key) = &self.virts[k].plan.levels[at].mark {
            let v = self.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
            self.virts[k].fields.push((key.clone(), v));
        }
    }

    /// One body of the construction `self.virts[k]`.
    #[allow(clippy::too_many_arguments)]
    fn construct_body(
        &mut self,
        k: usize,
        ctor: Option<(usize, usize)>,
        body: super::super::CtorBody,
        this: V,
        args: &[V],
        s: u32,
        blame: Option<u32>,
        callees: &FxHashMap<u32, super::OptCallee>,
        depth: u8,
    ) -> Option<()> {
        let callee = callees.get(&body.fid)?;
        let value = self.konst(Op::ConstTagged(body.bits), Rep::Tagged);
        self.ctor_next = ctor;
        self.inline_call(callee, body.fid, Some(value), this, args, s, blame, callees, depth + 1, None)?;
        (self.virts.len() == k + 1).then_some(())
    }

    /// The value `ins` join to, each from the end of its block, at the head
    /// of the current one: a phi, widened as needed, unless all are one.
    fn join(&mut self, ins: &[(B, V)]) -> V {
        let first = ins[0].1;
        if ins.iter().all(|&(_, v)| v == first) {
            return first;
        }
        let want = ins.iter().fold(self.rep(first), |r, &(_, v)| Rep::join(r, self.rep(v)));
        let mut from = Vec::with_capacity(ins.len());
        for &(at, v) in ins {
            let op = match (self.rep(v), want) {
                (have, want) if have == want => {
                    from.push(v);
                    continue;
                }
                (Rep::I32, Rep::F64) => Op::I32ToF64(v),
                (_, Rep::Tagged) => Op::Box(v),
                (have, want) => unreachable!("an inlined phi only widens: {have:?} to {want:?}"),
            };
            let conv = self.push(op, want, None);
            self.insts[conv as usize].block = at;
            self.blocks[at as usize].insts.push(conv);
            from.push(conv);
        }
        self.push_out(Op::Phi(from), want, None)
    }

    /// The instances under construction where `ins` meet: each has the same
    /// fields on every way in, or the construction is not built in line.
    fn join_virts(&mut self, ins: &[(B, &[Virt])]) -> Option<()> {
        let mut out = ins.first()?.1.to_vec();
        for (k, virt) in out.iter_mut().enumerate() {
            for (n, field) in virt.fields.iter_mut().enumerate() {
                let mut vals = Vec::with_capacity(ins.len());
                for &(at, virts) in ins {
                    let from = virts.get(k)?.fields.get(n)?;
                    if from.0 != field.0 {
                        return None;
                    }
                    vals.push((at, from.1));
                }
                field.1 = self.join(&vals);
            }
            for (n, store) in virt.stores.iter_mut().enumerate() {
                let mut vals = Vec::with_capacity(ins.len());
                for &(at, virts) in ins {
                    let from = virts.get(k)?.stores.get(n)?;
                    if from.0 != store.0 {
                        return None;
                    }
                    vals.push((at, from.1));
                }
                store.1 = self.join(&vals);
            }
            let same = |v: &Virt| v.fields.len() == virt.fields.len() && v.stores.len() == virt.stores.len();
            if !ins.iter().all(|(_, virts)| same(&virts[k])) {
                return None;
            }
        }
        self.virts = out;
        Some(())
    }

    fn inline_tail_op(&self, fid: u32, callee_v: V, this_v: V, args: &[V], fs: u32) -> Op {
        debug_assert!((1..=3).contains(&args.len()));
        Op::CallOut {
            helper: 0,
            ip: self.states[fs as usize].ip,
            packed: 0,
            argc: args.len() as u16,
            lane: CallLane::InlineTail {
                fid,
                callee_v,
                this_v,
                args_v: std::array::from_fn(|k| args.get(k).copied()),
            },
        }
    }

    /// Inline `callee` at the current call site: straight-line when `inline_sim`
    /// folds every branch, else multi-block forward-DAG inlining (`inline_cfg`).
    #[allow(clippy::too_many_arguments)]
    fn inline_call(
        &mut self,
        callee: &super::OptCallee,
        callee_fid: u32,
        callee_v: Option<V>,
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        callees: &FxHashMap<u32, super::OptCallee>,
        depth: u8,
        partial: Option<PartialSite<'_>>,
    ) -> Option<V> {
        if partial.as_ref().is_some_and(|(plan, _)| plan.forward_leaf) {
            // The caller has already guarded the callee identity and
            // evaluated the arguments. It immediately returns undefined.
            let op = self.inline_tail_op(callee_fid, callee_v?, this, args, call_fs);
            self.push_out(op, Rep::Void, Some(call_fs));
            return Some(self.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged));
        }
        let res = if let Some(site) = partial {
            self.inline_cfg(callee, callee_v, this, args, call_fs, i32_spec_blame, callees, depth, Some(site))
        } else if let Some(path) = self.inline_path(callee, args) {
            self.inline(callee, callee_v, this, args, call_fs, i32_spec_blame, &path, callees, depth)
        } else {
            self.inline_cfg(callee, callee_v, this, args, call_fs, i32_spec_blame, callees, depth, None)
        };
        if res.is_some() && !self.inlined_callees.contains(&callee_fid) {
            self.inlined_callees.push(callee_fid);
        }
        res
    }

    /// Point the edges `inline_cfg` left for a partially inlined callee's
    /// cold blocks at `fb_blk`, the block that calls the callee instead.
    fn patch_cold_exits(&mut self, exits: &[B], fb_blk: B) {
        for &e in exits {
            match &mut self.blocks[e as usize].term {
                Term::Jump(t) => {
                    if *t == COLD_EXIT {
                        *t = fb_blk;
                    }
                }
                Term::Branch { t, f, .. } => {
                    if *t == COLD_EXIT {
                        *t = fb_blk;
                    }
                    if *f == COLD_EXIT {
                        *f = fb_blk;
                    }
                }
                _ => {}
            }
        }
    }

    /// Polymorphic non-deopting call inlining: emits an `Op::IsFid` branch chain
    /// in strict RPO over `arms`, with a non-deopting `fallback_op` (`Op::CallOut`)
    /// on the miss arm and a `Rep::Tagged` `Op::Phi` at the merge continuation.
    #[allow(clippy::too_many_arguments)]
    fn inline_poly_call(
        &mut self,
        arms: &[(&super::OptCallee, u32)],
        callee_v: V,
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        fallback_op: Op,
        callees: &FxHashMap<u32, super::OptCallee>,
    ) -> Option<V> {
        debug_assert!(!arms.is_empty());
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());
        let entry_shapes = self.shape_memo.clone();
        let entry_atoms = self.atom_memo.clone();
        let entry_const_objs = self.const_obj_memo.clone();
        let entry_globals = self.global_memo.clone();
        let mut arm_exits: Vec<(B, V)> = Vec::with_capacity(arms.len() + 1);
        // One arm, inlined in part: its edges into cold blocks join the miss
        // arm's call below.
        let cold = self.partial_cold.take().filter(|_| arms.len() == 1);
        let mut cold_exits: Vec<B> = Vec::new();
        for &(callee_info, fid) in arms {
            let cond = self.emit(Op::IsFid { v: callee_v, fid }, Rep::Bool);
            let check_blk = self.cur_block;
            let arm_entry = check_blk + 1;
            self.blocks.push(Block {
                insts: std::mem::take(&mut self.out),
                term: Term::Exit,
                preds: std::mem::take(&mut self.cur_preds),
                entry_state: None,
            });
            self.cur_block = arm_entry;
            self.out.clear();
            self.memo.clear();
            self.shape_memo = entry_shapes.clone();
            self.atom_memo = entry_atoms.clone();
            self.const_obj_memo = entry_const_objs.clone();
            self.priv_memo.clear();
            self.global_memo = entry_globals.clone();
            self.cur_preds = vec![check_blk];
            let rv = self.inline_call(
                callee_info, fid, Some(callee_v), this, args, call_fs, i32_spec_blame, callees, 1,
                cold.as_ref().map(|plan| (plan, &mut cold_exits)),
            )?;
            let rv_t = self.tagged(rv);
            let arm_exit = self.cur_block;
            debug_assert_eq!(arm_exit as usize, self.blocks.len());
            self.blocks.push(Block {
                insts: std::mem::take(&mut self.out),
                term: Term::Exit,
                preds: std::mem::take(&mut self.cur_preds),
                entry_state: None,
            });
            arm_exits.push((arm_exit, rv_t));
            let next_blk = self.blocks.len() as B;
            self.blocks[check_blk as usize].term = Term::Branch {
                cond,
                t: arm_entry,
                f: next_blk,
            };
            self.cur_block = next_blk;
            self.out.clear();
            self.memo.clear();
            self.shape_memo = entry_shapes.clone();
            self.atom_memo = entry_atoms.clone();
            self.const_obj_memo = entry_const_objs.clone();
            self.priv_memo.clear();
            self.global_memo = entry_globals.clone();
            self.cur_preds = vec![check_blk];
        }
        // Fallback arm: non-deopting `Op::CallOut` (with `cross3_dyn`).
        let fb_blk = self.cur_block;
        debug_assert_eq!(fb_blk as usize, self.blocks.len());
        if !cold_exits.is_empty() {
            self.patch_cold_exits(&cold_exits, fb_blk);
            self.cur_preds.extend_from_slice(&cold_exits);
            self.shape_memo.clear();
            self.atom_memo.clear();
            self.const_obj_memo.clear();
            self.priv_memo.clear();
            self.global_memo.clear();
        }
        let mut fallback_op = fallback_op;
        if let Op::CallOut {
            lane: CallLane::Plain { partial_fallback, this: Some(_), .. }, ..
        } = &mut fallback_op {
            *partial_fallback = !cold_exits.is_empty();
        }
        let fb_v = self.push_out(fallback_op, Rep::Tagged, Some(call_fs));
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        arm_exits.push((fb_blk, fb_v));
        // Merge continuation block.
        let cont_id = self.blocks.len() as B;
        for &(eb, _) in &arm_exits {
            self.blocks[eb as usize].term = Term::Jump(cont_id);
        }
        self.cur_block = cont_id;
        self.out.clear();
        self.memo.clear();
        self.shape_memo.clear();
        self.atom_memo.clear();
        self.const_obj_memo.clear();
        self.priv_memo.clear();
        self.global_memo.clear();
        self.cur_preds = arm_exits.iter().map(|&(eb, _)| eb).collect();
        let phi_inputs = arm_exits.iter().map(|&(_, v)| v).collect();
        Some(self.push_out(Op::Phi(phi_inputs), Rep::Tagged, None))
    }

    /// Inline a class method, getter or (`setter`) setter that is a different
    /// function for different receivers: the receiver's class is asked arm by
    /// arm (`Op::IsClassPoly`), each arm's body inlined, and `fallback_op`
    /// makes the call for any other receiver. A setter gives no value.
    #[allow(clippy::too_many_arguments)]
    fn inline_class_arms(
        &mut self,
        arms: &[(&super::OptCallee, &super::super::ClassPolyLane)],
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        fallback_op: Op,
        setter: bool,
        callees: &FxHashMap<u32, super::OptCallee>,
    ) -> Option<V> {
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());
        let memos = (
            self.shape_memo.clone(),
            self.atom_memo.clone(),
            self.const_obj_memo.clone(),
            self.global_memo.clone(),
        );
        let mut exits: Vec<B> = Vec::with_capacity(arms.len() + 1);
        let mut vals: Vec<V> = Vec::with_capacity(arms.len() + 1);
        for &(callee, lane) in arms {
            let cond = self.emit(
                Op::IsClassPoly { obj: this, ways: lane.ways.clone(), epoch: lane.epoch },
                Rep::Bool,
            );
            let check = self.cur_block;
            self.end_block(Term::Exit);
            let arm = self.blocks.len() as B;
            self.begin_block(arm, vec![check], &memos);
            let cv = self.konst(Op::ConstTagged(lane.value), Rep::Tagged);
            // The receivers of a setter's arm have one shape.
            self.recv_shape = setter.then(|| (this, lane.ways[0].0));
            let r = self.inline_call(callee, lane.fid, Some(cv), this, args, call_fs, i32_spec_blame, callees, 1, None)?;
            self.recv_shape = None;
            if !setter {
                vals.push(self.tagged(r));
            }
            exits.push(self.cur_block);
            self.end_block(Term::Exit);
            let next = self.blocks.len() as B;
            self.blocks[check as usize].term = Term::Branch { cond, t: arm, f: next };
            self.begin_block(next, vec![check], &memos);
        }
        vals.push(self.push_out(fallback_op, if setter { Rep::Void } else { Rep::Tagged }, Some(call_fs)));
        exits.push(self.cur_block);
        self.end_block(Term::Exit);
        let cont = self.blocks.len() as B;
        for &e in &exits {
            self.blocks[e as usize].term = Term::Jump(cont);
        }
        self.begin_block(cont, exits, &Default::default());
        Some(if setter { vals[0] } else { self.push_out(Op::Phi(vals), Rep::Tagged, None) })
    }

    /// The call at state `s` of the array method `memo` of `arr`, its callback
    /// `callee` run in line for each element:
    ///
    /// ```text
    ///   start:  n = CbStart(arr)      n < 0 -> call
    ///   enter:  the elements' address
    ///   head:   i, and what there is so far; i < n -> body, done
    ///   body:   the callback's code   -> head, or found
    ///   done:   the answer            -> next
    ///   call:   the call as it was    -> next
    /// ```
    ///
    /// The callback changes nothing, so a guard of it that fails makes the
    /// whole call again.
    #[allow(clippy::too_many_arguments)]
    fn inline_callback(
        &mut self,
        site: &CallbackSite,
        arr: V,
        args: &[V],
        s: u32,
        i32_spec_blame: Option<u32>,
        callees: &FxHashMap<u32, super::OptCallee>,
        call_out: impl FnOnce(&mut Self, V, u32) -> V,
    ) -> Option<V> {
        let &CallbackSite { callee, fid, memo, code, ip, const_globals, cold, method } = site;
        let what = ArrayLoop::of(memo)?;
        let none = BlockMemos::default();
        let tag = |b: &mut Self, v: Value| b.konst(Op::ConstTagged(v.bits()), Rep::Tagged);
        let undef = tag(self, Value::UNDEFINED);
        let zero = self.konst(Op::ConstI32(0), Rep::I32);
        let cb = self.tagged(args[0]);
        let seed = args.get(1).copied();
        let no_seed = what == ArrayLoop::Reduce && seed.is_none();

        // Whose function it is is known where this body has just made it.
        let made = match self.insts[cb as usize].op {
            Op::MakeClosure { ip, inlined_plan: None, .. } | Op::MakeFunc { ip } => Some(ip as usize),
            _ => None,
        };
        let made = made.filter(|&at| made_at(code, at) == Some(fid));
        // The first failure in the loop is the guess's that Numbers are
        // int32s, if it makes any: the call is then built without it.
        let call_state = s;
        let s = match i32_spec_blame {
            Some(why) => {
                let st = FrameState { why, ..self.states[s as usize].clone() };
                self.states.push(st);
                self.states.len() as u32 - 1
            }
            None => s,
        };
        let mut misses = Vec::new();
        let intrinsic = match method {
            // Its place in the table is what `cb_start` looks at too.
            Some(m) => Some((m, *self.heap.arr_callback_bits.get(usize::from(memo).checked_sub(8)?).filter(|&&bits| bits != 0)?)),
            None => None,
        };
        let same_method = intrinsic.map(|(m, bits)| self.emit(Op::StrictEqBits(true, m, bits), Rep::Bool));
        let same_callback = made.is_none().then(|| self.emit(Op::IsFid { v: cb, fid }, Rep::Bool));
        for same in [same_method, same_callback].into_iter().flatten() {
            let from = self.cur_block;
            self.end_block(Term::Branch { cond: same, t: from + 1, f: COLD_EXIT });
            misses.push(from);
            self.begin_block(from + 1, vec![from], &none);
        }
        let kind = u32::from(memo) | if no_seed { crate::vm::inline_callback::CB_NO_SEED } else { 0 };
        let n = self.emit(Op::CbStart { arr, kind }, Rep::I32);
        let ok = self.emit(Op::CmpI(Cmp::Ge, n, zero), Rep::Bool);
        let start = self.cur_block;
        self.end_block(Term::Branch { cond: ok, t: start + 1, f: COLD_EXIT });
        misses.push(start);

        let enter = start + 1;
        self.begin_block(enter, vec![start], &none);
        let base = self.push_out(Op::ArrBase(arr), Rep::Raw, Some(s));
        let len = self.push_out(Op::ArrLen { obj: arr, base }, Rep::Raw, Some(s));
        let elem_reg = if what == ArrayLoop::Reduce { 2 } else { 1 };
        let elem = if i32_spec_blame.is_some() && int_param(callee, elem_reg) { Rep::I32 } else { Rep::Tagged };
        let (first, so_far) = match what {
            ArrayLoop::Reduce => {
                let (at, v) = match seed {
                    Some(v) => (zero, v),
                    None => {
                        let v = self.push_out(Op::ArrGet { obj: arr, base, len, key: zero, full: true }, elem, Some(s));
                        (self.konst(Op::ConstI32(1), Rep::I32), v)
                    }
                };
                // What it is all the way round: what the callback makes of it.
                let mut rep = self.rep(v);
                for _ in 0..2 {
                    rep = Rep::join(rep, callback_rep(callee, &[rep, elem, Rep::I32, Rep::Tagged], callees, const_globals));
                }
                (at, Some(self.widen(v, rep, s)))
            }
            ArrayLoop::Filter => (zero, Some(zero)),
            _ => (zero, None),
        };
        let head = enter + 1;
        self.end_block(Term::Jump(head));

        self.begin_block(head, vec![enter], &none);
        // What does not change from one element to the next is checked
        // before the first: a failure there makes the call too.
        let st = &self.states[s as usize];
        let entry_state = Some((st.ip, st.regs.clone()));
        let i = self.push_out(Op::Phi(vec![first]), Rep::I32, None);
        let acc = so_far.map(|v| {
            let rep = self.rep(v);
            self.push_out(Op::Phi(vec![v]), rep, None)
        });
        let more = self.emit(Op::CmpI(Cmp::Lt, i, n), Rep::Bool);
        self.end_block(Term::Branch { cond: more, t: head + 1, f: COLD_EXIT });
        self.blocks[head as usize].entry_state = entry_state;

        self.begin_block(head + 1, vec![head], &none);
        let v = self.push_out(Op::ArrGet { obj: arr, base, len, key: i, full: true }, elem, Some(s));
        let given = match (what, acc) {
            (ArrayLoop::Reduce, Some(acc)) => vec![acc, v, i, arr],
            _ => vec![v, i, arr],
        };
        let part = cold.map(|plan| (plan, &mut misses));
        let r = self.inline_call(callee, fid, Some(cb), undef, &given, s, i32_spec_blame, callees, 1, part)?;
        // The answers there are, by the blocks they come from.
        let mut answers: Vec<(B, V)> = Vec::new();
        let acc_next = match what {
            ArrayLoop::Map => {
                let r = self.tagged(r);
                self.push_out(Op::CbPut { at: i, val: r }, Rep::Void, None);
                None
            }
            ArrayLoop::Reduce => {
                let rep = self.rep(acc?);
                Some(self.widen(r, rep, s))
            }
            ArrayLoop::Filter => {
                let at = acc?;
                let keep = self.truthy_at(r, s);
                let from = self.cur_block;
                self.end_block(Term::Branch { cond: keep, t: from + 1, f: from + 2 });
                self.begin_block(from + 1, vec![from], &none);
                let val = self.tagged(v);
                self.push_out(Op::CbPut { at, val }, Rep::Void, None);
                let one_more = self.emit(Op::AddIK(at, 1, true), Rep::I32);
                self.end_block(Term::Jump(from + 2));
                self.begin_block(from + 2, vec![from, from + 1], &none);
                Some(self.push_out(Op::Phi(vec![at, one_more]), Rep::I32, None))
            }
            ArrayLoop::Until { stop, answer } => {
                let hit = self.truthy_at(r, s);
                let from = self.cur_block;
                let (on, off) = (from + 1, from + 2);
                let (t, f) = if stop { (on, off) } else { (off, on) };
                self.end_block(Term::Branch { cond: hit, t, f });
                self.begin_block(on, vec![from], &none);
                let found = match answer {
                    ArrayAnswer::True => tag(self, Value::TRUE),
                    ArrayAnswer::False => tag(self, Value::FALSE),
                    ArrayAnswer::Element => v,
                    ArrayAnswer::Index => self.tagged(i),
                };
                answers.push((on, found));
                self.end_block(Term::Exit);
                self.begin_block(off, vec![from], &none);
                None
            }
        };
        let next = self.emit(Op::AddIK(i, 1, true), Rep::I32);
        let latch = self.cur_block;
        self.end_block(Term::Jump(head));
        for (phi, v) in [(Some(i), Some(next)), (acc, acc_next)] {
            if let (Some(phi), Some(v)) = (phi, v) {
                let Op::Phi(from) = &mut self.insts[phi as usize].op else { unreachable!("the head's own") };
                from.push(v);
            }
        }
        self.blocks[head as usize].preds.push(latch);

        let done = latch + 1;
        self.patch_cold_exits(&[head], done);
        self.begin_block(done, vec![head], &none);
        let answer = match what {
            ArrayLoop::Map => self.emit(Op::CbTake { n }, Rep::Tagged),
            ArrayLoop::Filter => self.emit(Op::CbTake { n: acc? }, Rep::Tagged),
            ArrayLoop::Reduce => acc?,
            ArrayLoop::Until { answer: ArrayAnswer::True, .. } => tag(self, Value::FALSE),
            ArrayLoop::Until { answer: ArrayAnswer::False, .. } => tag(self, Value::TRUE),
            ArrayLoop::Until { answer: ArrayAnswer::Element, .. } => undef,
            ArrayLoop::Until { answer: ArrayAnswer::Index, .. } => tag(self, Value::int(-1)),
        };
        answers.push((done, answer));
        self.end_block(Term::Exit);

        let call = done + 1;
        self.patch_cold_exits(&misses, call);
        self.begin_block(call, misses, &none);
        // Only this call needs the function itself. Made for it here, it is
        // not made at all on the other way (`scalarize_local_closures`).
        let plain = made.filter(|&at| code[at + 1..ip].iter().all(loads_only));
        let called = if plain.is_some() {
            let Inst { op, fs, .. } = &self.insts[cb as usize];
            let (op, fs) = (op.clone(), *fs);
            let cb2 = self.push_out(op, Rep::Tagged, fs);
            let mut st = self.states[call_state as usize].clone();
            st.for_each_val_mut(|u| {
                if *u == cb {
                    *u = cb2;
                }
            });
            self.states.push(st);
            let s = self.states.len() as u32 - 1;
            call_out(self, cb2, s)
        } else {
            call_out(self, cb, call_state)
        };
        answers.push((call, called));
        self.end_block(Term::Exit);

        let cont = call + 1;
        for &(from, _) in &answers {
            self.blocks[from as usize].term = Term::Jump(cont);
        }
        self.begin_block(cont, answers.iter().map(|a| a.0).collect(), &none);
        Some(self.join(&answers))
    }

    /// `v` as a `rep`; a value that is not one fails at state `s`.
    fn widen(&mut self, v: V, rep: Rep, s: u32) -> V {
        match (self.rep(v), rep) {
            (have, want) if have == want => v,
            (Rep::I32, Rep::F64) => self.emit(Op::I32ToF64(v), Rep::F64),
            (_, Rep::Tagged) => self.tagged(v),
            (_, want) => {
                let v = self.tagged(v);
                let op = if want == Rep::I32 { Op::TaggedToI32Exact(v) } else { Op::TaggedToF64(v) };
                self.push_out(op, want, Some(s))
            }
        }
    }

    /// Whether `v` is truthy; a failure resumes at state `s`.
    fn truthy_at(&mut self, v: V, s: u32) -> V {
        match self.rep(v) {
            Rep::Bool => v,
            Rep::I32 => self.emit(Op::I32Truthy(v), Rep::Bool),
            Rep::F64 => self.emit(Op::F64Truthy(v), Rep::Bool),
            _ => self.push_out(Op::TaggedTruthy(v), Rep::Bool, Some(s)),
        }
    }

    /// `super.name` is still the function `known` found, a constant then.
    fn guard_super(&mut self, known: &super::super::SuperLane, fs: u32) -> Option<V> {
        let lane = u16::try_from(self.super_lanes.len()).ok()?;
        self.super_lanes.push(known.clone());
        self.push_out(Op::GuardSuper { lane }, Rep::Void, Some(fs));
        Some(self.konst(Op::ConstTagged(known.bits), Rep::Tagged))
    }

    /// Close the block being built with `term`.
    fn end_block(&mut self, term: Term) {
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
    }

    /// Start block `id`, entered from `preds` knowing what `memos` (shapes,
    /// atoms, constant objects, globals) says.
    fn begin_block(&mut self, id: B, preds: Vec<B>, memos: &BlockMemos) {
        self.cur_block = id;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = memos.0.clone();
        self.atom_memo = memos.1.clone();
        self.const_obj_memo = memos.2.clone();
        self.priv_memo.clear();
        self.global_memo = memos.3.clone();
        self.cur_preds = preds;
    }

    /// Polymorphic non-deopting same-FID class getter/method inlining: emits
    /// `Op::IsClassPoly` checking up to 8 `(recv_shape, class, ver)` receiver
    /// guards sharing ONE inlined callee body on the true arm, with a
    /// non-deopting `fallback_op` (`CallOut`) on the miss arm and a `Rep::Tagged`
    /// `Op::Phi` at the merge continuation.
    #[allow(clippy::too_many_arguments)]
    fn inline_class_poly(
        &mut self,
        callee_info: &super::OptCallee,
        fid: u32,
        value: u64,
        epoch: u32,
        ways: &[(u32, u32, u32)],
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        fallback_op: Op,
        callees: &FxHashMap<u32, super::OptCallee>,
    ) -> Option<V> {
        debug_assert!(!ways.is_empty());
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());
        let entry_shapes = self.shape_memo.clone();
        let entry_atoms = self.atom_memo.clone();
        let entry_const_objs = self.const_obj_memo.clone();
        let entry_globals = self.global_memo.clone();
        let cond = self.emit(
            Op::IsClassPoly {
                obj: this,
                ways: ways.to_vec(),
                epoch,
            },
            Rep::Bool,
        );
        let check_blk = self.cur_block;
        let arm_entry = check_blk + 1;
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        // True arm: shared inlined getter/method body.
        self.cur_block = arm_entry;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = entry_shapes.clone();
        self.atom_memo = entry_atoms.clone();
        self.const_obj_memo = entry_const_objs.clone();
        self.priv_memo.clear();
        self.global_memo = entry_globals.clone();
        self.cur_preds = vec![check_blk];
        let cv = self.konst(Op::ConstTagged(value), Rep::Tagged);
        // A callee inlined in part: its edges into cold blocks join the
        // miss arm's call below.
        let cold = self.partial_cold.take();
        let mut cold_exits: Vec<B> = Vec::new();
        let first = self.insts.len();
        let rv = self.inline_call(
            callee_info, fid, Some(cv), this, args, call_fs, i32_spec_blame, callees, 1,
            cold.as_ref().map(|plan| (plan, &mut cold_exits)),
        )?;
        if cold.is_some() && matches!(fallback_op, Op::CallOut { lane: CallLane::Prop { .. }, .. }) {
            guard_pure_getter(&mut self.insts[first..])?;
        }
        let rv_t = self.tagged(rv);
        let arm_exit = self.cur_block;
        debug_assert_eq!(arm_exit as usize, self.blocks.len());
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        // False arm: non-deopting slow fallback.
        let fb_blk = self.blocks.len() as B;
        self.blocks[check_blk as usize].term = Term::Branch {
            cond,
            t: arm_entry,
            f: fb_blk,
        };
        self.cur_block = fb_blk;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = entry_shapes;
        self.atom_memo = entry_atoms;
        self.const_obj_memo = entry_const_objs;
        self.priv_memo.clear();
        self.global_memo = entry_globals;
        self.cur_preds = vec![check_blk];
        if !cold_exits.is_empty() {
            self.patch_cold_exits(&cold_exits, fb_blk);
            self.cur_preds.extend_from_slice(&cold_exits);
            self.shape_memo.clear();
            self.atom_memo.clear();
            self.const_obj_memo.clear();
            self.priv_memo.clear();
            self.global_memo.clear();
        }
        let fb_v = self.push_out(fallback_op, Rep::Tagged, Some(call_fs));
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        // Merge continuation block.
        let cont_id = self.blocks.len() as B;
        self.blocks[arm_exit as usize].term = Term::Jump(cont_id);
        self.blocks[fb_blk as usize].term = Term::Jump(cont_id);
        self.cur_block = cont_id;
        self.out.clear();
        self.memo.clear();
        self.shape_memo.clear();
        self.atom_memo.clear();
        self.const_obj_memo.clear();
        self.priv_memo.clear();
        self.global_memo.clear();
        self.cur_preds = vec![arm_exit, fb_blk];
        Some(self.push_out(Op::Phi(vec![rv_t, fb_v]), Rep::Tagged, None))
    }

    /// Polymorphic non-deopting ES5 prototype getter/method inlining (`Op::IsProtoPoly`):
    /// guards `(recv_shapes, first_protos, chain_epoch[, check_slot_addr])`, runs
    /// the shared inlined body on the true arm (with optional partial-inline cold
    /// edges joining the slow fallback), and merges with `fallback_op` via `Phi`.
    #[allow(clippy::too_many_arguments)]
    fn inline_proto_poly(
        &mut self,
        callee_info: &super::OptCallee,
        lane: &super::super::ProtoPolyLane,
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        fallback_op: Op,
        callees: &FxHashMap<u32, super::OptCallee>,
        depth: u8,
    ) -> Option<V> {
        debug_assert!(!lane.recv_shapes.is_empty() || lane.key_id != 0);
        debug_assert!(!lane.first_protos.is_empty() || (lane.key_id != 0 && lane.holder_vals_ptr != 0));
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());
        let plan_idx = u16::try_from(self.proto_poly_plans.len()).ok()?;
        self.proto_poly_plans.push(lane.clone());
        let entry_shapes = self.shape_memo.clone();
        let entry_atoms = self.atom_memo.clone();
        let entry_const_objs = self.const_obj_memo.clone();
        let entry_globals = self.global_memo.clone();
        let cond = self.emit(
            Op::IsProtoPoly {
                obj: this,
                plan: plan_idx,
            },
            Rep::Bool,
        );
        let check_blk = self.cur_block;
        let arm_entry = check_blk + 1;
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        self.cur_block = arm_entry;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = entry_shapes.clone();
        self.atom_memo = entry_atoms.clone();
        self.const_obj_memo = entry_const_objs.clone();
        self.priv_memo.clear();
        self.global_memo = entry_globals.clone();
        self.cur_preds = vec![check_blk];
        let cv = self.konst(Op::ConstTagged(lane.value), Rep::Tagged);
        let cold = self.partial_cold.take();
        let mut cold_exits: Vec<B> = Vec::new();
        let first = self.insts.len();
        let rv = self.inline_call(
            callee_info,
            lane.fid,
            Some(cv),
            this,
            args,
            call_fs,
            i32_spec_blame,
            callees,
            depth,
            cold.as_ref().map(|plan| (plan, &mut cold_exits)),
        )?;
        if cold.is_some()
            && matches!(
                fallback_op,
                Op::CallOut { lane: CallLane::Prop { .. }, .. } | Op::InlineMegaGetProp { .. }
            )
        {
            guard_pure_getter(&mut self.insts[first..])?;
        }
        let rv_t = self.tagged(rv);
        let arm_exit = self.cur_block;
        debug_assert_eq!(arm_exit as usize, self.blocks.len());
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        let fb_blk = self.blocks.len() as B;
        self.blocks[check_blk as usize].term = Term::Branch {
            cond,
            t: arm_entry,
            f: fb_blk,
        };
        self.cur_block = fb_blk;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = entry_shapes;
        self.atom_memo = entry_atoms;
        self.const_obj_memo = entry_const_objs;
        self.priv_memo.clear();
        self.global_memo = entry_globals;
        self.cur_preds = vec![check_blk];
        if !cold_exits.is_empty() {
            self.patch_cold_exits(&cold_exits, fb_blk);
            self.cur_preds.extend_from_slice(&cold_exits);
            self.shape_memo.clear();
            self.atom_memo.clear();
            self.const_obj_memo.clear();
            self.priv_memo.clear();
            self.global_memo.clear();
        }
        let fb_v = self.push_out(fallback_op, Rep::Tagged, Some(call_fs));
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        let cont_id = self.blocks.len() as B;
        self.blocks[arm_exit as usize].term = Term::Jump(cont_id);
        self.blocks[fb_blk as usize].term = Term::Jump(cont_id);
        self.cur_block = cont_id;
        self.out.clear();
        self.memo.clear();
        self.shape_memo.clear();
        self.atom_memo.clear();
        self.const_obj_memo.clear();
        self.priv_memo.clear();
        self.global_memo.clear();
        self.cur_preds = vec![arm_exit, fb_blk];
        Some(self.push_out(Op::Phi(vec![rv_t, fb_v]), Rep::Tagged, None))
    }

    /// Polymorphic non-deopting ES5 prototype inherited-data read (`Op::IsProtoPoly`
    /// -> primitive constant or live `Op::LoadProtoSlot` vs slow `CallOut` fallback).
    fn emit_proto_data_poly(
        &mut self,
        lane: &super::super::ProtoPolyLane,
        obj: V,
        call_fs: u32,
        fallback_op: Op,
    ) -> Option<V> {
        debug_assert!(!lane.recv_shapes.is_empty() || lane.key_id != 0);
        debug_assert!(!lane.first_protos.is_empty() || (lane.key_id != 0 && lane.holder_vals_ptr != 0));
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());
        let plan_idx = u16::try_from(self.proto_poly_plans.len()).ok()?;
        self.proto_poly_plans.push(lane.clone());
        let entry_shapes = self.shape_memo.clone();
        let entry_atoms = self.atom_memo.clone();
        let entry_const_objs = self.const_obj_memo.clone();
        let entry_globals = self.global_memo.clone();
        let cond = self.emit(
            Op::IsProtoPoly {
                obj,
                plan: plan_idx,
            },
            Rep::Bool,
        );
        let check_blk = self.cur_block;
        let arm_entry = check_blk + 1;
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        self.cur_block = arm_entry;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = entry_shapes.clone();
        self.atom_memo = entry_atoms.clone();
        self.const_obj_memo = entry_const_objs.clone();
        self.priv_memo.clear();
        self.global_memo = entry_globals.clone();
        self.cur_preds = vec![check_blk];
        let rv_t = if lane.load_slot_addr != 0 {
            self.emit(
                Op::LoadProtoSlot {
                    addr: lane.load_slot_addr,
                },
                Rep::Tagged,
            )
        } else {
            self.konst(Op::ConstTagged(lane.value), Rep::Tagged)
        };
        let arm_exit = self.cur_block;
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        let fb_blk = self.blocks.len() as B;
        self.blocks[check_blk as usize].term = Term::Branch {
            cond,
            t: arm_entry,
            f: fb_blk,
        };
        self.cur_block = fb_blk;
        self.out.clear();
        self.memo.clear();
        self.shape_memo = entry_shapes;
        self.atom_memo = entry_atoms;
        self.const_obj_memo = entry_const_objs;
        self.priv_memo.clear();
        self.global_memo = entry_globals;
        self.cur_preds = vec![check_blk];
        let fb_v = self.push_out(fallback_op, Rep::Tagged, Some(call_fs));
        self.blocks.push(Block {
            insts: std::mem::take(&mut self.out),
            term: Term::Exit,
            preds: std::mem::take(&mut self.cur_preds),
            entry_state: None,
        });
        let cont_id = self.blocks.len() as B;
        self.blocks[arm_exit as usize].term = Term::Jump(cont_id);
        self.blocks[fb_blk as usize].term = Term::Jump(cont_id);
        self.cur_block = cont_id;
        self.out.clear();
        self.memo.clear();
        self.shape_memo.clear();
        self.atom_memo.clear();
        self.const_obj_memo.clear();
        self.priv_memo.clear();
        self.global_memo.clear();
        self.cur_preds = vec![arm_exit, fb_blk];
        Some(self.push_out(Op::Phi(vec![rv_t, fb_v]), Rep::Tagged, None))
    }

    /// Straight-line inlining along `path` (`inline_path`): every guard takes
    /// `call_fs`. Returns the callee's result in its own representation.
    #[allow(clippy::too_many_arguments)]
    fn inline(
        &mut self,
        callee_info: &super::OptCallee,
        callee_v: Option<V>,
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        path: &[usize],
        callees: &FxHashMap<u32, super::OptCallee>,
        depth: u8,
    ) -> Option<V> {
        let c = callee_info.proto;
        let undef = self.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
        let mut defs = vec![undef; c.reg_count as usize];
        let math = self.math;
        defs[0] = if c.lexical_this && callee_reads_this(callee_info, math.as_ref()) {
            let cv = callee_v?;
            self.push_out(Op::CalleeThis { callee: cv }, Rep::Tagged, Some(call_fs))
        } else {
            this
        };
        for (k, &a) in args.iter().take(c.param_count as usize).enumerate() {
            defs[1 + k] = a;
        }
        let heap = self.heap;
        let (atoms, lit_shapes) = (self.atoms, self.lit_shapes);
        let const_globals = self.const_globals;
        let const_global_fids = self.const_global_fids;
        let const_rooted_fns = self.const_rooted_fns;
        let callee = Fn {
            p: c,
            is_top: false,
            func_id: u64::from(callee_info.fid),
            trunc: super::super::emit_misc::trunc_only_arith_ips(c),
            handlers: false,
            lazy_plan: None,
            plan: &callee_info.prop_shape,
            priv_lanes: Some(&callee_info.priv_lanes),
            strs: Some(&callee_info.const_strs),
            math: math.as_ref(),
            math_reads: math_reads_known(&c.code, math.as_ref()),
            generic: None,
            #[cfg(not(feature = "safe-sandbox"))]
            addt: crate::vm::opt_partial_inline_setprop_enabled().then_some(&callee_info.addt),
            #[cfg(feature = "safe-sandbox")]
            addt: None,
            big: None,
            ushr_i: None,
            new_lanes: None,
            ta_regs: &[],
            ta_kinds: &callee_info.ta_kinds,
            iter_arrays: &[],
            class_values: Some(self.class_values),
            super_parents: None,
            poly: Some(&callee_info.poly),
            const_props: Some(&callee_info.const_props),
            supers: Some(&callee_info.supers),
            keyed_get: Some(&callee_info.keyed_get),
            keyed_set: None,
            has_prop: Some(&callee_info.has_prop),
            proto_data: None,
            proto_getters: (depth == 1 && !callee_info.proto_getters.is_empty())
                .then_some(&callee_info.proto_getters),
            new_empty_colls: Some(&callee_info.new_empty_colls),
            news: &callee_info.news,
            statics: &callee_info.statics,
            ctor: self.ctor_next.take(),
            super_ctors: None,
            add_sets: None,
            const_key_texts: None,
            keyed_lits: None,
            slow_global_loads: None,
            callee_sites: (depth == 1
                || (depth == 2 && c.code.len() <= 16 && super::opt_closure_inline_enabled()))
                .then_some(&callee_info.sites),
            callee_v,
            prop_key_ids: &callee_info.prop_key_ids,
            callees,
            inline_depth: depth,
            allow_inline_getter: true,
            arith_fb: None,
            plain_closures: Some(&callee_info.plain_closures),
            multi_prop: &[],
            heap: &heap,
            atoms,
            lit_shapes,
            cross_plan: None,
            class_read: None,
            dv_sites: None,
            array_fn_sites: None,
            array_fn_callee: Some(callee_info),
            opt_non_d3: None,
            const_globals,
            const_global_fids,
            const_rooted_fns,
            i32_spec_blame,
            live_before: None,
        };
        let mut fs = FsCtx {
            ip: 0,
            live: None,
            readonly_param: &[],
            id: Some(call_fs),
            to_number: false,
        };
        for &ip in path {
            match translate(self, &callee, ip, &c.code[ip], &mut defs, &mut fs, None, None)? {
                Flow::Next => {}
                Flow::Ret(v) => {
                    self.inlined += 1;
                    return Some(v);
                }
                Flow::Jump(_) | Flow::Branch { .. } | Flow::Exit => unreachable!("the path holds no branch"),
            }
        }
        None
    }

    /// Multi-block forward-DAG inlining for small pure callees with runtime
    /// branches (`if (!node) return false; return node.type === "Identifier";`)
    /// and optional depth-2 nested pure calls (`isAsciiLetter` calling
    /// `isAsciiUpper` / `isAsciiLower`). Uses two-phase block entry/exit
    /// tracking so a callee block that splits via nested `inline_cfg` patches
    /// its predecessor and terminator edges cleanly in RPO.
    #[allow(clippy::too_many_arguments)]
    fn inline_cfg(
        &mut self,
        callee_info: &super::OptCallee,
        callee_v: Option<V>,
        this: V,
        args: &[V],
        call_fs: u32,
        i32_spec_blame: Option<u32>,
        callees: &FxHashMap<u32, super::OptCallee>,
        depth: u8,
        cold: Option<PartialSite<'_>>,
    ) -> Option<V> {
        let c = callee_info.proto;
        let code = &c.code;
        let n = code.len();
        let nregs = c.reg_count as usize;
        // 1. Callee basic blocks (strictly forward-branching DAG).
        let mut leader = vec![false; n];
        leader[0] = true;
        for (ip, i) in code.iter().enumerate() {
            let (ft, t) = flow(i, ip);
            if let Some(t) = t {
                leader[t] = true;
                if ip + 1 < n {
                    leader[ip + 1] = true;
                }
            }
            if ft.is_none() && ip + 1 < n {
                leader[ip + 1] = true;
            }
        }
        let c_starts: Vec<usize> = (0..n).filter(|&ip| leader[ip]).collect();
        let c_nb = c_starts.len();
        let c_end_of = |cb: usize| if cb + 1 < c_nb { c_starts[cb + 1] } else { n };
        let c_block_of_ip = |ip: usize| c_starts.partition_point(|&s| s <= ip) - 1;
        let mut c_succs: Vec<Vec<usize>> = vec![Vec::new(); c_nb];
        for cb in 0..c_nb {
            let last = c_end_of(cb) - 1;
            let (ft, t) = flow(&code[last], last);
            if let Some(fip) = ft {
                let s = c_block_of_ip(fip);
                if !c_succs[cb].contains(&s) {
                    c_succs[cb].push(s);
                }
            }
            if let Some(tip) = t {
                let s = c_block_of_ip(tip);
                if !c_succs[cb].contains(&s) {
                    c_succs[cb].push(s);
                }
            }
        }
        // The blocks left to the call (`partial_inline_cold`) are not built,
        // and nothing is reached through one.
        let (partial_plan, mut cold_exits) = match cold {
            Some((m, e)) => (Some(m), Some(e)),
            None => (None, None),
        };
        let cold_map = partial_plan.map(|p| p.cold.as_slice());
        if cold_map.is_some_and(|m| m.len() != c_nb || m[0]) {
            return None;
        }
        let is_cold = |cb: usize| cold_map.is_some_and(|m| m[cb]);
        let mut reach = vec![false; c_nb];
        reach[0] = true;
        for cb in 0..c_nb {
            if reach[cb] && !is_cold(cb) {
                for &s in &c_succs[cb] {
                    reach[s] = true;
                }
            }
        }
        let reach_list: Vec<usize> = (0..c_nb).filter(|&cb| reach[cb] && !is_cold(cb)).collect();
        let mut c_preds: Vec<Vec<usize>> = vec![Vec::new(); c_nb];
        for &cb in &reach_list {
            for &s in &c_succs[cb] {
                if reach[s] && !is_cold(s) {
                    c_preds[s].push(cb);
                }
            }
        }
        debug_assert!(c_preds[0].is_empty(), "forward-DAG callee entry has no predecessors");
        debug_assert_eq!(self.cur_block as usize, self.blocks.len());

        let undef = self.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
        let math = self.math;
        let heap = self.heap;
        let (atoms, lit_shapes) = (self.atoms, self.lit_shapes);
        let const_globals = self.const_globals;
        let const_global_fids = self.const_global_fids;
        let const_rooted_fns = self.const_rooted_fns;
        let callee = Fn {
            p: c,
            is_top: false,
            func_id: u64::from(callee_info.fid),
            trunc: super::super::emit_misc::trunc_only_arith_ips(c),
            handlers: false,
            lazy_plan: None,
            plan: &callee_info.prop_shape,
            priv_lanes: Some(&callee_info.priv_lanes),
            strs: Some(&callee_info.const_strs),
            math: math.as_ref(),
            math_reads: math_reads_known(&c.code, math.as_ref()),
            generic: None,
            #[cfg(not(feature = "safe-sandbox"))]
            addt: crate::vm::opt_partial_inline_setprop_enabled().then_some(&callee_info.addt),
            #[cfg(feature = "safe-sandbox")]
            addt: None,
            big: None,
            ushr_i: None,
            new_lanes: None,
            ta_regs: &[],
            ta_kinds: &callee_info.ta_kinds,
            iter_arrays: &[],
            class_values: Some(self.class_values),
            super_parents: None,
            poly: Some(&callee_info.poly),
            const_props: Some(&callee_info.const_props),
            supers: Some(&callee_info.supers),
            keyed_get: Some(&callee_info.keyed_get),
            keyed_set: None,
            has_prop: Some(&callee_info.has_prop),
            proto_data: None,
            proto_getters: (depth == 1 && !callee_info.proto_getters.is_empty())
                .then_some(&callee_info.proto_getters),
            new_empty_colls: Some(&callee_info.new_empty_colls),
            news: &callee_info.news,
            statics: &callee_info.statics,
            ctor: self.ctor_next.take(),
            super_ctors: None,
            add_sets: None,
            const_key_texts: None,
            keyed_lits: None,
            slow_global_loads: None,
            callee_sites: (partial_plan.is_some() || depth == 1
                || (depth == 2 && c.code.len() <= 16 && super::opt_closure_inline_enabled()))
                .then_some(&callee_info.sites),
            callee_v,
            prop_key_ids: &callee_info.prop_key_ids,
            callees,
            inline_depth: depth,
            allow_inline_getter: !partial_plan.is_some_and(|p| p.defer_stores),
            arith_fb: None,
            plain_closures: Some(&callee_info.plain_closures),
            multi_prop: &[],
            heap: &heap,
            atoms,
            lit_shapes,
            cross_plan: None,
            class_read: None,
            dv_sites: None,
            array_fn_sites: None,
            array_fn_callee: Some(callee_info),
            opt_non_d3: None,
            const_globals,
            const_global_fids,
            const_rooted_fns,
            i32_spec_blame,
            live_before: None,
        };
        let mut fs = FsCtx {
            ip: 0,
            live: None,
            readonly_param: &[],
            id: Some(call_fs),
            to_number: false,
        };
        let lexical_this_val = if c.lexical_this && callee_reads_this(callee_info, math.as_ref()) {
            let cv = callee_v?;
            Some(self.push_out(Op::CalleeThis { callee: cv }, Rep::Tagged, Some(call_fs)))
        } else {
            None
        };

        enum InlineTerm {
            Jump(usize),
            Branch { cond: V, t: usize, f: usize },
            Ret,
            Exit,
        }
        let mut c_entry_ir: Vec<B> = vec![B::MAX; c_nb];
        let mut c_exit_ir: Vec<B> = vec![B::MAX; c_nb];
        let mut pending_c_terms: Vec<(B, InlineTerm)> = Vec::with_capacity(reach_list.len());
        let mut c_exit_defs: Vec<Vec<V>> = vec![Vec::new(); c_nb];
        let mut c_exit_shapes: Vec<Vec<(V, u32, V)>> = vec![Vec::new(); c_nb];
        let mut c_exit_atoms: Vec<Vec<(V, V)>> = vec![Vec::new(); c_nb];
        let mut c_exit_const_objs: Vec<Vec<(V, u32, u32)>> = vec![Vec::new(); c_nb];
        let mut c_exit_globals: Vec<Vec<(u32, V)>> = vec![Vec::new(); c_nb];
        let mut returns: Vec<(B, V)> = Vec::new();
        // The instances under construction, at each block's end and return.
        let in_new = !self.virts.is_empty();
        let mut c_exit_virts: Vec<Vec<Virt>> = vec![Vec::new(); if in_new { c_nb } else { 0 }];
        let mut ret_virts: Vec<Vec<Virt>> = Vec::new();
        // A counter trace has one hot successor per block, no merges.
        // Save the checked base and SSA value, never a mutable register.
        let defer_stores = partial_plan.is_some_and(|p| p.defer_stores);
        let mut pending_stores = Vec::new();
        for (j, &cb) in reach_list.iter().enumerate() {
            let mut c_defs: Vec<V>;
            if j == 0 {
                c_entry_ir[cb] = self.cur_block;
                c_defs = vec![undef; nregs];
                c_defs[0] = lexical_this_val.unwrap_or(this);
                for (k, &a) in args.iter().take(c.param_count as usize).enumerate() {
                    c_defs[1 + k] = a;
                }
            } else {
                let entry_id = self.blocks.len() as B;
                c_entry_ir[cb] = entry_id;
                self.cur_block = entry_id;
                self.out.clear();
                self.memo.clear();
                self.shape_memo.clear();
                self.atom_memo.clear();
                self.const_obj_memo.clear();
                self.priv_memo.clear();
                self.global_memo.clear();
                let preds_cb = &c_preds[cb];
                self.cur_preds = preds_cb.iter().map(|&p| c_exit_ir[p]).collect();
                if preds_cb.len() == 1 {
                    let p = preds_cb[0];
                    c_defs = c_exit_defs[p].clone();
                    self.shape_memo = c_exit_shapes[p].clone();
                    self.atom_memo = c_exit_atoms[p].clone();
                    self.const_obj_memo = c_exit_const_objs[p].clone();
                    self.priv_memo.clear();
                    self.global_memo = c_exit_globals[p].clone();
                } else {
                    c_defs = vec![undef; nregs];
                    for r in 0..nregs {
                        let first_v = c_exit_defs[preds_cb[0]][r];
                        if preds_cb.iter().all(|&p| c_exit_defs[p][r] == first_v) {
                            c_defs[r] = first_v;
                        } else {
                            let want = preds_cb
                                .iter()
                                .fold(self.rep(first_v), |acc, &p| Rep::join(acc, self.rep(c_exit_defs[p][r])));
                            let mut phi_inputs = Vec::with_capacity(preds_cb.len());
                            for &p in preds_cb {
                                let pv = c_exit_defs[p][r];
                                let have = self.rep(pv);
                                let wv = if have == want {
                                    pv
                                } else {
                                    let op = match (have, want) {
                                        (Rep::I32, Rep::F64) => Op::I32ToF64(pv),
                                        (_, Rep::Tagged) => Op::Box(pv),
                                        _ => unreachable!("inline phi only widens: {have:?} to {want:?}"),
                                    };
                                    let conv = self.push(op, want, None);
                                    let pb = c_exit_ir[p];
                                    self.insts[conv as usize].block = pb;
                                    self.blocks[pb as usize].insts.push(conv);
                                    conv
                                };
                                phi_inputs.push(wv);
                            }
                            let phi = self.push_out(Op::Phi(phi_inputs), want, None);
                            c_defs[r] = phi;
                        }
                    }
                }
                if in_new {
                    let ins: Vec<(B, &[Virt])> =
                        preds_cb.iter().map(|&p| (c_exit_ir[p], c_exit_virts[p].as_slice())).collect();
                    self.join_virts(&ins)?;
                }
            }
            let mut term: Option<InlineTerm> = None;
            // A construction that throws does so in the call.
            let leaves = in_new && matches!(code[c_end_of(cb) - 1], Instr::Throw { .. });
            if leaves {
                let ip = self.states[call_fs as usize].ip;
                self.push_out(Op::BailOnly { ip }, Rep::Void, Some(call_fs));
                term = Some(InlineTerm::Exit);
            }
            for ip in c_starts[cb]..if leaves { c_starts[cb] } else { c_end_of(cb) } {
                if defer_stores {
                    match code[ip] {
                        Instr::SetProp { obj: 0, val, .. } => {
                            let &(shape, slot) = callee_info.prop_shape.get(&ip)?;
                            let vals = self.shape_vals(this, shape, call_fs);
                            let value = self.tagged(c_defs[val as usize]);
                            pending_stores.push((slot, vals, value));
                            continue;
                        }
                        Instr::GetProp { obj: 0, dst, .. } => {
                            let &(shape, slot) = callee_info.prop_shape.get(&ip)?;
                            c_defs[dst as usize] = match pending_stores.iter().rev()
                                .find(|(field, _, _)| *field == slot)
                            {
                                Some(&(_, _, value)) => value,
                                None => {
                                    let vals = self.shape_vals(this, shape, call_fs);
                                    self.emit(Op::LoadSlot { vals, slot }, Rep::Tagged)
                                }
                            };
                            continue;
                        }
                        Instr::Return { .. } => {
                            for &(slot, vals, val) in &pending_stores {
                                self.emit(Op::StoreSlot { vals, obj: this, val, slot }, Rep::Void);
                            }
                        }
                        _ => {}
                    }
                }
                let child = partial_plan
                    .and_then(|p| p.children.iter().find(|(site, _)| *site == ip))
                    .map(|(_, plan)| plan)
                    .zip(cold_exits.as_deref_mut());
                match translate(self, &callee, ip, &code[ip], &mut c_defs, &mut fs, None, child)? {
                    Flow::Next => {}
                    Flow::Jump(t) => term = Some(InlineTerm::Jump(c_block_of_ip(t))),
                    Flow::Branch { cond, t, f } => {
                        let (yes, no) = (c_block_of_ip(t), c_block_of_ip(f));
                        // An unrecognized receiver may be truthy. Only use this
                        // stronger test if a miss calls the original method, so
                        // different shapes and accessor lookups run normally.
                        if is_cold(no) && !is_cold(yes) && c_preds[yes].len() == 1
                            && self.out.last() == Some(&cond) && super::opt_truthy_shape_enabled()
                        {
                            if let Op::TaggedTruthy(obj) = self.insts[cond as usize].op {
                                if let Some(shape) = inline_truthy_shape(callee_info, ip, t) {
                                    self.insts[cond as usize].op = Op::TruthyShape { obj, shape };
                                }
                            }
                        }
                        term = Some(InlineTerm::Branch { cond, t: yes, f: no });
                    }
                    Flow::Ret(rv) => {
                        returns.push((self.cur_block, rv));
                        if in_new {
                            ret_virts.push(self.virts.clone());
                        }
                        term = Some(InlineTerm::Ret);
                    }
                    Flow::Exit => unreachable!("inlined callee has no exit"),
                }
            }
            let exit_id = self.cur_block;
            debug_assert_eq!(exit_id as usize, self.blocks.len());
            c_exit_ir[cb] = exit_id;
            let iterm = term.unwrap_or_else(|| InlineTerm::Jump(c_block_of_ip(c_end_of(cb))));
            pending_c_terms.push((exit_id, iterm));
            c_exit_defs[cb] = c_defs;
            if in_new {
                c_exit_virts[cb] = self.virts.clone();
            }
            c_exit_shapes[cb] = std::mem::take(&mut self.shape_memo);
            c_exit_atoms[cb] = std::mem::take(&mut self.atom_memo);
            c_exit_const_objs[cb] = std::mem::take(&mut self.const_obj_memo);
            c_exit_globals[cb] = std::mem::take(&mut self.global_memo);
            self.blocks.push(Block {
                insts: std::mem::take(&mut self.out),
                term: Term::Exit,
                preds: std::mem::take(&mut self.cur_preds),
                entry_state: None,
            });
        }
        // A nested partial plan with arguments is admitted only at a void tail call.
        // Its leaf's cold arms can reuse the already checked callee and
        // computed arguments. A deferred counter must restart at the root.
        let tail = callee_v.filter(|_| {
            if depth <= 1 || !partial_plan.is_some_and(|p| !p.defer_stores && p.children.is_empty())
                || args.is_empty() || args.len() > 3 || !c.is_strict || c.lexical_this
                || c.rest_reg.is_some() || c.arguments_reg.is_some()
                || !super::opt_inline_tail_enabled()
            {
                return false;
            }
            // Keeping the arguments live can cause spills on every hot
            // return. Once the callee has warmed up, require evidence that
            // the cold code actually runs. An early caller compilation may
            // predate the first cache entry in the callee.
            !callee_info.warmed || callee_info.prop_shape.keys()
                .chain(callee_info.poly.keys())
                .chain(callee_info.const_props.keys())
                .chain(callee_info.sites.keys())
                .any(|&ip| is_cold(c_block_of_ip(ip)))
        });
        let mut tail_exits = Vec::new();
        let cont_id = self.blocks.len() as B + u32::from(tail.is_some());
        let entry_of = |t: usize| if is_cold(t) { COLD_EXIT } else { c_entry_ir[t] };
        for (exit_id, iterm) in pending_c_terms {
            let (term, to_cold) = match iterm {
                InlineTerm::Jump(t) => (Term::Jump(entry_of(t)), is_cold(t)),
                InlineTerm::Branch { cond, t, f } => {
                    let tb = entry_of(t);
                    let fb = entry_of(f);
                    let term = if tb == fb {
                        Term::Jump(tb)
                    } else {
                        Term::Branch { cond, t: tb, f: fb }
                    };
                    (term, is_cold(t) || is_cold(f))
                }
                InlineTerm::Ret => (Term::Jump(cont_id), false),
                InlineTerm::Exit => (Term::Exit, false),
            };
            self.blocks[exit_id as usize].term = term;
            if to_cold {
                if tail.is_some() {
                    tail_exits.push(exit_id);
                } else if let Some(exits) = cold_exits.as_mut() {
                    exits.push(exit_id);
                }
            }
        }
        if let Some(callee_v) = tail {
            let fallback = self.blocks.len() as B;
            self.patch_cold_exits(&tail_exits, fallback);
            self.cur_block = fallback;
            let call = self.push(
                self.inline_tail_op(callee_info.fid, callee_v, this, args, call_fs),
                Rep::Void,
                Some(call_fs),
            );
            self.blocks.push(Block {
                insts: vec![call],
                term: Term::Jump(cont_id),
                preds: tail_exits,
                entry_state: None,
            });
            returns.push((fallback, undef));
        }

        // Open the continuation block for the caller's remaining ops.
        self.cur_block = cont_id;
        self.out.clear();
        self.memo.clear();
        self.shape_memo.clear();
        self.atom_memo.clear();
        self.const_obj_memo.clear();
        self.priv_memo.clear();
        self.global_memo.clear();
        self.cur_preds = returns.iter().map(|&(pb, _)| pb).collect();
        if returns.is_empty() {
            return None;
        }
        if in_new {
            if ret_virts.len() != returns.len() {
                return None;
            }
            let ins: Vec<(B, &[Virt])> =
                returns.iter().zip(&ret_virts).map(|(&(at, _), virts)| (at, virts.as_slice())).collect();
            self.join_virts(&ins)?;
        }
        let ret_v = if returns.len() == 1 {
            returns[0].1
        } else {
            let want = returns
                .iter()
                .fold(self.rep(returns[0].1), |acc, &(_, rv)| Rep::join(acc, self.rep(rv)));
            let mut phi_inputs = Vec::with_capacity(returns.len());
            for &(pb, rv) in &returns {
                let have = self.rep(rv);
                let wv = if have == want {
                    rv
                } else {
                    let op = match (have, want) {
                        (Rep::I32, Rep::F64) => Op::I32ToF64(rv),
                        (_, Rep::Tagged) => Op::Box(rv),
                        _ => unreachable!("inline return phi only widens: {have:?} to {want:?}"),
                    };
                    let conv = self.push(op, want, None);
                    self.insts[conv as usize].block = pb;
                    self.blocks[pb as usize].insts.push(conv);
                    conv
                };
                phi_inputs.push(wv);
            }
            self.push_out(Op::Phi(phi_inputs), want, None)
        };
        self.inlined += 1;
        Some(ret_v)
    }

    /// `x <cmp> y`: on Numbers, unless the site deopted before (`generic`)
    /// with a boxed operand, which then compares strings too (`CmpT`).
    #[allow(clippy::too_many_arguments)]
    fn compare(&mut self, f: &Fn, ip: usize, cmp: Cmp, x: V, y: V, fs: &mut FsCtx, defs: &[V]) -> V {
        if f.big.is_some_and(|s| s.contains(&ip)) {
            let (xt, yt) = (self.tagged(x), self.tagged(y));
            let s = fs.id(self, defs);
            return self.push_out(Op::BigCmp(cmp, xt, yt), Rep::Bool, Some(s));
        }
        if f.generic(ip) && (self.rep(x) == Rep::Tagged || self.rep(y) == Rep::Tagged) {
            let xt = self.tagged(x);
            let yt = self.tagged(y);
            let s = fs.id(self, defs);
            return self.push_out(Op::CmpT(cmp, xt, yt), Rep::Bool, Some(s));
        }
        if self.rep(x) == Rep::I32 && self.rep(y) == Rep::I32 {
            return self.emit(Op::CmpI(cmp, x, y), Rep::Bool);
        }
        if let Some(why) = f.i32_spec_why(ip) {
            if ((self.rep(x) == Rep::I32 && self.rep(y) == Rep::Tagged)
                || (self.rep(y) == Rep::I32 && self.rep(x) == Rep::Tagged))
                && !matches!(self.insts[x as usize].op, Op::ConstTagged(bits) if !Value::from_bits(bits).is_int())
                && !matches!(self.insts[y as usize].op, Op::ConstTagged(bits) if !Value::from_bits(bits).is_int())
            {
                let xi = self.i32_exact(x, why, fs, defs);
                let yi = self.i32_exact(y, why, fs, defs);
                return self.emit(Op::CmpI(cmp, xi, yi), Rep::Bool);
            }
        }
        let xf = self.f64(x, fs, defs);
        let yf = self.f64(y, fs, defs);
        self.emit(Op::CmpF(cmp, xf, yf), Rep::Bool)
    }

    /// The numeric DataView accessor `slot` on `view`, which `Op::DvBase`
    /// proves pristine; the caller has proved the accessor. Every conversion
    /// and check comes before a store, so each may resume at the call.
    #[allow(clippy::too_many_arguments)]
    fn dv_access(&mut self, f: &Fn, ip: usize, slot: u8, view: V, args: &[V], fs: &mut FsCtx, defs: &[V]) -> V {
        let set = slot >= 10;
        let kind = DV_KINDS[slot as usize % 10];
        let obj = self.tagged(view);
        let pos = self.index_key(args[0]);
        let val = set.then(|| match kind {
            0..=6 => self.i32(args[1], fs, defs),
            7 | 8 => self.f64(args[1], fs, defs),
            _ => self.big_low64(args[1], fs, defs),
        });
        let le = match args.get(1 + usize::from(set)) {
            Some(&x) if kind > 2 => match self.insts[x as usize].op {
                Op::ConstTagged(bits) if bits == Value::UNDEFINED.bits() => self.konst(Op::ConstBool(false), Rep::Bool),
                _ => self.truthy(x, fs, defs),
            },
            _ => self.konst(Op::ConstBool(false), Rep::Bool),
        };
        let s = fs.id(self, defs);
        let base = self.push_out(Op::DvBase(obj), Rep::Raw, Some(s));
        let len = self.push_out(Op::DvLen { obj, base }, Rep::Raw, Some(s));
        if let Some(val) = val {
            self.push_out(Op::DvSet { obj, base, len, pos, val, le, kind }, Rep::Void, Some(s));
            return self.konst(Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged);
        }
        // A Uint32 past i32 ends the speculation, not the lane.
        let why = f.i32_spec_why(ip).filter(|_| kind == 6);
        let big = kind >= 9;
        let rep = if big { Rep::Raw } else { dv_result_rep(slot, why.is_some()) };
        let s = why.map_or(s, |why| fs.id_why(self, defs, why));
        let v = self.push_out(Op::DvGet { obj, base, len, pos, le, kind }, rep, Some(s));
        if !big {
            return v;
        }
        self.push_out(Op::BigFromRaw { raw: v, signed: kind == 9 }, Rep::Tagged, Some(s))
    }

    /// The low 64 bits of `v`, a BigInt or a deopt.
    fn big_low64(&mut self, v: V, fs: &mut FsCtx, defs: &[V]) -> V {
        if let Op::BigFromRaw { raw, .. } = self.insts[v as usize].op {
            return raw;
        }
        let t = self.tagged(v);
        let s = fs.id(self, defs);
        self.push_out(Op::BigLow64(t), Rep::Raw, Some(s))
    }

    /// Whether `v` is a BigInt for certain.
    fn is_big(&self, v: V) -> bool {
        match self.insts[v as usize].op {
            Op::BigFromRaw { .. } | Op::BigRawBit { .. } | Op::BigFromNum(_) => true,
            // Two Numbers take a `BigBin` too; one with a literal has none.
            Op::BigBin(_, x, y) => self.big_literal(x).or(self.big_literal(y)).is_some(),
            Op::ConstTagged(_) => self.big_literal(v).is_some(),
            _ => false,
        }
    }

    /// The immediate BigInt `v` is a constant of.
    fn big_literal(&self, v: V) -> Option<i64> {
        match self.insts[v as usize].op {
            Op::ConstTagged(bits) => Value::from_bits(bits).small_bigint_val(),
            _ => None,
        }
    }

    /// `x <op> y` on the raw word one of them is the BigInt of, when the
    /// result fits an immediate whatever the word.
    fn big_raw_bit(&mut self, op: BigArith, x: V, y: V) -> Option<V> {
        let word = |b: &Builder, v: V| match b.insts[v as usize].op {
            Op::BigFromRaw { raw, signed } => Some((raw, signed)),
            _ => None,
        };
        let ((raw, signed), k) = match op {
            BigArith::And => match (word(self, x), word(self, y)) {
                (Some(w), _) => (w, self.big_literal(y)?),
                (_, Some(w)) => (w, self.big_literal(x)?),
                _ => return None,
            },
            BigArith::Shr => (word(self, x)?, self.big_literal(y)?),
            _ => return None,
        };
        let shr = op == BigArith::Shr;
        let ok = if shr { (if signed { 17 } else { 18 }..64).contains(&k) } else { (0..1 << 46).contains(&k) };
        ok.then(|| self.emit(Op::BigRawBit { raw, k: k as u64, shr, signed }, Rep::Tagged))
    }

    /// Whether a later pass may do without the array `v`, telling the uses of
    /// it by `Op::GetIndex`: a match result of which only the captures read
    /// are made (`hoist::optimize_regexp_exec`), the parts of a `split` by a
    /// literal (`hoist::split_summary_plan`), and `[x]` where the other arm
    /// has a list (`hoist::specialize_singleton_array_phi`). Their elements
    /// are read once or twice, so the array's entry would cost more than it
    /// saves.
    fn elided_array(&self, v: V) -> bool {
        use crate::bytecode::RegExpMethod as R;
        let op = |v: V| &self.insts[v as usize].op;
        match op(v) {
            Op::RegExpMethod { op: R::Exec | R::Match, .. } => true,
            Op::CallOut { argc: 1, lane: CallLane::Plain { this_v: Some(_), args_v: [Some(sep), None, None], .. }, .. } => {
                matches!(op(*sep), Op::AllocOut { helper, .. } if *helper == crate::vm::jit_new_regexp_ic as *const () as u64)
            }
            Op::Phi(inputs) => inputs
                .iter()
                .any(|&i| (i as usize) < self.insts.len() && matches!(op(i), Op::NewArrayLit { vals, .. } if vals.len() == 1)),
            // The value of an iterator's step, made right after it.
            Op::WindowLoad(r) => {
                let Some(step) = (v as usize).checked_sub(1).map(|i| &self.insts[i]) else { return false };
                let Op::IterStep { value_dst, iter, .. } = step.op else { return false };
                let Some(sid) = step.fs.filter(|_| value_dst == *r) else { return false };
                let from = self.states[sid as usize].regs.iter().find(|&&(reg, _)| reg == iter);
                from.is_some_and(|&(_, it)| match op(it) {
                    Op::IterPure { src, .. } => matches!(op(*src), Op::RegExpMethod { op: R::MatchAll, .. }),
                    _ => false,
                })
            }
            _ => false,
        }
    }

    /// Whether `v` may be a stack that `hoist::scalarize_stack_lits` keeps
    /// flat, by the calls it knows one by.
    fn stack_of_literals(&self, p: &FuncProto, v: V) -> bool {
        matches!(self.insts[v as usize].op, Op::NewArrayLit { .. }) && p.string_constants.iter().any(|k| k == "pop")
    }

    /// `v`, an Array that iterates as built in: `GetIterator` answers it, and
    /// its elements are what destructuring reads.
    fn built_in_array(&mut self, v: V, fs: &mut FsCtx, defs: &[V]) -> V {
        let a = self.tagged(v);
        let s = fs.id(self, defs);
        self.push_out(Op::ArrBase(a), Rep::Raw, Some(s));
        self.push_out(Op::GuardArrProto(a), Rep::Void, Some(s));
        self.push_out(Op::GuardArrIter, Rep::Void, Some(s));
        a
    }

    /// The start of a `for...of` body: the step's element, and its other two
    /// registers as it leaves them.
    fn iter_element(&mut self, e: &IterElem, defs: &mut [V]) {
        let get = Op::ArrGet { obj: e.arr, base: e.base, len: e.len, key: e.key, full: false };
        let [value_dst, done_dst, idx] = e.regs;
        defs[value_dst as usize] = self.push_out(get, ta_rep(e.kind), Some(e.state));
        defs[done_dst as usize] = self.konst(Op::ConstTagged(Value::FALSE.bits()), Rep::Tagged);
        // Less than a length, so one more cannot wrap.
        defs[idx as usize] = self.emit(Op::AddIK(e.key, 1, true), Rep::I32);
    }

    /// `v` as an element key: a Number as it is (an i32 or a double), any
    /// other value boxed.
    fn str_has(&mut self, which: StrFn, obj: V, lit: StrLit, bits: u64, at: Option<V>, s: u32) -> V {
        let ptr = self.push_out(Op::GuardStrFn(obj, which), Rep::Raw, Some(s));
        let at = at.filter(|&v| !matches!(self.insts[v as usize].op, Op::ConstI32(0)));
        let at = at.map(|v| self.index_key(v));
        let end = which == StrFn::EndsWith;
        self.push_out(Op::StrHas { ptr, obj, at, lit, bits, end }, Rep::Bool, Some(s))
    }

    fn index_key(&mut self, v: V) -> V {
        match self.rep(v) {
            Rep::I32 | Rep::F64 => v,
            _ => self.tagged(v),
        }
    }

    /// The Number that boxed operand `v` of arithmetic converts to: any
    /// primitive's, where a guard for Numbers has failed (`FsCtx::to_number`).
    fn number(&mut self, v: V, fs: &mut FsCtx, defs: &[V]) -> V {
        if !fs.to_number {
            return v;
        }
        let s = fs.id(self, defs);
        self.push_out(Op::ToNum { src: v, ip: fs.ip, number: false }, Rep::Tagged, Some(s))
    }

    /// The Bool `v` as the Number it converts to.
    fn bool_i32(&mut self, v: V) -> V {
        if let Op::ConstBool(b) = self.insts[v as usize].op {
            return self.konst(Op::ConstI32(i32::from(b)), Rep::I32);
        }
        if let Some(c) = self.memo_get(v, Rep::I32) {
            return c;
        }
        let c = self.emit(Op::UshrI(v, 0), Rep::I32);
        self.memo.push((v, Rep::I32, c));
        c
    }

    /// `v` as an f64; a boxed value is unboxed behind a guard.
    fn f64(&mut self, v: V, fs: &mut FsCtx, defs: &[V]) -> V {
        if let Op::ConstI32(c) = self.insts[v as usize].op {
            return self.konst(Op::ConstF64(c as f64), Rep::F64);
        }
        match self.rep(v) {
            Rep::F64 => v,
            r => {
                if let Some(c) = self.memo_number(v, Rep::F64, fs) {
                    return c;
                }
                let c = match r {
                    Rep::I32 => self.emit(Op::I32ToF64(v), Rep::F64),
                    Rep::Bool => {
                        let n = self.bool_i32(v);
                        match self.insts[n as usize].op {
                            Op::ConstI32(k) => self.konst(Op::ConstF64(k as f64), Rep::F64),
                            _ => self.emit(Op::I32ToF64(n), Rep::F64),
                        }
                    }
                    _ => {
                        let t = self.tagged(v);
                        let n = self.number(t, fs, defs);
                        let s = fs.id(self, defs);
                        self.push_out(Op::TaggedToF64(n), Rep::F64, Some(s))
                    }
                };
                self.memo.push((v, Rep::F64, c));
                c
            }
        }
    }

    /// `x ** y` (`js_pow`). `MathF1` of `Pow` is the square root it has.
    fn pow(&mut self, x: V, y: V) -> V {
        match self.insts[y as usize].op {
            Op::ConstF64(2.0) => self.emit(Op::MulF(x, x), Rep::F64),
            Op::ConstF64(0.5) => self.emit(Op::MathF1(MathFn::Pow, x), Rep::F64),
            _ => self.emit(Op::MathCall2(MathFn::Pow, x, y), Rep::F64),
        }
    }

    /// `v` as an exact i32: succeeds only when `v` is already `Rep::I32` or a
    /// boxed `Value::is_int` (`Op::TaggedToI32Exact`, blaming `why` on deopt so
    /// float values downgrade cleanly to `f64`).
    fn i32_exact(&mut self, v: V, why: u32, fs: &mut FsCtx, defs: &[V]) -> V {
        match self.rep(v) {
            Rep::I32 => return v,
            Rep::Bool => return self.bool_i32(v),
            _ => {}
        }
        if let Some(&(_, _, c)) = self.memo.iter().find(|&&(a, r, c)| {
            a == v && r == Rep::I32 && matches!(self.insts[c as usize].op, Op::TaggedToI32Exact(_))
        }) {
            return c;
        }
        let s = fs.id_why(self, defs, why);
        let c = self.push_out(Op::TaggedToI32Exact(v), Rep::I32, Some(s));
        self.memo.push((v, Rep::I32, c));
        c
    }

    /// `v` as an i32 by ToInt32.
    fn i32(&mut self, v: V, fs: &mut FsCtx, defs: &[V]) -> V {
        match self.rep(v) {
            Rep::I32 => return v,
            Rep::Bool => return self.bool_i32(v),
            _ => {}
        }
        // `(x >>> 0) | 0`: a Uint32Array's element, whose bits these are.
        if let Op::UshrF(x, by) = self.insts[v as usize].op {
            if matches!(self.insts[by as usize].op, Op::ConstI32(0)) {
                return x;
            }
        }
        if let Op::ConstF64(x) = self.insts[v as usize].op {
            let c = Value::num(x);
            if c.is_int() {
                return self.konst(Op::ConstI32(c.as_int()), Rep::I32);
            }
        }
        if let Some(c) = self.memo_number(v, Rep::I32, fs) {
            return c;
        }
        let c = if self.rep(v) == Rep::Tagged && self.memo_number(v, Rep::F64, fs).is_none() {
            // A boxed Int needs no double on its way.
            let n = self.number(v, fs, defs);
            let s = fs.id(self, defs);
            self.push_out(Op::TaggedToI32(n), Rep::I32, Some(s))
        } else {
            let x = self.f64(v, fs, defs);
            self.emit(Op::F64ToI32(x), Rep::I32)
        };
        self.memo.push((v, Rep::I32, c));
        c
    }

    /// `v`'s truthiness as a Bool.
    fn truthy(&mut self, v: V, fs: &mut FsCtx, defs: &[V]) -> V {
        match self.rep(v) {
            Rep::Bool => v,
            Rep::I32 => self.emit(Op::I32Truthy(v), Rep::Bool),
            Rep::F64 => self.emit(Op::F64Truthy(v), Rep::Bool),
            _ => {
                let s = fs.id(self, defs);
                self.push_out(Op::TaggedTruthy(v), Rep::Bool, Some(s))
            }
        }
    }

    /// `v` boxed.
    fn tagged(&mut self, v: V) -> V {
        if self.rep(v) == Rep::Tagged {
            return v;
        }
        let boxed = match self.insts[v as usize].op {
            Op::ConstI32(c) => Some(Value::int(c)),
            Op::ConstF64(x) => Some(Value::num(x)),
            Op::ConstBool(b) => Some(Value::bool(b)),
            _ => None,
        };
        if let Some(c) = boxed {
            return self.konst(Op::ConstTagged(c.bits()), Rep::Tagged);
        }
        if let Some(c) = self.memo_get(v, Rep::Tagged) {
            return c;
        }
        let c = self.emit(Op::Box(v), Rep::Tagged);
        self.memo.push((v, Rep::Tagged, c));
        c
    }
}
