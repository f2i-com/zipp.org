//! Tier O: the optimizing tier.
//!
//! Every other tier translates bytecode straight to machine code: Tier C
//! keeps each value boxed in the VM register window, and only loop regions
//! keep unboxed values in machine registers. Tier O builds an IR first: the
//! function's control-flow graph in SSA form over the VM registers
//! (`build`), with each value in one representation (an unboxed `f64`, an
//! `i32`, a boolean or a NaN-boxed value), then allocates machine registers
//! by linear scan (`alloc`) and emits x86-64 (`emit`).
//!
//! A body has Tier C's ABI (`extern "efiapi" fn(regs, *mut u32 bail, vm)`):
//! it installs as the function's compiled body and cross entry, and the
//! interpreter enters it wherever it enters Tier C's. Every speculation is a
//! guard that carries a frame state: the bytecode position and, for each VM
//! register live there, the SSA value it holds. A failed guard boxes those
//! values into the register window and leaves through the bail word at that
//! position, where the interpreter goes on exactly as after a Tier C bail.
//! A body that deopts `DEOPT_LIMIT` times is evicted and its function never
//! takes Tier O again (`Jit::note_opt_deopt`).
//!
//! First slice: Number arithmetic, comparisons, strict equality, bitwise
//! ops, branches and loops, own-data property reads behind the receiver's
//! shape (the interpreter cache's `PropShapePlan` pair), returns. On by
//! default (`ZIPP_NO_OPT=1` turns it off); `ZIPP_OPT_DEOPT_EVERY=N` fails
//! every Nth guard check for testing.

mod alloc;
mod build;
mod emit;
mod hoist;
mod osr;
pub(crate) mod worker;

use rustc_hash::FxHashMap;

pub(crate) use build::{array_fns_ready, callback_at, CallbackFrom, numeric_operands, plain_loop_op, result_reg, site_ip, OsrEntry, OsrKind, MAX_POLY_INLINE_ARMS as MAX_CLASS_ARMS};
pub(super) use osr::OsrLoop;
pub(crate) use osr::{opt_osr_enabled, OsrState};

use super::{ClassReadPlan, CrossCallPlan, FuncProto, JitFn, MathIntrinsicGuard, PropShapePlan};

/// Inline constant-key shaped property read plan for a `GetIndex` site
/// (`ownerDocument[MIME]`, `this[NEXT]`, etc.), gathered from `Vm::keyed_get_ic`.
#[derive(Clone, Debug)]
pub(crate) struct KeyedGetPlan {
    pub(crate) key_bits: u64,
    pub(crate) key_idx: u32,
    pub(crate) key_ver: u32,
    /// True when `key_idx` holds an immutable `HeapObj::Symbol` or `HeapObj::Str`:
    /// paired with a compile-time rooted `ConstTagged(key_bits)` operand, its
    /// slot can never be freed/reused or version-bumped, so the runtime
    /// `versions[key_idx] == key_ver` load/compare can be elided.
    pub(crate) key_immutable: bool,
    pub(crate) ways: Vec<(u32, u32)>,
}

/// One cached shape outcome for a constant-string `Op::HasProp` site
/// (`'tagName' in node`), harvested from `Vm::keyed_slot_memo`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum HasPropWay {
    /// Own data property at `slot` on any plain/class object of `shape`
    /// (`vals[slot] != Value::UNINITIALIZED`).
    Own { shape: u32, slot: u32 },
    /// Proved absent on a plain object (`fid == FID_MIRROR_NONE`) of `shape`
    /// with default `%Object.prototype%` at `obj_proto_ver`.
    PlainAbsentDefault { shape: u32, obj_proto_ver: u32 },
    /// Proved inherited-present (`present = true`) or absent (`present = false`)
    /// on a clean class instance (`fid == FID_MIRROR_CLASS | cidx`,
    /// `!proto_of.has(oidx)`) of `shape`.
    Class {
        shape: u32,
        fid: u32,
        cidx_ver: u32,
        proto_epoch: u32,
        chain_epoch: u32,
        present: bool,
    },
}

/// Inline shape IC plan for a constant-string `Op::HasProp` site.
#[derive(Clone, Debug)]
pub(crate) struct HasPropPlan {
    pub(crate) key_bits: u64,
    pub(crate) ways: Vec<HasPropWay>,
}

/// A `New` whose construction may be built in line. `off` once a build found
/// it cannot: it was made again without it.
pub(crate) struct NewSite {
    pub(crate) plan: &'static super::CtorInline,
    pub(crate) off: std::cell::Cell<bool>,
}

impl NewSite {
    pub(crate) fn new(plan: &'static super::CtorInline) -> NewSite {
        NewSite { plan, off: std::cell::Cell::new(false) }
    }

    /// The functions the construction runs.
    pub(crate) fn fids(&self) -> impl Iterator<Item = u32> {
        let plan = self.plan;
        let bodies = plan.levels.iter().flat_map(|l| l.body.iter().chain(&l.fields));
        bodies.chain(plan.methods.iter().map(|(_, b)| b)).map(|b| b.fid)
    }
}

/// One inlinable callee's bytecode and cached feedback (`OptCallees::bodies`).
pub(crate) struct OptCallee<'a> {
    pub(crate) fid: u32,
    /// A Tier O body means this callee has already had its warmup period.
    pub(crate) warmed: bool,
    pub(crate) proto: &'a FuncProto,
    pub(crate) prop_shape: PropShapePlan,
    pub(crate) const_strs: FxHashMap<u32, u64>,
    pub(crate) poly: FxHashMap<usize, Vec<(u32, u32)>>,
    /// Constant own-data primitive properties on `const_watched_objs` (`ip -> (oidx, ver, bits)`).
    pub(crate) const_props: FxHashMap<usize, (u32, u32, u64)>,
    /// `super.name` reads found to be a plain method (`Vm::opt_super_plan`).
    pub(crate) supers: super::SuperPlan,
    /// Canonical VM-wide property key IDs indexed by `name_idx` in `proto.string_constants`.
    pub(crate) prop_key_ids: Vec<u32>,
    /// Constant-key shaped `GetIndex` plans for this callee (`ip -> KeyedGetPlan`).
    pub(crate) keyed_get: FxHashMap<usize, KeyedGetPlan>,
    /// Constant-string `HasProp` inline shape IC plans for this callee (`ip -> HasPropPlan`).
    pub(crate) has_prop: FxHashMap<usize, HasPropPlan>,
    /// Polymorphic ES5 prototype getters inside this callee (`ip -> ProtoPolyLane`),
    /// enabling 1-hop getter forwarding unwraps (e.g. `nodeName -> tagName`).
    pub(crate) proto_getters: super::ProtoPolyPlan,
    /// Nested call targets and guarded class-method reads (`ip -> Site`).
    pub(crate) sites: FxHashMap<usize, build::Site>,
    /// The static members of classes it names.
    pub(crate) statics: FxHashMap<usize, super::StaticSite>,
    /// The constructions inside this callee that may be built in line.
    pub(crate) news: FxHashMap<usize, NewSite>,
    /// Whether its calls of `push` and `pop` may be taken for the Arrays'
    /// (`build::ArrayFn`).
    pub(crate) array_fns: bool,
    /// `OptCallees::new_empty_colls` of the callee.
    pub(crate) new_empty_colls: FxHashMap<usize, (u64, bool)>,
    /// Whether every class it names has the one value (`Inputs::class_values`).
    pub(crate) classes_known: bool,
    /// `Jit::ta_site_kinds` of the callee.
    pub(crate) ta_kinds: Vec<u8>,
    /// Its private-name sites' lanes (`Vm::priv_lanes_of`).
    pub(crate) priv_lanes: FxHashMap<usize, super::PrivLane>,
    /// Plain `Upvals::Vals` `MakeClosure` / `MakeArrow` plans inside this callee
    /// for closure-factory inlining (`ip -> PlainClosurePlan`).
    pub(crate) plain_closures: FxHashMap<usize, super::PlainClosurePlan>,
    /// Callee `Instr::Add` bytecode offsets that observed non-numeric operands
    /// (`ARITH_FB_OTHER` or same-block string operand) for pure string concat
    /// (`Op::AddStrPure`) during partial inlining (Step 39B).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) addt: rustc_hash::FxHashSet<usize>,
}

/// What the VM supplies for Tier O's inlining, from the caches.
#[derive(Default)]
pub(crate) struct OptCallees<'a> {
    /// Existing CallWithThis plans for calls forwarded through an inline.
    pub(crate) tail_calls: FxHashMap<(u32, u16), super::SameProtoCross3Plan>,
    /// The bodies Tier O may inline, by function id, each with its own
    /// property plan, rooted string constants, and polymorphic read ways.
    pub(crate) bodies: FxHashMap<u32, OptCallee<'a>>,
    /// Clean parentless classes, keyed by heap index and slot version.
    pub(crate) local_class_versions: rustc_hash::FxHashSet<(u32, u32)>,
    /// The `GetProp` sites whose cache found a class getter
    /// (`Vm::ic_class_getter_read`), by position.
    pub(crate) getters: ClassReadPlan,
    /// Polymorphic same-FID class getters (`Vm::ic_class_getter_poly`), by position.
    pub(crate) poly_getters: super::ClassPolyPlan,
    /// Polymorphic same-FID class methods (`Vm::ic_class_method_poly`), by position.
    pub(crate) poly_methods: super::ClassPolyPlan,
    /// Class methods and getters of several functions (`Vm::ic_class_arms`).
    pub(crate) class_arms: FxHashMap<usize, Vec<super::ClassPolyLane>>,
    /// Polymorphic same-target ES5 prototype getters, methods, and inherited data.
    pub(crate) proto_getters: super::ProtoPolyPlan,
    pub(crate) proto_methods: super::ProtoPolyPlan,
    pub(crate) proto_data: super::ProtoPolyPlan,
    /// The class values `LoadClassValue` has while no class is evaluated
    /// again (`Vm::class_value_fixed`), by class id, and the stamp that says
    /// so.
    pub(crate) class_values: FxHashMap<u32, (u64, super::ClassStamp)>,
    /// For `SuperCtorFetch { home_class_id }`: `(home_heap_idx, parent_bits)`
    /// for classes evaluated once (`Vm::class_value_fixed`, undecorated), valid
    /// while its stamp stands (and `proto_of[home_heap_idx]` checked live
    /// inline).
    pub(crate) super_parents: FxHashMap<u32, (u32, u64, super::ClassStamp)>,
    /// `super.name` reads found to be a plain method (`Vm::opt_super_plan`).
    pub(crate) supers: super::SuperPlan,
    /// The `GetProp` sites with no single-shape plan whose cache holds own
    /// data properties of several shapes (`Vm::ic_own_data_ways`).
    pub(crate) poly: FxHashMap<usize, Vec<(u32, u32)>>,
    /// Constant own-data primitive properties on `const_watched_objs` for the
    /// top-level function (`ip -> (oidx, ver, bits)`).
    pub(crate) const_props: FxHashMap<usize, (u32, u32, u64)>,
    /// Constant-key shaped `GetIndex` plans for the top-level function (`ip -> KeyedGetPlan`).
    pub(crate) keyed_get: FxHashMap<usize, KeyedGetPlan>,
    /// Constant-key shaped writable `SetIndex` plans for the top-level function (`ip -> KeyedGetPlan`).
    pub(crate) keyed_set: FxHashMap<usize, KeyedGetPlan>,
    /// Constant-string `HasProp` inline shape IC plans for the top-level function (`ip -> HasPropPlan`).
    pub(crate) has_prop: FxHashMap<usize, HasPropPlan>,
    /// Zero-arg `new Map()` / `new Set()` sites (`ip -> (ctor_bits, is_set)`).
    pub(crate) new_empty_colls: FxHashMap<usize, (u64, bool)>,
    /// The static members of classes the top-level function names.
    pub(crate) statics: FxHashMap<usize, super::StaticSite>,
    /// The `New`s whose construction may be built in line.
    pub(crate) news: FxHashMap<usize, NewSite>,
    /// Native-to-native `SuperCtor` plans (`ip -> &'static SuperCtorPlan`).
    pub(crate) super_ctors: FxHashMap<usize, &'static super::SuperCtorPlan>,
    /// Pure property-append (`AddWay`) `SetProp` sites with no overwrite ways
    /// (`this.x = v` in constructors), eligible for direct GPR `Op::SetPropAdd`.
    pub(crate) add_sets: rustc_hash::FxHashSet<usize>,
    /// True when `func_id` still has poly-shape replan budget remaining so cold
    /// `<stub:mega_prop>` hits may harvest observed `(shape, slot)` pairs.
    pub(crate) harvest_poly: bool,
    /// Permanently immutable, initialized ES module global slots
    /// (`global_idx -> Value bits`) folded to constants in Tier O.
    pub(crate) const_globals: FxHashMap<u32, u64>,
    /// The calls of array methods, each with its method and the function its
    /// callback is, or was when this was planned (`callback_at`).
    pub(crate) callbacks: FxHashMap<usize, (u8, u32)>,
    /// Those of them something may still write (`Vm::foldable_fn_global`):
    /// each read has a guard (`Op::RouteGuard`), and the write that comes
    /// takes every body out of use.
    pub(crate) folded_globals: rustc_hash::FxHashSet<u32>,
    /// Verified `func_id`s for folded `const_globals` holding user functions/closures
    /// (`Value bits -> fid`), allowing zero-instruction `GuardFid` and direct D3 dispatch.
    pub(crate) const_global_fids: FxHashMap<u64, u32>,
    /// Subset of `const_props` function `Value` bits rooted in `Vm::jit_const_strings`
    /// (from non-extensible watched tables), safe for arbitrary `ConstTagged` uses.
    pub(crate) const_rooted_fns: rustc_hash::FxHashSet<u64>,
    /// Folded `const_globals` / `const_props` holding heap values with pure
    /// bit-identity `===` semantics (not `Str`/`Cons`/`BigInt`/`BigIntBig`).
    pub(crate) const_identity_bits: rustc_hash::FxHashSet<u64>,
    /// The property key a constant already is (`Value bits -> key text`): a
    /// symbol's own key, a flat string's text (`Vm::const_key_text`). For
    /// the `const_globals` and the string constants the top-level function
    /// names; a value held here is rooted for the VM's life and its text
    /// never changes.
    pub(crate) const_key_texts: FxHashMap<u64, Box<str>>,
    /// The shapes each `FinalizeObjectKeyed` site of the top-level function
    /// has made, each with the address of a plan kept for the VM's life
    /// (`ip -> [(shape, plan)]`, `Vm::keyed_literal_plans`).
    pub(crate) keyed_lits: FxHashMap<usize, Vec<(u32, u64)>>,
    /// The `const_globals` that are symbols (`Value bits`): the keys a
    /// fused run of appends may name (`Op::AddRun`).
    pub(crate) const_syms: rustc_hash::FxHashSet<u64>,
    /// Referenced callee `func_id`s that are either already compiled as
    /// `D3Kind::CommitTailMut` (`d3_table[fid] & 1 != 0`) or contain a mutating
    /// bytecode op (`SetProp`/`SetIndex`/`UpvalSet`), so pure callers invoking
    /// them at commit-tail positions promote to `D3Kind::CommitTailMut`.
    pub(crate) mut_callees: rustc_hash::FxHashSet<u32>,
    /// Class-method callee `fid`s statically proven to return `undefined` on
    /// every path (no `Instr::Return`, not async/generator), for zero-frame
    /// void commit-tail jumps in `d3-mut` callers (Step 39D).
    pub(crate) void_callees: rustc_hash::FxHashSet<u32>,
    /// Top-level 1-arg `Instr::Call` sites whose target passed
    /// `Vm::verify_pure_closure_factory` (`Step 29A`).
    pub(crate) pure_factory_ips: rustc_hash::FxHashSet<usize>,
}

/// The call sites with one or more plain user-function callees: a `CallMethod`
/// site's class method (the class-method lane's plan), else its own data
/// method by shape, a `Call` site's single or polymorphic (up to 4) cross-call
/// arms, and a `GetProp` site's class getter.
pub(crate) fn plan_sites(
    proto: &FuncProto,
    func_id: u32,
    cross_plan: &CrossCallPlan,
    class_read: &ClassReadPlan,
    getters: &ClassReadPlan,
    poly_getters: &super::ClassPolyPlan,
    poly_methods: &super::ClassPolyPlan,
    class_arms: &FxHashMap<usize, Vec<super::ClassPolyLane>>,
    proto_getters: &super::ProtoPolyPlan,
    proto_methods: &super::ProtoPolyPlan,
) -> FxHashMap<usize, build::Site> {
    let mut sites = FxHashMap::default();
    for (&ip, arms) in class_arms {
        let mut fids = [0u32; build::MAX_POLY_INLINE_ARMS];
        let len = arms.len().min(fids.len());
        for (f, a) in fids.iter_mut().zip(arms) {
            *f = a.fid;
        }
        sites.insert(ip, build::Site::ClassArms { fids, len: len as u8 });
    }
    for (&ip, lane) in poly_getters {
        if sites.contains_key(&ip) {
            continue;
        }
        sites.insert(
            ip,
            build::Site::ClassGetterPoly {
                epoch: lane.epoch,
                fid: lane.fid,
                value: lane.value,
            },
        );
    }
    for (&ip, lane) in getters {
        if sites.contains_key(&ip) {
            continue;
        }
        sites.insert(
            ip,
            build::Site::ClassGetter {
                recv_shape: lane.recv_shape,
                class: lane.class,
                ver: lane.ver,
                epoch: lane.epoch,
                fid: lane.fid,
                value: lane.value,
            },
        );
    }
    for (&ip, lane) in proto_getters {
        if sites.contains_key(&ip) {
            continue;
        }
        sites.insert(
            ip,
            build::Site::ProtoGetterPoly { fid: lane.fid },
        );
    }
    for (&ip, lane) in poly_methods {
        if sites.contains_key(&ip) {
            continue;
        }
        sites.insert(
            ip,
            build::Site::ClassMethodPoly {
                epoch: lane.epoch,
                fid: lane.fid,
                value: lane.value,
            },
        );
    }
    for (&ip, lane) in class_read {
        if sites.contains_key(&ip) {
            continue;
        }
        sites.insert(
            ip,
            build::Site::ClassMethod {
                recv_shape: lane.recv_shape,
                class: lane.class,
                ver: lane.ver,
                epoch: lane.epoch,
                fid: lane.fid,
                value: lane.value,
            },
        );
    }
    for (&ip, lane) in proto_methods {
        if sites.contains_key(&ip) {
            continue;
        }
        sites.insert(
            ip,
            build::Site::ProtoMethodPoly { fid: lane.fid },
        );
    }
    for (&ip, site) in cross_plan {
        if sites.contains_key(&ip) {
            continue;
        }
        if let Some(m) = site.cross3m {
            sites.insert(
                ip,
                build::Site::Method {
                    shape: m.shape,
                    slot: m.slot,
                    fid: m.fid,
                },
            );
        } else if !site.cross3.is_empty() && !site.class_getter && !site.class_method {
            let mut fids = [0u32; build::MAX_POLY_INLINE_ARMS];
            let mut len = 0usize;
            for arm in site.cross3.iter() {
                if !fids[..len].contains(&arm.fid) && len < build::MAX_POLY_INLINE_ARMS {
                    fids[len] = arm.fid;
                    len += 1;
                }
            }
            if len == 1 {
                sites.insert(ip, build::Site::Call { fid: fids[0] });
            } else if len >= 2 {
                sites.insert(
                    ip,
                    build::Site::PolyCall {
                        fids,
                        len: len as u8,
                    },
                );
            }
        }
    }
    if opt_local_closure_sroa_enabled() {
        let local_defs = build::local_callable_defs(proto, func_id);
        if !local_defs.is_empty() {
            for (ip, ins) in proto.code.iter().enumerate() {
                if sites.contains_key(&ip) {
                    continue;
                }
                if let crate::bytecode::Instr::Call { callee, .. } = *ins {
                    if let Some(&fid) = local_defs.get(&callee) {
                        sites.insert(ip, build::Site::Call { fid });
                    }
                }
            }
        }
    }
    sites
}

/// The callees `plan_sites` names, for the VM to supply (`OptCallees`).
pub(crate) fn plan_callee_ids(
    proto: &FuncProto,
    func_id: u32,
    cross_plan: &CrossCallPlan,
    class_read: &ClassReadPlan,
    getters: &ClassReadPlan,
    poly_getters: &super::ClassPolyPlan,
    poly_methods: &super::ClassPolyPlan,
    class_arms: &FxHashMap<usize, Vec<super::ClassPolyLane>>,
    proto_getters: &super::ProtoPolyPlan,
    proto_methods: &super::ProtoPolyPlan,
) -> Vec<u32> {
    let mut ids: Vec<u32> = Vec::new();
    for s in plan_sites(
        proto,
        func_id,
        cross_plan,
        class_read,
        getters,
        poly_getters,
        poly_methods,
        class_arms,
        proto_getters,
        proto_methods,
    )
    .values()
    {
        s.for_each_fid(|fid| ids.push(fid));
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

env_off_switch! {
    /// Call every callback of an array method, as before `inline_callback`.
    #[cfg(not(feature = "safe-sandbox"))]
    fn opt_callback_inline_enabled() = "ZIPP_NO_OPT_CALLBACK_INLINE"
}

#[cfg(feature = "safe-sandbox")]
pub(crate) fn opt_callback_inline_enabled() -> bool {
    false
}

env_off_switch! {
    /// Run in line only a callback made for the call, and only a whole one:
    /// not `list.filter(isElement)`, nor the parts of one that change nothing.
    fn opt_named_callback_enabled() = "ZIPP_NO_OPT_NAMED_CALLBACK"
}

env_off_switch! {
    /// Check a partially inlined receiver and its observed shape in one branch.
    fn opt_truthy_shape_enabled() = "ZIPP_NO_OPT_TRUTHY_SHAPE"
}

env_off_switch! {
    /// Share a guarded field and its length along a pure control-flow edge.
    fn opt_array_length_reuse_enabled() = "ZIPP_NO_OPT_ARRAY_LENGTH_REUSE"
}

env_off_switch! {
    /// Specialize a string addition immediately stored back to its source field.
    #[cfg(not(feature = "safe-sandbox"))]
    fn opt_field_string_append_enabled() = "ZIPP_NO_OPT_FIELD_STRING_APPEND"
}

env_off_switch! {
    /// Share the owner's field storage across a guarded callback lookup.
    fn opt_field_callback_enabled() = "ZIPP_NO_OPT_FIELD_CALLBACK"
}

env_off_switch! {
    /// Reuse the guarded windowed call for a forwarded, known method.
    fn opt_tail_cross_enabled() = "ZIPP_NO_OPT_TAIL_CROSS"
}

env_off_switch! {
    /// Prefer the windowed call on the cold edge of a partial inline.
    fn opt_cold_cross_enabled() = "ZIPP_NO_OPT_COLD_CROSS"
}

env_off_switch! {
    /// Retain only paths leading to an inlined return, including early exits before loops.
    fn opt_inline_returns_enabled() = "ZIPP_NO_OPT_INLINE_RETURNS"
}

env_off_switch! {
    /// Forward void tail calls when all of the leaf's paths require a call.
    fn opt_forward_leaf_enabled() = "ZIPP_NO_OPT_FORWARD_LEAF"
}

env_off_switch! {
    /// Inline small methods assigning a freshly created record to this.
    fn opt_record_store_enabled() = "ZIPP_NO_OPT_RECORD_STORE"
}

env_off_switch! {
    /// Disable partial inlining through the first arm of a state dispatcher.
    fn opt_dispatch_inline_enabled() = "ZIPP_NO_OPT_DISPATCH_INLINE"
}

pub(crate) fn opt_dispatch_site(c: &FuncProto) -> Option<usize> {
    if opt_dispatch_inline_enabled() && opt_partial_inline_enabled() && opt_nested_partial_inline_enabled() {
        build::dispatch_site(c)
    } else {
        None
    }
}

/// Counter methods have one small hot path even if cold arms make the
/// full function larger than the normal callee budget.
pub(crate) fn opt_counter_candidate(c: &FuncProto) -> bool {
    opt_partial_inline_enabled() && opt_counter_inline_enabled() && build::counter_candidate(c)
}

env_off_switch! {
    /// Disable forwarding of guarded receiver updates through a hot path.
    fn opt_counter_inline_enabled() = "ZIPP_NO_OPT_COUNTER_INLINE"
}

env_off_switch! {
    /// Call the guarded leaf directly on a nested partial inline's cold edges.
    fn opt_inline_tail_enabled() = "ZIPP_NO_OPT_INLINE_TAIL"
}

/// Gather the extra call feedback only for a small forwarding method
/// that may itself end in a partial inline.
pub(crate) fn has_partial_tail(callee: &FuncProto) -> bool {
    use crate::bytecode::Instr;
    opt_partial_inline_enabled()
        && opt_nested_partial_inline_enabled()
        && callee.code.iter().enumerate().any(|(ip, i)| {
            matches!(i, Instr::CallMethod { .. } | Instr::CallWithThis { .. })
                && build::void_tail(&callee.code, ip)
        })
}

/// Nested call targets and class-method reads inside a callee (`OptCallee::sites`),
/// excluding recursion (`self_fid` / `top_fid`) and polymorphic sites.
pub(crate) fn plan_nested_sites(
    proto: &FuncProto,
    cross_plan: &CrossCallPlan,
    class_read: &ClassReadPlan,
    const_props: &FxHashMap<usize, (u32, u32, u64)>,
    const_global_fids: &FxHashMap<u64, u32>,
    self_fid: u32,
    top_fid: u32,
) -> (FxHashMap<usize, build::Site>, Vec<u32>) {
    use crate::bytecode::Instr;
    let empty_getters = ClassReadPlan::default();
    let empty_poly = super::ClassPolyPlan::default();
    let empty_proto = super::ProtoPolyPlan::default();
    let mut planned = plan_sites(
        proto,
        self_fid,
        cross_plan,
        class_read,
        &empty_getters,
        &empty_poly,
        &empty_poly,
        &FxHashMap::default(),
        &empty_proto,
        &empty_proto,
    );
    for (&ip, &(_, _, bits)) in const_props {
        if planned.contains_key(&ip) {
            continue;
        }
        if matches!(proto.code.get(ip), Some(Instr::CallMethod { .. })) {
            if let Some(&fid) = const_global_fids.get(&bits) {
                planned.insert(
                    ip,
                    build::Site::Method {
                        shape: crate::shape::DICT,
                        slot: 0,
                        fid,
                    },
                );
            }
        }
    }
    let mut sites = FxHashMap::default();
    let mut sub_fids = Vec::new();
    for (ip, site) in planned {
        let Some(sub_fid) = site.single_fid() else {
            continue;
        };
        if sub_fid == self_fid || sub_fid == top_fid {
            continue;
        }
        // Preserve a resolved method read before argument evaluation, e.g.
        // obj.m(String.fromCodePoint(cp)). It does not enqueue another body.
        if matches!(proto.code.get(ip), Some(Instr::GetProp { .. }))
            && matches!(site, build::Site::ClassMethod { .. })
        {
            sites.insert(ip, site);
            continue;
        }
        let ok = match (proto.code.get(ip), site) {
            (Some(Instr::Call { .. } | Instr::CallWithThis { .. }), build::Site::Call { .. }) => true,
            (
                Some(Instr::CallMethod { .. }),
                build::Site::Method { .. } | build::Site::ClassMethod { .. },
            ) => true,
            _ => false,
        };
        if ok {
            sites.insert(ip, site);
            if !sub_fids.contains(&sub_fid) {
                sub_fids.push(sub_fid);
            }
        }
    }
    (sites, sub_fids)
}

env_off_switch! {
    /// `ZIPP_NO_OPT=1`: disable Tier O (functions stay on Tier C).
    #[inline]
    fn opt_enabled() = "ZIPP_NO_OPT"
}

#[cfg(not(feature = "safe-sandbox"))]
env_off_switch! {
    /// `ZIPP_NO_OPT_STACK_LIT_SROA=1`: disable Tier O scalarization of
    /// non-escaping local LIFO arrays of homogeneous fixed-shape object
    /// literals into flat stride-`K` dense arrays (Step 27B).
    fn opt_stack_lit_sroa_enabled() = "ZIPP_NO_OPT_STACK_LIT_SROA"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_LOCAL_CLOSURE_SROA=1`: disable static local-closure call
    /// resolution, direct local-closure upvalue lowering, non-escaping
    /// `MakeCell`/`MakeClosure` scalar replacement, and inlined `UshrI`.
    fn opt_local_closure_sroa_enabled() = "ZIPP_NO_OPT_LOCAL_CLOSURE_SROA"
}

env_off_switch! {
    /// `ZIPP_NO_D3_SELF_TAIL=1`: disable the zero-frame D3 self-tail-call fast
    /// path (`emit_d3_tail_call`) and dynamic-closure windowed `d3_tainted`
    /// pre-check (same-binary A/B).
    fn opt_d3_self_tail_enabled() = "ZIPP_NO_D3_SELF_TAIL"
}

env_off_switch! {
    /// `ZIPP_NO_D3_LIVE_ROUTE_EPOCH=1`: compare `global_route_epoch` in D3
    /// prologues against the baked compile-time `f.route_epoch` immediate
    /// instead of reading the live refreshed epoch from `cross_table[fid]`
    /// (same-binary A/B).
    fn opt_d3_live_route_epoch_enabled() = "ZIPP_NO_D3_LIVE_ROUTE_EPOCH"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_KEYED_HARVEST=1`: disable Tier O cold `<stub:keyed_get_pure>`
    /// shape harvesting into `keyed_get_ic` and the 1024-op poly-harvest ceiling
    /// (same-binary A/B).
    fn opt_keyed_harvest_enabled() = "ZIPP_NO_OPT_KEYED_HARVEST"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_PROP_PUSH_FAST=1`: disable Tier O zero-FFI `<stub:arr_push>`
    /// fast path on `CallLane::Plain` when `callee_v` comes from a `GetProp` with
    /// `Array.prototype.push`'s `arr_slot_ptr` (same-binary A/B).
    fn opt_prop_push_fast_enabled() = "ZIPP_NO_OPT_PROP_PUSH_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_SINGLETON_ARR_PEEL=1`: disable SSA singleton `NewArrayLit`
    /// branch specialization (`if (typeof x === 'string') x = [x]; for (...) arr.includes(x[i])`)
    /// (same-binary A/B).
    fn opt_singleton_arr_peel_enabled() = "ZIPP_NO_OPT_SINGLETON_ARR_PEEL"
}

env_off_switch! {
    /// Disable batched includes probes on a verified membership loop.
    fn opt_arr_intersect_enabled() = "ZIPP_NO_OPT_ARR_INTERSECT"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_UNDO_HEAP=1`: such a rollback takes no property store of
    /// a value that may be an object (same-binary A/B).
    fn opt_d3_undo_heap_enabled() = "ZIPP_NO_OPT_D3_UNDO_HEAP"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_UNDO_STORE=1`: disable D3 reverse-order rollback of up to
    /// 4 `StoreSlot`/`SetPropShape` pre-deopt writes (same-binary A/B).
    fn opt_d3_undo_store_enabled() = "ZIPP_NO_OPT_D3_UNDO_STORE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_PARTIAL_PRUNE_MUT=1`: stop pruning cold non-entry
    /// mutating blocks whose successors can deopt inside
    /// `d3_partial_commit_tail_blocks` (same-binary A/B).
    fn opt_d3_partial_prune_mut_enabled() = "ZIPP_NO_OPT_D3_PARTIAL_PRUNE_MUT"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_SUBSTRING=1`: disable D3 zero-GC admission of
    /// `MethodIntr::Substring` (`String.prototype.slice`/`substring`)
    /// (same-binary A/B).
    fn opt_d3_substring_enabled() = "ZIPP_NO_OPT_D3_SUBSTRING"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_UPVAL_NO_RESHAPE=1`: keep `Op::UpvalSet` in
    /// `Op::may_reshape()` instead of treating closure cell writes like
    /// `Op::CellSet` (same-binary A/B).
    fn opt_upval_no_reshape_enabled() = "ZIPP_NO_OPT_UPVAL_NO_RESHAPE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_PARTIAL_WIDE=1`: keep call-free `d3_partial_pure_blocks`
    /// capped at `<= 20` blocks / `<= 64` values instead of admitting loop-free
    /// switch/state bodies up to `<= 56` blocks / `<= 160` values (same-binary A/B).
    fn opt_d3_partial_wide_enabled() = "ZIPP_NO_OPT_D3_PARTIAL_WIDE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_BUILTIN_CONST_PROP=1`: disable `GuardConstObj` static
    /// constant-prop folding on main-realm `Array`, `Object`, and `Number`
    /// constructors (`Array.isArray`, `Object.keys`, `Number.POSITIVE_INFINITY`,
    /// etc.) (same-binary A/B).
    fn opt_builtin_const_prop_enabled() = "ZIPP_NO_OPT_BUILTIN_CONST_PROP"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_MAKE_CELL=1`: disable D3 admission of `Op::MakeCell`,
    /// local `Op::CellSet`, and `Upvals::Inline` cell `Op::MakeClosure`
    /// (same-binary A/B).
    fn opt_d3_make_cell_enabled() = "ZIPP_NO_OPT_D3_MAKE_CELL"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CLOSURE_INLINE=1`: disable inlining plain `Upvals::Vals`
    /// `MakeClosure`/`MakeArrow` inside inlined closure-factory callees
    /// (same-binary A/B).
    fn opt_closure_inline_enabled() = "ZIPP_NO_OPT_CLOSURE_INLINE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_F64_FS_FUSE=1`: restrict `fuse_get_index_f64` to single-use
    /// sites including `FrameState` uses, disabling unboxed `Rep::F64` fusion on
    /// `a[i] + b[i]` first operands and extra TypedArray kinds (same-binary A/B).
    fn opt_f64_fs_fuse_enabled() = "ZIPP_NO_OPT_F64_FS_FUSE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_PRIM_NO_BARRIER=1`: emit the inline `0x7FFD` heap-tag store
    /// barrier check even when the stored SSA value is statically non-heap
    /// (same-binary A/B).
    fn opt_prim_no_barrier_enabled() = "ZIPP_NO_OPT_PRIM_NO_BARRIER"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_STR_LEN_FAST=1`: disable the string-first tightened
    /// `Op::Length` fast path in Tier O (same-binary A/B).
    fn opt_str_len_fast_enabled() = "ZIPP_NO_OPT_STR_LEN_FAST"
}

env_off_switch! {
    /// `ZIPP_NO_D3_PUSH_POP=1`: disable CommitTailMut D3 admission of
    /// `Array.prototype.push(x)` (1-arg) and `Array.prototype.pop()` (0-arg)
    /// (same-binary A/B).
    fn opt_d3_push_pop_enabled() = "ZIPP_NO_D3_PUSH_POP"
}

env_off_switch! {
    /// `ZIPP_NO_D3_CAPTURED_PUSH=1`: disable CommitTailMut D3 admission of
    /// 1-arg captured `Array.prototype.push(x)` (`CallLane::Plain` with
    /// `CapturedLane::Direct`) (same-binary A/B).
    fn opt_d3_captured_push_enabled() = "ZIPP_NO_D3_CAPTURED_PUSH"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_STR_FROM_CHAR=1`: disable Tier O inline `Op::StringFromChar`
    /// ASCII fast path and `String.fromCodePoint`/`fromCharCode` const-prop
    /// folding (same-binary A/B).
    fn opt_str_from_char_on() = "ZIPP_NO_OPT_STR_FROM_CHAR"
}

#[inline]
pub(crate) fn opt_str_from_char_enabled() -> bool {
    opt_str_from_char_on()
}

env_off_switch! {
    /// `ZIPP_NO_D3_MUT_TAIL=1`: disable D3 string+string `AddT`, partial
    /// `CommitTailMut` D3 bodies, `CommitTailMut` D3 call chaining, and
    /// non-tainting switch-arm D3 method misses (same-binary A/B).
    fn opt_d3_mut_tail_on() = "ZIPP_NO_D3_MUT_TAIL"
}

#[inline]
pub(crate) fn opt_d3_mut_tail_enabled() -> bool {
    opt_d3_mut_tail_on()
}

env_off_switch! {
    /// `ZIPP_NO_D3_LAZY_DEPTH=1`: keep `JIT_CALL_DEPTH` check/inc/dec in D3
    /// prologues/epilogues instead of moving it to nested `call r11` sites
    /// (same-binary A/B, Step 45A).
    fn opt_d3_lazy_depth_enabled() = "ZIPP_NO_D3_LAZY_DEPTH"
}

env_off_switch! {
    /// `ZIPP_NO_D3_LEAF_NOTNT=1`: keep `JIT_D3_TAINTED` prologue check and
    /// `d3_callee_off` stack slot on leaf D3 bodies with no JS `CallOut`s
    /// (same-binary A/B, Step 45B).
    fn opt_d3_leaf_no_taint_enabled() = "ZIPP_NO_D3_LEAF_NOTNT"
}

env_off_switch! {
    /// `ZIPP_NO_D3_VAL_UV_DIRECT=1`: keep `upvals_mirror` indirection and
    /// `d3_callee_off` stack store on `Upvals::Vals` D3 prologues/self-tail
    /// loops (same-binary A/B, Step 46A).
    fn opt_d3_val_uv_direct_enabled() = "ZIPP_NO_D3_VAL_UV_DIRECT"
}

env_off_switch! {
    /// `ZIPP_NO_D3_SELF_TAIL_TRIM=1`: jump via the shared tail-loop trampoline
    /// on same-param self-tail calls instead of jumping directly to block 0
    /// (same-binary A/B, Step 46B).
    fn opt_d3_self_tail_trim_enabled() = "ZIPP_NO_D3_SELF_TAIL_TRIM"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_BIGRAM_FAST=1`: skip the zero-FFI 1+1 ASCII bigram
    /// `packed_ascii_slots` probe in `ColdTask::AddTSlow` (same-binary A/B, Step 46K).
    fn opt_bigram_fast_enabled() = "ZIPP_NO_OPT_BIGRAM_FAST"
}

env_off_switch! {
    /// Route every pure string append through the regular concat helper.
    #[cfg(not(feature = "safe-sandbox"))]
    fn opt_packed_append_enabled() = "ZIPP_NO_OPT_PACKED_APPEND"
}

env_off_switch! {
    /// Send non-flat prefixes back through the boxed concat helper.
    #[cfg(not(feature = "safe-sandbox"))]
    fn opt_rope_append_enabled() = "ZIPP_NO_OPT_ROPE_APPEND"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_TA_OUTLINE=1`: keep the `ta_record_check_split` TypedArray
    /// cache lane inline inside `GetIndex` (`Rep::Tagged`/`Rep::I32`) instead of
    /// deferring it to `ColdTask` (same-binary A/B, Step 46J).
    fn opt_ta_outline_enabled() = "ZIPP_NO_OPT_TA_OUTLINE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_TA_HOIST=1`: disable pure-loop preheader TypedArray record
    /// validation/pinning and TA-first inline loads in Tier O / D3 (Step 51A).
    fn opt_ta_hoist_enabled() = "ZIPP_NO_OPT_TA_HOIST"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_USHR_I32=1`: disable `F64ToI32(UshrF)` -> `Bit(Ushr)`,
    /// wrap relaxation on bitwise-only `AddI`/`SubI`/`AddIK`, and identity
    /// bitwise folding in Tier O (Step 51B).
    fn opt_ushr_i32_enabled() = "ZIPP_NO_OPT_USHR_I32"
}

env_off_switch! {
    /// `ZIPP_NO_D3_SELF_CALL_DIRECT=1`: route non-tail recursive dynamic D3
    /// calls through `d3_table[fid]` + indirect `call r11` instead of direct
    /// `call => d3_self_entry` when `fid == self_fid` (same-binary A/B, Step 47C).
    fn opt_d3_self_call_direct_enabled() = "ZIPP_NO_D3_SELF_CALL_DIRECT"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_STRICT_EQ_FID_FIRST=1`: revert `HotMirror::fid`-first checks
    /// in `<stub:strict_eq>`, `emit_strict_eq_h` branch fallthrough elision,
    /// and `Op::StrCase` mirror-base reuse (same-binary A/B, Step 47D).
    fn opt_strict_eq_fid_first_on() = "ZIPP_NO_OPT_STRICT_EQ_FID_FIRST"
}

#[inline]
pub(crate) fn opt_strict_eq_fid_first_enabled() -> bool {
    opt_strict_eq_fid_first_on()
}

env_off_switch! {
    /// `ZIPP_NO_STUB_MICRO_TRIM=1`: disable `<stub:arr_search>` loop-hoisted
    /// `this_mirror` base + `fid`-first checks and `<stub:coll_lookup>` single
    /// `(coll_idx << 2) | op` tag computation (same-binary A/B, Step 47E).
    fn stub_micro_trim_on() = "ZIPP_NO_STUB_MICRO_TRIM"
}

#[inline]
pub(crate) fn stub_micro_trim_enabled() -> bool {
    stub_micro_trim_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_DISP8_LOADS=1`: emit 4-byte `disp32` encodings for Tier-O
    /// `LoadSlot` / `StoreSlot` offsets even when `0..=127` (same-binary A/B, Step 47F).
    fn opt_disp8_loads_enabled() = "ZIPP_NO_OPT_DISP8_LOADS"
}

env_off_switch! {
    /// `ZIPP_NO_STUB_MICRO_OPT=1`: disable `<stub:arr_search>` `atom_loop`
    /// push/reload trimming and index-0 heap identity fast path
    /// (same-binary A/B, Step 45E).
    fn stub_arr_search_atom_opt_on() = "ZIPP_NO_STUB_MICRO_OPT"
}

#[inline]
pub(crate) fn stub_arr_search_atom_opt_enabled() -> bool {
    stub_arr_search_atom_opt_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_HAS_PROP_INLINE=1`: disable Tier O inline shape/class IC
    /// and branch fusion for constant-string `Op::HasProp` (`'k' in obj`)
    /// (same-binary A/B).
    fn opt_has_prop_inline_on() = "ZIPP_NO_OPT_HAS_PROP_INLINE"
}

#[inline]
pub(crate) fn opt_has_prop_inline_enabled() -> bool {
    opt_has_prop_inline_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CAPTURED_COLL_STUB=1`: disable Tier O zero-FFI
    /// `<stub:coll_lookup>` fast path on split `CallLane::Plain`
    /// `Map.get`/`Map.has`/`Set.has` sites (same-binary A/B).
    fn opt_captured_coll_stub_on() = "ZIPP_NO_OPT_CAPTURED_COLL_STUB"
}

#[inline]
pub(crate) fn opt_captured_coll_stub_enabled() -> bool {
    opt_captured_coll_stub_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CALL_COMPUTED_STUB=1`: disable Tier O zero-FFI
    /// `<stub:keyed_get_pure>` + `<stub:cross3_dyn>` fast path for
    /// `Instr::CallMethodComputed` (`obj[key](args...)`) and its `keyed_slot_memo`
    /// seeding (same-binary A/B).
    fn opt_call_computed_stub_on() = "ZIPP_NO_OPT_CALL_COMPUTED_STUB"
}

#[inline]
pub(crate) fn opt_call_computed_stub_enabled() -> bool {
    opt_call_computed_stub_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_BRANCH_FUSE_CONST=1`: disable merging empty single-pred
    /// jump trampolines and sinking fusible branch conditions / D3 tail calls
    /// past trailing `Const*` ops before register allocation (same-binary A/B).
    fn opt_branch_fuse_const_on() = "ZIPP_NO_OPT_BRANCH_FUSE_CONST"
}

#[inline]
pub(crate) fn opt_branch_fuse_const_enabled() -> bool {
    opt_branch_fuse_const_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_STRICT_EQ_NONSTR=1`: disable hoisting loop-invariant
    /// `Op::IsIdentityVal` checks for `Op::StrictEqH` into loop preheaders
    /// (same-binary A/B).
    fn opt_strict_eq_nonstr_on() = "ZIPP_NO_OPT_STRICT_EQ_NONSTR"
}

#[inline]
pub(crate) fn opt_strict_eq_nonstr_enabled() -> bool {
    opt_strict_eq_nonstr_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_MAKE_CLOSURE_REG=1`: disable direct register/memory
    /// initialization of `Upvals::Vals` captures in fast `Op::MakeClosure`
    /// (fall back to `OUT_AREA` stack staging) (same-binary A/B).
    fn opt_d3_make_closure_reg_on() = "ZIPP_NO_OPT_D3_MAKE_CLOSURE_REG"
}

#[inline]
pub(crate) fn opt_d3_make_closure_reg_enabled() -> bool {
    opt_d3_make_closure_reg_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_MATCHALL_COUNT_FUSE=1`: disable Tier-O fusion of
    /// `[...str.matchAll(re)].length` into `RegExpExecMode::CountOnly`
    /// (`jit_str_matchall_count_reg`) (same-binary A/B).
    fn opt_matchall_count_fuse_on() = "ZIPP_NO_OPT_MATCHALL_COUNT_FUSE"
}

#[inline]
pub(crate) fn opt_matchall_count_fuse_enabled() -> bool {
    opt_matchall_count_fuse_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_MATCH_COUNT_FUSE=1`: disable Tier-O fusion of
    /// `(str.match(re) ?? []).length` and `(str.match(re) || []).length`
    /// into `RegExpExecMode::CountOnly` (`jit_str_match_count_reg`) (same-binary A/B).
    #[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
    fn opt_match_count_fuse_on() = "ZIPP_NO_OPT_MATCH_COUNT_FUSE"
}

#[cfg(not(feature = "safe-sandbox"))]
#[inline]
pub(crate) fn opt_match_count_fuse_enabled() -> bool {
    opt_match_count_fuse_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_POLY_FALSE_THREAD=1`: disable fast-way-only edge threading
    /// of consecutive identical `GetPropPoly`/`GetPropShape` + `StrictEqBits`
    /// branch checks in Tier O (same-binary A/B).
    fn opt_poly_false_thread_on() = "ZIPP_NO_OPT_POLY_FALSE_THREAD"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_DV_INTR=1`: disable Tier-O direct `DataView` prototype
    /// getter/setter intrinsic lane (`jit_dv_method_call`; same-binary A/B, Step 49A).
    fn opt_dv_intr_on() = "ZIPP_NO_OPT_DV_INTR"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_DV_LANE=1`: numeric DataView accessors through the helper
    /// (`MethodIntr::DataView`) instead of compiled reads and writes
    /// (`Op::DvGet`, `Op::DvSet`).
    fn opt_dv_lane_on() = "ZIPP_NO_OPT_DV_LANE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_BIGINT=1`: Tier O takes no BigInt literal and builds no
    /// operator for BigInts (`Op::BigBin`, `Op::BigCmp`), which then deopt.
    fn opt_bigint_on() = "ZIPP_NO_OPT_BIGINT"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_TA_LANE=1`: every typed-array access through
    /// `Op::GetIndex` and `Op::SetIndex`, which find the element kind at run
    /// time, instead of `Op::TaGet` and `Op::TaSet`.
    fn opt_ta_lane_on() = "ZIPP_NO_OPT_TA_LANE"
}

/// Not in a build without `Vm::ta_read_cache` slots.
#[inline]
pub(crate) fn opt_ta_lane_enabled() -> bool {
    !cfg!(any(feature = "meter-only", feature = "safe-sandbox")) && opt_ta_lane_on()
}

#[inline]
pub(crate) fn opt_bigint_enabled() -> bool {
    opt_bigint_on()
}

#[inline]
pub(crate) fn opt_dv_lane_enabled() -> bool {
    opt_dv_lane_on()
}

#[inline]
pub(crate) fn opt_dv_intr_enabled() -> bool {
    opt_dv_intr_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_NARROW_I32_PHIS=1`: disable Tier-O narrowing of
    /// `F64` (`I32ToF64`/bitwise-only) and `Tagged` (`Box(I32)`) loop phis to
    /// `Rep::I32` (same-binary A/B, Step 49B).
    fn opt_narrow_i32_phis_on() = "ZIPP_NO_OPT_NARROW_I32_PHIS"
}

#[inline]
pub(crate) fn opt_narrow_i32_phis_enabled() -> bool {
    opt_narrow_i32_phis_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_TA_I32_FS_FUSE=1`: require zero `FrameState` references in
    /// `fuse_get_index_i32` (blocking `TaggedToI32(GetIndex)` whenever its own
    /// or a sibling bitwise guard's frame state retains the temp; same-binary
    /// A/B, Step 49A).
    fn opt_ta_i32_fs_fuse_on() = "ZIPP_NO_OPT_TA_I32_FS_FUSE"
}

#[inline]
pub(crate) fn opt_ta_i32_fs_fuse_enabled() -> bool {
    opt_ta_i32_fs_fuse_on()
}

#[inline]
pub(crate) fn opt_poly_false_thread_enabled() -> bool {
    opt_poly_false_thread_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_IC=1`: Tier O's slow property reads go straight to their
    /// helper, without Tier C's inline cache probe (`CallLane::Prop`).
    fn opt_ic_on() = "ZIPP_NO_OPT_IC"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_TIER_UP=1`: Tier O takes a function at its first compile,
    /// with what eight interpreted calls taught the caches, instead of after
    /// `TIER_UP_ENTRIES` entries of its Tier C body.
    fn tier_up_on() = "ZIPP_NO_OPT_TIER_UP"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_PARTIAL_INLINE=1`: a callee Tier O cannot inline whole is
    /// called, never inlined in part (`build::partial_inline_cold`).
    fn opt_partial_inline_on() = "ZIPP_NO_OPT_PARTIAL_INLINE"
}

/// `opt_partial_inline_on`, for `build`.
#[inline]
pub(crate) fn opt_partial_inline_enabled() -> bool {
    opt_partial_inline_on()
}

env_off_switch! {
    /// Require the global prototype epoch even on clean parentless classes.
    fn opt_local_class_version_enabled() = "ZIPP_NO_OPT_LOCAL_CLASS_VERSION"
}

env_off_switch! {
    /// Keep direct partial inlining but require nested calls to inline whole.
    fn opt_nested_partial_inline_enabled() = "ZIPP_NO_OPT_NESTED_PARTIAL_INLINE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3=1`: disables direct Tier-O-to-Tier-O register calls
    /// (`d3_fast_entry` and caller D3 probes), for same-binary A/B.
    fn opt_d3_on() = "ZIPP_NO_OPT_D3"
}

/// `opt_d3_on`, for `build` and `emit`.
#[inline]
pub(crate) fn opt_d3_enabled() -> bool {
    opt_d3_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_D3_COMPACT_FRAME=1`: always allocate full `VOL_SAVE_AREA`
    /// and `OUT_AREA` on D3 entries that make calls (same-binary A/B).
    fn opt_d3_compact_frame_on() = "ZIPP_NO_OPT_D3_COMPACT_FRAME"
}

/// `opt_d3_compact_frame_on`, for `emit`.
#[inline]
pub(crate) fn opt_d3_compact_frame_enabled() -> bool {
    opt_d3_compact_frame_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CALL_SPREAD_COLD=1`: leave `CallSpread`, `Pow`, and
    /// `DeleteProp` as `Op::BailOnly` in Tier O instead of calling
    /// `jit_call_spread_ic` / `jit_cold_op_ic` (same-binary A/B).
    fn opt_call_spread_cold_on() = "ZIPP_NO_OPT_CALL_SPREAD_COLD"
}

/// `opt_call_spread_cold_on`, for `build`.
#[inline]
pub(crate) fn opt_call_spread_cold_enabled() -> bool {
    opt_call_spread_cold_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_CONST_KEY_NO_TA=1`: keep dead `ta` stack slots on
    /// constant-key shaped `GetIndex`/`SetIndex` ops in Tier O (same-binary A/B).
    fn opt_const_key_no_ta_on() = "ZIPP_NO_OPT_CONST_KEY_NO_TA"
}

/// `opt_const_key_no_ta_on`, for `hoist`.
#[inline]
pub(crate) fn opt_const_key_no_ta_enabled() -> bool {
    opt_const_key_no_ta_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_TAGGED_TO_I32_PRIM=1`: deopt `Op::TaggedToI32` on `bool`,
    /// `null`, and `undefined` instead of folding them inline on the cold path
    /// (same-binary A/B, Step 53B).
    fn opt_tagged_to_i32_prim_on() = "ZIPP_NO_OPT_TAGGED_TO_I32_PRIM"
}

#[inline]
pub(crate) fn opt_tagged_to_i32_prim_enabled() -> bool {
    opt_tagged_to_i32_prim_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_PRIV_GVN=1`: disable dominance-based GVN and store-to-load
    /// forwarding for `priv_lanes`-proved private data fields in `dom_gvn`
    /// (same-binary A/B, Step 53C).
    fn opt_priv_gvn_on() = "ZIPP_NO_OPT_PRIV_GVN"
}

#[inline]
pub(crate) fn opt_priv_gvn_enabled() -> bool {
    opt_priv_gvn_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_ITER_GENERIC=1`: keep emitting deopting `Op::IterPure` on
    /// `f.generic(ip)` `GetIterator`/`IterPrime` sites instead of non-deopting
    /// `CallOut` helpers (same-binary A/B, Step 53C).
    fn opt_iter_generic_on() = "ZIPP_NO_OPT_ITER_GENERIC"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_ITER_SITE=1`: Tier O finds by deopting which `for-of`
    /// sites go over iterators of the program's own (`Jit::note_iter_site`).
    fn opt_iter_site_enabled() = "ZIPP_NO_OPT_ITER_SITE"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_ITER_ARRAY=1`: Tier O steps a `for...of` over an Array
    /// through the register window, as it does one over anything else.
    fn opt_iter_array_enabled() = "ZIPP_NO_OPT_ITER_ARRAY"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_NUM_TESTS=1`: Tier O calls `Number.isInteger(x)`,
    /// `isNaN(x)` and their kin.
    fn opt_num_tests_enabled() = "ZIPP_NO_OPT_NUM_TESTS"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_NATIVE_ASK=1`: Tier O makes a whole call of
    /// `o.hasOwnProperty(k)`, `hasOwn.call(o, k)` and `toString.call(x)`.
    fn opt_native_ask_enabled() = "ZIPP_NO_OPT_NATIVE_ASK"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_STR_HAS=1`: Tier O calls `startsWith` and `endsWith` also
    /// for a short literal, and `trim` also where there is nothing to trim.
    fn opt_str_has_enabled() = "ZIPP_NO_OPT_STR_HAS"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_ARRAY_FNS=1`: Tier O pushes to an Array and pops from
    /// one through the shared stubs, as calls that may do anything.
    fn opt_array_fns_enabled() = "ZIPP_NO_OPT_ARRAY_FNS"
}

#[inline]
pub(crate) fn opt_iter_generic_enabled() -> bool {
    opt_iter_generic_on()
}

env_off_switch! {
    /// `ZIPP_NO_OPT_COUNTED_ADD_WRAP=1`: disable dominating `CmpI(Lt/Gt)`
    /// overflow-freedom proofs that relax `Op::AddIK(iv, ±1, false)` to
    /// `wrap = true` in counted loops (same-binary A/B, Step 53E).
    fn opt_counted_add_wrap_on() = "ZIPP_NO_OPT_COUNTED_ADD_WRAP"
}

#[inline]
pub(crate) fn opt_counted_add_wrap_enabled() -> bool {
    opt_counted_add_wrap_on()
}

/// `tier_up_on`, for `Jit::compile`.
pub(crate) fn tier_up_enabled() -> bool {
    tier_up_on()
}

/// Entries of a function's Tier C body before it asks for Tier O.
pub(crate) const TIER_UP_ENTRIES: u32 = 256;

/// Weight of one function entry relative to one loop back-edge in Tier C's
/// `opt_tier_up` countdown (`TIER_UP_ENTRIES * TIER_UP_SCALE = 16,384`):
/// loop-free functions tier up after the exact same 256 entries, while a
/// single-entry hot loop tiers up after ~16K iterations with warm ICs.
pub(crate) const TIER_UP_SCALE: u32 = 64;

/// Runtime override for `TIER_UP_ENTRIES` (`ZIPP_OPT_TIER_UP=N`).
fn tier_up_override() -> Option<u32> {
    use std::sync::OnceLock;
    static N: OnceLock<Option<u32>> = OnceLock::new();
    *N.get_or_init(|| {
        crate::env_var("ZIPP_OPT_TIER_UP")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n >= 1)
    })
}

/// Count distinct Tier C bodies admitted for optimization. Parked counters
/// persist, so the count can only increase during a JIT's lifetime.
pub(super) const MANY_CANDIDATES: usize = 64;

/// Wait longer before optimizing large bodies or collecting feedback at
/// many property sites. Use the site count already computed for Tier C.
pub(crate) fn tier_up_entries_for(code_len: usize, property_sites: usize, candidates: usize) -> u32 {
    tier_up_override().unwrap_or_else(|| default_tier_up_entries(code_len, property_sites, candidates))
}

fn default_tier_up_entries(code_len: usize, property_sites: usize, candidates: usize) -> u32 {
    // Small helpers with few property caches are cheap to optimize even
    // when unrelated modules have already populated the candidate set.
    if code_len <= 64 && property_sites <= 2 {
        TIER_UP_ENTRIES
    } else if code_len > 160 || candidates >= 3 * MANY_CANDIDATES {
        TIER_UP_ENTRIES * 4
    } else if code_len > 64 || candidates >= MANY_CANDIDATES {
        TIER_UP_ENTRIES * 2
    } else {
        TIER_UP_ENTRIES
    }
}

#[test]
fn tier_up_cost_and_candidate_floors() {
    for (count, expected) in [
        (0, [1, 2, 2, 4]),
        (MANY_CANDIDATES - 1, [1, 2, 2, 4]),
        (MANY_CANDIDATES, [2, 2, 2, 4]),
        (3 * MANY_CANDIDATES - 1, [2, 2, 2, 4]),
        (3 * MANY_CANDIDATES, [4; 4]),
    ] {
        let actual = [64, 65, 160, 161].map(|n| default_tier_up_entries(n, 3, count));
        assert_eq!(actual, expected.map(|weight| weight * TIER_UP_ENTRIES));
        for sites in 0..=2 {
            assert_eq!(default_tier_up_entries(64, sites, count), TIER_UP_ENTRIES);
            assert_eq!(default_tier_up_entries(65, sites, count), actual[1]);
        }
    }
}

/// A small inner loop can be hot before the enclosing function has run
/// through its other branches. Compiling the whole body then speculates
/// on cold sites and often pays for a second compilation on the first call.
/// Leave the compiled loop installed and let ordinary entry counts decide.
fn region_can_promote_body(code_len: usize, bounds: (u32, u32)) -> bool {
    let width = (bounds.1 - bounds.0) as usize + 1;
    code_len <= 512 || width * 16 >= code_len
}

#[test]
fn early_promotion_requires_coverage_in_large_functions() {
    assert!(region_can_promote_body(512, (3, 4)));
    assert!(!region_can_promote_body(1024, (16, 78)));
    assert!(region_can_promote_body(1024, (16, 79)));
}

/// Whether Tier O would admit `proto` (`build::admits`): only then does its
/// Tier C body count toward Tier O.
pub(crate) fn admits(proto: &FuncProto, const_strs: &FxHashMap<u32, u64>, math: Option<&MathIntrinsicGuard>) -> bool {
    build::admits(proto, const_strs, math)
}

/// `opt_ic_on`, for the compile that reserves the sites.
pub(crate) fn opt_ic_enabled() -> bool {
    opt_ic_on()
}

/// Whether the property op at `ip` keys its inline cache site by its
/// receiver's identity (Tier C's ways) rather than by its shape (the
/// direct form's shape ways): a receiver a captured or global binding holds
/// is most often one object (a module's Map, a cache) of no shape the ways
/// could key, any other most often one of many objects of a shape (fresh
/// records a call makes). Read off the few ops before it; a guess either
/// way stays exact, the other kind only misses.
pub(crate) fn ic_identity_keyed(code: &[crate::bytecode::Instr], ip: usize) -> bool {
    use crate::bytecode::Instr;
    let obj = match code.get(ip) {
        Some(&Instr::GetProp { obj, .. }) | Some(&Instr::SetProp { obj, .. }) => obj,
        _ => return false,
    };
    for i in code[..ip].iter().rev().take(8) {
        match *i {
            Instr::UpvalGet { dst, .. } | Instr::LoadGlobal { dst, .. } if dst == obj => return true,
            _ if super::fn_int::writes_reg(i) == Some(obj) => return false,
            _ => {}
        }
    }
    false
}

/// Deopts after which a Tier O body is evicted for good.
pub(crate) const DEOPT_LIMIT: u32 = 64;

/// `ZIPP_OPT_DEOPT_EVERY=N`: every Nth guard check deopts (0: off).
pub(crate) fn stress_every() -> u32 {
    use std::sync::OnceLock;
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        crate::env_var("ZIPP_OPT_DEOPT_EVERY")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    })
}

/// `ZIPP_OPT_IR=<fid>[,<fid>...]` or `all`: whether to print this body's IR.
fn ir_wanted(func_id: u32) -> bool {
    let Some(want) = crate::env_var_os("ZIPP_OPT_IR") else {
        return false;
    };
    let want = want.to_string_lossy();
    want == "all" || want.split(',').any(|w| w.trim().parse::<u32>() == Ok(func_id))
}

/// The body as text on stderr: each block's predecessors, values (number,
/// representation, op, the position its frame state resumes at) and
/// terminator. A diagnostic, read by people: `ZIPP_OPT_IR`.
fn print_ir(f: &build::Func, stage: &str) {
    use build::Term;
    eprintln!("[opt-ir] fn{} {stage}: {} blocks, {} values", f.func_id, f.blocks.len(), f.insts.len());
    #[cfg(not(feature = "safe-sandbox"))]
    if !f.split_summary.is_empty() {
        eprintln!("  split summaries {:?}, materialize {:?}", f.split_summary, f.split_materialize);
    }
    for (b, block) in f.blocks.iter().enumerate() {
        eprintln!("  b{b}: preds {:?}", block.preds);
        for &v in &block.insts {
            let inst = &f.insts[v as usize];
            let state = match inst.fs {
                Some(s) => format!("  @ip{}", f.states[s as usize].ip),
                None => String::new(),
            };
            eprintln!("    v{v}: {:?} = {:?}{state}", inst.rep, inst.op);
        }
        match block.term {
            Term::Jump(to) => eprintln!("    jump b{to}"),
            Term::Branch { cond, t, f } => eprintln!("    branch v{cond} ? b{t} : b{f}"),
            Term::Switch { val, min_val, ref targets, default } => {
                eprintln!("    switch v{val} from {min_val}: {targets:?} else b{default}")
            }
            Term::Return(v) => eprintln!("    return v{v}"),
            Term::Exit => eprintln!("    exit"),
        }
    }
}

/// `ZIPP_OPT_ONLY=3,7`: only these functions take Tier O (a diagnostic,
/// to weigh one body at a time).
fn only_fns() -> Option<&'static [u32]> {
    use std::sync::OnceLock;
    static ONLY: OnceLock<Option<Vec<u32>>> = OnceLock::new();
    ONLY.get_or_init(|| {
        let s = crate::env_var("ZIPP_OPT_ONLY").ok()?;
        Some(s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
    })
    .as_deref()
}

/// The stress countdown the emitted guards decrement (`stress_every`).
pub(crate) static STRESS_COUNTDOWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);


/// What a function's Tier O bodies learned by deopting.
#[derive(Default)]
pub(crate) struct OptFeedback {
    /// Deopts of the current body.
    deopts: u32,
    /// Its deopt sites (`FrameState::why`).
    sites: rustc_hash::FxHashSet<u32>,
    /// The sites the next body builds without the speculation that failed:
    /// a property read with its slow path, `+` as the whole operator, `===`
    /// with the string compare, a call not inlined, parameters left boxed.
    pub(crate) generic: rustc_hash::FxHashSet<u32>,
    /// Bodies evicted so far.
    rounds: u32,
    /// Those of them that only met other kinds of arrays, which `rounds`
    /// leaves out.
    kind_rounds: u32,
    /// Those that only met other layouts of objects with private names.
    priv_rounds: u32,
    /// Those evicted at once for a loop they left (`Jit::opt_deopt_costly`),
    /// which `rounds` leaves out: each learned a site.
    early: u32,
}

/// Bodies a function may have evicted for loops they left, before it takes
/// `DEOPT_LIMIT` deopts again.
const MAX_EARLY: u32 = 8;

/// Bodies a function may have evicted (each recompiled with what the last
/// one learned) before it takes Tier C for good.
const MAX_ROUNDS: u32 = 4;

/// Bodies a function, or a loop, may have evicted for the arrays they met
/// before its element accesses take every kind.
const MAX_KIND_ROUNDS: u32 = 3;

/// Bodies a function, or a loop, may have evicted for the layouts its
/// private-name accesses met before those take the helpers: a site learns at
/// most eight, each good for the function's other sites.
const MAX_PRIV_ROUNDS: u32 = 10;

/// Slow property reads at one site before its function asks for a replan
/// (`Jit::opt_slow_read_due`), and the replans a function may have.
const SLOW_READS_REPLAN: u32 = 1024;
const MAX_REPLANS: u8 = 2;

/// `finally` routings a function's Tier O bodies may leave for before it
/// takes Tier C (`Jit::note_opt_route_exit`).
const ROUTE_EXITS_LIMIT: u32 = 64;

/// The cycles between two `return`s through a `finally`, on average, from
/// which they cost too little (a few hundred cycles each) to give the body up:
/// it does its real work between them. An exit for a jump leaves the rest of
/// the call to the interpreter, whatever came before it.
const ROUTE_RETURN_CYCLES: u64 = 20_000;

/// What a compile knows of the running VM besides the function's plans
/// (`CompilePlans`). With those it is all a compile reads, so it may be made
/// on another thread (`worker`).
pub(crate) struct Env {
    pub(crate) proto: *const FuncProto,
    /// The loop to make instead of the function (`osr`).
    pub(crate) osr: Option<OsrEntry>,
    pub(crate) func_id: u32,
    /// The intrinsic `Math` and its methods.
    pub(crate) math: Option<MathIntrinsicGuard>,
    /// The nursery barrier may test generation bytes.
    pub(crate) gen_lane: bool,
    /// The body's number (`Func::body_gen`).
    pub(crate) body_gen: u32,
    /// The inline cache sites reserved for the body (`Func::ic_sites`).
    pub(crate) ic_base: Option<u32>,
    /// The sites earlier bodies deopted at (`OptFeedback::generic`).
    pub(crate) generic: Option<rustc_hash::FxHashSet<u32>>,
    /// `Jit::ta_site_kinds` of the function.
    pub(crate) ta_kinds: Vec<u8>,
    /// The parameters (bit r: register r) that hold an int32 at the entry
    /// this compile is made for.
    pub(crate) param_ints: u64,
    /// The helpers Tier C's emitted cross-call lanes call.
    pub(crate) heap: super::HeapHelpers,
    /// Tier C per-IP arithmetic type feedback (`ARITH_FB_DOUBLE` / `ARITH_FB_OTHER`).
    pub(crate) arith_fb: Option<Vec<u8>>,
    /// VM-wide shared JIT helper stub addresses.
    pub(crate) shared_stubs: super::proto_mem::SharedStubAddrs,
    /// Validated `Vm::global_route_epoch` at compile time, guarded by D3 entries
    /// that read direct globals.
    pub(crate) route_epoch: u32,
    /// Functions already compiled to Tier O and proven non-D3 (`d3_entry == 0`).
    pub(crate) opt_non_d3: rustc_hash::FxHashSet<u32>,
    /// Iterations call the function as an iterator's `next`
    /// (`Jit::note_iter_next`).
    pub(crate) iter_next: bool,
}

/// A compile for the helper thread.
pub(crate) struct Job {
    env: Env,
    /// `native_call_cap` of the VM's thread.
    call_cap: u32,
    plans: Box<super::CompilePlans<'static>>,
}

// SAFETY: a job owns its tables. Its addresses are of bytecode, plans and
// helper code that live as long as the VM, are never written once made, and
// are read only as such (the VM waits for the worker before it drops any:
// `worker::Guard`); heap values in it are numbers here, never followed.
unsafe impl Send for Job {}

impl Job {
    pub(crate) fn new(env: Env, plans: Box<super::CompilePlans<'_>>) -> Job {
        Job {
            env,
            call_cap: crate::vm::native_call_cap(),
            plans: outlive_vm(plans),
        }
    }

    fn run(&self) -> Option<Made> {
        crate::vm::set_native_call_cap(self.call_cap);
        make(&self.env, &self.plans)
    }
}

/// `plans` for a job.
fn outlive_vm(plans: Box<super::CompilePlans<'_>>) -> Box<super::CompilePlans<'static>> {
    // SAFETY: only the lifetime of the bytecode the plans borrow, which
    // `worker::Guard` keeps the thread within.
    unsafe {
        std::mem::transmute::<Box<super::CompilePlans<'_>>, Box<super::CompilePlans<'static>>>(plans)
    }
}

/// `make`'s result: the code, the ips of the reads it was built knowing
/// nothing of their receivers, the functions inlined into it, and whether it
/// reads globals directly.
pub(crate) struct Made {
    pub(crate) code: emit::Assembled,
    pub(crate) plain: rustc_hash::FxHashSet<u32>,
    pub(crate) inlined_callees: Vec<u32>,
    pub(crate) has_globals: bool,
    /// `Func::osr_handlers`.
    pub(crate) osr_handlers: Vec<(u64, bool)>,
    /// For a function iterations call as `next`: the code whose direct entry
    /// serves them (`hoist::iter_results`).
    pub(crate) iter_code: Option<emit::Assembled>,
    /// `Env::iter_next`.
    pub(crate) iter_next: bool,
}

/// Tier O's code for `env.proto`, or `None` when the tier does not admit it.
/// Reads its arguments and nothing else of the VM.
#[cold]
pub(crate) fn make(env: &Env, plans: &super::CompilePlans) -> Option<Made> {
    // SAFETY: a function's bytecode outlives the VM.
    let proto = unsafe { &*env.proto };
    let func_id = env.func_id;
    let super::CompilePlans { prop_shape, cross_plan, class_read, opt_callees: callees, .. } = plans;
    let generic = env.generic.as_ref();
    if stress_every() != 0 && STRESS_COUNTDOWN.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        STRESS_COUNTDOWN.store(stress_every(), std::sync::atomic::Ordering::Relaxed);
    }
    let mut sites = plan_sites(
        proto,
        func_id,
        cross_plan,
        class_read,
        &callees.getters,
        &callees.poly_getters,
        &callees.poly_methods,
        &callees.class_arms,
        &callees.proto_getters,
        &callees.proto_methods,
    );
    for (&ip, &(_, _, bits)) in &callees.const_props {
        let Some(&fid) = callees.const_global_fids.get(&bits) else {
            continue;
        };
        if fid == func_id {
            continue;
        }
        match proto.code.get(ip) {
            Some(crate::bytecode::Instr::CallMethod { .. }) if !sites.contains_key(&ip) => {
                sites.insert(
                    ip,
                    build::Site::Method {
                        shape: crate::shape::DICT,
                        slot: 0,
                        fid,
                    },
                );
            }
            Some(&crate::bytecode::Instr::GetProp { dst, .. }) => {
                let lim = (ip + 8).min(proto.code.len().saturating_sub(1));
                for j in (ip + 1)..=lim {
                    if let crate::bytecode::Instr::CallWithThis { callee, .. } = proto.code[j] {
                        if callee == dst && !sites.contains_key(&j) {
                            sites.insert(j, build::Site::Call { fid });
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    let new_lanes: FxHashMap<usize, &'static super::NewLanePlan> =
        cross_plan.iter().filter_map(|(&ip, s)| s.new_lane.map(|l| (ip, l))).collect();
    let inputs = build::Inputs {
        osr: env.osr.as_ref(),
        new_lanes: &new_lanes,
        class_values: &callees.class_values,
        super_parents: &callees.super_parents,
        supers: &callees.supers,
        poly: &callees.poly,
        poly_getters: &callees.poly_getters,
        poly_methods: &callees.poly_methods,
        class_arms: &callees.class_arms,
        proto_getters: &callees.proto_getters,
        proto_methods: &callees.proto_methods,
        proto_data: &callees.proto_data,
        const_props: &callees.const_props,
        keyed_get: &callees.keyed_get,
        keyed_set: &callees.keyed_set,
        has_prop: &callees.has_prop,
        new_empty_colls: &callees.new_empty_colls,
        statics: &callees.statics,
        news: &callees.news,
        super_ctors: &callees.super_ctors,
        add_sets: &callees.add_sets,
        harvest_poly: callees.harvest_poly,
        enum_switches: &plans.enum_switches,
        slow_global_loads: &plans.slow_global_loads,
        prop_shape,
        sites: &sites,
        callees: &callees.bodies,
        const_strs: &plans.const_strs,
        math: env.math,
        generic,
        arith_fb: env.arith_fb.as_deref(),
        ta_kinds: &env.ta_kinds,
        param_ints: env.param_ints,
        plain_closures: &plans.callable_make.plain_closures,
        plain_makefunc: &plans.callable_make.plain_makefunc,
        heap: &env.heap,
        atoms: &plans.atoms,
        lit_shapes: &plans.lit_shapes,
        cross_plan,
        class_read,
        opt_non_d3: &env.opt_non_d3,
        const_globals: &callees.const_globals,
        callbacks: &callees.callbacks,
        folded_globals: &callees.folded_globals,
        const_global_fids: &callees.const_global_fids,
        const_rooted_fns: &callees.const_rooted_fns,
        const_identity_bits: &callees.const_identity_bits,
        const_key_texts: &callees.const_key_texts,
        keyed_lits: &callees.keyed_lits,
        const_syms: &callees.const_syms,
    };
    let compile = |iter_result: bool| -> Option<(build::Func, alloc::Alloc, emit::Assembled)> {
        let mut func = build::build(proto, func_id, &inputs)?;
        if iter_result && !hoist::iter_results(&mut func) {
            return None;
        }
        func.class_read = class_read.iter().map(|(&ip, &l)| (ip as u32, l)).collect();
        if opt_local_class_version_enabled() {
            func.local_class_versions.clone_from(&callees.local_class_versions);
        }
        func.heap = Some(env.heap);
        let pure_factory_ips = &callees.pure_factory_ips;
        hoist::optimize_regexp_exec(&mut func, proto, generic);
        hoist::lower_array_fns(&mut func, true);
        let show_ir = ir_wanted(func_id);
        if show_ir {
            print_ir(&func, "built");
        }
        hoist::optimize(&mut func, generic);
        if crate::vm::opt_range_fold_enabled() {
            hoist::fold_int_ranges(&mut func);
        }
        if crate::vm::opt_bitmask_fold_enabled() {
            hoist::fold_int_bitmasks(&mut func);
        }
        // Folding turns chains of equality tests into the short diamond
        // that the guarded load scheduler can prove safe to cross.
        hoist::schedule_join_loads(&mut func);
        #[cfg(not(feature = "safe-sandbox"))]
        if opt_match_count_fuse_enabled() {
            hoist::fuse_match_count(&mut func, generic);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if crate::vm::opt_split_direct_enabled() {
            for (ip, ins) in proto.code.iter().enumerate() {
                let is_split = match *ins {
                    crate::bytecode::Instr::CallWithThis {
                        callee, argc, name, ..
                    } if argc == 1 || argc == 2 => {
                        let resolved = if name != crate::bytecode::NO_NAME {
                            Some(name)
                        } else {
                            proto.code[..ip].iter().rev().find_map(|prev| match *prev {
                                crate::bytecode::Instr::GetProp { dst, name, .. } if dst == callee => {
                                    Some(name)
                                }
                                _ => None,
                            })
                        };
                        resolved
                            .and_then(|n| proto.string_constants.get(n as usize))
                            .is_some_and(|k| k == "split")
                    }
                    crate::bytecode::Instr::CallMethod { name, argc, .. } if argc == 1 || argc == 2 => {
                        proto
                            .string_constants
                            .get(name as usize)
                            .is_some_and(|k| k == "split")
                    }
                    _ => false,
                };
                if is_split {
                    func.split_sites.insert(ip as u32);
                }
            }
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if crate::vm::opt_rx_lit_elide_enabled() {
            hoist::elide_regexp_literals(&mut func, proto, generic);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if opt_stack_lit_sroa_enabled() {
            hoist::scalarize_stack_lits(&mut func);
        }
        hoist::lower_array_fns(&mut func, false);
        #[cfg(not(feature = "safe-sandbox"))]
        if crate::vm::opt_pure_factory_memo_enabled() && !pure_factory_ips.is_empty() {
            hoist::rewrite_pure_factory_calls(&mut func, pure_factory_ips);
        }
        if show_ir {
            print_ir(&func, "optimised");
        }
        func.gen_lane = env.gen_lane;
        func.body_gen = env.body_gen;
        func.route_epoch = env.route_epoch;
        func.d3_mut_callees = callees.mut_callees.clone();
        func.d3_void_callees = callees.void_callees.clone();
        func.tail_calls = callees.tail_calls.clone();
        func.cross = cross_plan
            .iter()
            .filter(|(_, s)| !s.cross3.is_empty() || s.cross3m.is_some() || s.proto_read.is_some() || s.class_method)
            .map(|(&ip, &s)| (ip as u32, s))
            .collect();
        func.captured = proto
            .code
            .iter()
            .enumerate()
            .filter_map(|(ip, i)| match *i {
                crate::bytecode::Instr::CallWithThis { callee, argc, .. } => {
                    super::inline::captured_builtin_lane(proto, ip, callee, argc, &env.heap).map(|l| (ip as u32, l))
                }
                _ => None,
            })
            .collect();
        if opt_native_ask_enabled() {
            func.asks = proto
                .code
                .iter()
                .enumerate()
                .filter_map(|(ip, i)| Some((ip as u32, build::Ask::of(proto, i)?)))
                .collect();
        }
        func.captured_callbacks = proto
            .code
            .iter()
            .enumerate()
            .filter_map(|(ip, i)| match *i {
                crate::bytecode::Instr::CallWithThis { argc, name, .. } if name != crate::bytecode::NO_NAME => {
                    let memo = crate::vm::arr_callback_captured_memo(proto.string_constants.get(name as usize)?, argc)?;
                    let bits = *env.heap.arr_callback_bits.get(usize::from(memo).checked_sub(8)?)?;
                    (bits != 0).then_some((ip as u32, (memo, bits)))
                }
                _ => None,
            })
            .collect();
        if let Some(base) = env.ic_base {
            let mut k = base;
            let direct_on = super::direct_ic_miss_enabled();
            for (ip, i) in proto.code.iter().enumerate() {
                match i {
                    crate::bytecode::Instr::GetProp { .. }
                    | crate::bytecode::Instr::SetProp { .. } => {
                        let direct = direct_on && !ic_identity_keyed(&proto.code, ip);
                        func.ic_sites.insert(ip as u32, (k, direct));
                        k += 1;
                    }
                    _ => {}
                }
            }
        }
        let alloc = alloc::allocate(&func, None);
        let code = emit::emit(&func, &alloc, &plans.prop_key_ids, &env.shared_stubs)?;
        Some((func, alloc, code))
    };
    let (func, alloc, code) = compile(false)?;
    // The reads built knowing nothing of their receivers: the ones a replan
    // may build better (`Jit::opt_slow_read_due`).
    let opt_slow_helper = crate::vm::jit_opt_get_prop_slow as *const () as u64;
    let plain: rustc_hash::FxHashSet<u32> = func
        .insts
        .iter()
        .filter_map(|i| match i.op {
            build::Op::CallOut {
                helper,
                ip,
                lane: build::CallLane::Prop { .. },
                ..
            } if helper == opt_slow_helper => Some(ip),
            _ => None,
        })
        .collect();
    if crate::jitlog_enabled() {
        let d3_tag = match code.d3_commits() {
            Some(true) => ", d3-mut".to_string(),
            Some(false) => ", d3".to_string(),
            None => format!(", no-d3({})", emit::d3_reject_reason(&func)),
        };
        eprintln!(
            "[jit] Tier O fn{func_id}{} compiled ({} ops, {} blocks, {} values, {} guards, {} spills, {} inlined{d3_tag})",
            env.osr.as_ref().map_or(String::new(), |o| format!(" loop [{},{}]", o.head, o.end)),
            proto.code.len(),
            func.blocks.len(),
            func.insts.len(),
            func.states.len(),
            alloc.slots,
            func.inlined,
        );
    }
    let iter_code = env
        .iter_next
        .then(|| compile(true))
        .flatten()
        .map(|(f, _, code)| {
            if crate::jitlog_enabled() && code.d3_commits().is_none() {
                eprintln!("[jit] Tier O fn{func_id} makes result objects ({})", emit::d3_reject_reason(&f));
            }
            code
        })
        .filter(|code| code.d3_commits().is_some());
    let has_globals = super::proto_has_direct_globals(&proto.code)
        || func
            .inlined_callees
            .iter()
            .any(|cid| callees.bodies.get(cid).is_some_and(|c| super::proto_has_direct_globals(&c.proto.code)));
    Some(Made {
        code,
        plain,
        inlined_callees: func.inlined_callees,
        has_globals,
        osr_handlers: func.osr_handlers,
        iter_code,
        iter_next: env.iter_next,
    })
}

/// Whether the loop `head..=end` of `func_id` may have a body of its own
/// (`osr`), as far as its function and kind decide. A Python loop has its own
/// tier, and an op Tier O takes none of: asking for one costs the wait.
pub(crate) fn opt_loop_ok(p: &FuncProto, func_id: u32, head: usize, end: usize) -> bool {
    opt_enabled()
        && opt_osr_enabled()
        && only_fns().is_none_or(|only| only.contains(&func_id))
        && build::osr_fn_ok(p)
        && !super::has_py_ops(&p.code[head..=end])
}

/// Entries of a Tier C body between its looks for the Tier O code that will
/// replace it.
const POLL_ENTRIES: u32 = 32;

/// A body taken out of use so that its function's next entry compiles it
/// again, and what taking it out dropped with it. It comes back while the
/// helper thread makes the new one (`Jit::opt_restore`).
pub(crate) struct ParkedBody {
    body: JitFn,
    entry: usize,
    /// Of a JavaScript generator's body (`Jit::gen_entries`).
    gen_entry: usize,
    rec: Option<super::CrossEntryRec>,
    cross: Option<super::CrossEntry>,
    wide_uninit: Option<Box<[u64]>>,
    needs_frame: bool,
    lazy_ff: bool,
    /// Of a Tier O body.
    opt: Option<ParkedOpt>,
}

struct ParkedOpt {
    body_gen: u32,
    inlined_callees: Option<Vec<u32>>,
    d3_entry: u64,
    iter_entry: u64,
    #[cfg(not(feature = "safe-sandbox"))]
    d3_arg_mask: u8,
    non_d3: bool,
}

/// What installing a Tier O body needs besides its code.
pub(crate) struct OptInstall {
    pub(super) proto: *const FuncProto,
    pub(super) body_gen: u32,
    pub(super) slow_global_loads: rustc_hash::FxHashSet<u32>,
    pub(super) route_epoch: u32,
    pub(super) int_body: Option<JitFn>,
}

/// Whether Tier C's code is made there too, the function running interpreted
/// meanwhile.
pub(crate) fn mem_thread_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_thread_enabled() && crate::env_var_os("ZIPP_NO_MEM_THREAD").is_none())
}

/// Whether Tier O's code is made on a helper thread while the Tier C body
/// runs on (`worker`): the default where there is a second processor.
/// `ZIPP_NO_OPT_THREAD=1` makes it on the VM's thread, and so do the switches
/// that log or stress compiles, whose output has to come in a fixed order;
/// `ZIPP_OPT_THREAD=1` uses the helper with those too.
pub(crate) fn opt_thread_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if !cfg!(jit_native) || crate::env_var_os("ZIPP_NO_OPT_THREAD").is_some() {
            return false;
        }
        crate::env_var_os("ZIPP_OPT_THREAD").is_some()
            || (!crate::jitlog_enabled()
                && stress_every() == 0
                && crate::env_var_os("ZIPP_OPT_IR").is_none()
                && std::thread::available_parallelism().is_ok_and(|n| n.get() > 1))
    })
}

impl super::Jit {
    /// Whether `func_id` may take Tier O.
    pub(crate) fn opt_may_compile(&self, func_id: u32) -> bool {
        opt_enabled()
            && self.meter.is_none()
            && !self.opt_blacklist.contains(&func_id)
            && only_fns().is_none_or(|only| only.contains(&func_id))
    }

    /// The `IterPrime` at `ip` of `func_id` read the `next` of an iterator:
    /// what its loop goes over is not an array, a string or another iterable
    /// the engine steps by itself. A site that does so now and again gets the
    /// protocol in Tier O from the first body on, with the `GetIterator`
    /// before it, as `note_opt_deopt` has it done after a body's worth of
    /// deopts, each of which takes a whole loop nest out of compiled code.
    pub(crate) fn note_iter_site(&mut self, func_id: u32, ip: usize) {
        const OFTEN: u8 = 4;
        let key = u64::from(func_id) << 32 | ip as u64;
        let seen = &mut self.iter_sites[ip & 15];
        if seen.0 != key {
            *seen = (key, 0);
        }
        if seen.1 > OFTEN {
            return;
        }
        seen.1 += 1;
        if seen.1 == OFTEN && opt_iter_site_enabled() {
            let generic = &mut self.opt_feedback.entry(func_id).or_default().generic;
            generic.insert(ip as u32);
            if ip > 0 {
                generic.insert(ip as u32 - 1);
            }
        }
    }

    /// A Tier O body of `func_id` deopted, blaming site `why`
    /// (`FrameState::why`): after `DEOPT_LIMIT` deopts the body is evicted
    /// (parked, never freed under itself) and the function compiles again,
    /// building every site that deopted without its speculation; after
    /// `MAX_ROUNDS` bodies it takes Tier C. Under the stress switch every
    /// guard deopts in turn, and nothing is evicted. Whether it was the
    /// function's body, and not a loop's.
    pub(crate) fn note_opt_deopt(&mut self, func_id: u32, why: u32, body_gen: u32) -> bool {
        let every = stress_every();
        if every != 0 {
            STRESS_COUNTDOWN.store(every, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        if !self.opt_body_current(func_id, body_gen) {
            self.note_osr_deopt(why, body_gen);
            return false;
        }
        let fb = self.opt_feedback.entry(func_id).or_default();
        fb.deopts += 1;
        fb.sites.insert(why);
        let limit = if fb.rounds == 0
            && fb.sites.len() == 1
            && crate::vm::opt_fast_mono_deopt_enabled()
        {
            16
        } else {
            DEOPT_LIMIT
        };
        if fb.deopts < limit {
            return true;
        }
        let deopt_count = fb.deopts;
        fb.deopts = 0;
        let sites = std::mem::take(&mut fb.sites);
        // A guess at the parameters, made once: not a body that learned. Nor
        // is one whose arrays changed, which most of its ops do not notice.
        if sites.iter().all(|&s| build::elem_kind_site(s)) {
            fb.kind_rounds += 1;
            if fb.kind_rounds >= MAX_KIND_ROUNDS {
                fb.generic.insert(build::ALL_ELEM_KINDS);
            }
        } else if sites.iter().all(|&s| build::priv_layout_site(s)) {
            fb.priv_rounds += 1;
            if fb.priv_rounds >= MAX_PRIV_ROUNDS {
                fb.generic.insert(build::ALL_PRIV_LAYOUTS);
            }
        } else {
            fb.rounds += u32::from(!sites.iter().all(|&s| s == build::ENTRY_INT_SITE));
        }
        fb.generic.extend(sites.iter().copied());
        // A second body that deopted as often learned too slowly site by
        // site (a comparator's every compare met strings): every site.
        if fb.rounds >= 2 && !sites.iter().all(|&s| build::widens(s)) {
            fb.generic.insert(build::ALL_SITES);
        }
        let round = fb.rounds;
        if round >= MAX_ROUNDS {
            self.opt_blacklist.insert(func_id);
        }
        if crate::jitlog_enabled() && self.compiled.contains_key(&func_id) {
            let mut s: Vec<u32> = sites.into_iter().collect();
            s.sort_unstable();
            eprintln!("[jit] Tier O fn{func_id} EVICTED ({deopt_count} deopts, round {round}, sites {s:?})");
        }
        self.evict_opt(func_id);
        true
    }

    /// The interpreter has run a loop of `func_id` for long after the
    /// function's body deopted, and may do so once a call until the body has
    /// deopted often enough: it is made again now, with what it learned.
    pub(crate) fn opt_deopt_costly(&mut self, func_id: u32) {
        if !self.opt_gen.contains_key(&func_id) {
            return;
        }
        let Some(fb) = self.opt_feedback.get_mut(&func_id) else {
            return;
        };
        if fb.sites.is_empty() || fb.early >= MAX_EARLY {
            return;
        }
        fb.early += 1;
        fb.deopts = 0;
        let sites = std::mem::take(&mut fb.sites);
        if crate::jitlog_enabled() {
            let mut s: Vec<u32> = sites.iter().copied().collect();
            s.sort_unstable();
            eprintln!("[jit] Tier O fn{func_id} EVICTED (long loop interpreted, sites {s:?})");
        }
        fb.generic.extend(sites);
        self.evict_opt(func_id);
    }

    /// Whether `func_id`'s next compile is Tier O's: a function it may take,
    /// once its Tier C body has asked (`opt_tier_up`).
    pub(crate) fn opt_compiles_now(&self, func_id: u32) -> bool {
        self.osr_planning == Some(func_id)
            || (self.opt_may_compile(func_id) && (self.opt_ready.contains(&func_id) || !tier_up_enabled()))
    }

    /// `func_id`'s Tier C countdown expired. Its body is parked
    /// (it may be the one running, which runs on) and the function's next
    /// entry compiles it again, for Tier O this time, from the caches and
    /// callee entries the Tier C body's runs filled.
    ///
    /// While that compile is on the helper thread the Tier C body is back in
    /// use, counting down to its next look for the finished code.
    pub(crate) fn opt_tier_up(&mut self, func_id: u32) {
        if self.opt_pending.contains_key(&func_id) {
            self.opt_poll();
            if self.opt_pending.contains_key(&func_id) {
                self.opt_poll_after(func_id);
                return;
            }
        }
        // Another Tier C body is being made to replace this one: asked for
        // now, Tier O would be forgotten when it is installed. This look may
        // be the only one: a loop that calls nothing but compiled code
        // enters no other place that polls.
        if self.mem_pending.contains_key(&func_id) {
            self.opt_poll_after(func_id);
            self.opt_poll();
            return;
        }
        if let Some(c) = self.opt_counters.get_mut(&func_id) {
            // Clamp high so a still-running Tier C loop back-edge does not
            // re-enter `jit_opt_tier_up` on every subsequent iteration.
            **c = i32::MAX as u32;
        }
        if !self.opt_ready.insert(func_id) {
            return;
        }
        let entry = self.fn_entries.get(func_id as usize).copied().unwrap_or(0);
        let Some(f) = self.take_tier_c_body(func_id) else {
            return;
        };
        if crate::jitlog_enabled() {
            eprintln!("[jit] Tier C fn{func_id} tiers up");
        }
        self.park_body(func_id, f, entry);
        let rearm = self.fn_threshold().saturating_sub(1);
        self.set_count(func_id, rearm);
        self.set_fn_state(func_id, super::FN_COLD);
        self.clear_cross_entry(func_id);
        if self.self_cache.is_some_and(|(id, _)| id == func_id) {
            self.self_cache = None;
        }
    }

    /// Account for an off-frame getter execution (`accessor_fast_get` /
    /// `try_method_inline` / `leaf_getter`) toward Tier O + D3 tier-up when
    /// `func_id` does not yet have a D3 entry. Returns `true` when the caller
    /// should fall through to `jit_accessor_call` once so `setup_call` compiles
    /// `func_id` (Tier C -> Tier O + D3).
    #[inline]
    pub(crate) fn tick_getter_tier_up(&mut self, func_id: u32) -> bool {
        if self.d3_table.get(func_id as usize).copied().unwrap_or(0) != 0 {
            return false;
        }
        if !opt_enabled()
            || !opt_d3_enabled()
            || self.opt_bodies.contains(&func_id)
            || self.opt_non_d3.contains(&func_id)
            || self.opt_blacklist.contains(&func_id)
        {
            return false;
        }
        if self.opt_pending.contains_key(&func_id) {
            self.opt_poll();
            return false;
        }
        if self.opt_ready.contains(&func_id) {
            return true;
        }
        if let Some(c) = self.opt_counters.get_mut(&func_id) {
            let next = (**c).saturating_sub(TIER_UP_SCALE);
            **c = next;
            if next == 0 {
                self.opt_tier_up(func_id);
                return true;
            }
            return false;
        }
        if self.fn_state(func_id) == super::FN_COLD {
            let i = func_id as usize;
            if self.counts.len() <= i {
                self.counts.resize(i + 1, 0);
            }
            let thresh = self.fn_threshold();
            let next = self.counts[i].saturating_add(1);
            if next >= thresh {
                self.counts[i] = thresh.saturating_sub(1);
                return true;
            }
            self.counts[i] = next;
        }
        false
    }

    /// Count clean completions of a cold function's `MEM` OSR loop region.
    /// Returns `true` on the 2nd completion so the caller can promote a hot
    /// low-entry loop function (e.g. HTML tokenizer `parse()`) straight to
    /// Tier O without waiting for `large_fn_threshold` (256) function entries.
    pub(crate) fn note_mem_region_exit_for_opt(
        &mut self,
        func_id: u32,
        bounds: (u32, u32),
        code_len: usize,
    ) -> bool {
        if !region_can_promote_body(code_len, bounds) {
            return false;
        }
        let n = self.opt_osr_runs.entry(func_id).or_insert(0);
        if *n >= 2 {
            return false;
        }
        *n += 1;
        *n == 2
    }

    /// Whether BigInt operators in `func_id` are for Tier O.
    pub(crate) fn opt_takes_bigints(&self, func_id: u32) -> bool {
        opt_bigint_on() && tier_up_on() && self.opt_may_compile(func_id)
    }

    /// `func_id`'s next compile is Tier O's.
    pub(crate) fn opt_want(&mut self, func_id: u32) {
        if !self.mem_pending.contains_key(&func_id) {
            self.opt_ready.insert(func_id);
        }
    }

    /// Arm a cold function whose `MEM` OSR region has warmed its ICs to compile
    /// directly to Tier O on its next entry.
    pub(crate) fn opt_tier_up_osr(&mut self, func_id: u32) {
        // A Tier C body on its way asks for itself.
        if self.mem_pending.contains_key(&func_id) || !self.opt_ready.insert(func_id) {
            return;
        }
        if crate::jitlog_enabled() {
            eprintln!("[jit] OSR MEM fn{func_id} promotes to Tier O");
        }
        let rearm = self.fn_threshold().saturating_sub(1);
        self.set_count(func_id, rearm);
    }

    /// Whether the helper thread should make `func_id`'s Tier O body: it has
    /// a body to run meanwhile, or its caller can do without (`defer`).
    pub(super) fn opt_can_hand_over(&self, func_id: u32, defer: bool) -> bool {
        self.opt_parked.contains_key(&func_id) || (defer && opt_thread_enabled())
    }

    /// Give `job` to the helper thread, and `func_id` its last body back
    /// until the code is ready.
    pub(super) fn opt_hand_over(&mut self, func_id: u32, install: OptInstall, job: Job) {
        self.opt_worker.submit(func_id, install.body_gen, worker::Work::Opt(job));
        self.opt_pending.insert(func_id, install);
        self.opt_restore(func_id);
        self.opt_poll_after(func_id);
    }

    /// Put `body`, just taken out of `compiled`, aside for `opt_restore`,
    /// before `clear_cross_entry` forgets how it is entered. Without the
    /// helper thread nothing runs meanwhile, and it is only kept from being
    /// freed under itself.
    pub(super) fn park_body(&mut self, func_id: u32, body: JitFn, entry: usize) {
        if !opt_thread_enabled() {
            self.retired_fns.push(body);
            return;
        }
        self.retire_parked(func_id);
        let i = func_id as usize;
        let opt = self.opt_gen.get(&func_id).copied().map(|body_gen| ParkedOpt {
            body_gen,
            inlined_callees: self.opt_inlined_callees.remove(&func_id),
            d3_entry: self.d3_table.get(i).copied().unwrap_or(0),
            iter_entry: self.iter_entry(func_id),
            #[cfg(not(feature = "safe-sandbox"))]
            d3_arg_mask: self.d3_arg_mask.get(i).copied().unwrap_or(0b111),
            non_d3: self.opt_non_d3.contains(&func_id),
        });
        let parked = ParkedBody {
            body,
            entry,
            gen_entry: 0,
            rec: self.cross_table.get(i).copied(),
            cross: self.cross_entries.get_mut(i).map(|e| (e.0, e.1, e.2.take(), e.3.take())),
            wide_uninit: self.cross_wide_uninit.get_mut(i).and_then(Option::take),
            needs_frame: self.cross_needs_frame.get(i).copied().unwrap_or(false),
            lazy_ff: self.cross_lazy_ff.get(i).copied().unwrap_or(false),
            opt,
        };
        self.opt_parked.insert(func_id, parked);
    }

    /// The generator entry of the body [`Self::park_body`] has just parked.
    pub(super) fn park_gen_entry(&mut self, func_id: u32, gen_entry: usize) {
        if let Some(p) = self.opt_parked.get_mut(&func_id) {
            p.gen_entry = gen_entry;
        }
    }

    /// Undo `park_body`, if `func_id` has a parked body: `clear_cross_entry`
    /// in reverse.
    pub(super) fn opt_restore(&mut self, func_id: u32) {
        let Some(p) = self.opt_parked.remove(&func_id) else {
            return;
        };
        let i = func_id as usize;
        self.compiled.insert(func_id, p.body);
        self.set_fn_entry(func_id, p.entry);
        if let Some(to) = self.gen_entries.get_mut(i) {
            *to = p.gen_entry;
        }
        self.set_fn_state(func_id, super::FN_COMPILED);
        if let (Some(to), Some(from)) = (self.cross_table.get_mut(i), p.rec) {
            // Only the entry's own recompile changes the generation.
            debug_assert_eq!(to.mask_gen, from.mask_gen);
            *to = from;
        }
        if let (Some(to), Some(from)) = (self.cross_entries.get_mut(i), p.cross) {
            *to = from;
        }
        // The same allocation: `rec.uninit_mask` may be its address.
        if let Some(to) = self.cross_wide_uninit.get_mut(i) {
            *to = p.wide_uninit;
        }
        if let Some(to) = self.cross_needs_frame.get_mut(i) {
            *to = p.needs_frame;
        }
        if let Some(to) = self.cross_lazy_ff.get_mut(i) {
            *to = p.lazy_ff;
        }
        if let Some(o) = p.opt {
            self.opt_bodies.insert(func_id);
            self.opt_gen.insert(func_id, o.body_gen);
            if let Some(inlined) = o.inlined_callees {
                self.opt_inlined_callees.insert(func_id, inlined);
            }
            if o.non_d3 {
                self.opt_non_d3.insert(func_id);
            } else {
                self.opt_non_d3.remove(&func_id);
            }
            if o.d3_entry != 0 {
                self.set_d3_entry(func_id, o.d3_entry);
                #[cfg(not(feature = "safe-sandbox"))]
                self.set_d3_arg_mask(func_id, o.d3_arg_mask);
            }
            self.set_iter_entry(func_id, o.iter_entry);
        }
        self.cross_code_epoch = self.cross_code_epoch.wrapping_add(1);
        self.cross_parked.remove(&func_id);
        if self.cross_entries.get(i).is_some_and(|e| !e.0.is_null()) {
            if let Some(callers) = self.cross_pending.remove(&func_id) {
                for caller in callers {
                    self.evict_for_cross_retry(caller);
                }
            }
        }
    }

    /// `func_id`, which runs on in its last body while Tier C makes the next
    /// one, looks for it soon. Gives the count it had left, for the new body.
    pub(super) fn mem_look_soon(&mut self, func_id: u32) -> Option<u32> {
        let left = self.opt_counters.get(&func_id).map(|c| **c)?;
        self.opt_poll_after(func_id);
        Some(left)
    }

    /// `func_id`'s Tier C body asks again after `POLL_ENTRIES` entries.
    pub(super) fn opt_poll_after(&mut self, func_id: u32) {
        if let Some(c) = self.opt_counters.get_mut(&func_id) {
            **c = POLL_ENTRIES * TIER_UP_SCALE;
        }
    }

    /// Whether `func_id`'s Tier O body is being made on the helper thread.
    pub(crate) fn opt_is_pending(&self, func_id: u32) -> bool {
        self.opt_pending.contains_key(&func_id)
    }

    /// Install the bodies the helper thread has finished.
    #[inline]
    pub(crate) fn opt_poll(&mut self) {
        if self.opt_worker.ready() {
            self.opt_install_made();
        }
    }

    #[cold]
    fn opt_install_made(&mut self) {
        for (func_id, body_gen, code) in self.opt_worker.take() {
            let made = match code {
                worker::Code::Opt(made) => made,
                worker::Code::Mem(code) => {
                    self.mem_install_made(func_id, body_gen, code);
                    continue;
                }
            };
            let Some(made) = self.osr_install(body_gen, made) else {
                continue;
            };
            // A compile given up on meanwhile (`opt_forget`).
            if self.opt_pending.get(&func_id).is_none_or(|p| p.body_gen != body_gen) {
                continue;
            }
            let install = self.opt_pending.remove(&func_id).expect("just looked up");
            let installed = made.is_some_and(|made| self.install_opt(func_id, install, made).is_ok());
            if !installed {
                self.opt_non_d3.insert(func_id);
                // It keeps the body it has, or gets Tier C's at its next entry.
                if !self.compiled.contains_key(&func_id) {
                    self.opt_blacklist.insert(func_id);
                    self.replan_at_entry(func_id);
                } else if self.has_reg_region(func_id) {
                    // Its loops' own code comes first again (`regions_first`).
                    self.opt_blacklist.insert(func_id);
                    self.replace_body(func_id);
                }
            }
            if let Some(c) = self.opt_counters.get_mut(&func_id) {
                **c = i32::MAX as u32;
            }
        }
    }

    /// Called before `func_id` is planned: whether it has a body after all,
    /// from the helper thread. One being made is waited for.
    pub(crate) fn opt_settle(&mut self, func_id: u32) -> bool {
        self.opt_poll();
        if !self.compiled.contains_key(&func_id) {
            let opt = self.opt_pending.get(&func_id).map(|p| p.body_gen);
            if let Some(body_gen) = opt.or(self.mem_pending.get(&func_id).map(|p| p.body_gen)) {
                self.opt_worker.wait(body_gen);
                self.opt_install_made();
            }
        }
        self.compiled.contains_key(&func_id)
    }

    /// Whether `func_id` runs interpreted while its body is made. Its entries
    /// look for finished code (`record_and_should_compile`).
    pub(crate) fn body_coming(&mut self, func_id: u32) -> bool {
        self.opt_poll();
        (self.mem_pending.contains_key(&func_id) || self.opt_pending.contains_key(&func_id))
            && !self.compiled.contains_key(&func_id)
    }

    /// Whether any body is being made on the helper thread, or is finished
    /// and not installed.
    #[inline]
    pub(crate) fn code_pending(&self) -> bool {
        !self.mem_pending.is_empty() || !self.opt_pending.is_empty() || self.osr_pending != 0
    }

    /// Whether a new body of `func_id` is being made, so that what its present
    /// one asks for has been or will be heard.
    pub(super) fn body_pending(&self, func_id: u32) -> bool {
        self.mem_pending.contains_key(&func_id) || self.opt_pending.contains_key(&func_id)
    }

    /// `func_id`, with no body, is planned at its next entry.
    pub(super) fn replan_at_entry(&mut self, func_id: u32) {
        let count = self.fn_threshold_for(func_id).saturating_sub(1);
        self.set_count(func_id, count);
    }

    /// Give up on the Tier O body being made of `func_id`, planned from what
    /// is no longer so; its next entry plans it again. Whether there was one.
    pub(super) fn opt_forget(&mut self, func_id: u32) -> bool {
        let Some(p) = self.opt_pending.remove(&func_id) else {
            return false;
        };
        self.opt_worker.cancel(p.body_gen);
        if self.opt_gen.contains_key(&func_id) {
            self.replace_opt(func_id);
        } else if self.compiled.contains_key(&func_id) {
            self.opt_ready.remove(&func_id);
            self.opt_tier_up(func_id);
        } else {
            self.replan_at_entry(func_id);
        }
        true
    }

    /// A global slot no longer matches what the bodies being made assume of
    /// it: plan them again. An installed body is checked at its next entry
    /// (`Vm::jit_globals_still_routable`), but that answer is kept by function,
    /// and would be taken for a body that came later.
    #[inline]
    pub(crate) fn opt_routes_changed(&mut self) {
        if self.code_pending() {
            self.opt_forget_routes();
        }
    }

    #[cold]
    fn opt_forget_routes(&mut self) {
        let opt: Vec<u32> = self.opt_pending.keys().copied().collect();
        for func_id in opt {
            self.opt_forget(func_id);
        }
        self.osr_forget_pending();
        let mem: Vec<u32> = self.mem_pending.keys().copied().collect();
        for func_id in mem {
            self.mem_forget(func_id);
        }
    }

    /// A global that bodies hold the value of has another: take every Tier O
    /// body out of use. One that is running fails its next `Op::RouteGuard`.
    #[cold]
    pub(crate) fn opt_drop_bodies(&mut self) {
        self.opt_forget_all();
        for func_id in self.opt_bodies.iter().copied().collect::<Vec<u32>>() {
            self.evict_opt(func_id);
        }
    }

    /// Give up on every body being made, and on every Tier C body parked to
    /// come back.
    pub(super) fn opt_forget_all(&mut self) {
        self.osr_forget_all();
        for (func_id, p) in std::mem::take(&mut self.opt_pending) {
            self.opt_worker.cancel(p.body_gen);
            if !self.compiled.contains_key(&func_id) {
                self.replan_at_entry(func_id);
            }
        }
        for (_, p) in std::mem::take(&mut self.opt_parked) {
            self.retired_fns.push(p.body);
        }
        let mem: Vec<u32> = self.mem_pending.keys().copied().collect();
        for func_id in mem {
            self.mem_forget(func_id);
        }
    }

    /// `func_id` is getting another body: forget how the installed one, if
    /// any, is entered. It may be running.
    pub(super) fn retire_body(&mut self, func_id: u32) {
        if let Some(old) = self.compiled.remove(&func_id) {
            self.retired_fns.push(old);
        }
        if self.opt_gen.remove(&func_id).is_some() {
            self.opt_bodies.remove(&func_id);
            self.opt_inlined_callees.remove(&func_id);
            self.set_fn_entry(func_id, 0);
            self.clear_cross_entry(func_id);
        }
    }

    /// `func_id` is getting another body: its parked one is not coming back.
    pub(super) fn retire_parked(&mut self, func_id: u32) {
        if let Some(p) = self.opt_parked.remove(&func_id) {
            self.retired_fns.push(p.body);
        }
    }

    /// Make `made` the body of `func_id`. Gives `install` back when there is
    /// no memory for the code.
    pub(super) fn install_opt(
        &mut self,
        func_id: u32,
        install: OptInstall,
        made: Made,
    ) -> Result<(), OptInstall> {
        let Made { code, plain, inlined_callees, has_globals, iter_code, iter_next, .. } = made;
        let Some((f, d3_entry, d3_arg_mask, d3_switch_tail)) = emit::publish(code) else {
            return Err(install);
        };
        let OptInstall { proto, body_gen, slow_global_loads, route_epoch, int_body } = install;
        // SAFETY: a function's bytecode outlives the VM.
        let proto = unsafe { &*proto };
        #[cfg(feature = "safe-sandbox")]
        let _ = d3_arg_mask;
        self.opt_plain_reads.insert(func_id, plain);
        if slow_global_loads.is_empty() {
            self.slow_global_loads.remove(&func_id);
        } else {
            self.slow_global_loads.insert(func_id, slow_global_loads);
        }
        // The body it replaces may be running.
        self.retire_parked(func_id);
        self.retire_body(func_id);
        let entry = f.entry();
        {
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "tier-o")
            });
        }
        self.compiled.insert(func_id, f);
        self.set_fn_entry(
            func_id,
            if !proto.is_generator && !proto.is_async {
                entry as usize
            } else {
                0
            },
        );
        self.opt_bodies.insert(func_id);
        self.opt_gen.insert(func_id, body_gen);
        self.cross_no_refresh.remove(&func_id);
        self.set_fn_state(func_id, super::FN_COMPILED);
        if let Some(a) = int_body {
            let (at, n) = a.code_span();
            crate::vm::prof::pc::register(at, n, || {
                Self::perf_map_label_at(func_id, proto, "int-body")
            });
            self.int_bodies.insert(func_id, a);
        }
        // A body with handler ops mutates its frame's handler stack
        // unless every bracket is lazy (`lazy_frame_free_opt`): in
        // that case it runs frame-free (`cross_lazy_ff`) and its
        // exit stubs defer handler pushes via `jit_lazy_push`.
        let has_handlers = super::proto_has_handler_ops(proto);
        let lazy_ff = has_handlers && super::proto_mem::lazy_frame_free_opt(proto);
        let needs_frame = has_handlers && !lazy_ff;
        if has_handlers && !super::cross_framed_entry_enabled() {
            self.clear_cross_entry(func_id);
            return Ok(());
        }
        let (mask, wide_mask) = if needs_frame || !super::crosscall2_enabled() {
            (u64::MAX, None)
        } else {
            let small = super::cross_uninit_mask(proto);
            let wide = if small == u64::MAX && super::crosscall_wide_mask_enabled() {
                super::cross_uninit_wide_mask(proto)
            } else {
                None
            };
            (small, wide)
        };
        let tier_o_zero_free = !needs_frame
            && super::crosscall2_enabled()
            && !has_handlers
            && proto.rest_reg.is_none()
            && proto.param_count <= 62;
        if !inlined_callees.is_empty() {
            self.opt_inlined_callees.insert(func_id, inlined_callees);
        }
        // As in Tier C, legacy f.arguments and f.caller walk the
        // live frame stack. Tiering up must not make the body
        // reachable through a frame-free dynamic call or apply.
        if self.needs_live_frame(proto) {
            self.clear_cross_entry(func_id);
            self.opt_non_d3.insert(func_id);
            return Ok(());
        }
        // Nor an arrow that calls super(): its own frame is what
        // tells a second call from the first.
        if proto.lexical_this && super::proto_has_super_ctor(proto) {
            self.clear_cross_entry(func_id);
            self.opt_non_d3.insert(func_id);
            return Ok(());
        }
        self.set_cross_entry(
            func_id,
            proto,
            entry,
            mask,
            wide_mask,
            None,
            None,
            needs_frame,
            lazy_ff,
            route_epoch,
            has_globals,
            tier_o_zero_free,
        );
        if d3_entry != 0
            && !needs_frame
            && self
                .cross_table
                .get(func_id as usize)
                .is_some_and(|r| (r.dyn_flags & super::CROSS_DYN_OK) != 0)
        {
            self.set_d3_entry(func_id, d3_entry);
            #[cfg(not(feature = "safe-sandbox"))]
            self.set_d3_arg_mask(func_id, d3_arg_mask);
            if d3_switch_tail {
                if let Some(rec) = self.cross_table.get_mut(func_id as usize) {
                    rec.dyn_flags |= super::CROSS_DYN_D3_SWITCH;
                }
            }
            self.opt_non_d3.remove(&func_id);
        } else {
            self.opt_non_d3.insert(func_id);
        }
        if !iter_next && self.is_iter_next(func_id) {
            // Noted while this one was made.
            self.replace_opt(func_id);
        } else if let Some(code) = iter_code.filter(|_| {
            !needs_frame
                && self
                    .cross_table
                    .get(func_id as usize)
                    .is_some_and(|r| (r.dyn_flags & super::CROSS_DYN_OK) != 0)
        }) {
            if let Some((f, entry, ..)) = emit::publish(code) {
                let (a, n) = f.code_span();
                crate::vm::prof::pc::register(a, n, || Self::perf_map_label_at(func_id, proto, "tier-o-next"));
                self.set_iter_fn(func_id, f, entry & !1);
            }
        }
        Ok(())
    }

    /// Whether body `body_gen` is `func_id`'s installed Tier O body, not a
    /// parked one an array builtin still runs from the entry it took.
    fn opt_body_current(&self, func_id: u32, body_gen: u32) -> bool {
        self.opt_gen.get(&func_id) == Some(&body_gen)
    }

    pub(crate) fn has_opt_body(&self, func_id: u32) -> bool {
        self.opt_gen.contains_key(&func_id)
    }

    /// The number the next Tier O body of any function takes.
    pub(crate) fn opt_next_gen(&mut self) -> u32 {
        self.opt_gen_next = self.opt_gen_next.wrapping_add(1);
        self.opt_gen_next
    }

    /// Whether this is the first deopt Tier O makes at `(func_id, why)`,
    /// for the log.
    pub(crate) fn opt_first_deopt(&mut self, func_id: u32, why: u32) -> bool {
        self.opt_deopt_logged.insert((func_id, why))
    }

    /// A Tier O body of `func_id` left for the interpreter to route a
    /// `break` or a return through a `finally`, which Tier C does natively:
    /// after `ROUTE_EXITS_LIMIT` such exits the function takes Tier C, unless
    /// they are returns (`leaves`) at least `ROUTE_RETURN_CYCLES` apart.
    pub(crate) fn note_opt_route_exit(&mut self, func_id: u32, body_gen: u32, leaves: bool) {
        if !self.opt_body_current(func_id, body_gen) {
            self.note_osr_route_exit(body_gen);
            return;
        }
        let now = crate::codegen::cycle_stamp();
        let (n, since) = self.opt_route_exits.entry(func_id).or_insert((0, now));
        *n += 1;
        if *n < ROUTE_EXITS_LIMIT {
            return;
        }
        if leaves && now.saturating_sub(*since) >= ROUTE_EXITS_LIMIT as u64 * ROUTE_RETURN_CYCLES {
            (*n, *since) = (0, now);
            return;
        }
        self.opt_blacklist.insert(func_id);
        if crate::jitlog_enabled() && self.opt_bodies.contains(&func_id) {
            eprintln!("[jit] Tier O fn{func_id} EVICTED ({ROUTE_EXITS_LIMIT} finally routings)");
        }
        self.evict_opt(func_id);
    }

    /// Whether the `GetProp` at `(func_id, ip)` of a Tier O body has gone
    /// through its slow helper `SLOW_READS_REPLAN` times since the last ask
    /// (`vm::jit_opt_get_prop_slow`), with a replan still allowed.
    pub(crate) fn opt_slow_read_due(&mut self, func_id: u32, ip: u32) -> bool {
        // One lookup per read; the rest only at the count.
        let n = self.opt_slow_reads.entry((func_id, ip)).or_insert(0);
        *n += 1;
        if *n < SLOW_READS_REPLAN {
            return false;
        }
        *n = 0;
        if self.opt_replans.get(&func_id).copied().unwrap_or(0) >= MAX_REPLANS {
            return false;
        }
        // A read built with its shapes (a poly read's miss) would build alike.
        if !self.opt_plain_reads.get(&func_id).is_some_and(|s| s.contains(&ip)) {
            return false;
        }
        // A site made generic by its deopts reads slowly on purpose.
        !self
            .opt_feedback
            .get(&func_id)
            .is_some_and(|fb| fb.generic.contains(&ip) || fb.generic.contains(&build::ALL_SITES))
    }

    /// Compile `func_id` again from its caches as they are now: the
    /// interpreter's cache knows the shapes of the read at `ip`, which the
    /// body was compiled without (`MAX_REPLANS` per function).
    pub(crate) fn opt_replan(&mut self, func_id: u32, ip: u32) {
        *self.opt_replans.entry(func_id).or_insert(0) += 1;
        if crate::jitlog_enabled() && self.compiled.contains_key(&func_id) {
            eprintln!("[jit] Tier O fn{func_id} EVICTED (replan: read at ip {ip} now has shapes)");
        }
        self.replace_opt(func_id);
    }

    /// Recompile `func_id`'s Tier O body after cold `<stub:mega_prop>` hits
    /// harvested additional `(shape, slot)` ways for top-level or inlined reads.
    pub(crate) fn opt_poly_replan(&mut self, func_id: u32) {
        if crate::jitlog_enabled() && self.compiled.contains_key(&func_id) {
            eprintln!("[jit] Tier O fn{func_id} EVICTED (poly-harvest replan)");
        }
        self.replace_opt(func_id);
    }

    /// Take `func_id`'s Tier O body out of use (it is never freed under
    /// itself) and re-arm its counter so its next call compiles it again.
    pub(super) fn evict_opt(&mut self, func_id: u32) {
        self.take_opt(func_id, false);
    }

    /// As `evict_opt`, for a body that is right but could be better: it runs
    /// on while the new one is made.
    pub(super) fn replace_opt(&mut self, func_id: u32) {
        if !self.opt_pending.contains_key(&func_id) {
            self.take_opt(func_id, true);
        }
    }

    fn take_opt(&mut self, func_id: u32, keep: bool) {
        // A parked body still running may ask after another tier's took over.
        if !self.opt_bodies.contains(&func_id) {
            return;
        }
        let entry = self.fn_entries.get(func_id as usize).copied().unwrap_or(0);
        let Some(f) = self.compiled.remove(&func_id) else {
            return;
        };
        if keep {
            self.park_body(func_id, f, entry);
        } else {
            self.retired_fns.push(f);
            // One being made was planned without what this one taught.
            if let Some(p) = self.opt_pending.remove(&func_id) {
                self.opt_worker.cancel(p.body_gen);
            }
        }
        self.set_fn_entry(func_id, 0);
        self.opt_gen.remove(&func_id);
        self.opt_inlined_callees.remove(&func_id);
        self.opt_non_d3.remove(&func_id);
        let rearm = self.fn_threshold().saturating_sub(1);
        self.set_count(func_id, rearm);
        self.set_fn_state(func_id, super::FN_COLD);
        self.clear_cross_entry(func_id);
        if self.self_cache.is_some_and(|(id, _)| id == func_id) {
            self.self_cache = None;
        }
    }
}
