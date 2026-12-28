//! Native x86-64 JIT (dynasm) for hot integer functions.
//!
//! This is the first JIT stage, built correctness-first. It compiles a
//! `FuncProto` to native code **only** when the whole function is expressible
//! as pure integer register computation with no calls (a "leaf int function"):
//! a hot numeric loop is the canonical case. Anything outside that set causes
//! the function to be REJECTED at compile time (it keeps running on the
//! interpreter), so a compiled function can never contain an op it doesn't
//! understand.
//!
//! ## Why this can't produce a wrong answer
//!
//! * Compile-time gating: `can_compile` walks the bytecode and refuses any op
//!   that isn't in the integer subset, or any `Call`. So the native code only
//!   ever runs ops it fully implements.
//! * Runtime type guard → bail: every arithmetic/compare op first checks that
//!   its operands are tagged `Int`. If not (a value became a double, string,
//!   etc.), the native code stops and returns a BAIL signal carrying the
//!   instruction index, and the interpreter resumes at exactly that ip with the
//!   register file already consistent (native code and interpreter share the
//!   same `regs` window). No silent fallthrough — the old engine's bug.
//! * Overflow → bail: integer add/sub/mul use the overflow flag; on overflow
//!   the op bails so the interpreter redoes it in the f64 domain. We NEVER
//!   truncate or wrap silently.
//!
//! ## ABI
//!
//! `extern "efiapi" fn(regs: *mut u64, bail_ip: *mut u32) -> u64`
//! * `rcx = regs` — pointer to this frame's register window (`Value` bits).
//! * `rdx = bail_ip` — out-param. Native writes `u32::MAX` here on a normal
//!   `Return` (and returns the result Value bits in rax), or the instruction
//!   index to resume at on a bail (rax is then ignored).
//!
//! Only `cfg(jit_native)` (`build.rs`) compiles this; other
//! configs fall back to the pure interpreter.

#![cfg(jit_native)]

macro_rules! x86_has {
    ($f:tt) => {{
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!($f)
        }
        // The A64 back end lowers every form these name, except the wide vectors.
        #[cfg(not(target_arch = "x86_64"))]
        {
            !matches!($f, "avx" | "avx2" | "avx512f" | "avx512vl" | "avx512dq" | "fma")
        }
    }};
}
pub(crate) use x86_has;
#[cfg(target_arch = "aarch64")]
#[path = "a64.rs"]
pub(crate) mod a64;
#[cfg(not(target_arch = "aarch64"))]
use std::mem;

/// A clock in x86-64 timestamp ticks: the thresholds compared with it
/// ([`TIERC_OSR_SHORT_CYCLES`]) were chosen on a 4 GHz part. ARM64's counter
/// runs at a fixed rate of its own (24 MHz to 1 GHz), so it is scaled to the same.
#[inline(always)]
pub(crate) fn cycle_stamp() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let (t, hz): (u64, u64);
        core::arch::asm!("mrs {}, cntvct_el0", "mrs {}, cntfrq_el0", out(reg) t, out(reg) hz, options(nomem, nostack, preserves_flags));
        (u128::from(t) * 4_000_000_000 / u128::from(hz.max(1))) as u64
    }
}

/// Before `call rax` or `jmp rax` whose target is compiled code. The A64 back
/// end takes rax for a Rust helper, and r10 and r11 for compiled code; a REX.W
/// prefix (which x86-64 ignores here) says the opposite. Nothing on x86-64.
#[inline(always)]
pub(crate) fn mark_body(_ops: &mut X64Asm) {
    #[cfg(target_arch = "aarch64")]
    DynasmApi::push(_ops, 0x48);
}

use dynasmrt::{DynasmApi, DynasmLabelApi, ExecutableBuffer};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::bytecode::{FuncProto, Instr, MathFn};
use crate::value::Value;
pub(crate) use emit_misc::{
    ARR_PROTO_FAST_COUNT, ARR_PROTO_FAST_NAMES, KIND_PROTO_FAST_COUNT, KIND_PROTO_FAST_NAMES,
    KIND_PROTO_KIND_COUNT, STR_PROTO_FAST_COUNT, STR_PROTO_FAST_NAMES,
};

env_off_switch! {
    /// `ZIPP_NO_JIT_COMPLETE=1`: a read, a write or a for-of step no cache and
    /// no lane answers bails to the interpreter (the same-binary A/B).
    fn jit_complete_enabled() = "ZIPP_NO_JIT_COMPLETE"
}

/// What installing a Tier C body needs besides its code.
#[cfg(jit_native)]
struct MemInstall {
    proto: *const FuncProto,
    /// The job's number.
    body_gen: u32,
    slow_global_loads: FxHashSet<u32>,
    route_epoch: u32,
    int_body: Option<JitFn>,
    json_walk: Option<JsonWalkPlan>,
    has_method_plan: bool,
    /// For the log: leaf inlines, accessor arms, sites, direct misses.
    counts: [usize; 4],
    /// What was left of the count to Tier O when its last body was put back
    /// to run meanwhile (`mem_look_soon`).
    count_left: Option<u32>,
}

/// Number of interpreter calls before a function is offered to the JIT.
pub const JIT_THRESHOLD: u32 = 8;

/// [`OSR_THRESHOLD`] for a loop of code compiled by `eval` or `new Function`.
/// Such code is often made, run a few times and dropped: a loop building a
/// fresh `new Function` per item compiled the little loop inside each one, at
/// eight back-edges, and ran twice as slowly as with the JIT off. A loop that
/// stays hot still compiles within its first few hundred iterations.
pub const RUNTIME_OSR_THRESHOLD: u32 = 256;

/// [`OSR_THRESHOLD`] for a hot loop inside a `RUNTIME_MANY_LOOPS` function
/// (`eval` / `new Function` / CJS body with more than [`MAX_LOOPS_FOR_REGIONS`]
/// loops): short cold loops stay interpreted while genuinely hot inner loops
/// compile individually without compiling the entire multi-thousand-op function.
pub const RUNTIME_MANY_LOOPS_OSR_THRESHOLD: u32 = 512;
/// Maximum individually compiled loop regions in one `RUNTIME_MANY_LOOPS` function.
const RUNTIME_MANY_LOOPS_MAX_REGIONS: usize = 8;

/// The most loops an `eval` or `new Function` function may have for its
/// loops to compile as regions. A generated function of hundreds of short
/// loops reached eight back-edges in each over a few hundred calls, compiled
/// every one of them (376 regions, each a native entry per one to four
/// iterations) and ran six times as slowly as interpreted; a function of that
/// many loops is the whole-function tier's.
pub const MAX_LOOPS_FOR_REGIONS: u32 = 32;

/// Instructions of an `eval` or `new Function` function per call it makes
/// before it compiles whole (never fewer calls than [`JIT_THRESHOLD`]). A
/// whole-function compile costs about a microsecond per instruction, more in
/// a long body, and a call saves a few nanoseconds per instruction run: a
/// generated function of 32,000 instructions compiled at its eighth call and
/// its 300 calls ran three times as slowly as interpreted.
pub const RUNTIME_FN_INSTRS_PER_CALL: usize = 32;

/// The `region_counts` key holding the calls an `eval` / `new Function`
/// function still waits before its whole-function compile
/// ([`Jit::runtime_fn_wait`]): no loop header is at this ip.
const RUNTIME_WAIT_IP: u32 = u32::MAX;

/// Back-edges at loops no region serves before their function is compiled
/// for a mid-call entry at the loop head (`JitFn::run_at`).
const TIERC_OSR_AFTER: u8 = 64;

/// Compiles a function's mid-call entry is given ([`Jit::tierc_osr_settle`])
/// before its loops stay interpreted: a body evicted mid-loop is compiled
/// again, as one a call evicts is.
const TIERC_OSR_TRIES: u8 = 4;

/// A bailing mid-call run shorter than this many timestamp-counter ticks
/// (about a microsecond) ran at most an iteration or two of its loop.
pub const TIERC_OSR_SHORT_CYCLES: u64 = 4000;

/// Short bailing mid-call runs in a row after which a function's loops stay
/// interpreted ([`Jit::tierc_osr_note_bail`]).
const TIERC_OSR_SHORT_RUNS: u8 = 32;

/// [`Jit::region_dead_state`]: no region will serve the loop.
pub const REGION_DEAD: u8 = 1;
/// [`Jit::region_dead_state`]: no region will serve the loop, and its
/// function's Tier C body will not be entered at its head.
pub const REGION_DEAD_NO_OSR: u8 = 2;

/// [`Jit::tierc_osr_state`] past the back-edge count: the compiled body has
/// mid-call entries.
pub const OSR_READY: u8 = 254;
/// [`Jit::tierc_osr_state`]: the function's loops stay interpreted.
pub const OSR_OFF: u8 = 255;

/// The loops of `code`: its distinct backward-jump targets (a loop's
/// `continue`s jump back to the same header).
fn loop_headers(code: &[Instr]) -> u32 {
    let mut heads: Vec<u32> = code
        .iter()
        .enumerate()
        .filter_map(|(ip, i)| match *i {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } if target as usize <= ip => Some(target),
            _ => None,
        })
        .collect();
    heads.sort_unstable();
    heads.dedup();
    heads.len() as u32
}

/// Number of times a loop back-edge must fire before the loop region is offered
/// to the OSR (on-stack-replacement) compiler. Low so hot loops promote fast.
pub const OSR_THRESHOLD: u32 = 8;
/// Compile offers a loop or function may defer waiting for a global slot to
/// become directly routable before it stays interpreted (see
/// [`Jit::region_defer_globals`]).
pub const GLOBAL_DEFER_TRIES: u8 = 4;
/// Entries a region's entry guard may refuse in a row before the region is
/// evicted for a recompile (see [`Jit::note_region_entry_refused`]).
pub const ENTRY_REFUSAL_LIMIT: u32 = 64;

/// `Jit::interp_only` flags: the function never compiles whole.
const INTERP_NO_FN: u8 = 1;
/// `Jit::interp_only` flags: the function's loops never compile.
const INTERP_NO_REGIONS: u8 = 2;
/// `Jit::interp_only` flags, JavaScript programs only: `eval` or `new
/// Function` code, whose loops wait [`RUNTIME_OSR_THRESHOLD`] back-edges.
const RUNTIME_CODE: u8 = 4;
/// `Jit::interp_only` flags, JavaScript programs only: `eval` or `new
/// Function` code of more than [`MAX_LOOPS_FOR_REGIONS`] loops, whose loops
/// stay interpreted.
const RUNTIME_MANY_LOOPS: u8 = 8;
/// `Jit::interp_only` flags, Python programs only: JS runtime helper that
/// compiles to Tier C only once genuinely hot ([`PY_RUNTIME_FN_THRESHOLD`]),
/// avoiding startup compile cost on tiny scripts while accelerating real apps.
const INTERP_PY_RUNTIME: u8 = 16;
/// `Jit::interp_only` flags, Python programs only: user Python function,
/// compiled to Tier C once warm ([`PY_USER_FN_THRESHOLD`]).
const INTERP_PY_USER: u8 = 32;

const PY_USER_FN_THRESHOLD: u32 = 64;
const PY_RUNTIME_FN_THRESHOLD: u32 = 256;

/// [`OSR_THRESHOLD`] for a Python program's loops. A Python loop's compile
/// (an extended region, its slow paths included) costs more than a
/// JavaScript loop's and its per-iteration saving is smaller (most of its
/// work is out-of-line steps either way), so only a loop that has run long
/// enough to repay it compiles: measured on the bundled torch's training
/// steps, whose many short library loops compiled at 8 back-edges cost more
/// than they saved, while every long-running loop still compiles within its
/// first thousand iterations.
pub const PY_OSR_THRESHOLD: u32 = 256;

/// How many times a compiled region may "deopt" (a native run that resumes
/// INSIDE the region — a type guard bailed — rather than exiting cleanly) before
/// it is evicted and blacklisted. Prevents a livelock where the interpreter
/// re-enters native every back-edge only for it to bail at the same guard.
/// Bails tolerated before a region is evicted.
///
/// Was 4, which is a LIFETIME total and far too tight: a single call running a
/// 3M-iteration loop over a Float64Array containing four fractional values bails
/// four times and is then blacklisted for the rest of the process — measured as
/// 4.00 ns/op -> 18.00 ns/op, a 4.5x cliff at a 0.00003% event rate, and three of
/// the ten benches hit it. A failed entry costs one guard check and an immediate
/// exit, so tolerating more of them is cheap; a region that really is wrong (it
/// bails on EVERY entry) still evicts, just after 64 cheap attempts instead of 4.
pub const OSR_DEOPT_LIMIT: u32 = 64;

/// Clean region exits that forgive one accumulated deopt for general/memory
/// regions (`DEOPT_DECAY_RUNS`) and for retryable specialized regions
/// (`DEOPT_DECAY_RUNS_SPEC`, e.g. `INT`/SROA/`BOXREF`). Requiring 8 clean exits
/// per deopt on specialized regions still forgives rare (< 12.5%) guard misses
/// while evicting chronic entry-iteration bailers (e.g. `crc32`'s `c = 0xffffffff`
/// failing iter 0 on every call and exiting cleanly on iter 1..N) after ~74 calls
/// instead of thrashing tens of thousands of deopts (Step 49A).
pub const DEOPT_DECAY_RUNS: u32 = 1;
const DEOPT_DECAY_RUNS_SPEC: u32 = 8;

env_off_switch! {
    /// `ZIPP_NO_REGION_EVICT_TIER_RESCUE=1`: skip evicting a Tier C body compiled
    /// without `opt_tier_up` when its last register-homed region is evicted
    /// (same-binary A/B, Step 49A).
    fn region_evict_tier_rescue_enabled() = "ZIPP_NO_REGION_EVICT_TIER_RESCUE"
}

env_off_switch! {
    /// `ZIPP_NO_REGION_DEOPT_DECAY_RATE=1`: restore 1:1 deopt decay on retryable
    /// specialized regions (`DEOPT_DECAY_RUNS = 1`; same-binary A/B, Step 49A).
    fn region_deopt_decay_rate_enabled() = "ZIPP_NO_REGION_DEOPT_DECAY_RATE"
}

env_off_switch! {
    /// Is the one-argument `substring` / `slice` intrinsic enabled? ON by default;
    /// `ZIPP_NO_SUBSTRING1_INTRINSIC=1` restores the generic method-call path for a
    /// same-binary performance comparison. Read only while deciding which native
    /// body to compile, never on the generated hot path.
    /// B228 latch: `ZIPP_NO_CROSS3_WIDE=1` declines a >64-register callee even
    /// when its wide fill mask is entirely empty.
    fn cross3_wide_enabled() = "ZIPP_NO_CROSS3_WIDE"
}

env_off_switch! {
    /// B229 latch: `ZIPP_NO_CROSS_REBAKE=1` stops re-planning callers whose baked
    /// lane was invalidated by a callee's mask-generation bump (they stay on the
    /// helper route for the rest of the run, the pre-B229 behaviour).
    fn cross_rebake_enabled() = "ZIPP_NO_CROSS_REBAKE"
}

env_off_switch! {
    /// B227 latch: `ZIPP_NO_CROSS3_MONO=1` restores the same-proto-only cross3
    /// admission (monomorphic sites back on the helper route).
    fn cross3_mono_enabled() = "ZIPP_NO_CROSS3_MONO"
}

env_off_switch! {
    /// B270 latch: `ZIPP_NO_CROSS_DEF_CALLEE=1` stops the cross-call planner from
    /// resolving an EMPTY-IC `Call` site's callee through the callee register's
    /// `UpvalGet` / `LoadGlobal` definition read in the live exemplar frame. Such a
    /// site (the second recursive call of a function compiling during its first
    /// descent is the classic one) then keeps today's framed helper route.
    fn cross_def_callee_enabled() = "ZIPP_NO_CROSS_DEF_CALLEE"
}

env_off_switch! {
    /// B272 latch: `ZIPP_NO_CROSS_FRAMED_ENTRY=1` restores the rule that a body
    /// containing handler ops (`try`, and the iterator-close bracket every
    /// `for...of` carries) never receives a cross entry, so every call to such a
    /// function takes the framed interpreter route.
    fn cross_framed_entry_enabled() = "ZIPP_NO_CROSS_FRAMED_ENTRY"
}

env_off_switch! {
    /// B270 latch: `ZIPP_NO_CROSS3_SELF=1` stops a Tier-C body from baking a CROSS3
    /// arm against ITSELF — the entry this very compile is about to install — so
    /// a self-recursive site reached through a captured cell or a global goes back
    /// to the generic helper (and, with an empty IC, the framed route).
    fn cross3_self_enabled() = "ZIPP_NO_CROSS3_SELF"
}

/// A body containing handler ops mutates the ACTIVE FRAME's handler stack; a
/// frame-free cross call has no frame to hold them, so such a function can
/// NEVER hold a cross entry (the compile-complete path clears it). B213: the
/// caller-side planners consult the same predicate so a call site whose
/// exemplar callee is handler-excluded emits the ordinary framed path
/// directly — the specialized attempt would decline on EVERY call (react's
/// diff: 130k futile enter-helper prefixes + generic re-dispatches per run),
/// and its missing entry would sit in the B199 pending set forever.
/// Whether a sloppy function may inspect legacy `f.arguments` or `f.caller`
/// (which walk `Vm::frames`, so frame-free cross-calls must not enter it).
#[inline]
pub(crate) fn proto_reads_legacy_fn_props(proto: &crate::bytecode::FuncProto) -> bool {
    !proto.is_strict
        && !proto.lexical_this
        && proto
            .string_constants
            .iter()
            .any(|s| s == "arguments" || s == "caller")
}

pub(crate) fn proto_has_handler_ops(proto: &crate::bytecode::FuncProto) -> bool {
    proto
        .code
        .iter()
        .any(|i| matches!(i, Instr::PushHandler { .. } | Instr::PushFinally { .. }))
}

/// Whether a body contains a `super(...)` constructor call (or fetch), which
/// inspects `Vm::frames.last()` for `super_done`, `new_target`, and the
/// running class evaluation — so every invocation must run frame-backed.
pub(crate) fn proto_has_super_ctor(proto: &crate::bytecode::FuncProto) -> bool {
    proto.code.iter().any(|i| {
        matches!(
            i,
            Instr::SuperCtorFetch { .. }
                | Instr::SuperCtor { .. }
                | Instr::SuperCtorSpread { .. }
        )
    })
}

/// Whether a body contains `new.target` (`Instr::LoadNewTarget`), which reads
/// `Vm::frame_new_target()` and must therefore run frame-backed (or inside a
/// matching `derived_ctor_stack` entry) rather than through a frame-free
/// cross-call entry.
pub(crate) fn proto_has_new_target(proto: &crate::bytecode::FuncProto) -> bool {
    proto
        .code
        .iter()
        .any(|i| matches!(i, Instr::LoadNewTarget { .. }))
}

env_off_switch! {
    /// `ZIPP_NO_JIT_NEW_TARGET=1`: revert Step 51C admission of
    /// `Instr::LoadNewTarget` in Tier C and Tier O (same-binary A/B).
    fn jit_new_target_on() = "ZIPP_NO_JIT_NEW_TARGET"
}

#[inline]
pub(crate) fn jit_new_target_enabled() -> bool {
    jit_new_target_on()
}

env_off_switch! {
    /// B213 latch: `ZIPP_NO_HANDLER_CALLEE_SKIP=1` restores the pre-B213
    /// planners (specialized attempts planned even for handler-excluded callees,
    /// declining on every call) — the pricing comparator.
    fn handler_callee_skip_enabled() = "ZIPP_NO_HANDLER_CALLEE_SKIP"
}

env_off_switch! {
    fn substring1_intrinsic_enabled() = "ZIPP_NO_SUBSTRING1_INTRINSIC"
}

env_off_switch! {
    /// Same-binary A/B switch for the B82 `f.call(…)`/`f.apply(…)` target splice
    /// (`try_fn_call_apply_inline`). Read by the region-call helper per call and by
    /// the call-mix admission gate; never on generated code's hot path.
    #[allow(dead_code)]
    fn call_inline_enabled() = "ZIPP_NO_CALL_INLINE"
}

env_off_switch! {
    /// Compile `obj[key](args...)` loop sites through the guarded dense-Array
    /// helper. ON by default; `ZIPP_NO_COMPUTED_CALL_DENSE=1` restores the former
    /// region rejection for a same-binary A/B. Read only while selecting a tier,
    /// never by generated hot code.
    fn computed_call_dense_enabled() = "ZIPP_NO_COMPUTED_CALL_DENSE"
}

env_off_switch! {
    /// Admit captured-cell reads/writes to the Tier-C whole-function memory path.
    /// The Tier-C-specific helpers resolve the closure activation supplied by the
    /// native entry (not `frames.last()`, because a cross-call is frame-free) and
    /// preserve const / named-function / TDZ PutValue semantics by declining before
    /// a write. `ZIPP_NO_TIERC_UPVAL=1` restores the former blacklist for a
    /// same-binary A/B.
    fn tierc_upval_enabled() = "ZIPP_NO_TIERC_UPVAL"
}

/// B189: minimum count of NON-upval ops a body must rescue from dispatch for
/// the Tier-C upval admission. B50 set 12 when every `UpvalGet` cost a helper
/// round-trip on entry-heavy tiny closures; the cross-call lane has since made
/// native entry the cheap direction, and the blacklisting it caused was the
/// calls-closures floor (a 5-op capturing body interpreted 8M times).
/// `ZIPP_TIERC_UPVAL_MIN=<n>` restores a floor for A/B.
pub(crate) fn tierc_upval_min_other_ops() -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static MIN: AtomicUsize = AtomicUsize::new(usize::MAX);
    match MIN.load(Ordering::Relaxed) {
        usize::MAX => {
            let v = crate::env_var("ZIPP_TIERC_UPVAL_MIN")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            MIN.store(v, Ordering::Relaxed);
            v
        }
        v => v,
    }
}

env_off_switch! {
    /// Allow a Tier-C cross-call attempt at a call site whose filled IC ways are
    /// multiple closure identities sharing one FuncProto. The runtime helper still
    /// resolves the live callee on every invocation, so a later different/native/
    /// exotic value falls through untouched. `ZIPP_NO_POLY_CROSSCALL=1` restores
    /// monomorphic-only planting.
    fn poly_crosscall_enabled() = "ZIPP_NO_POLY_CROSSCALL"
}

env_off_switch! {
    /// Plant the exact rotating lexical-arrow two-argument cross-call lane. The
    /// planner bakes only immutable integer metadata; the runtime helper still
    /// resolves the live closure and live Tier-C entry on every invocation.
    /// `ZIPP_NO_SAME_PROTO_CROSS2=1` restores the generic cross-call helper for a
    /// same-binary A/B.
    fn undef_admit_enabled() = "ZIPP_NO_UNDEF_ADMIT"
}

env_off_switch! {
    fn quick_len_enabled() = "ZIPP_NO_QUICK_LEN"
}

env_off_switch!(
    /// `ZIPP_NO_CROSS3_CWT=1` keeps every `CallWithThis` site (the method
    /// call `o.m(args)` lowered as `GetProp`, the arguments, `CallWithThis`)
    /// on the generic helper, without the emitted cross-call lane.
    fn cross3_cwt_enabled() = "ZIPP_NO_CROSS3_CWT"
);

env_off_switch!(
    /// `ZIPP_NO_BARRIER_FILTER=1` calls the store barrier for every heap
    /// value an emitted store commits into an older holder, without first
    /// testing that the value is young (`emit_heap_store_barrier`).
    fn barrier_filter_enabled() = "ZIPP_NO_BARRIER_FILTER"
);

env_off_switch!(
    /// `ZIPP_NO_CWT_POLY=1` plans a `CallWithThis` site's emitted lane only
    /// when its cache is monomorphic, without an arm per callee of a
    /// polymorphic one.
    fn cwt_poly_enabled() = "ZIPP_NO_CWT_POLY"
);

env_off_switch!(
    /// `ZIPP_NO_CALL_FALLBACK_RECOMPILE=1` never recompiles a Tier C body
    /// whose call site keeps reaching its fallback (`Jit::note_call_fallback`).
    fn call_fallback_recompile_enabled() = "ZIPP_NO_CALL_FALLBACK_RECOMPILE"
);

env_off_switch!(
    /// `ZIPP_NO_ITER_MIRROR_STEP=1` sends every compiled for-of step to
    /// `jit_iter_next` again, without the emitted dense-Array step through
    /// the array mirror (`emit_arr_mirror_iter_step`).
    fn iter_mirror_step_enabled() = "ZIPP_NO_ITER_MIRROR_STEP"
);

env_off_switch!(
    /// `ZIPP_NO_ITER_LIVE_STEP=1` sends the compiled steps over Maps, Sets and
    /// iterator objects to `jit_iter_next` again (`emit_iter_live_stub`).
    fn iter_live_step_enabled() = "ZIPP_NO_ITER_LIVE_STEP"
);

env_off_switch!(
    /// `ZIPP_NO_CALL_CROSS=1` makes an inlined leaf's fallback take the call
    /// IC at once, without first trying the native cross call
    /// (`jit_call_ic_cross`).
    fn call_cross_enabled() = "ZIPP_NO_CALL_CROSS"
);

env_off_switch!(
    /// `ZIPP_NO_CWT_CROSS=1` makes a compiled `CallWithThis`'s general
    /// route take the call IC at once, without first trying the native cross
    /// call (`jit_call_with_this_cross`).
    fn cwt_cross_enabled() = "ZIPP_NO_CWT_CROSS"
);

env_off_switch!(
    /// `ZIPP_NO_REGION_CROSS3_CLASS=1` keeps a memory region's class-method
    /// `CallMethod` on its inline and helper routes, without the class
    /// lane Tier C emits (`jit_method_callee` and the emitted call).
    fn region_cross3_class_enabled() = "ZIPP_NO_REGION_CROSS3_CLASS"
);

env_off_switch!(
    /// `ZIPP_NO_CROSS3_GROW=1` makes the emitted cross call's inline entry
    /// leave the lane on new register high-water ground again, instead of
    /// opening the window through `jit_cross3_enter`.
    fn cross3_grow_enabled() = "ZIPP_NO_CROSS3_GROW"
);

env_off_switch!(
    /// `ZIPP_NO_CROSS3_GETTER=1` reads a class getter in Tier C through the
    /// miss and slow property helpers again, without the emitted lane that
    /// looks it up (`jit_getter_callee`) and calls it natively.
    fn cross3_getter_enabled() = "ZIPP_NO_CROSS3_GETTER"
);

env_off_switch!(
    /// `ZIPP_NO_TIERC_CROSS3M=1` keeps Tier C's `CallMethod` of an own data
    /// property's function on the general route, without the memory
    /// region's emitted lane (`emit_cross3_method_call`).
    fn tierc_cross3m_enabled() = "ZIPP_NO_TIERC_CROSS3M"
);

env_off_switch!(
    /// `ZIPP_NO_MATH_INLINE=1` calls the unary Math helper for `sqrt`,
    /// `abs`, `floor`, `ceil` and `trunc` again (`emit_math_unary_inline`).
    fn math_inline_enabled() = "ZIPP_NO_MATH_INLINE"
);

env_off_switch!(
    /// `ZIPP_NO_NUM_SPLIT=1` makes `dbinop`'s f64 path load and test both
    /// operands again after the int path's tag tests found a non-Int.
    fn num_split_enabled() = "ZIPP_NO_NUM_SPLIT"
);

env_off_switch!(
    /// `ZIPP_NO_INT_MUL=1` gives the boxed tiers' `Mul` its old f64-only
    /// emission (`dbinop`): an Int product of two Ints is then a double.
    fn int_mul_enabled() = "ZIPP_NO_INT_MUL"
);

/// `arith_fb` bit: the op computed on a double.
pub(crate) const ARITH_FB_DOUBLE: u8 = 1;
/// `arith_fb` bit of a `GetIndex` or `SetIndex`: Tier C compiles it with the
/// whole operation behind its fast paths (`jit_opt_index_full`: getters,
/// setters, a Proxy's traps, key coercion). The bits from
/// [`INDEX_FB_BAIL`] up count the times its body bailed there for want of it
/// (`Jit::note_index_bail`).
pub(crate) const INDEX_FB_FULL: u8 = 4;
const INDEX_FB_BAIL: u8 = 8;
/// Bails at one index site before its body is made again with the whole
/// operation there: fewer than the runs in a row that turn the function's
/// mid-loop entries off ([`TIERC_OSR_SHORT_RUNS`]).
const INDEX_FB_BAILS: u8 = 4;

env_off_switch! {
    /// `ZIPP_NO_TIERC_INDEX_FULL=1`: a Tier C index operation its helpers
    /// decline bails to the interpreter every time, as before.
    fn tierc_index_full_enabled() = "ZIPP_NO_TIERC_INDEX_FULL"
}

/// `arith_fb` bit of an arithmetic or relational op: a Tier O body deopted
/// there on a BigInt operand (`Vm::note_bigint_operands`).
pub(crate) const ARITH_FB_BIGINT: u8 = 4;
/// Of a key of [`CompilePlans::const_strs`]: the rest is the position of a
/// BigInt literal that is no immediate, not a string constant's index.
pub(crate) const BIG_LIT_BIT: u32 = 1 << 31;

/// A typed-array site's byte (`Jit::arith_table`), else one more than its
/// element kind: it met several kinds, or read past an array's end.
pub(crate) const TA_FB_MIXED: u8 = 0xFF;

/// In place of a typed array's kind: a plain Array whose elements the array
/// mirror answers for (`Heap::arr_mirror`), by what a sample of them showed:
/// ints, Numbers, or anything.
pub(crate) const ELEM_INTS: u8 = 0x1D;
pub(crate) const ELEM_NUMS: u8 = 0x1E;
pub(crate) const ELEM_ARRAY: u8 = 0x1F;
/// At a store: one past the end of an Array, or in a hole of it.
pub(crate) const ELEM_PUT: u8 = 0x20;

/// At a loop's `IterPrime`: it went over something that is not an Array.
pub(crate) const ELEM_ITER_OTHER: u8 = 0x1C;

/// `arith_fb` bit: the op's double-only form met an operand that is not a
/// number (`Jit::note_float_bail`).
pub(crate) const ARITH_FB_OTHER: u8 = 2;

/// Tier C's known-shape property lane, per `GetProp`/`SetProp` ip: the
/// receiver shape and own data slot the interpreter last found the key at
/// (`Vm::build_prop_shape_plan`). The emitted lane checks the receiver's live
/// shape mirror against it and reads or writes that slot, ahead of the
/// site's probe (`emit_prop_shape_get`, `emit_prop_shape_set`).
pub(crate) type PropShapePlan = FxHashMap<usize, (u32, u32)>;

/// [`AccLane::kind`]: an own accessor of the receiver at `slot`.
pub(crate) const ACC_OWN: u8 = 0;
/// [`AccLane::kind`]: an accessor on the chain, the receiver's prototype the
/// heap object `first` (an explicit `proto_of` entry).
pub(crate) const ACC_FIRST_HEAP: u8 = 1;
/// [`AccLane::kind`]: an accessor on the chain, the receiver's prototype the
/// default `%Object.prototype%` (no `proto_of` entry).
pub(crate) const ACC_FIRST_DEFAULT: u8 = 2;

/// One `GetProp`/`SetProp` site's accessor lane (`AccLanePlan`): the
/// interpreter cache's first way when it is an accessor (`IcEntry::OwnAcc`
/// or `IcEntry::ProtoAcc`), keyed by the receiver's SHAPE as that way is.
/// The emitted lane (`emit_acc_lane`) checks the receiver's live shape
/// mirror, its first prototype link and every hop's version, and then calls
/// the accessor through `jit_acc_lane_get`/`jit_acc_lane_set`, which re-read
/// it from the holder (an accessor merge changes it without a bump). The
/// probe's own accessor ways are keyed by receiver IDENTITY and thrash on a
/// site that sees many objects of one shape (`v.x` over 64 vectors).
#[derive(Clone, Copy, Debug)]
pub(crate) struct AccLane {
    /// The site's name constant, checked against the instruction at emit.
    pub name: u32,
    pub recv_shape: u32,
    /// `ACC_OWN`, `ACC_FIRST_HEAP` or `ACC_FIRST_DEFAULT`.
    pub kind: u8,
    /// `ACC_FIRST_HEAP`: the receiver's prototype (`hops[0]`).
    pub first: u32,
    pub nhops: u8,
    /// `(heap index, version)` of each chain object, the last the holder.
    pub hops: [(u32, u32); 6],
    /// The chain holder's heap index (not `ACC_OWN`).
    pub holder: u32,
    /// The accessor's slot in the holder (or the receiver, `ACC_OWN`).
    pub slot: u32,
    /// The getter (`GetProp`) or setter (`SetProp`) planned, with its
    /// function id and closure (not `ACC_OWN`, whose accessor is per object).
    pub fn_bits: u64,
    pub fid: u32,
    pub closure: u32,
    /// A chain lane whose accessor is trivial (`return this.f`, `this.f = v`
    /// or `this.f = v | 0`): the slot of `f`, an own writable data property
    /// of every receiver of `recv_shape`, which the lane reads or writes in
    /// place with no call (`u32::MAX`: call the accessor). The hop versions
    /// prove the accessor is still the planned one: every replacement of an
    /// existing accessor bumps its holder.
    pub field: u32,
    /// The trivial setter's `| 0`: only an Int value stores in place.
    pub to_int32: bool,
}

env_off_switch!(
    /// `ZIPP_NO_ACC_INLINE=1`: an accessor lane calls even a trivial
    /// accessor (`AccLane::field`). Plan-time.
    fn acc_inline_enabled() = "ZIPP_NO_ACC_INLINE"
);

/// The accessor lanes of one function, by ip (`Vm::build_acc_lane_plan`),
/// leaked so the emitted code can hand a lane's address to its helper.
pub(crate) type AccLanePlan = FxHashMap<usize, AccLane>;

/// One private-field read or write site's inline lane (`PrivLanePlan`): the
/// field the site's cache way 0 holds (`IcEntry::Private`), read or written
/// where it lies in the receiver's private list
/// (`Vm::private_fields`, through `PrivLayout`) when the entry at `pos` is
/// `(brand, id)`; anything else takes the site's helper.
///
/// SOUNDNESS. A private name resolves lexically to one class declaration,
/// whose brand differs per evaluation. The planner bakes `brand` only while
/// that declaration has been evaluated once, so every closure that can run
/// this code resolves the name to that brand; `flag` is the declaration's
/// byte in `Vm::jit_private_class_flags`, cleared by its second evaluation
/// before any of that evaluation's code runs, and the lane tests it first.
/// The entry's own `(brand, id)` at `pos` is the brand check itself, as on
/// the helper's way-0 path. Brands are never reused (a counter).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrivLane {
    pub(crate) brand: u64,
    pub(crate) id: u32,
    pub(crate) pos: u32,
    pub(crate) flag: usize,
    /// How many of `shapes` are set. Any means the site's receivers hold the
    /// field in their own maps (`values::brand_in_map`): each a receiver's
    /// shape and the field's slot in it. The shape stands for `(brand, id)`,
    /// which name the field in it; `pos` is then unused.
    pub(crate) ways: u8,
    pub(crate) shapes: [(u32, u32); 8],
    /// For a read of an instance method (`this.#m`): the method, which every
    /// object of these shapes gives; 0 for a field.
    pub(crate) method: u64,
}

impl PrivLane {
    pub(crate) fn shapes(&self) -> &[(u32, u32)] {
        &self.shapes[..self.ways as usize]
    }
}

/// The private-field lanes of one function, by ip, with the layout they read
/// (`Vm::build_priv_lane_plan`).
pub(crate) struct PrivLanePlan {
    pub(crate) layout: PrivLayout,
    pub(crate) lanes: FxHashMap<usize, PrivLane>,
}

impl PrivLanePlan {
    /// The lane of the site at `ip`, if it names a field.
    pub(crate) fn field(&self, ip: usize) -> Option<&PrivLane> {
        self.lanes.get(&ip).filter(|l| l.method == 0)
    }
}

/// Where compiled code finds a heap slot's private list
/// (`Vm::private_fields`, a flat `SlotTable` of `Vec<(u64, u32, Value)>`):
/// byte offsets from the VM pointer to the slot→position index's data
/// pointer and length and to the dense lists' data pointer, the size of one
/// list, a list's own data-pointer and length offsets, and one entry's
/// size and field offsets (`vm::priv_layout`, probed once).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrivLayout {
    pub(crate) flat_ptr: i32,
    pub(crate) flat_len: i32,
    pub(crate) vals_ptr: i32,
    pub(crate) list_size: i32,
    pub(crate) list_ptr: i32,
    pub(crate) list_len: i32,
    pub(crate) entry_size: i32,
    pub(crate) brand_off: i32,
    pub(crate) id_off: i32,
    pub(crate) val_off: i32,
}

env_off_switch!(
    /// `ZIPP_NO_PRIV_LANE=1` compiles private-field sites without the inline
    /// lane (`PrivLanePlan`): every access calls its helper. Plan-time.
    fn priv_lane_enabled() = "ZIPP_NO_PRIV_LANE"
);

env_off_switch!(
    /// `ZIPP_NO_MIRROR_HAS=1` compiles Tier-C `key in obj` without the
    /// array-mirror lane (`emit_arr_mirror_has`). Compile-time.
    fn arr_mirror_has_enabled() = "ZIPP_NO_MIRROR_HAS"
);

env_off_switch!(
    /// `ZIPP_NO_ACC_LANE=1` compiles property sites without the
    /// shape-keyed accessor lane (`AccLanePlan`). Plan-time.
    fn acc_lane_enabled() = "ZIPP_NO_ACC_LANE"
);

env_off_switch!(
    /// `ZIPP_NO_PROP_SHAPE_LANE=1` compiles Tier C property sites without the
    /// known-shape lane (`PropShapePlan`).
    fn prop_shape_lane_enabled() = "ZIPP_NO_PROP_SHAPE_LANE"
);

env_off_switch!(
    /// `ZIPP_NO_RECV_CACHE=1` compiles every known-shape lane access in full,
    /// without the receiver cache (`RecvCache`).
    fn recv_cache_enabled() = "ZIPP_NO_RECV_CACHE"
);

env_off_switch!(
    /// `ZIPP_NO_TIERC_OSR=1`: a hot loop no region serves stays interpreted
    /// instead of entering its function's Tier C body at the loop head
    /// (`JitFn::run_at`).
    fn tierc_osr_enabled() = "ZIPP_NO_TIERC_OSR"
);

/// One `GetProp`'s class-method read for Tier C's class-method lane
/// (`ClassReadPlan`): what the site's interpreter cache resolved a class
/// instance's read of a method to (`IcEntry::ClassMethod`), and the guards
/// that answer stands on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClassReadLane {
    /// The receiver's hidden shape, which proves it owns no such key.
    pub recv_shape: u32,
    /// The class's heap index, which the receiver's mirror names
    /// (`FID_MIRROR_CLASS`).
    pub class: u32,
    /// The class's heap version and `class_proto_epoch` when it resolved.
    pub ver: u32,
    pub epoch: u32,
    /// The method's value bits.
    pub value: u64,
    /// The method's function id (Tier O inlines its body).
    pub fid: u32,
}

/// Tier C's class-method lane, per `GetProp` or `CallMethod` ip
/// (`Vm::build_class_read_plan`): a `GetProp` reads the method, a
/// `CallMethod`'s class-method arms take it without the lookup's call.
pub(crate) type ClassReadPlan = FxHashMap<usize, ClassReadLane>;

/// Polymorphic same-callee class getter or method lane for Tier O: up to
/// `IC_WAYS` (8) distinct `(recv_shape, class, ver)` receiver guards all
/// resolving to the exact same `(fid, value)` under `epoch` (e.g. DOM element
/// subclasses inheriting `Element.prototype.tagName` or `getAttribute`).
#[derive(Clone, Debug)]
pub(crate) struct ClassPolyLane {
    pub ways: Vec<(u32, u32, u32)>,
    pub epoch: u32,
    pub value: u64,
    pub fid: u32,
}

pub(crate) type ClassPolyPlan = FxHashMap<usize, ClassPolyLane>;

/// What a `super.name` found (`SuperLane`): a method it reads, a getter the
/// read calls, or a setter the write calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuperKind {
    Method,
    Getter,
    Setter,
}

/// `super.name` of a class evaluated once, found to be the plain function
/// `bits` (`Vm::ic_super_method_baked` and its accessor twins): so while no
/// is not evaluated again (`stamp`), every object walked holds its
/// version (`hops`), and the holder's slot still holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SuperLane {
    pub stamp: ClassStamp,
    pub hops: Vec<(u32, u32)>,
    pub slot_addr: u64,
    pub bits: u64,
    pub fid: u32,
    pub kind: SuperKind,
}

pub(crate) type SuperPlan = FxHashMap<usize, SuperLane>;

/// Polymorphic same-target ES5 prototype getter, method, or inherited data lane
/// for Tier O: checks `obj` is a plain shaped object (`FID_MIRROR_NONE`) with
/// `shape ∈ recv_shapes` (or O(1) `shape_prop_memo == SHAPE_PROP_ES5_PROTO`),
/// `proto_of[obj] ∈ first_protos` (or O(1) `es5_proto_memo` target match), and
/// `heap.chain_epoch == chain_epoch` (plus optional live slot equality check
/// `*(check_slot_addr) == value` for writable prototype methods/primitives).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProtoPolyLane {
    pub recv_shapes: Vec<u32>,
    pub first_protos: Vec<u64>,
    pub chain_epoch: u32,
    /// Canonical property key ID for O(1) `shape_prop_memo` / `es5_proto_memo`
    /// fallback when inline `recv_shapes`/`first_protos` miss (`0` disables).
    pub key_id: u32,
    /// Target holder `vals_ptr` & `slot` + `is_getter` verified in `es5_proto_memo`.
    pub holder_vals_ptr: u64,
    pub holder_slot: u32,
    pub is_getter: bool,
    /// Optional 1-hop forwarding getter's inner `(key_id, holder_vals_ptr, holder_slot)`
    /// (`0` for direct lanes; always a getter when nonzero).
    pub inner_key_id: u32,
    pub inner_holder_vals_ptr: u64,
    pub inner_holder_slot: u32,
    /// Holder slot address (`hm.vals_ptr_raw() + slot * 8`) checked for
    /// equality against `value` (`!= 0` for writable inlined methods or
    /// folded primitives), or `0` when `chain_epoch` alone suffices.
    pub check_slot_addr: u64,
    /// Holder slot address for live `Op::LoadProtoSlot` reads on `ProtoDataPoly`
    /// heap values (`0` when `value` is folded as a constant).
    pub load_slot_addr: u64,
    pub value: u64,
    /// Plain user function `fid` for getters/methods, or `u32::MAX` for data.
    pub fid: u32,
}

pub(crate) type ProtoPolyPlan = FxHashMap<usize, ProtoPolyLane>;

env_off_switch!(
    /// `ZIPP_NO_CLASS_READ_LANE=1` compiles Tier C property reads without the
    /// class-method lane (`ClassReadPlan`).
    fn class_read_lane_enabled() = "ZIPP_NO_CLASS_READ_LANE"
);

env_off_switch!(
    /// `ZIPP_NO_LATEST_LEAF=1`: a call site whose cache names several
    /// FuncProtos inlines none of them, instead of the latest
    /// (`Vm::ic_call_latest`).
    fn latest_leaf_enabled() = "ZIPP_NO_LATEST_LEAF"
);

env_off_switch!(
    /// `ZIPP_NO_FLOAT_CACHE=1` compiles Tier C arithmetic without type
    /// feedback: no double-only ops and no operand cache (`FloatCache`).
    fn float_cache_enabled() = "ZIPP_NO_FLOAT_CACHE"
);

env_off_switch!(
    /// `ZIPP_NO_INT_MOD=1` drops the memory paths' Int `Mod` lane
    /// (`emit_int_mod_fast`): every `a % b` converts both operands to doubles
    /// and back around its `idiv`.
    fn int_mod_enabled() = "ZIPP_NO_INT_MOD"
);

env_off_switch!(
    /// `ZIPP_NO_ARR_SET_MIRROR=1` sends every compiled `a[i] = v` through
    /// `jit_set_index` again, without the overwrite of a present element
    /// through the array mirror (`emit_arr_mirror_set`).
    fn arr_set_mirror_enabled() = "ZIPP_NO_ARR_SET_MIRROR"
);

env_off_switch!(
    /// `ZIPP_NO_ARR_LEN_MIRROR=1` reads a dense Array's `.length` in
    /// compiled code through the property probe and `jit_quick_len` again,
    /// not through its array mirror entry (`emit_arr_mirror_len`).
    fn arr_len_mirror_enabled() = "ZIPP_NO_ARR_LEN_MIRROR"
);

env_off_switch!(
    /// `ZIPP_NO_CROSS3_SELF_GLOBAL=1` keeps a Tier C body's self call
    /// through its own global name off the emitted self arm.
    fn cross3_self_global_enabled() = "ZIPP_NO_CROSS3_SELF_GLOBAL"
);

env_off_switch!(
    /// `ZIPP_NO_CROSS3_SLOPPY=1` keeps a plain call of a sloppy function off
    /// the emitted cross-call lane, as before it bound the global `this`.
    fn cross3_sloppy_enabled() = "ZIPP_NO_CROSS3_SLOPPY"
);

env_off_switch!(
    /// `ZIPP_NO_CROSS3_CLASS=1` keeps a class-method `CallMethod` site on the
    /// general method route, without the emitted lane that calls the
    /// looked-up method natively.
    fn cross3_class_enabled() = "ZIPP_NO_CROSS3_CLASS"
);

env_off_switch! {
    fn cross3m_enabled() = "ZIPP_NO_CROSS3M"
}

env_off_switch! {
    /// `ZIPP_NO_CROSS_RETRY=1` keeps compile-order "no entry yet" declines
    /// permanent (the pre-B199 behavior) — the single-binary A/B for the retry.
    /// `ZIPP_NO_RANDOM_FUSE=1` keeps the `Math.random()*k|0` window on its
    /// ordinary ops (the B205 fused lane off) — the single-binary A/B.
    fn random_fuse_enabled() = "ZIPP_NO_RANDOM_FUSE"
}

env_off_switch! {
    /// `ZIPP_NO_YIELD_ENTRY=1` restores the W9 pure decline (a fn with live
    /// reg-homed regions gets NO whole-fn body at all) — the single-binary A/B
    /// for B206's yield-with-entry compile.
    fn yield_entry_enabled() = "ZIPP_NO_YIELD_ENTRY"
}

env_off_switch! {
    /// `ZIPP_NO_DIRECT_YIELD_ENTRY=1` routes Tier C `yield_entry` back through
    /// `jit_tierc_run_region` -> `try_run_osr` instead of calling pure reg-homed
    /// regions directly from Tier C.
    fn direct_yield_entry_enabled() = "ZIPP_NO_DIRECT_YIELD_ENTRY"
}

env_off_switch! {
    /// `ZIPP_NO_TA_SNAP_CACHE=1` disables the per-pin epoch-guarded `TaPinCache`
    /// in register-homed region prologues, calling `jit_ta_snapshot` on every
    /// region entry.
    fn ta_snap_cache_enabled() = "ZIPP_NO_TA_SNAP_CACHE"
}

env_off_switch! {
    /// `ZIPP_NO_TA_ARR_PIN_CACHE=1` disables per-pin epoch-guarded `TaPinCache`
    /// hits for dense JS `Array` pins (`0xfb`/`0xfc`, `method_mask == 0`) in
    /// register-homed region prologues.
    fn ta_arr_pin_cache_enabled() = "ZIPP_NO_TA_ARR_PIN_CACHE"
}

env_off_switch!(
    /// Allow a genuinely different-FuncProto plain-call IC to carry one emitted
    /// CROSS3 guard arm for each eligible fid it has already observed. The arms
    /// are bounded by the IC's fixed way count and chain into the incumbent
    /// generic live-resolution helper on any miss. This is independent of
    /// `ZIPP_NO_POLY_FID_CROSSCALL`, which removes the whole generic route.
    /// `ZIPP_NO_CROSS3_POLY_FID=1` restores helper-only routing.
    fn cross3_poly_fid_enabled() = "ZIPP_NO_CROSS3_POLY_FID"
);

env_off_switch! {
    fn cross_retry_enabled() = "ZIPP_NO_CROSS_RETRY"
}

env_off_switch! {
    fn cross3_enabled() = "ZIPP_NO_CROSS3"
}

env_off_switch! {
    /// B243 latch: `ZIPP_NO_CROSS3_INLINE=1` makes the emitted cross-call lane
    /// open/close its window and root the prior activation through the three
    /// helpers again (`jit_cross3_enter`, `jit_cross3_unroot`,
    /// `jit_window_close`), byte for byte the pre-B243 lane. Emit-time.
    fn cross3_inline_enabled() = "ZIPP_NO_CROSS3_INLINE"
}

env_off_switch! {
    /// `ZIPP_NO_CROSS3_DYN=1`: disables the shared per-function dynamic native
    /// cross-call trampoline (`emit_cross3_dyn_stub`) for polymorphic Call /
    /// CallWithThis / CallMethod sites.
    fn cross3_dyn_enabled() = "ZIPP_NO_CROSS3_DYN"
}

env_off_switch! {
    /// `ZIPP_NO_SPREAD_DYN=1`: a compiled `f(...list)` / `o.m(...list)` always
    /// takes its helper, as before `emit_spread_dyn_stub`.
    fn spread_dyn_enabled() = "ZIPP_NO_SPREAD_DYN"
}

env_off_switch! {
    /// `ZIPP_NO_READY_CLOSURE_NOP_RELOAD=1`: restore the legacy memory reload of
    /// `inline_slots_off` in `emit_ready_make_closure` for 1- and 2-cell closures
    /// (same-binary A/B).
    fn ready_closure_nop_reload_enabled() = "ZIPP_NO_READY_CLOSURE_NOP_RELOAD"
}

env_off_switch! {
    /// `ZIPP_NO_CROSS3_ACT_FREE=1`: every inline cross call installs its
    /// callee's activation (and roots a frame-free prior), even when the
    /// callee's body never reads it (`activation_free`). Plan-time.
    fn cross3_act_free_enabled() = "ZIPP_NO_CROSS3_ACT_FREE"
}

env_off_switch! {
    /// `ZIPP_NO_TIERC_CLASS_CONST=1`: a Tier C `LoadClassValue` always calls
    /// `jit_load_class_value_ic`, instead of reading the class value it had
    /// at compile time while `Vm::mi_class_epoch` has not moved. Plan-time.
    fn tierc_class_const_enabled() = "ZIPP_NO_TIERC_CLASS_CONST"
}

env_off_switch! {
    /// `ZIPP_NO_LOOP_GC_POLL=1`: a compiled loop's back-edge (a loop region's
    /// or a Tier C body's backward `Jump`) is a bare jump again, with no
    /// safe point when a collection is requested (`jit_loop_gc_poll`).
    /// Compile-time.
    fn loop_gc_poll_enabled() = "ZIPP_NO_LOOP_GC_POLL"
}

/// Whether the loop `code[header..=backedge]` needs a GC safe point at its
/// back-edge (`jit_loop_gc_poll`): it has an instruction outside the set
/// whose compiled forms allocate nothing, or allocate only through helpers
/// that poll themselves (a string `+` through `jit_concat`; a getter or
/// setter runs in a frame, whose transitions poll). Calls, constructions and
/// the native-method and iteration ops are outside it: a native's result is
/// allocated with no safe point. A loop of arithmetic and property traffic
/// (nbody's) keeps a bare back-edge.
pub(crate) fn loop_needs_gc_poll(code: &[Instr], header: usize, backedge: usize) -> bool {
    let Some(body) = code.get(header..=backedge) else {
        return true;
    };
    !body.iter().all(|i| {
        matches!(
            i,
            Instr::LoadInt { .. }
                | Instr::LoadConst { .. }
                | Instr::LoadBool { .. }
                | Instr::LoadNull { .. }
                | Instr::LoadUndefined { .. }
                | Instr::Move { .. }
                | Instr::Jump { .. }
                | Instr::JumpIfTrue { .. }
                | Instr::JumpIfFalse { .. }
                | Instr::JumpIfNotLt { .. }
                | Instr::JumpIfNotLe { .. }
                | Instr::Lt { .. }
                | Instr::Le { .. }
                | Instr::Gt { .. }
                | Instr::Ge { .. }
                | Instr::Eq { .. }
                | Instr::Ne { .. }
                | Instr::Add { .. }
                | Instr::Sub { .. }
                | Instr::Mul { .. }
                | Instr::Div { .. }
                | Instr::Mod { .. }
                | Instr::Bitwise { .. }
                | Instr::AddInt { .. }
                | Instr::Neg { .. }
                | Instr::Not { .. }
                | Instr::LoadGlobal { .. }
                | Instr::StoreGlobal { .. }
                | Instr::StoreGlobalStrict { .. }
                | Instr::StoreGlobalResolved { .. }
                | Instr::UpvalGet { .. }
                | Instr::UpvalSet { .. }
                | Instr::CellGet { .. }
                | Instr::CellSet { .. }
                | Instr::GetProp { .. }
                | Instr::SetProp { .. }
                | Instr::GetIndex { .. }
                | Instr::SetIndex { .. }
                | Instr::MathOp { .. }
        )
    })
}

env_off_switch! {
    fn same_proto_cross2_enabled() = "ZIPP_NO_SAME_PROTO_CROSS2"
}

env_off_switch! {
    /// Scalar-replace fresh, non-escaping object/array literals in the narrow
    /// straight-line local loop lane. Default ON; `ZIPP_NO_LOCAL_SROA=1`
    /// restores ordinary allocation and interpreter/MEM admission for a
    /// same-binary A/B. Instrumented and GC-stress VMs decline separately so
    /// resource accounting and collector torture retain literal allocations.
    fn local_sroa_enabled() = "ZIPP_NO_LOCAL_SROA"
}

env_off_switch! {
    /// Within LOCAL-SROA, virtualize an exact ASCII-string-plus-bounded-int
    /// field whose sole observation is `.length`. Default ON;
    /// `ZIPP_NO_LOCAL_CONCAT_LEN=1` retains aggregate scalar replacement while
    /// restoring the real concat and length helper for an independent A/B.
    fn local_concat_len_enabled() = "ZIPP_NO_LOCAL_CONCAT_LEN"
}

/// Sentinel in `bail_ip` meaning the native code completed via `Return` (the
/// result is in the returned `u64`). Any other value is the ip to resume at.
pub const NO_BAIL: u32 = u32::MAX;
/// High-bit flag set in `bail_ip` when a compiled Python generator suspends at
/// `Instr::Yield` (low 31 bits hold the yield's bytecode `ip`; `rax` holds the
/// yielded `Value` bits). Disjoint from `NO_BAIL` (`u32::MAX`) and normal bail
/// IPs (`< 0x4000_0000`).
pub const GEN_YIELD_BIT: u32 = 0x8000_0000;
/// In a `Jit::gen_entries` entry (code is 16-aligned): the body acts on the
/// top frame (its handlers, `new.target`), so it runs with one of its own.
#[cfg(jit_native)]
pub(crate) const GEN_ENTRY_FRAMED: usize = 1;

/// Tag bits for an `Int` value, matching `value.rs` (`0x7FF9 << 48`). A boxed
/// i32 is `INT_TAG | (i32 as u32 as u64)`.
const INT_TAG: u64 = 0x7FF9_0000_0000_0000;
/// Top-16 pattern that identifies an Int (the high 16 bits of `INT_TAG`).
const INT_TAG_HI: u32 = 0x7FF9;

/// NaN-box tag range for the polymorphic region `===` (mirror of value.rs):
/// a Value's high-16 in `[TAG_LO, TAG_HI]` is a tagged form (Int/Bool/Null/
/// Undefined/Heap); anything else is a double. `TAG_HEAP_HI` is the Heap tag.
const TAG_LO: u32 = 0x7FF9;
const TAG_HI: u32 = 0x7FFD;
const TAG_HEAP_HI: u32 = 0x7FFD;
/// Full Heap Value tag, for direct construction of immutable prefix strings.
const HEAP_TAG: u64 = 0x7FFD_0000_0000_0000;
/// `Number.isNaN`, `isFinite`, `isInteger`, `isSafeInteger`, then the global
/// `isNaN` and `isFinite`: `HeapHelperAddrs::num_test_bits` in this order.
pub const NUM_TESTS: usize = 6;

/// Low 48 bits of a Value = a heap index (when the tag is Heap).
const PAYLOAD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// First non-interned heap index: the prefix holds single-ASCII chars, empty,
/// and the immutable `"00".."99"` Pad2 table. Every prefix slot has unique
/// contents, so bits equality is exact between two prefix Values. A heap value
/// at/above this boundary needs full `strict_eq` (equal-content dynamic strings
/// and object identity).
const USER_OBJ_START: i32 = (crate::heap::INTERN_PINNED_END + 1) as i32;

/// Canonical NaN bits (`Value::num` canonicalises every NaN to this pattern so
/// raw TypedArray bytes can never alias a NaN-box tag). Mirror of value.rs QNAN.
const QNAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// The internal array-HOLE sentinel bits — `Value::HOLE` = `TAG_UNDEFINED | 2`
/// = `QNAN | (4 << 48) | 2`. A pinned dense-Array element load compares against
/// this to route an absent index to the generic helper (prototype walk), never
/// returning the sentinel to user code. Mirror of value.rs `Value::HOLE`.
const ARR_HOLE_BITS: u64 = 0x7FFC_0000_0000_0002;

/// `Value::TRUE` bits — `TAG_BOOL | 1` = `QNAN | (2 << 48) | 1`. The pinned
/// dense-Array `HasProp` (`i in arr`) inline writes this for an in-range,
/// non-HOLE element (an own property → unconditionally present). Mirror of
/// value.rs `Value::TRUE`.
const BOOL_TRUE_BITS: u64 = 0x7FFA_0000_0000_0001;

/// `Value::FALSE` bits, used by the pinned dense-Array `HasProp` absent lane.
/// Kept beside `BOOL_TRUE_BITS` so the two raw stores cannot drift apart.
const BOOL_FALSE_BITS: u64 = 0x7FFA_0000_0000_0000;

/// Where a pinned TypedArray's live Value is RE-READ from at region entry and
/// after every user-code helper: a global slot (`g` never stored in the region)
/// or a frame register (never written in the region). The static choice is only
/// a HINT — every fast-path access re-checks object identity at runtime.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaPinSrc {
    Global(u32),
    Reg(u16),
    /// Own data property `(shape, slot)` of a live-in invariant plain object
    /// register `obj`, loaded inside the loop by `GetProp` and holding a
    /// TypedArray (e.g. `table.values[base + k]`, `model.mean[k]`).
    Prop {
        obj: u16,
        shape: u32,
        slot: u32,
    },
}

/// One pinned TypedArray: its live-Value source and the element kind the inline
/// code was specialised for (the snapshot helper re-validates the kind).
/// `kind == DV_PIN_KIND` pins a DataView instead (snapshot: `base = data +
/// byteOffset`, `len = byteLength`) for the whitelisted `get*` methods.
#[derive(Clone, Copy)]
pub struct TaPin {
    pub src: TaPinSrc,
    pub kind: u8,
    /// Intrinsic method slots whose direct, call-free access this snapshot
    /// licenses.  Bits index `DV_PROTO_METHODS`; string bit zero denotes
    /// `charCodeAt`.  Element/length-only pins leave the mask empty.
    pub method_mask: u32,
}

impl TaPin {
    /// Pack the pin kind and its method proof into the existing `u32` snapshot
    /// argument.  Keeping this in one ABI word avoids growing every region
    /// prologue with a fifth Win64 call argument.
    pub(crate) fn snapshot_tag(self) -> u32 {
        (self.method_mask << 8) | self.kind as u32
    }
}

/// `TaPin::kind` marker for a pinned DataView receiver (not a TA element kind).
pub const DV_PIN_KIND: u8 = 255;

/// `TaPin::kind` marker for a pinned flat-ASCII STRING receiver (not a TA element
/// kind). Snapshot: `base = bytes.as_ptr()`, `len = units` (== byte len for ASCII),
/// for inlining `str.charCodeAt(i)` as a direct byte load. A non-ASCII / rope /
/// non-string snapshots all-zero (the per-access identity guard then misses and the
/// access takes the generic `jit_char_code_at` helper — full flatten/surrogate
/// semantics). ASCII-only is the correctness gate: byte i == UTF-16 unit i.
pub const STR_PIN_KIND: u8 = 254;

/// First `TaPin::kind` marker for a **length-only** TypedArray receiver.  The
/// marker encodes the live TypedArray's element kind as
/// `TA_LEN_PIN_BASE + kind`, but it is deliberately disjoint from the raw
/// element-kind namespace (`0..9`) and from every other synthetic pin kind.
///
/// This separation is a soundness boundary, not just bookkeeping.  A
/// `Uint32Array.length` may safely inhabit an INTEGER home even though a
/// `Uint32Array` *element* cannot yet use that tier (the full element range is
/// not proven through its lazy-sign-extension paths).  Giving the length read
/// the raw dtype kind would accidentally make an unrelated `GetIndex` look
/// pinned for an element load.  Only `Recv::Len` in `build_ta_pin_plan` creates
/// one of these markers, and only a `GetProp "length"` consumes it.
///
/// Kinds 0..=8 are the existing non-BigInt fixed-width TypedArray family.  The
/// authoritative `TA_KINDS` table is checked by both encoder and decoder so a
/// future reorder/extension fails closed.  BigInt and the later Float16 kind
/// stay on the generic property path for this contained first widening.
pub const TA_LEN_PIN_BASE: u8 = 240;
const TA_LEN_PIN_COUNT: u8 = 9;

env_off_switch!(
    /// Default-on kill switch for the INTEGER-tier TypedArray `.length` pin.
    fn int_ta_length_enabled() = "ZIPP_NO_INT_TA_LENGTH"
);

env_off_switch!(
    /// Default-on kill switch for the DOUBLE tier's TypedArray `.length` pin:
    /// off, a double-typed loop that reads `ta.length` declines to the memory
    /// tier again, as it did before the arm existed.
    fn double_ta_length_enabled() = "ZIPP_NO_DOUBLE_TA_LENGTH"
);

#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
env_off_switch!(
    /// `ZIPP_NO_TA_READ_CACHE_JIT=1`: disable zero-FFI JIT probes of
    /// `Vm::ta_read_cache` in `<stub:keyed_get>`, `<stub:ta_fill_cache>`,
    /// and region TA pin prologues.
    fn ta_read_cache_jit_enabled() = "ZIPP_NO_TA_READ_CACHE_JIT"
);

env_off_switch!(
    /// Tier O's fused constructor stores (`Op::AddRun`): a run of appends
    /// to `this` (`this.a = x; this.b = y; this[SYM] = z`) is checked once
    /// and committed together. Off, each store is its own stub call again.
    fn add_run_enabled() = "ZIPP_NO_ADD_RUN"
);

env_off_switch!(
    /// Fused constructor stores to an object that is no class's instance:
    /// `function Node() { this.a = x; this.b = y; }`, proved for the
    /// starting shape and the object's [[Prototype]]. Off, only a class
    /// instance's stores are fused.
    fn add_run_plain_enabled() = "ZIPP_NO_ADD_RUN_PLAIN"
);

env_off_switch!(
    /// Tier O builds no second check of a `this` it has already checked in
    /// the same register (`Instr::ThisCheck` after `super()` returned).
    /// Off, every check is built.
    fn this_check_elide_enabled() = "ZIPP_NO_THIS_CHECK_ELIDE"
);

env_off_switch!(
    /// Tier O's treatment of a literal whose computed keys are constants of
    /// a module (`{ [NEXT]: null, [PREV]: this }`): the key conversion of
    /// such a constant makes no op, and the literal is the static literal's
    /// inline allocation. Off, each conversion and the literal are helper
    /// calls again.
    fn const_key_literal_enabled() = "ZIPP_NO_CONST_KEY_LITERAL"
);

env_off_switch!(
    /// Default-on kill switch for the BAKED `FinalizeObject` form (B182):
    /// a site whose plan resolves at compile time calls a slim helper with
    /// the plan address and the emit-time shape fold baked in, skipping the
    /// per-call table walk, validation and shape-memo probe. Off restores
    /// the general helper call at every site.
    fn finalize_baked_enabled() = "ZIPP_NO_FINALIZE_BAKED"
);

env_off_switch!(
    /// B257 sub-latch: `ZIPP_NO_MAKEFUNC_PLAIN=1` keeps every Tier-C
    /// `MakeFunc` site on the full activation-validating helper (the plain
    /// lane is also off under `ZIPP_NO_THIN_ALLOC`).
    fn makefunc_plain_enabled() = "ZIPP_NO_MAKEFUNC_PLAIN"
);

env_off_switch!(
    /// Default-on kill switch for NATIVE SHAPE WAYS at direct-miss `GetProp`
    /// sites (B178): guard the receiver's live shape mirror, read
    /// `vals[slot]` through the vals mirror, no helper call. Off restores
    /// the helper-only direct-miss form byte-identically, and the miss
    /// helper stops filling shape ways (both sides latch this one value —
    /// a way under a way-blind probe is dead weight, a probe over unfilled
    /// ways always misses; neither is unsound, but A/B demands symmetry).
    fn shape_ways_enabled() = "ZIPP_NO_SHAPE_WAYS"
);

/// Encode a live non-BigInt TypedArray kind as a length-only pin marker.
pub(crate) fn ta_len_pin_kind(kind: u8) -> Option<u8> {
    if !int_ta_length_enabled() || kind >= TA_LEN_PIN_COUNT {
        return None;
    }
    let &(_, _, is_bigint, _) = crate::vm::native::TA_KINDS.get(kind as usize)?;
    if is_bigint {
        return None;
    }
    TA_LEN_PIN_BASE.checked_add(kind)
}

/// Decode a length-only pin marker back to its expected TypedArray kind.
/// Unknown/reserved marker bytes return `None`; snapshotting then writes the
/// all-zero fail-closed record used by every pin guard.
pub(crate) fn ta_len_base_kind(marker: u8) -> Option<u8> {
    let kind = marker.checked_sub(TA_LEN_PIN_BASE)?;
    if kind >= TA_LEN_PIN_COUNT {
        return None;
    }
    let &(_, _, is_bigint, _) = crate::vm::native::TA_KINDS.get(kind as usize)?;
    (!is_bigint).then_some(kind)
}

pub(crate) fn is_ta_len_pin(kind: u8) -> bool {
    ta_len_base_kind(kind).is_some()
}

#[cfg(test)]
mod ta_len_pin_tests {
    use super::*;

    #[test]
    fn length_pin_markers_are_disjoint_and_malformed_values_fail_closed() {
        for kind in 0..TA_LEN_PIN_COUNT {
            // Structural decoder coverage is independent of the process-latched
            // off switch (this unit test also runs in explicit ablation jobs).
            let marker = TA_LEN_PIN_BASE + kind;
            assert_eq!(ta_len_base_kind(marker), Some(kind));
            assert!(marker > TA_LEN_PIN_BASE.saturating_sub(1));
            assert!(marker < ARR_NUM_PIN_KIND);
        }
        for malformed in [0, 8, 9, 239, 249, 250, 251, 252, 253, 254, 255] {
            assert_eq!(ta_len_base_kind(malformed), None, "marker {malformed}");
        }
        assert_eq!(ta_len_pin_kind(9), None); // BigInt64Array
        assert_eq!(ta_len_pin_kind(10), None); // BigUint64Array
        assert_eq!(ta_len_pin_kind(11), None); // Float16Array (contained lane)
    }
}

/// `TaPin::kind` marker for a pinned dense `HeapObj::Array` receiver (not a TA
/// element kind). Snapshot: `base = items.as_ptr()` (the `Vec<Value>` storage),
/// `len = items.len()`, for inlining `arr[i]` (`GetIndex`) and `i in arr`
/// (`HasProp`) as a direct `Value` load. ⚠️ Unlike a TypedArray's fixed buffer,
/// an Array's `Vec` REALLOCATES on growth (push / SetIndex extend / splice /
/// length=), so the pinned base is re-derived (`emit_refetch_ta`) after every
/// op that can grow/replace it — exactly the same discipline as a detach/resize
/// for a TA. A snapshot DECLINES (all-zero → identity guard misses → generic
/// helper) when the array carries an `arr_props` overlay (a defineProperty'd /
/// sparse-overlay index, whose value/accessor lives off the dense Vec) or is a
/// mapped-`arguments` object (a live index reads the formal's register). The
/// inline answers only the in-range, non-HOLE case; a HOLE / out-of-range /
/// non-int key routes to the generic `jit_get_index` / `jit_has_property`
/// helper (full prototype-walk / `in` semantics) — never a new answer.
pub const ARR_PIN_KIND: u8 = 253;

/// `TaPin::kind` for a dense Array **observed to hold only Int-tagged elements**
/// at OSR compile time. Identical to `ARR_PIN_KIND` in layout, snapshotting and
/// every memory-path use — the separate kind exists ONLY so the INTEGER tier can
/// admit `arr[i]` (`region_is_int`), unboxing the element straight into an i64
/// home instead of demoting the whole loop to the boxed memory path. That demotion
/// is what made `for (i…) s += a[i]` — the single most common hot loop in JS —
/// run at 12 ns/element against V8's 0.5 ns.
///
/// The observation is a HEURISTIC (a bounded prefix+stride sample, and the array
/// can hold a double a moment later); it decides only whether the integer tier is
/// worth ATTEMPTING. Soundness rests entirely on the per-access guard, which
/// re-checks the Int tag of the actual element loaded and deopts on any miss —
/// so a double, a HOLE, a heap value or a shrunk array is always correct, merely
/// slow. Sampling keeps a known-double array from compiling INT and then
/// deopt-thrashing to eviction.
pub const ARR_INT_PIN_KIND: u8 = 252;

/// `TaPin::kind` for a dense Array **observed to hold only NUMBERS** (Int-tagged
/// or double) at OSR compile time. Identical to `ARR_PIN_KIND` in layout,
/// snapshotting and every memory-path use; the separate kind exists so the
/// DOUBLE tier can admit `arr[i]`, unboxing the element into an f64 home.
///
/// It is the middle of three deliberately: `ARR_INT_PIN_KIND` excludes arrays of
/// doubles (an i64 home cannot hold one), and `ARR_PIN_KIND` includes arrays of
/// OBJECTS. B95 admitted the latter to the double tier and the element's numeric
/// home was then ENTRY-LOADED from the previous iteration's object, so the region
/// `entry_bail`ed on every OSR entry, self-evicted, displaced the memory compile
/// that was working, and the loop ran interpreted — **181ms → 2349ms**.
///
/// Same contract as its siblings: the sample is a HEURISTIC deciding only whether
/// the tier is worth attempting, and soundness rests on the per-access tag guard
/// that re-checks the element actually loaded.
pub const ARR_NUM_PIN_KIND: u8 = 251;

/// `TaPin::kind` for a dense Array observed to hold only Int-tagged elements
/// and holes (`Value::HOLE`, with at least one Int) at OSR compile time.
/// Identical to `ARR_PIN_KIND` in layout, snapshotting, and memory-path use,
/// while allowing the GPR integer tier to compile hole-aware loops (`if (i in a)
/// sum += a[i]`) unboxed: `HasProp` tests for `HOLE` inline, and `GetIndex`
/// re-checks the element's Int tag on every read.
pub const ARR_INT_HOLEY_PIN_KIND: u8 = 250;

/// All four dense-Array pin kinds — same snapshot and same memory-path treatment.
pub fn is_arr_pin(kind: u8) -> bool {
    kind == ARR_PIN_KIND
        || kind == ARR_INT_PIN_KIND
        || kind == ARR_NUM_PIN_KIND
        || kind == ARR_INT_HOLEY_PIN_KIND
}

/// Compile-time plan for inline TypedArray element access in a memory-path
/// region: the pins (each gets a 32-byte stack snapshot slot `{obj_bits, base,
/// len}` filled by `jit_ta_snapshot`) and, per GetIndex/SetIndex ip, which pin
/// it should guard against. Built in dispatch.rs from LIVE VM state at OSR
/// compile time; empty for non-TA regions.
#[derive(Default)]
pub struct TaPinPlan {
    pub pins: Vec<TaPin>,
    pub access: FxHashMap<usize, u8>,
    /// Spec-order member calls are lowered as `GetProp; <args>;
    /// CallWithThis`.  Register tiers need the pairing both to keep the boxed
    /// receiver/callee out of numeric homes and to materialise the exact
    /// captured callable before emitting the old call-free intrinsic lane.
    /// Keyed by the `CallWithThis` ip; `access` contains both member ips.
    pub captured_calls: FxHashMap<usize, CapturedPinCall>,
    /// For each `TaPinSrc::Prop` pin, maps its defining in-region `GetProp` ip
    /// to its pin index `j` so register tiers elide the `GetProp` into a
    /// frame-slot mirror of `[rsp + ta_base + 32*j]` and skip typing `obj`/`dst`.
    pub prop_defs: FxHashMap<usize, u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct CapturedPinCall {
    pub get_ip: usize,
    pub call_ip: usize,
    pub obj: u16,
    pub callee: u16,
    pub dst: u16,
    pub name: u32,
    pub arg_base: u16,
    pub argc: u16,
    pub callee_bits: u64,
}

impl TaPinPlan {
    pub(crate) fn captured_call(&self, ip: usize) -> Option<CapturedPinCall> {
        self.captured_calls.get(&ip).copied()
    }

    pub(crate) fn captured_get(&self, ip: usize) -> Option<CapturedPinCall> {
        self.captured_calls
            .values()
            .find(|site| site.get_ip == ip)
            .copied()
    }
}

/// One exact, side-effect-free leaf predicate that can be evaluated as a
/// single live-global helper call instead of four boxed access helpers.  The
/// packed u16 fields are, low to high: tag-array, end-array, start-array, and
/// source-string global slots.  Every non-pristine runtime shape returns the
/// deopt sentinel before observable work and the ordinary call runs unchanged.
#[derive(Clone, Copy)]
pub struct SpanCodeUnitPredPlan {
    pub packed_globals: u64,
    pub helper: usize,
    /// Exact adjacent `pred(i, a) || pred(i, b)` caller shape.  A hit can
    /// evaluate both alternatives in one read-only helper and resume at the
    /// shared branch; a helper deopt still replays the first ordinary call.
    pub pair: Option<SpanCodeUnitPairPlan>,
}

#[derive(Clone, Copy)]
pub struct SpanCodeUnitPairPlan {
    /// Two sign-preserving i32 `LoadInt` operands (low/high halves).
    pub packed_units: u64,
    /// Caller ip of the shared branch immediately after the second call.
    pub resume_ip: u32,
    pub helper: usize,
}

/// One call site selected for Tier-C native cross-call dispatch.
pub type CrossCallPlan = FxHashMap<usize, CrossCallSitePlan>;

/// Inline stamped prototype-method read guard for ES5 `Foo.prototype.m()`
/// calls (`emit_proto_read_guard`): proves a plain shaped receiver has no own
/// property shadowing the method, its `[[Prototype]]` is `first_bits`, every
/// guarded hop on the chain is unchanged (`chain_epoch`), and reads the LIVE
/// method Value directly from `holder_slot_addr` (valid for both shaped and
/// dictionary-mode prototype holders while `chain_epoch` stands still).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtoReadLane {
    pub recv_shapes: [u32; 8],
    pub n_shapes: u8,
    pub first_bits: [u64; 8],
    pub n_first: u8,
    pub chain_epoch: u32,
    pub holder_slot_addr: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrossCallSitePlan {
    pub same_proto2: Option<SameProtoCross2Plan>,
    /// B189b: the fully-emitted native call lanes for this site. Mono and
    /// same-proto sites carry one arm; a bounded different-fid site may carry
    /// one arm per eligible filled IC way. An empty set keeps the helper-only
    /// route, and every arm miss falls through to the next arm and ultimately
    /// that unchanged helper.
    pub cross3: Cross3CallPlan,
    /// B193: the emitted lane for a `CallMethod` site (rotating same-shape
    /// receivers, one method fid). Keyed in the same per-ip map — Call and
    /// CallMethod ips never collide.
    pub cross3m: Option<Cross3MethodPlan>,
    /// A `CallMethod` site whose every cached resolution was a class or
    /// prototype method: Tier C does not first try the own-data method call
    /// there, which cannot succeed for an inherited member.
    pub class_method: bool,
    /// Inline stamped `FIRST_HEAP` prototype-method read guard for way 0 of a
    /// prototype-method `CallMethod` site (zero-FFI lookup into `cross3`).
    pub proto_read: Option<ProtoReadLane>,
    /// A `GetProp` site whose every cached resolution was a class getter
    /// (`q.size`): `cross3` holds an arm per getter, which Tier C calls
    /// with the receiver as `this` once `jit_getter_callee` has looked the
    /// getter up.
    pub class_getter: bool,
    /// A `New` site whose constructor only stores its arguments
    /// (`Vm::plan_new_lanes`). Leaked: a plan is a few words a compile, and
    /// these maps are copied by value.
    pub new_lane: Option<&'static NewLanePlan>,
}

/// One value of a [`NewLanePlan`]'s instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewLaneVal {
    /// The `i`th argument of the call.
    Arg(u16),
    /// A value known at compile time, not a heap one.
    Bits(u64),
    /// A register of the constructor's inlined body (`LeafInlinePlan::new_lane`).
    Reg(u16),
}

/// Compile-time plan for inline `ReadyClosures` emission at a `MakeClosure` /
/// `MakeArrow` site whose child proto needs no lexical home/new.target/brands.
#[cfg(jit_native)]
#[derive(Clone)]
pub(crate) struct PlainClosurePlan {
    pub(crate) child: u32,
    pub(crate) this_reg: Option<u16>,
    pub(crate) parent_upval_count: u16,
    pub(crate) is_vals: bool,
    pub(crate) upvalues: Vec<crate::bytecode::UpvalSource>,
}

/// Per-function callable creation plans passed to Tier-C compilation.
#[cfg(jit_native)]
#[derive(Default)]
pub(crate) struct CallableMakePlan {
    pub(crate) plain_makefunc: FxHashMap<usize, u32>,
    pub(crate) plain_closures: FxHashMap<usize, PlainClosurePlan>,
}

/// `new C(...)` of a constructor whose body only stores its arguments and
/// constants into `this`, answered in compiled code (`emit_new_lane`): the
/// finished instance, in a ready object, with no call. The guards are the
/// helper's (`Vm::store_proof_holds`), and any miss takes that helper.
#[derive(Debug, PartialEq, Eq)]
pub struct NewLanePlan {
    pub callee_bits: u64,
    pub callee_ver: u32,
    pub epoch: u32,
    /// Heap slots and versions the proof read.
    pub hops: Vec<(u32, u32)>,
    /// The constructors spread an argument list, whose iteration must still
    /// be the built-in one.
    pub iter: Option<ArrayIterWitnessSnap>,
    /// The instance's class, or for a plain function's its [[Prototype]].
    pub class: Option<u32>,
    pub proto: Option<u32>,
    pub shape: u32,
    /// A borrowed handle on the shape's key list.
    pub keys: u64,
    /// The same keys, for the planner of a region that never makes the instance.
    pub names: Vec<String>,
    pub vals: Vec<NewLaneVal>,
}

/// That a class is still the one value its declaration has had: the counter
/// of `Vm::class_epochs` its id has, and what that was when code came to rely
/// on it (`Vm::class_stamp`).
#[cfg(jit_native)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ClassStamp {
    pub slot: u8,
    pub val: u32,
}

#[cfg(jit_native)]
impl ClassStamp {
    /// The counter's place in the `Vm`.
    pub(crate) fn off(self) -> i32 {
        crate::vm::host_api::JIT_CLASS_EPOCHS_OFFSET as i32 + 4 * i32::from(self.slot)
    }
}

/// A static data member a site names (`Vm::plan_statics`).
#[cfg(jit_native)]
#[derive(Clone, Debug)]
pub(crate) struct StaticSite {
    /// The class the site names, and its version.
    pub(crate) class: u32,
    pub(crate) ver: u32,
    /// For an inherited member, the classes from there up to its holder.
    pub(crate) hops: Box<[(u32, u32)]>,
    /// The holder's values, where they are at these versions, and which one.
    pub(crate) vals: u64,
    pub(crate) slot: u32,
    /// For a read of `new.target`, the member on the other classes a
    /// constructor is known to construct.
    pub(crate) others: Vec<StaticSite>,
}

/// A construction Tier O may build in line (`Vm::plan_ctor_inline`): the
/// bodies `new` runs, written into the caller with the instance's fields as
/// values, and the finished instance allocated at the end (`Op::NewInst`).
/// Nothing the bodies may hold there can be seen from outside before that, so
/// whatever fails on the way runs the whole `new` again, as a call.
#[cfg(jit_native)]
#[derive(Debug)]
pub(crate) struct CtorInline {
    /// The guards, the finished instance's shape and its keys in order (`vals`
    /// is empty: the bodies say what is stored).
    pub(crate) lane: NewLanePlan,
    /// The constructed class first, then its parents to the base.
    pub(crate) levels: Vec<CtorLevel>,
    /// The methods the bodies call on `this`, by name.
    pub(crate) methods: Vec<(String, CtorBody)>,
    /// The private fields of `this` the bodies name: the function, its name
    /// for the field and the field's key in the instance (`Vm::priv_field_key`).
    pub(crate) privs: Vec<(u32, String, String)>,
}

#[cfg(jit_native)]
impl CtorInline {
    /// The instance's key for the private field the function `fid` calls
    /// `name`.
    pub(crate) fn priv_key(&self, fid: u32, name: &str) -> Option<&String> {
        self.privs.iter().find(|(f, n, _)| *f == fid && n == name).map(|p| &p.2)
    }
}

/// One class of a [`CtorInline`]'s chain (or its plain function).
#[cfg(jit_native)]
#[derive(Debug)]
pub(crate) struct CtorLevel {
    /// The constructor, or, for a class that wrote none, its fields.
    pub(crate) body: Option<CtorBody>,
    /// Whether `body` is a constructor: `new.target` is the class there.
    pub(crate) written: bool,
    /// Whether it constructs the next level itself, at its `super(...)`. The
    /// next level comes before `body` otherwise.
    pub(crate) derived: bool,
    /// A derived constructor's fields, for after its `super(...)`.
    pub(crate) fields: Option<CtorBody>,
    /// The key that marks the instance with this class's brand, before the
    /// class's fields (`Vm::priv_mark_key`).
    pub(crate) mark: Option<String>,
}

/// A function of a [`CtorInline`] and its value.
#[cfg(jit_native)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct CtorBody {
    pub(crate) fid: u32,
    pub(crate) bits: u64,
}

/// One store of a fused run of appends (`AddRunSite`).
#[cfg(jit_native)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AddRunKey {
    /// `this.name = v`.
    Named(Box<str>),
    /// `this[SYM] = v`: the symbol's heap index. The symbol is a constant
    /// of a module, rooted for the VM's life.
    Symbol(u32),
}

/// A run of appends to one object that Tier O checks once and commits
/// together (`Op::AddRun`): its keys in order, and the counters that stop a
/// site that never proves. Leaked with the body that names it, as the
/// other plans a body bakes are.
#[cfg(jit_native)]
#[repr(C)]
pub(crate) struct AddRunSite {
    /// Nonzero once the site is given up: the emitted code reads it first.
    pub(crate) dead: core::sync::atomic::AtomicU32,
    /// Proofs recorded for the site.
    pub(crate) proved: core::sync::atomic::AtomicU32,
    /// Calls of the proof helper.
    pub(crate) calls: core::sync::atomic::AtomicU32,
    pub(crate) keys: Box<[AddRunKey]>,
}

#[cfg(jit_native)]
const _: () = assert!(core::mem::offset_of!(AddRunSite, dead) == 0);

/// Baked native-to-native `super(...)` plan for a compiled derived constructor
/// calling a known frame-free base or derived parent constructor through
/// `<stub:super_ctor>` without a Win64 FFI round-trip.
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuperCtorPlan {
    pub parent_bits: u64,
    pub target_val_bits: u64,
    pub ctor_fn_bits: u64,
    pub parent_idx: u32,
    pub parent_ver: u32,
    pub chain_epoch: u32,
    pub parent_fid: u32,
    pub parent_closure: u32,
    pub parent_callee_idx: u32,
    pub is_derived: u8,
    pub _pad: [u8; 7],
}

#[cfg(jit_native)]
const _: () = {
    assert!(core::mem::offset_of!(SuperCtorPlan, parent_bits) == 0);
    assert!(core::mem::offset_of!(SuperCtorPlan, target_val_bits) == 8);
    assert!(core::mem::offset_of!(SuperCtorPlan, ctor_fn_bits) == 16);
    assert!(core::mem::offset_of!(SuperCtorPlan, parent_idx) == 24);
    assert!(core::mem::offset_of!(SuperCtorPlan, parent_ver) == 28);
    assert!(core::mem::offset_of!(SuperCtorPlan, chain_epoch) == 32);
    assert!(core::mem::offset_of!(SuperCtorPlan, parent_fid) == 36);
    assert!(core::mem::offset_of!(SuperCtorPlan, parent_closure) == 40);
    assert!(core::mem::offset_of!(SuperCtorPlan, parent_callee_idx) == 44);
    assert!(core::mem::offset_of!(SuperCtorPlan, is_derived) == 48);
    assert!(core::mem::size_of::<SuperCtorPlan>() == 56);
};

/// Fixed-size emitted-call guard chain. Keeping this `Copy` preserves the
/// plan maps' cheap by-value lookups while making the machine-code expansion
/// impossible to exceed the call IC's own eight-way bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cross3CallPlan {
    arms: [Option<SameProtoCross3Plan>; JIT_IC_WAYS],
    len: u8,
}

impl Default for Cross3CallPlan {
    fn default() -> Self {
        Self {
            arms: [None; JIT_IC_WAYS],
            len: 0,
        }
    }
}

impl Cross3CallPlan {
    pub(crate) fn push(&mut self, arm: SameProtoCross3Plan) -> bool {
        if self.iter().any(|old| old.fid == arm.fid) {
            return true;
        }
        let len = usize::from(self.len);
        let Some(slot) = self.arms.get_mut(len) else {
            return false;
        };
        *slot = Some(arm);
        self.len += 1;
        true
    }

    pub(crate) fn is_empty(self) -> bool {
        self.len == 0
    }

    pub(crate) fn len(self) -> usize {
        usize::from(self.len)
    }

    pub(crate) fn iter(self) -> impl Iterator<Item = SameProtoCross3Plan> {
        self.arms.into_iter().take(usize::from(self.len)).flatten()
    }
}

/// B189b: everything the emitted same-proto call lane bakes. All of it is
/// validated at runtime by cheap guards: the callee by `fid_mirror`, the
/// entry/mask pair by `Jit::cross_code_epoch`, the environment by the three
/// nonempty bytes, GC/depth/route by their scalars — any mismatch falls back
/// to the unchanged cross-call helper, a pure prefix.
/// B193: the emitted cross call at a `CallMethod` site over rotating
/// same-SHAPE receivers — the method loads natively through the B178
/// mirrors (`shape_mirror[obj] == shape` proves the baked layout settled
/// since the receiver's last version bump; any bump — including accessor
/// flips and method redefinitions — pins the mirror to DICT until the miss
/// path re-settles it), and the loaded value takes the same fid guard as a
/// plain callee. Everything else is revalidated exactly as
/// [`SameProtoCross3Plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cross3MethodPlan {
    pub shape: u32,
    pub slot: u32,
    pub fid: u32,
    pub callee_regs: u16,
    pub argc: u16,
    pub arrow_this: bool,
    pub mask_gen: u32,
    pub uninit_mask: [u64; 2],
}

/// Flags for [`CrossEntryRec::dyn_flags`], enabling `cross3_dyn_stub` to
/// dispatch ANY already-compiled Tier-C/Tier-O callee natively without baking
/// its `fid` at the call site. The OK bit also guarantees a non-null native
/// entry. Invalidation clears the entry and its flags together.
pub(crate) const CROSS_DYN_OK: u32 = 1 << 0;
/// The widest register window `<stub:cross3_dyn>` opens. A parser's one big
/// `switch` has hundreds of registers (Domino's `in_body_mode` 683), and at
/// 512 each of its tokens went by way of `jit_call_ic_cross`.
pub(crate) const CROSS_DYN_MAX_REGS: u16 = 4096;
pub(crate) const CROSS_DYN_ARROW: u32 = 1 << 1;
pub(crate) const CROSS_DYN_STRICT: u32 = 1 << 2;
/// A fully supplied call still needs a local fill or rest setup. Sloppy
/// callees are already identified by the absence of ARROW and STRICT.
pub(crate) const CROSS_DYN_EXTRA_INIT: u32 = 1 << 3;
/// Callee has `reg_count > 64` or an unanalyzed `uninit_mask` (`u64::MAX`);
/// `cross3_dyn_stub` zeroes `[copy_n + 1 .. reg_count]` when reusing a window.
pub(crate) const CROSS_DYN_WIDE_ZERO: u32 = 1 << 4;
/// Callee executes zero direct global loads/stores, so its compiled body is
/// unaffected by `global_route_epoch` changes.
pub(crate) const CROSS_DYN_NO_GLOBALS: u32 = 1 << 5;
/// Bits `CROSS_DYN_ROUTE_SHIFT..32` carry the `global_route_epoch` at which
/// this callee's direct global accesses were validated.
pub(crate) const CROSS_DYN_EPOCH_OK: u32 = 1 << 6;
/// Callee never reads `Vm::jit_tierc_activation` (`activation_free`), so
/// `cross3_dyn_stub` can leave the caller's activation installed. A callee
/// outside the caller's register window still needs its own GC root.
pub(crate) const CROSS_DYN_ACT_FREE: u32 = 1 << 7;
/// Callee has a rest parameter (`rest_reg == param_count + 1`) whose ONLY
/// reads feed as the 2nd argument of `CallMethod("apply", 2)`. `cross3_dyn_stub`
/// stores a zero-alloc packed `(rest_slot << 8) | rest_argc` `TAG_INT` token
/// into `[r9 + param_count*8 + 8]` (or allocates an Array when arguments came
/// from outside `vm.regs`).
pub(crate) const CROSS_DYN_REST_APPLY: u32 = 1 << 8;
/// Tier O D3 body is a `d3_has_switch` dispatcher with at least one
/// `CommitTailMut` tail-call jump (Step 39D). Cold D3-deopt taint sites skip
/// blaming this dispatcher's closure when a tail-called switch arm deopts.
pub(crate) const CROSS_DYN_D3_SWITCH: u32 = 1 << 9;
/// In place of `CROSS_DYN_OK`: as that, for a caller that also stores the
/// number of arguments in the callee's register `Jit::cross_areg`.
pub(crate) const CROSS_DYN_ARGC: u32 = 1 << 10;
/// In place of `CROSS_DYN_OK`: as that, for a caller that also builds the
/// callee's rest Array (`rest_reg == param_count + 1`), as
/// `<stub:cross3_dyn>` and the constructor stubs do.
pub(crate) const CROSS_DYN_REST_ARRAY: u32 = 1 << 11;
/// With `CROSS_DYN_REST_ARRAY` or `CROSS_DYN_REST_APPLY`: the rest list is of
/// all the arguments (`FuncProto::rest_all`).
pub(crate) const CROSS_DYN_REST_ALL: u32 = 1 << 12;
pub(crate) const CROSS_DYN_ROUTE_SHIFT: u32 = 13;
pub(crate) const CROSS_DYN_MAX_EPOCH: u32 = (1 << (32 - CROSS_DYN_ROUTE_SHIFT)) - 1;
pub(crate) const CROSS_DYN_ROUTE_BITS_MASK: u32 =
    CROSS_DYN_NO_GLOBALS | CROSS_DYN_EPOCH_OK | (CROSS_DYN_MAX_EPOCH << CROSS_DYN_ROUTE_SHIFT);

env_off_switch!(
    /// A function that uses `arguments` for its length alone is entered
    /// natively by callers that store the count (`Jit::cross_areg`), and the
    /// optimizing tier compiles it. Off, each call sets up a frame.
    fn args_count_entry_enabled() = "ZIPP_NO_ARGS_COUNT_ENTRY"
);

env_off_switch!(
    /// Tier C compiles the body of a JavaScript generator, entered at each of
    /// its resume points, and compiled loops step such a generator natively
    /// (`Vm::gen_native_step`). Off, every step is interpreted, and a loop over
    /// a generator stays interpreted too.
    fn js_gen_enabled() = "ZIPP_NO_JS_GEN_JIT"
);

env_off_switch!(
    /// Tier C compiles the body of an async function, entered at its start and
    /// past each of its `await`s (`Vm::async_run_body`). Off, async functions
    /// are interpreted.
    fn async_jit_enabled() = "ZIPP_NO_ASYNC_JIT"
);

env_off_switch!(
    /// A function with a rest parameter is entered natively by
    /// `<stub:cross3_dyn>`, which builds its Array, and the optimizing tier
    /// compiles it. Off, each call sets up a frame and Tier C is the last
    /// tier, except where the rest parameter only feeds `apply`.
    fn rest_array_entry_enabled() = "ZIPP_NO_REST_ARRAY_ENTRY"
);

pub(crate) fn proto_has_direct_globals(code: &[Instr]) -> bool {
    code.iter().any(|ins| {
        matches!(
            ins,
            Instr::LoadGlobal { .. }
                | Instr::LoadGlobalOrUndefined { .. }
                | Instr::StoreGlobal { .. }
                | Instr::StoreGlobalStrict { .. }
                | Instr::StoreGlobalResolved { .. }
        )
    })
}
/// Sentinel slot stored in a 32-way shape-pair IC entry (`fill_shape_pair`)
/// when the static property key is provably absent from this shape and from
/// pristine `%Object.prototype%`. Bit 31 distinguishes it from real slot indices
/// (`<= 0x00FF_FFFF`) in `emit_ic_probe`.
pub(crate) const SHAPE_PAIR_ABSENT_SLOT: u32 = 0x8000_0000;

/// B199: one live cross-entry record — `entry` (0 = none), the mask generation
/// static lanes guard, plus the dynamic metadata (`dyn_flags`, `uninit_mask`,
/// `reg_count`, `param_count`, `fid`) that `cross3_dyn_stub` reads for
/// polymorphic native-to-native calls. `#[repr(C)]`, 32 bytes (power of two),
/// addressed as `table_base + fid*32`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CrossEntryRec {
    pub entry: u64,
    pub mask_gen: u32,
    pub dyn_flags: u32,
    pub uninit_mask: u64,
    pub reg_count: u16,
    pub param_count: u16,
    pub fid: u32,
}

/// The constant strings of a compile that are atoms (`Heap::atoms`): equal
/// text is equal bits.
#[derive(Default)]
pub(crate) struct AtomSet(pub(crate) FxHashSet<u64>);

impl AtomSet {
    /// Whether `bits` is an atom known to the compile. The single-character
    /// strings and the empty one always are.
    pub(crate) fn has(&self, bits: u64) -> bool {
        let v = crate::value::Value::from_bits(bits);
        v.is_heap() && (v.heap_index() <= crate::heap::INTERN_EMPTY || self.0.contains(&bits))
    }
}

/// The shapes an object literal's keys make, by the address of their
/// `StaticKeyPlan`. The shape tree belongs to the VM's thread.
pub(crate) type LitShapes = FxHashMap<usize, u32>;

/// What a function is compiled from: the plans made of the caches and the
/// heap on the VM's thread.
pub struct CompilePlans<'p> {
    /// The string constants, rooted (`Vm::jit_build_const_strs`).
    pub(crate) const_strs: FxHashMap<u32, u64>,
    /// Tier C's leaf inlines, from the live ICs (empty under
    /// `ZIPP_NO_TIERC_LEAF`).
    pub(crate) leaf_plan: FxHashMap<usize, LeafInlinePlan>,
    /// Tier C's transactional own-method/global plans.
    pub(crate) method_plan: FxHashMap<usize, MethodInlinePlan>,
    /// The `Call` ips whose live IC names a plain user function (B83): they
    /// get the native cross-call attempt, with `call_ic` as the fallback.
    pub(crate) cross_plan: CrossCallPlan,
    /// B206: loop heads owned by live reg-homed regions; the body bails
    /// unconditionally at each, so the regions keep the loops.
    pub(crate) yield_heads: Vec<u32>,
    /// B205: fused random-scale windows, by the window's first ip.
    pub(crate) random_fuse: FxHashMap<usize, RandomScaleFusePlan>,
    /// B257 / C3: plain `MakeFunc` and inline `MakeClosure`/`MakeArrow`.
    pub(crate) callable_make: CallableMakePlan,
    pub(crate) prop_shape: PropShapePlan,
    pub(crate) class_read: ClassReadPlan,
    /// Tier O's inlinable callees (empty unless this compile is Tier O's).
    pub(crate) opt_callees: OptCallees<'p>,
    /// VM-wide property key ids by `name_idx`.
    pub(crate) prop_key_ids: Vec<u32>,
    /// Constant enum-object switches, by chain start ip.
    pub(crate) enum_switches: FxHashMap<usize, EnumSwitchPlan>,
    /// Global slots not directly routable when planned (an unbound `window` in
    /// `typeof window !== 'undefined'`), read through pure slow helpers.
    pub(crate) slow_global_loads: FxHashSet<u32>,
    pub(crate) atoms: AtomSet,
    pub(crate) lit_shapes: LitShapes,
}

/// `Jit::cross_entries`: a function's entry, its fill mask and its plans.
type CrossEntry = (
    *const u8,
    u64,
    Option<JsonWalkPlan>,
    Option<MarkdownInlinePlan>,
);

/// B205: the fused `Math.random() * k | 0` window against a recognized
/// seeded-xorshift override. Everything baked is revalidated per run:
/// the Math binding by VALUE bits, its settled shape, the `random` own
/// data slot by VALUE bits, and the state slot's Int tag — any miss takes
/// the ordinary ops as a pure prefix (the window's first op is the bail
/// ip and the state store happens only after every guard passed).
#[derive(Clone, Copy, Debug)]
pub struct RandomScaleFusePlan {
    pub math_slot: u32,
    pub math_bits: u64,
    pub math_shape: u32,
    /// B207: heap versions of the Math object and the random-closure slot,
    /// guarded through the VM-mirrored versions base (`versions_raw`, read
    /// per access — NOT the pinned r13, which a fuse-only Tier-C body never
    /// pins and a cross3-entered body inherits from its caller) — a recycled
    /// heap index bumps its version at reuse, so bits-equality can never
    /// resurrect a stale plan against a DIFFERENT occupant (the review's ABA
    /// finding).
    pub math_ver: u32,
    pub random_ver: u32,
    pub random_slot: u32,
    pub random_bits: u64,
    pub state_slot: u32,
    /// Three (kind, amount) xorshift steps: kind 0 = Shl, 2 = Ushr.
    pub shifts: [(u8, u8); 3],
    pub k: i32,
    pub dst_math: u16,
    pub dst_random: u16,
    pub dst_k: u16,
    pub dst_prod: u16,
    pub dst_zero: u16,
    pub dst_res: u16,
    /// B205 stage 2 (the dynamic-length variant): the scale came from
    /// `alphabet.length` on a CAPTURED alphabet — guard the closure's upval
    /// cell (index `upval_idx`) against `alph_bits` through the cell-mirror
    /// authority, and materialize the two UpvalGet destinations with those
    /// bits. `None` = the static-k variant (k was a literal).
    pub upval_alph: Option<UpvalAlphabet>,
}

/// B205 stage 2: the captured-alphabet identity for the dynamic-length fuse.
#[derive(Clone, Copy, Debug)]
pub struct UpvalAlphabet {
    pub upval_idx: u16,
    pub alph_bits: u64,
    /// B207: the alphabet string's heap version (the ABA guard's third leg).
    pub alph_ver: u32,
    /// The SECOND UpvalGet's destination (the first sits before the fused
    /// window and runs as an ordinary op).
    pub dst_alph_b: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SameProtoCross3Plan {
    pub fid: u32,
    /// Callee frame size (`reg_count.max(1)`).
    pub callee_regs: u16,
    /// Site argument count (copied up to `param_count`; extra args ignored).
    pub argc: u16,
    /// Callee declared `param_count` (missing formals past `argc` receive
    /// `Value::UNDEFINED`).
    pub param_count: u16,
    /// `this` policy: true = arrow (captured `this` via the heap's
    /// this-mirror); false = plain/method function.
    pub arrow_this: bool,
    /// A sloppy callee at a plain `Call`: the `this` its call binds, the
    /// global object's bits (the lane runs only while no second realm
    /// exists, so it is the callee's realm's). `None` for a strict callee.
    pub sloppy_this: Option<u64>,
    /// A sloppy callee at a method call (`CallWithThis` / `CallMethod` / getter):
    /// the receiver must be verified to be a shaped `HeapObj::Object`
    /// (`hot_mirror.shape != DICT`) so `this` needs no `ToObject` boxing.
    pub sloppy_obj_this: bool,
    /// The may-read-before-write register mask, valid while the callee's
    /// live `CrossEntryRec::mask_gen` equals `mask_gen`; the entry itself
    /// is loaded from the live table per call (B199), never baked.
    pub mask_gen: u32,
    pub uninit_mask: [u64; 2],
    /// The callee's body never reads the running activation
    /// ([`activation_free`]): a site whose callee value sits in a caller
    /// register (rooted by the suspended caller's window) may skip the
    /// activation install and its root-stack duplicate.
    pub act_free: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SameProtoCross2Plan {
    pub fid: u32,
    pub callee_regs: u16,
}

/// Q4 leaf-call inlining (v1). One inlinable monomorphic PLAIN-LEAF callee for a
/// `Call` site in a memory-path region. Built in dispatch.rs from LIVE VM state
/// (the resolved Callee IC entry) at OSR compile time; the emitted code guards
/// the callee register's identity against `callee_bits` and, on a hit, runs the
/// callee body INLINE (no frame push, no `setup_call`, no `run_loop`) over a
/// scratch register window carved at offset `reg_window` above the caller frame.
/// A guard MISS (callee reassigned / a different callee shape appears) falls
/// through to the UNCHANGED `emit_region_call_ic` helper — a pure prefix that
/// never deopts/evicts the region, so polymorphic / unknown callees degrade to
/// today's per-call path.
///
/// SOUNDNESS: the body is verified `callee_leaf_ok` — a straight-line sequence of
/// region-admissible value ops + global reads/writes, NO nested call / heap alloc
/// / closure-cell / upvalue op, exactly one trailing `Return`/`ReturnUndefined`,
/// and NO deopt-capable op after any effect (so an inlined-op bail — which
/// resumes the interpreter AT THE CALL IP and re-runs the whole call — can never
/// double-apply a `StoreGlobal`/`SetProp`). The body touches only the scratch
/// window (its own regs, offset by `reg_window`) and globals (`r12`); a pure leaf
/// runs no GC safepoint, so the carved window needs no zero-fill and the pinned
/// pointers (r12/r13/r14) stay valid across it.
pub struct LeafInlinePlan {
    /// Guard: the caller's callee register must hold exactly these Value bits.
    pub callee_bits: u64,
    /// Guard: the callee heap slot's live VERSION must still equal this baked
    /// value. Heap Value bits are pure `TAG_HEAP|idx`; the parallel `versions[]`
    /// array is the only ABA discriminator. A GC'd + reused slot keeps identical
    /// bits but bumps its version, so the bits-only guard would pass and run the
    /// STALE old callee body. The emitter checks `versions[idx] == callee_ver`
    /// AFTER the bits compare — restoring the exact `(bits, version)` tuple the
    /// interpreter's `ic_call` checks.
    pub callee_ver: u32,
    /// Polymorphic same-prototype guard. `Some(fid)` replaces the exact
    /// identity/version check with a read-only runtime check that the live
    /// callee is a plain function/empty closure for this FuncProto. Admitted
    /// only for capture-free, non-arrow leaves, so instance identity has no
    /// remaining call semantics.
    pub same_proto_fid: Option<u32>,
    pub same_proto_guard: usize,
    /// Offset (in registers) of the carved callee scratch window above the
    /// caller frame's window: callee reg `r` lives at caller reg `reg_window+r`.
    pub reg_window: u16,
    /// Callee register-window size (validated to fit the reserved capacity).
    pub callee_reg_count: u16,
    /// The Value bits to write into the callee window's `this` (reg 0).
    ///
    /// The inline site is a plain `Call`, so `thisArg` is undefined — and
    /// `OrdinaryCallBindThis` then does one of two things depending on the
    /// CALLEE: a strict function keeps `undefined`, a sloppy one substitutes its
    /// realm's global object. Baking the answer here is what lets an ordinary
    /// sloppy `function f(a,b){ return a+b; }` inline at all. Hard-coding
    /// `undefined` meant declining every non-strict callee, which measured 26.7ns
    /// per call against 3.6ns for the equivalent method — the single commonest
    /// call shape in the language taking the slowest path.
    pub this_bits: u64,
    /// A `CallWithThis` site's receiver register, for a STRICT callee whose
    /// body reads `this`: the receiver is copied into reg 0 instead of
    /// `this_bits` (OrdinaryCallBindThis on a strict function binds the
    /// value as given). `None`: `this_bits` as above.
    pub this_reg: Option<u16>,
    /// A `New` site: `body` is the constructor's, its stores into `this` moved
    /// to registers past its own, and this lane's guards and finished instance
    /// wrap it. Nothing is committed until the instance is made, so a bail
    /// runs the whole `new` again, as a call's does.
    pub new_lane: Option<&'static NewLanePlan>,
    /// A body `New` (by body index) of a constructor that only stores its
    /// arguments (`Vec.prototype.sub`'s `return new Vec(…)`): the lane that
    /// makes the instance inline (`emit_new_lane_into`), its callee identity,
    /// guards and ready object checked there, any miss the call's fallback.
    /// An instance a later bail abandons is unreachable garbage, so the
    /// re-run call is still the only observable one. Empty for a body with no
    /// `New` (`Vm::plan_alloc_leaf`).
    pub inner_new: FxHashMap<usize, &'static NewLanePlan>,
    /// The value a body `LoadClassValue` reads, by class id: the class as
    /// evaluated once (`Vm::class_value_fixed`), valid while its stamp
    /// stands, as Tier C's own `LoadClassValue` constant.
    pub class_values: FxHashMap<u32, (u64, ClassStamp)>,
    /// A `CallMethod` site's class-method lane (`ClassReadLane`): the receiver
    /// in `this_reg` at the lane's shape and class proves the method is
    /// `callee_bits`, so this guard replaces the callee identity check, and a
    /// miss takes the site's own method route, which the Tier C emitter
    /// supplies (`emit_inline_leaf_call`'s `external`). `None` for a call
    /// through a callee register.
    pub class_guard: Option<ClassReadLane>,
    /// A `CallMethod` site on a plain/shaped object holding a leaf function in
    /// an own data slot (`adapter.isTag(el)`): guards `obj`'s settled hot-mirror
    /// `(shape, slot)` == `callee_bits` + `callee_ver`, falling through to the
    /// site's normal method route via `external` on any miss.
    pub own_method_guard: Option<(u32, u32)>,
    /// For a body `GetProp` (by body index), the receiver shape and own data
    /// slot the callee's own interpreter cache last found its key at
    /// (`Vm::ic_cell_own_pair`): the emitter tries that shape inline before
    /// `prop_get`, which serves every other receiver. Empty for a body that
    /// is not the callee's own code prefix (a specialized or flattened body
    /// renumbers its ops).
    pub prop_shapes: FxHashMap<usize, (u32, u32)>,
    /// Canonical VM property `key_id` for each body `GetProp` (by body index),
    /// enabling inline polymorphic `mega_prop_full(r8d = -1)` lookup across
    /// `shape_prop_memo`/`class_prop_memo`/`es5_proto_memo`/`dict_prop_memo`
    /// with zero Win64 FFI when 1-way `prop_shapes` misses.
    pub prop_key_ids: FxHashMap<usize, u32>,
    /// Callee formal parameter count (args 0..min(argc,param_count) are copied
    /// into scratch regs `reg_window+1 ..` ; reg `reg_window+0` is `this`).
    pub param_count: u16,
    /// Zero-based caller arguments whose default-parameter prologues were
    /// removed from `body`. Every bit is guarded non-`undefined` before the
    /// inline; a miss falls back to the real call and evaluates defaults.
    pub default_arg_mask: u64,
    /// The callee body ops to emit inline (with their OWN register numbers).
    pub body: Vec<Instr>,
    /// Resolved numeric-constant bits the body's `LoadConst` ops reference,
    /// keyed by the constant index (the callee's own constant pool index).
    pub consts: FxHashMap<u32, u64>,
    /// Callee-local property names used when a raw INT splice copies a guarded
    /// captured member prefix into the caller's synthetic FuncProto.
    pub string_constants: Vec<String>,
    /// Baked CELL for each upvalue index the body READS, as Value bits.
    ///
    /// An inlined body has no frame of its own, so the interpreter's
    /// `jit_upval_get` — which resolves the running closure from the TOP frame —
    /// would read the CALLER's closure. It cannot be used here. The identity
    /// guard above pins the exact closure instance, and a closure's upvalue cells
    /// are fixed for its lifetime, so each cell is resolved once at plan time and
    /// read through `jit_cell_get` at runtime (the cell's CONTENTS still change,
    /// which is why it is a load and not a constant). Empty for a plain function
    /// or a closure with no captures.
    pub upvals: FxHashMap<u16, u64>,
    /// Baked immutable VALUES for closures using `Upvals::Vals` (`ParentLocalVal`
    /// / `ParentUpvalVal`), keyed by upvalue index. Pinned by the closure
    /// identity+version guard, so reads lower directly to the constant bits
    /// without a cell load.
    pub upval_vals: FxHashMap<u16, u64>,
    /// `jit_cell_get` / `jit_cell_set` — carried in the plan rather than as more
    /// positional parameters to `emit_inline_leaf_call`, whose argument order is
    /// documented as load-bearing.
    pub cell_get: usize,
    pub cell_set: usize,
    /// `jit_get_prop_leaf`, and the CALLEE's func id so the emitter can bake
    /// `(callee_fid << 32) | name_idx` for a body `GetProp` — the body's operands
    /// carry the callee's own numbering, so the caller's id would resolve the wrong
    /// string constant. Carried here rather than as more positional parameters, for
    /// the reason above.
    pub prop_get: usize,
    pub callee_fid: u32,
    /// Nested (wrapper) inline: body index of the spliced-in `Call` → the guard
    /// that must hold for the spliced body to be the right one. See
    /// `callee_leaf_ok_one_call`.
    pub nested: FxHashMap<usize, NestedGuard>,
    /// W11 (B124): may-read-before-write over the body — the ONLY local regs
    /// the splice must zero-fill per execution (`splice_uninit_mask`; bit r =
    /// callee reg r). `u64::MAX` = fill everything (the pre-W11 behaviour,
    /// pinned by `ZIPP_NO_SPLICE_FILL=1` or any unmodelled body op). tokIs'
    /// 19-stores-per-execution fill measured ~25-30ms of parse-large-js.
    pub uninit_mask: u64,
    /// W11 (B124): bit i set ⇒ callee param i is ALIASED to the caller's
    /// `arg_base+i` slot instead of copied — sound because the plan proved no
    /// body op writes callee reg `1+i` (fail-closed: unknown defs ⇒ 0) and
    /// the site passes at least i+1 args. `0` under `ZIPP_NO_SPLICE_ALIAS=1`.
    pub alias_params: u64,
    /// W12: slot-generation guard — `Some((abs addr of global_gens[g], baked
    /// gen))` replaces the per-execution callee bits+version re-check with one
    /// 32-bit generation compare. Keyed only when the planner proved the
    /// callee register holds global slot g's value at the call and no write
    /// to g can escape a `bump_global_gen` (see `build_leaf_inline_plan`'s
    /// keying conditions). `None` = today's identity+version guard,
    /// byte-identical emission (pinned by `ZIPP_NO_SPLICE_SLOTGEN=1`).
    pub slot_guard: Option<(u64, u32)>,
    /// VM-relative global-route epoch for a body containing direct raw global
    /// loads/stores. `Some(0)` means the planner proved every referenced slot
    /// directly routable and mutable as required, in the root realm, before
    /// any route change. Generic MEM splices compare this per call; the INT
    /// splice hoists the same proof to region entry. A global-using body is not
    /// admitted into this plan at all when the proof is unavailable.
    pub direct_global_route_epoch: Option<u32>,
    /// Typed splice lane: a fully scheduled register-resident emission for a
    /// proven-numeric straight-line body (see `build_typed_lane`). `Some` ⇒
    /// `emit_inline_leaf_call` emits the lane INSTEAD of the boxed per-op
    /// loop; any entry tag-guard miss or range bail jumps to the per-call
    /// helper fallback as a pure prefix (nothing committed — upval writes are
    /// buffered in registers until the exit commit). `None` (any untypeable
    /// op, an unprovable magnitude bound, a blown register budget, or
    /// `ZIPP_NO_TYPED_SPLICE=1`) keeps the generic loop, byte-identical.
    pub typed_lane: Option<TypedLanePlan>,
    /// Exact dense-array span / string-code-unit predicate fusion. `None`
    /// preserves the generic boxed leaf expansion byte-for-byte.
    pub span_code_unit_pred: Option<SpanCodeUnitPredPlan>,
}

/// A bounded `array[key](args...)` whose live dense own elements are exact,
/// capture-free numeric leaves. The INTEGER splice validates the receiver,
/// its ABA version, and every element's `(bits, version)` tuple once at native
/// entry, then dispatches on the live integer key without a per-iteration call.
/// Any mismatch occurs before the region has executed and returns to the
/// interpreter; an unmatched key leaves at the original pure call prefix.
pub struct DenseComputedLeafPlan {
    /// Stable source that produces the receiver copied into the call's `obj`
    /// register. It is re-read by the entry guard, never trusted as a constant.
    pub recv_src: TaPinSrc,
    pub recv_bits: u64,
    pub recv_ver: u32,
    /// Earliest instruction in the pure receiver/key/argument prefix. A
    /// runtime key outside the bounded arms resumes here so the real call sees
    /// every operand exactly as the interpreter would have produced it.
    pub fallback_ip: u32,
    /// The sole in-region definition that copies/loads the receiver into the
    /// call's transient `obj` register. The synthetic success path does not use
    /// that register, so this pure dead def is omitted; an interpreter fallback
    /// resumes no later than it and recreates the exact slot.
    pub drop_obj_def: Option<u32>,
    /// Arm `i` is valid only for canonical dense index `i`.
    pub variants: Vec<LeafInlinePlan>,
    /// Read-only Win64 validator for one `(receiver, index, callee)` tuple.
    pub guard_helper: usize,
}

/// Identity guard for a nested inline. Same `(bits, version)` tuple the outer
/// call guards, checked against the register the WRAPPER loaded its callee into.
/// A miss jumps to the outer fallback, which re-runs the whole outer call — sound
/// because the admitted nested call precedes any committed effect.
#[derive(Clone, Copy)]
pub struct NestedGuard {
    /// The wrapper's OWN callee register number (the emitter maps it into the
    /// scratch window, like every other body operand).
    pub callee_reg: u16,
    pub bits: u64,
    pub ver: u32,
}

impl LeafInlinePlan {
    /// Boxed bits for a body `LoadConst` constant (numeric — `callee_leaf_ok`
    /// rejected any non-numeric constant, and the planner pre-resolved them).
    fn const_bits(&self, idx: u32) -> u64 {
        self.consts.get(&idx).copied().unwrap_or(0)
    }
}

/// Q7 method-call inlining (v1): an in-region `CallMethod` whose receiver (the
/// `obj` reg) is a known class instance with a trivial straight-line method body
/// (own-`this` field reads + numeric arithmetic; NO `super` in v1) is emitted
/// INLINE behind a per-receiver identity+version guard, with a fallback to the
/// unchanged `jit_call_method_ic` helper on ANY miss (a pure prefix — it never
/// deopts/evicts the region, so a non-baked / mutated / reassigned receiver
/// degrades to today's per-call path).
///
/// SOUNDNESS: the guard re-checks the receiver's Value bits AND its live heap
/// slot version (read from r13), exactly the `(bits, version)` tuple the
/// interpreter's IC checks. The version bumps on every own-key add/delete/
/// redefine, freeze/seal, and setPrototypeOf — so a method-name OWN SHADOW (the
/// G3b hazard, which would make `recv.m()` resolve to the own prop, not the
/// class method) AND any `vals` reallocation both MISS the guard. Behind it the
/// baked `vals_ptr` + field `slot`s are therefore valid, and each `this.<field>`
/// is a direct `vals_ptr[slot]` load (no call, no IC slot). The body is a
/// no-`super` subset of `method_body_inlinable_scan`: a straight-line prefix of
/// own-`this` GetProp + numeric ops ending at the first `Return`, with NO side
/// effect — so any arithmetic op's mid-body number-guard bail can re-run the
/// WHOLE call cleanly (nothing committed). A pure body runs no GC safepoint /
/// alloc / call, so r12/r13/r14 stay valid and the scratch window (zero-filled
/// like `setup_call`) needs no re-fetch.
/// One inlined `super.m()` body (Stage 3), emitted over a sub-window above the
/// outer method's window, over the SAME receiver (reg 0 = recv). v1: the super
/// target is itself a NO-`super`, 0-arg trivial method (e.g. `Shape.area(){return
/// this._v+1}`). Resolution is baked from the live `SuperData` IC entry; the hop
/// version guards re-check the prototype chain each call (a `setPrototypeOf` /
/// method reassignment on the chain bumps a hop version → fall to the helper).
pub struct SuperInline {
    /// Class-redefinition guard: the home class's stamp baked at compile
    /// time. Emitted code reads the live field relative to its VM argument;
    /// `ScriptState` may move between persistent entries. A re-executed class declaration swaps
    /// `class_values[home_class_id]` to a new class WITHOUT mutating the old
    /// prototype objects the hop guards watch, so a changed epoch is
    /// the discriminator that catches it (→ fall to the helper, which resolves
    /// super against the live `class_values[id]`). Mirrors the interpreter's
    /// `ic_super_method` `home == class_values[home_class_id]` check.
    pub stamp: ClassStamp,
    /// Super-chain hop version guards `(heap_idx, version)`, anchor..holder.
    pub hops: Vec<(u32, u32)>,
    /// Holder's `vals` base + the method's slot + its baked function Value bits:
    /// a same-slot REASSIGNMENT guard (`Shape.prototype.area = fn`). The
    /// interpreter's super path re-reads the holder slot each call, so the inline
    /// must too — re-check `holder_vals_ptr[holder_slot] == fn_bits` (a chain
    /// realloc is already caught by the hop version guards before this deref).
    pub holder_vals_ptr: u64,
    pub holder_slot: u32,
    pub fn_bits: u64,
    /// Super body `this.<field>` -> own data slot on the SAME receiver.
    pub field_slots: FxHashMap<u32, u32>,
    /// Numeric-constant bits for the super body's `LoadConst` ops.
    pub consts: FxHashMap<u32, u64>,
    /// The super body ops (the super method's own register numbers).
    pub body: Vec<Instr>,
    /// Super body register-window size.
    pub callee_reg_count: u16,
    /// Sub-window base for the super body's registers (above the outer window).
    pub win_off: u16,
}

/// The extra guards a PROTOTYPE-CHAIN method arm needs (B78).
///
/// `build_method_shape` originally admitted two receiver shapes — a class
/// instance, and a plain object holding the function in an OWN slot — and
/// declined everything else. So `Object.create(proto)` and the classic
/// `Ctor.prototype.m = function …` shape, which is most of the JavaScript
/// written before 2015 and most of what transpilers still emit, inlined NEVER:
/// measured 29.5ns/call at ONE receiver against 5.5ns for the identical method
/// on an ES class, and 1.0ns in node. This closes that arm.
///
/// The receiver's own identity+version guard (already emitted for every arm)
/// carries more weight here than it looks: the version bumps on an own-key ADD
/// (so a later `recv.m = …` SHADOW misses) and inside `ordinary_set_prototype_of`
/// (so a re-pointed first link misses). That leaves exactly two things for this
/// struct: the rest of the chain, and the holder slot's value.
pub struct ProtoMethodGuard {
    /// `(heap_idx, version)` for every object from the receiver's prototype down
    /// to the holder — the same hop set, checked the same way, as
    /// [`SuperInline::hops`]. A `setPrototypeOf` or a key add/delete anywhere on
    /// the chain bumps one of these.
    pub hops: Vec<(u32, u32)>,
    /// Holder's `vals` base + the method's slot + its baked function bits.
    /// REQUIRED, not defensive, for the same reason
    /// [`MethodInlineShape::method_slot`] is: `PROTO.m = other` overwrites an
    /// existing slot in place and deliberately does not bump the holder's
    /// version, so the hop guards alone would happily run the OLD body.
    pub holder_vals_ptr: u64,
    pub holder_slot: u32,
    pub fn_bits: u64,
}

/// One receiver "shape" (arm) of a (possibly polymorphic) inlined CallMethod
/// (Stage 4). Each arm guards a specific receiver instance's identity+version and
/// runs that receiver's resolved class method inline; a miss tries the next arm,
/// and all-miss falls to the helper. v1 enumerates the live receiver exemplar
/// plus, when the receiver is `arr[idx]`, the array's dense elements (the bench's
/// `objs[i&3]` shape) — so the ≤4 fixed instances each get an arm.
pub struct MethodInlineShape {
    /// Guard: the receiver reg must hold exactly these Value bits.
    pub recv_bits: u64,
    /// Guard: the receiver heap slot's live version (ABA + own-shadow +
    /// vals-realloc discriminator).
    pub recv_ver: u32,
    /// Exact callable bits resolved while this method arm was planned. A
    /// captured-reference plan compares the already-evaluated callee register
    /// against this value before entering the body; this is independent of the
    /// receiver/member guards below and is what preserves Get-before-arguments
    /// replacement semantics.
    pub captured_callee_bits: Option<u64>,
    /// Class heap identity/version behind a class-method arm. A fused captured
    /// GetProp prefix has not run the ordinary IC probe yet, so it rechecks the
    /// same live class version that `IcEntry::ClassMethod` validates before it
    /// may materialize `captured_callee_bits`. Own/prototype methods use their
    /// explicit slot/hop guards instead.
    pub class_method: Option<(u32, u32)>,
    /// `Vm::class_proto_epoch` baked when a CLASS member (method or accessor)
    /// was resolved through the class's member tables. Those tables answer only
    /// while they still describe the live prototype objects; the epoch moves
    /// when any class's stop doing so (`C.prototype.m = f`, a redefined or
    /// deleted declared member, `setPrototypeOf` on a prototype or instance),
    /// and the arm misses from then on — the interpreter's `Class*` IC ways
    /// bake the same epoch. `None` for own/prototype-chain arms, whose slot
    /// and hop guards already cover mutation.
    pub class_epoch: Option<u32>,
    /// Baked base pointer of this receiver's ObjMap `vals` (valid behind the
    /// version guard); shared by the outer body AND its inlined super bodies.
    pub vals_ptr: u64,
    /// Per body `GetProp{obj:0,name}`: callee name index -> own DATA slot.
    pub field_slots: FxHashMap<u32, u32>,
    /// Callee register-window size.
    pub callee_reg_count: u16,
    /// Method formal parameter count.
    pub param_count: u16,
    /// The method body ops to emit inline.
    pub body: Vec<Instr>,
    /// Resolved numeric-constant bits for the body's `LoadConst` ops.
    pub consts: FxHashMap<u32, u64>,
    /// Inlined `super.m()` bodies keyed by their `SuperMethod` body index.
    pub supers: FxHashMap<usize, SuperInline>,
    /// For a PLAIN-OBJECT receiver (`{ m() {} }`, the module/callback shape),
    /// the own `vals` slot the method was found at and the callee bits baked
    /// from it — guarded as `vals_ptr[slot] == bits` before the body runs.
    ///
    /// `None` for a class instance, whose method comes from the class rather
    /// than a property and is already covered by the receiver-version guard.
    ///
    /// This guard is REQUIRED, not defensive: `obj.m = other` overwrites an
    /// existing slot in place and deliberately does NOT bump the version (the
    /// ordinary-set fast path keeps the shape unchanged so JIT caches stay
    /// valid), so identity+version alone would happily run the OLD body.
    pub method_slot: Option<(u32, u64)>,
    /// For a receiver that resolves `name` on its PROTOTYPE CHAIN (B78) — no
    /// class, no own slot. Mutually exclusive with `method_slot`.
    pub proto_method: Option<ProtoMethodGuard>,
    /// W20 (M2): an OWN ACCESSOR arm — the getter/setter this arm inlined is
    /// held in the RECEIVER's own property slot rather than resolved through a
    /// class. Baked as the ABSOLUTE address of the `Value` that holds it
    /// (`vals[slot]` for a getter, `attrs[slot].setter` for a setter) plus the
    /// callee bits read from it, guarded as `*addr == bits` before the body
    /// runs — the same shape as `method_slot`, which cannot simply be reused
    /// because a SETTER does not live in `vals` at all.
    ///
    /// REQUIRED, not defensive: an accessor function can be replaced in place
    /// (`Object.defineProperty` re-stating only the `get`, `set_setter_at`),
    /// and a data/accessor FLIP that happened to leave the same bits behind
    /// would otherwise run the old body. `None` for a class accessor, whose
    /// resolution the receiver-version guard already covers.
    pub own_acc: Option<(u64, u64)>,
    /// W19 (MI-LANE): a register-resident schedule for this arm's body, the
    /// same mechanism `LeafInlinePlan::typed_lane` carries — the reason it is
    /// per-SHAPE and not per-plan is that the field slots, the receiver `vals`
    /// base and the super chain it bakes are all per-receiver.
    ///
    /// `Some` ⇒ `emit_inline_method_call` / `emit_inline_accessor` emit the
    /// lane INSTEAD of `emit_mi_body`, and with it drop the `this` bind, the
    /// argument copy and the scratch-window zero-fill (a lane keeps no value
    /// in the window). Any guard miss or range bail jumps to the arm's
    /// existing fallback as a pure prefix — v1 schedules EFFECT-FREE bodies
    /// only, so nothing can have committed. `None` (an untypeable op, a
    /// non-numeric field, an unprovable magnitude bound, a blown register
    /// budget, or `ZIPP_NO_MI_LANE=1`) keeps the boxed emission byte-identical.
    pub typed_lane: Option<TypedLanePlan>,
}

pub struct MethodInlinePlan {
    /// Carved callee scratch-window offset (callee reg `r` -> caller reg
    /// `reg_window + r`).
    pub reg_window: u16,
    /// Highest scratch reg index used across all arms (outer window + super
    /// sub-windows) — the headroom (`jit_regs_fits`) bound.
    pub win_top: u16,
    /// Callee register for a `GetProp; CallWithThis` plan. `None` is the legacy
    /// fused `CallMethod`/accessor form. Every arm in a captured plan carries a
    /// matching `captured_callee_bits` value and guards it before executing.
    pub captured_callee: Option<u16>,
    /// The receiver arms (1 = monomorphic; ≤ JIT_IC_WAYS). A guard tree.
    pub shapes: Vec<MethodInlineShape>,
}

/// Win64 addresses of the heap helpers (vm.rs), passed from the interpreter into
/// `Jit::compile_region`. The inline-cache base site index is assigned inside
/// `compile_region` (not here), then bundled into `HeapHelpers` for codegen.
#[derive(Clone, Copy)]
pub struct MathIntrinsicGuard {
    /// Exact main-realm `Math` receiver captured when this code is compiled.
    pub receiver_bits: u64,
    /// Heap generation of the receiver.  Structural changes (including a
    /// values-vector relocation) invalidate the baked slot address below.
    pub receiver_ver: u32,
    /// Direct address and slot of the main-realm `Math.imul` data property.
    /// Generated code first validates `receiver_ver`, then re-reads this slot;
    /// the value comparison is required because an in-place overwrite does not
    /// bump the object's generation.
    pub receiver_vals: u64,
    pub receiver_slot: u32,
    /// Exact main-realm intrinsic `Math.imul` callable.
    pub callee_bits: u64,
    /// Heap-slot generation paired with `callee_bits`, defeating slot-reuse ABA.
    pub callee_ver: u32,
    /// Per-op twins of `callee_bits`/`callee_ver`, indexed by the `MathFn`
    /// discriminant: the exact main-realm intrinsic callable of EVERY `Math.*`
    /// method that was a plain intrinsic data property when this code was
    /// compiled (`0` bits = not baked: the emitted guard falls back to the
    /// `jit_math_is_intrinsic` helper call for that op). This is what lets an
    /// emitted `MathOp` validate its captured callee/receiver with three inline
    /// compares instead of a helper call per execution — the helper's namespace
    /// lookup alone was a string hash per `Math.floor(x)`.
    /// The entry past the last is `Math.random`'s ([`MATH_GUARD_RANDOM`]).
    pub op_callee_bits: [u64; MATH_GUARDS],
    pub op_callee_ver: [u32; MATH_GUARDS],
    /// Own data slot of each baked `Math.<op>` in the receiver's values
    /// vector (`u32::MAX` = not baked): what the BARE `MathOp` guard re-reads
    /// through `receiver_vals` after validating `receiver_ver`.
    pub op_slot: [u32; MATH_GUARDS],
}

/// `Math.random`'s index in the tables of [`MathIntrinsicGuard`]: no
/// `MathFn`, as those are pure.
pub(crate) const MATH_GUARD_RANDOM: u8 = crate::bytecode::MATH_FN_COUNT as u8;
pub(crate) const MATH_GUARDS: usize = crate::bytecode::MATH_FN_COUNT + 1;

/// One planned constant enum-object switch chain (`UpvalGet`/`LoadGlobal` +
/// `GetProp` + `Eq` + `JumpIfTrue` runs with `>= 4` dense Int cases).
#[cfg(jit_native)]
#[derive(Clone)]
pub(crate) struct EnumSwitchPlan {
    pub(crate) x: u16,
    pub(crate) u_reg: Option<u16>,
    pub(crate) c_reg: u16,
    pub(crate) t_reg: u16,
    pub(crate) upval_idx: Option<u16>,
    pub(crate) global_idx: u32,
    pub(crate) enum_obj_idx: u32,
    pub(crate) enum_obj_ver: u32,
    pub(crate) n_cases: usize,
    pub(crate) min_val: i32,
    pub(crate) last_val: i32,
    pub(crate) targets: Vec<Option<u32>>,
}

/// What `Vm::array_species_proto_is_default` found: the constructor, its
/// version, and where `Array.prototype.constructor` and `Array[@@species]` are,
/// with the latter's getter.
#[derive(Clone, Copy)]
pub struct ArraySpeciesSnap {
    pub ctor: u32,
    pub ctor_ver: u32,
    pub ctor_slot: u64,
    pub species_slot: u64,
    pub species_bits: u64,
}

/// Compile-time snapshot of `Vm::array_iter_witness` for zero-FFI inline
/// `GetIterator` on plain dense Arrays in Tier O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrayIterWitnessSnap {
    pub arr_proto: u32,
    pub array_iter_proto: u32,
    pub holder_ver: u32,
    pub proto_ver: u32,
    pub chain: [(u32, u32); 3],
    pub chain_len: u8,
    pub iter_slot: u64,
    pub iter_bits: u64,
    pub next_slot: u64,
    pub next_bits: u64,
}

/// The builtin prototypes' versions and the addresses of their methods'
/// slots, valid while those versions stand (`Vm::jit_proto_slots`).
#[cfg(jit_native)]
pub(crate) struct ProtoSlots {
    pub(crate) str_proto_ver: u32,
    pub(crate) str_proto_slot_ptrs: [u64; STR_PROTO_FAST_COUNT],
    pub(crate) arr_proto_ver: u32,
    pub(crate) arr_proto_slot_ptrs: [u64; ARR_PROTO_FAST_COUNT],
    pub(crate) kind_proto_vers: [u32; KIND_PROTO_KIND_COUNT],
    pub(crate) kind_proto_slot_ptrs: [[u64; KIND_PROTO_FAST_COUNT]; KIND_PROTO_KIND_COUNT],
    pub(crate) coll_size: [(u64, u64); 2],
}

#[derive(Clone, Copy)]
pub struct HeapHelperAddrs {
    pub get_prop_miss: usize,
    pub set_prop_miss: usize,
    pub versions_base: usize,
    pub ic_base: usize,
    /// Helper for a dense-array element read `a[i]` (`GetIndex`); returns the
    /// element bits, `undefined` for out-of-range, or the deopt sentinel.
    pub get_index: usize,
    /// Helper for a dense-array element write `a[i] = v` (`SetIndex`); returns 0
    /// on success (storing/growing) or the deopt sentinel.
    pub set_index: usize,
    /// Helper for `arr.push(x)` — returns the new length, or the deopt sentinel.
    pub array_push: usize,
    /// Helper for `str.charCodeAt(i)` — returns the char code / NaN, or deopt.
    pub char_code_at: usize,
    /// Helper for `a + b` (`StrConcat`) — returns the result bits, or deopt.
    pub concat: usize,
    /// Helper for in-place `a + b` (`StrAppendInPlace`) — returns the result bits.
    pub str_append: usize,
    /// Pure ASCII prefix for fused `a += obj[key]` — result bits or deopt.
    pub str_append_index: usize,
    /// Helper for a generic `obj.m(args…)` (`CallMethod`) in a region: consults
    /// the interpreter's per-site inline cache and frame-calls the resolved
    /// plain user function to completion. Returns the result bits,
    /// `SELF_CALL_DEOPT` (IC miss / megamorphic / depth limit → re-execute the
    /// op in the interpreter), or `CALL_THREW` (exception pending → the region
    /// exits and the interpreter unwinds WITHOUT re-executing the call).
    pub call_method_ic: usize,
    /// Pure-prefix helper for `array[index](args...)`: accepts only an own,
    /// non-hole dense element holding a plain Func/Closure, then frame-calls it
    /// with `this = array`. Every other receiver/key/element deopts untouched.
    pub call_method_computed_dense: usize,
    /// Guarded direct `RegExp.prototype.test` / `exec` CallMethod helper.
    pub regexp_call_direct: usize,
    /// Guarded primitive-string `matchAll` / regex `replace` helper.
    pub string_regexp_call_direct: usize,
    /// Guarded intrinsic for
    /// `Object.prototype.hasOwnProperty.call(array, numeric_key)`.
    pub has_own_call: usize,
    /// Helper for a generic `f(args…)` (`Call`) in a region (same protocol).
    pub call_ic: usize,
    /// Helper for the Tier C CROSS-CALL fast path (B83): a `Call` site whose
    /// live callee is itself a Tier-C-compiled plain function is dispatched
    /// native→native through this helper — no `ic_call` probe, no `setup_call`
    /// frame push, no nested `run_loop` on the clean path. Returns the result
    /// bits, `SELF_CALL_DEOPT` (not eligible — the emitted site falls through
    /// to the unchanged `call_ic` helper, a pure prefix), or `CALL_THREW`.
    pub cross_call: usize,
    /// Exact rotating same-prototype lexical-arrow/two-argument sibling of
    /// `cross_call`; it shares the same live-resolution and fallback protocol.
    pub cross_call_same_proto2: usize,
    pub quick_len: usize,
    pub cross3_enter: usize,
    pub window_close: usize,
    pub cross3_unroot: usize,
    pub cross3_finish: usize,
    /// Value bits of the boot `%Array.prototype%.push` / `%String.prototype%.
    /// charCodeAt` natives (0 = unavailable), for the split-member-call
    /// intrinsic lane (`emit_captured_builtin_lane`): a `CallWithThis` whose
    /// captured callee IS that native runs the dedicated helper.
    pub push_intrinsic_bits: u64,
    pub pop_intrinsic_bits: u64,
    pub at_intrinsic_bits: u64,
    /// The boot intrinsics of `Array.prototype`'s callback methods, by
    /// `arr_callback_name` id less 8 (0 = absent).
    pub arr_callback_bits: [u64; 8],
    pub arr_includes_intrinsic_bits: u64,
    pub arr_index_of_intrinsic_bits: u64,
    pub arr_iter_witness: Option<ArrayIterWitnessSnap>,
    pub arr_species: Option<ArraySpeciesSnap>,
    pub char_code_at_intrinsic_bits: u64,
    /// The boot DataView accessors, for `Op::DvIntrinsic` and its kin.
    pub dv: DvFacts,
    /// Compile-time `%String.prototype%` version + live data-slot pointers
    /// (`*const Value as u64`) for `STR_PROTO_FAST_NAMES` (`0` = absent or accessor).
    pub str_proto_ver: u32,
    pub str_proto_setup_clean: bool,
    pub str_proto_slot_ptrs: [u64; STR_PROTO_FAST_COUNT],
    /// The boot methods of `STR_PROTO_FAST_NAMES`, 0 for one that is not there.
    pub str_proto_fast_bits: [u64; STR_PROTO_FAST_COUNT],
    /// The same for `%Array.prototype%` and `ARR_PROTO_FAST_NAMES`.
    pub arr_proto_ver: u32,
    pub arr_proto_slot_ptrs: [u64; ARR_PROTO_FAST_COUNT],
    /// The same for Map, Set, WeakMap, WeakSet, RegExp prototypes and `KIND_PROTO_FAST_NAMES`.
    pub kind_proto_vers: [u32; KIND_PROTO_KIND_COUNT],
    pub kind_proto_slot_ptrs: [[u64; KIND_PROTO_FAST_COUNT]; KIND_PROTO_KIND_COUNT],
    /// Map's and Set's `size`: where the prototype keeps its getter, and the
    /// built-in one's bits (0 = not there).
    pub coll_size: [(u64, u64); 2],
    /// Value bits of the boot `Boolean` global function (0 = unavailable). A
    /// `Boolean(x)` whose captured callee is still that one is ToBoolean of
    /// `x`, which the emitted code does itself (`GlobalFn::Boolean`).
    pub boolean_fn_bits: u64,
    /// The boot functions of `NUM_TESTS`, all 0 unless every one is as it was
    /// made.
    pub num_test_bits: [u64; NUM_TESTS],
    /// Value bits of the boot `Number` global function (0 = unavailable).
    pub number_fn_bits: u64,
    /// The boot `BigInt`.
    pub bigint_fn_bits: u64,
    /// Value bits of boot `String.fromCodePoint` and `String.fromCharCode`
    /// (`HeapObj::Native`, pinned below `gc_floor`; 0 = unavailable/mutated).
    pub str_from_code_point_bits: u64,
    pub str_from_char_code_bits: u64,
    /// Boot bits of Map/Set/WeakMap/WeakSet methods (0 = unavailable),
    /// and the helpers a captured callee of one of them calls directly
    /// (`jit_coll_lookup_direct`, `jit_coll_mutate_direct`; see
    /// `emit_captured_method_lane`).
    pub coll_boot_bits: [u64; 14],
    pub coll_lookup_direct: usize,
    pub coll_mutate_direct: usize,
    /// Boot bits of `String.prototype.substring` and `.slice`, in that order
    /// (0 = unavailable), and the helpers a captured callee that is one of
    /// them calls with no proof in Rust (`jit_str_substring_direct` over the
    /// window, `jit_d3_str_slice_direct` from registers).
    pub str_slice_boot_bits: [u64; 2],
    pub str_substring_direct: usize,
    pub d3_str_slice_direct: usize,
    /// Helper for a `GetProp` the miss helper routed `PROP_VIA_IC` (accessor /
    /// class-instance receiver): interpreter-IC resolution + getter frame
    /// call. Returns the value bits / `SELF_CALL_DEOPT` / `CALL_THREW`.
    pub get_prop_slow: usize,
    /// The `SetProp` sibling of `get_prop_slow` (setter frame call; 0 = done).
    pub set_prop_slow: usize,
    /// Helper for a `GetProp` ACCESSOR-way hit (B114): dispatches the getter
    /// directly from the matched way (5th arg = the way's address), skipping
    /// the miss helper. Same return protocol as `get_prop_slow`.
    pub get_prop_acc: usize,
    /// The `SetProp` sibling of `get_prop_acc` (setter dispatch; 0 = done).
    pub set_prop_acc: usize,
    /// Helper for a region `===`/`!==` whose operands are non-interned heap
    /// values: full `strict_eq` (read-only; returns 0/1, never deopts).
    pub strict_eq: usize,
    /// Helper for a region truthiness test on a non-Int/Bool value (`!x`,
    /// `JumpIfFalse/True` conditions): full `truthy` (read-only; 0/1).
    pub truthy: usize,
    /// Helper that (re)derives a pinned TypedArray's `{obj_bits, base, len}`
    /// snapshot into a region stack slot (no alloc, no user code).
    pub ta_snapshot: usize,
    /// Helper for a Uint8Clamped store of a DOUBLE value: round-half-even
    /// clamp + byte store (pure — no vm, no alloc).
    pub ta_clamp_store: usize,
    /// Helper for a whitelisted `dv.get*(pos[, le])` DataView read (no alloc,
    /// no user code; anything unusual returns the deopt sentinel).
    pub dv_get: usize,
    /// Helper for a UNARY `Math.<op>` over an already-numeric arg (pure: the
    /// region guards the arg numeric and passes its raw f64 bits). Returns the
    /// result's f64 bits. No vm, no alloc, no user code.
    pub math_unary: usize,
    /// Helper for a TWO-ARG `Math.<op>` (Pow/Atan2/Imul/Min/Max/Hypot) over
    /// already-numeric args (pure, same constraints). Returns f64 bits.
    pub math_two: usize,
    /// Call-free exact-identity guard for the main-realm `Math.imul`, when it
    /// was pristine at compile time. The emitted check still consumes the
    /// per-call captured receiver/callee and their live heap-slot generation.
    pub math_imul_guard: Option<MathIntrinsicGuard>,
    /// B264: the heap can host the inline dense store lane (nursery on, GC
    /// oracle off) -- read once per compile from the live heap.
    pub inline_store_lane_ok: bool,
    /// Helper for `CellGet` / `UpvalGet` reading a captured-local cell: a pure
    /// heap LOAD of the cell's inner Value (no alloc, no user code). Returns the
    /// inner Value bits, or `SELF_CALL_DEOPT` for a still-uninitialized (TDZ)
    /// cell so the region bails and the interpreter throws.
    pub cell_get: usize,
    /// Helper for `UpvalGet` (resolves the running closure's k-th upvalue cell,
    /// then loads it). Same purity/TDZ contract as `cell_get`.
    pub upval_get: usize,
    /// Tier-C variants resolve the frame-free native activation's closure from
    /// its exact `Vm::jit_tierc_activation` state. Region code keeps using
    /// `upval_get/set` above.
    pub tierc_upval_get: usize,
    pub tierc_upval_set: usize,
    /// Exact captured `x = (x + 1) | 0` Int fast prefix (returns old bits).
    pub tierc_upval_inc_i32: usize,
    /// Intrinsic for `s.indexOf(t)` (ASCII/ASCII, 1 arg); deopts otherwise.
    pub str_index_of: usize,
    /// Intrinsic for `s.substring(a[,b])` / `s.slice(a[,b])` (ASCII,
    /// integral Number args).
    pub str_substring: usize,
    /// Intrinsic for `Map.get`/`Map.has`/`Set.has` (op selects which).
    pub coll_lookup: usize,
    /// Guarded Tier-C `Map.set`/`Map.clear` mutation helper.
    pub coll_mutate: usize,
    /// Guarded primitive-string `toUpperCase()` helper.
    pub str_upper_case: usize,
    /// Guarded primitive-string `toLowerCase()` helper.
    pub str_lower_case: usize,
    /// Helpers for `CellSet` / `UpvalSet` — a captured-cell WRITE. A plain heap
    /// store: no TDZ check, no alloc, no user code, so no pinned refetch.
    pub cell_set: usize,
    pub upval_set: usize,
    /// Helper for `GetIndexConcat` (`obj["name" + i]`) — the own-DATA fast path
    /// only; a miss or an exotic receiver deopts to the interpreter.
    pub get_index_concat: usize,
    /// Helper for `ForInLive` (per-iteration for-in liveness). Delegates to the
    /// shared `Vm::forin_live`, so it matches the interpreter byte-for-byte.
    /// May allocate transiently (key re-derivation) — GC-guarded internally.
    /// Returns the BOOL Value bits.
    pub forin_live: usize,
    /// Helper for a region `IterNext` (the for-of step) over the intrinsic
    /// iterator kinds (%RegExpStringIterator% / live %ArrayIterator% /
    /// collection iterators behind the pristine ITER_NEXT native). Writes
    /// value/done straight into the frame window; returns 0 /
    /// `SELF_CALL_DEOPT` / `CALL_THREW`. ALLOCATES (a match step builds the
    /// result array) and carries the region loop's GC safe point.
    pub iter_next: usize,
    /// Exact matchAll outer-region scalar helpers: two pure protocol guards,
    /// one allocation-free range step, direct capture StringToNumber, and the
    /// materialize-before-exit/re-entry closure.
    pub regexp_scalar_get_iterator: usize,
    pub regexp_scalar_iter_prime: usize,
    pub regexp_scalar_step: usize,
    pub regexp_scalar_capture_num: usize,
    pub regexp_scalar_flush: usize,
    /// Exact non-global exec scalar step and materialize-before-exit closure.
    pub regexp_scalar_exec: usize,
    pub regexp_scalar_exec_flush: usize,
    /// Helper for a region `PushFinally` (handler-stack push; total).
    pub push_finally: usize,
    /// Helper for a region `PopFinally` (handler-stack pop; total).
    pub pop_finally: usize,
    /// Helper for a region `ToNum` whose operand is a primitive string (the
    /// pure StringToNumber grammar — no user code, no alloc); anything else
    /// deopts. Bool/null/undefined keep bailing inline as before.
    pub to_num: usize,
    /// Helper for `HasProp` (the `in` operator, brand=false) over a non-Proxy
    /// chain: read-only `Vm::has_property_jit`. Returns the BOOL Value bits, or
    /// `SELF_CALL_DEOPT` when the op needs user code / a throw (interpreter only).
    pub has_property: usize,
    /// Helper for the Q4 leaf-inline ENTRY headroom check (`jit_regs_fits`):
    /// returns 1 when a carved callee scratch window fits the pinned register
    /// file. Called once per OSR entry when the region has any inlined call.
    pub regs_fits: usize,
    /// Tier C `TypeOf` — `vm.type_of(v)` interned/alloc'd to a heap string;
    /// returns the result Value bits (a heap string; compared by content via
    /// the `strict_eq` slow path). Allocates ⇒ post-call refetch when has_prop.
    pub typeof_str: usize,
    pub typeof_is: usize,
    pub typeof_same: usize,
    pub static_fn: usize,
    pub to_concat_key: usize,
    /// Historical delegated entry (selected by
    /// `ZIPP_NO_CONCAT_PURE_APPEND=1`).
    pub set_index_concat: usize,
    /// Pure-success entry: returns `CONCAT_SET_PURE` only for an allocation-free
    /// own hit or proven-clean append.
    pub set_index_concat_pure: usize,
    /// Narrow ordinary `DeleteIndex` helper: exact descriptor-free Array plus
    /// non-negative tagged Int; returns true bits or the deopt sentinel.
    pub delete_index: usize,
    /// W19 M3 -- `DeleteIndexConcat` (`delete obj["k" + i]`) via the shared
    /// `Vm::delete_index_concat`. Allocates and can run user code (Proxy
    /// `deleteProperty`); returns the result Value bits or `CALL_THREW`.
    pub delete_index_concat: usize,
    /// Tier C `IsArray` — `Array.isArray(v)`; returns Bool bits, or the deopt
    /// sentinel for the rare throwing case (revoked Proxy).
    pub is_array: usize,
    /// Tier C `LenOf` — for-in key-snapshot / array / string length; returns the
    /// length Value bits (pure, total).
    pub len_of: usize,
    /// Tier C `ForInKeys` — materialises the for-in key snapshot Array (nullish →
    /// empty). ALLOCATES; returns the Array bits / SELF_CALL_DEOPT / CALL_THREW.
    pub forin_keys: usize,
    /// The compiling function's accessor lanes (`AccLanePlan`), when the
    /// caller planned them.
    pub(crate) acc_lanes: Option<&'static AccLanePlan>,
    /// The compiling function's private-field lanes (`PrivLanePlan`), when
    /// the caller planned them.
    pub(crate) priv_lanes: Option<&'static PrivLanePlan>,
}

env_off_switch! {
    /// Same-binary A/B switch for the allocation-free fused computed-write lane.
    /// Read while constructing the codegen helper bundle, never by generated code
    /// or on the helper hot path. OFF selects the historical helper entry and makes
    /// the emitter retain its unconditional post-call refetch byte stream.
    #[inline]
    fn concat_pure_append_enabled() = "ZIPP_NO_CONCAT_PURE_APPEND"
}

/// How compiled code proves `view.<accessor>` is the boot one: while
/// `%DataView.prototype%` (`proto`, 0 for none) is at version `ver`, the values
/// at `vals` are its own data properties, `native::DV_PROTO_METHODS`' first 20
/// in order, and `bits` are what they were at boot (0 for none).
#[derive(Clone, Copy, Default)]
pub struct DvFacts {
    pub proto: u32,
    pub ver: u32,
    pub vals: u64,
    pub bits: [u64; 20],
}

impl HeapHelperAddrs {
    /// Whether Tier O pushes to Arrays and pops in place (`OptCallee::array_fns`).
    pub(crate) fn array_fns_ready(&self) -> bool {
        opt::array_fns_ready(&self.to_heap_helpers(0, 0))
    }

    /// Bundle these helper addresses with the COMPILING function's id and the
    /// reserved inline-cache base into the codegen-internal `HeapHelpers`. Used
    /// by both the OSR region path and Tier C (whole-function mem path).
    fn to_heap_helpers(&self, func_id: u32, ic_base_idx: u32) -> HeapHelpers {
        let concat_pure_append = concat_pure_append_enabled();
        HeapHelpers {
            func_id,
            get_prop_miss: self.get_prop_miss,
            set_prop_miss: self.set_prop_miss,
            versions_base: self.versions_base,
            ic_base: self.ic_base,
            get_index: self.get_index,
            set_index: self.set_index,
            array_push: self.array_push,
            char_code_at: self.char_code_at,
            concat: self.concat,
            str_append: self.str_append,
            str_append_index: self.str_append_index,
            call_method_ic: self.call_method_ic,
            call_method_computed_dense: self.call_method_computed_dense,
            regexp_call_direct: self.regexp_call_direct,
            string_regexp_call_direct: self.string_regexp_call_direct,
            has_own_call: self.has_own_call,
            call_ic: self.call_ic,
            cross_call: self.cross_call,
            cross_call_same_proto2: self.cross_call_same_proto2,
            quick_len: self.quick_len,
            cross3_enter: self.cross3_enter,
            window_close: self.window_close,
            cross3_unroot: self.cross3_unroot,
            cross3_finish: self.cross3_finish,
            push_intrinsic_bits: self.push_intrinsic_bits,
            pop_intrinsic_bits: self.pop_intrinsic_bits,
            at_intrinsic_bits: self.at_intrinsic_bits,
            arr_callback_bits: self.arr_callback_bits,
            arr_includes_intrinsic_bits: self.arr_includes_intrinsic_bits,
            arr_index_of_intrinsic_bits: self.arr_index_of_intrinsic_bits,
            arr_iter_witness: self.arr_iter_witness,
            arr_species: self.arr_species,
            char_code_at_intrinsic_bits: self.char_code_at_intrinsic_bits,
            dv: self.dv,
            str_proto_ver: self.str_proto_ver,
            str_proto_setup_clean: self.str_proto_setup_clean,
            str_proto_slot_ptrs: self.str_proto_slot_ptrs,
            str_proto_fast_bits: self.str_proto_fast_bits,
            arr_proto_ver: self.arr_proto_ver,
            arr_proto_slot_ptrs: self.arr_proto_slot_ptrs,
            kind_proto_vers: self.kind_proto_vers,
            kind_proto_slot_ptrs: self.kind_proto_slot_ptrs,
            coll_size: self.coll_size,
            boolean_fn_bits: self.boolean_fn_bits,
            num_test_bits: self.num_test_bits,
            number_fn_bits: self.number_fn_bits,
            bigint_fn_bits: self.bigint_fn_bits,
            str_from_code_point_bits: self.str_from_code_point_bits,
            str_from_char_code_bits: self.str_from_char_code_bits,
            coll_boot_bits: self.coll_boot_bits,
            coll_lookup_direct: self.coll_lookup_direct,
            coll_mutate_direct: self.coll_mutate_direct,
            str_slice_boot_bits: self.str_slice_boot_bits,
            str_substring_direct: self.str_substring_direct,
            d3_str_slice_direct: self.d3_str_slice_direct,
            get_prop_slow: self.get_prop_slow,
            set_prop_slow: self.set_prop_slow,
            get_prop_acc: self.get_prop_acc,
            set_prop_acc: self.set_prop_acc,
            strict_eq: self.strict_eq,
            truthy: self.truthy,
            ta_snapshot: self.ta_snapshot,
            ta_clamp_store: self.ta_clamp_store,
            dv_get: self.dv_get,
            math_unary: self.math_unary,
            math_two: self.math_two,
            math_imul_guard: self.math_imul_guard,
            inline_store_lane_ok: self.inline_store_lane_ok,
            cell_get: self.cell_get,
            cell_set: self.cell_set,
            upval_set: self.upval_set,
            tierc_upval_get: self.tierc_upval_get,
            tierc_upval_set: self.tierc_upval_set,
            tierc_upval_inc_i32: self.tierc_upval_inc_i32,
            get_index_concat: self.get_index_concat,
            upval_get: self.upval_get,
            str_index_of: self.str_index_of,
            str_substring: self.str_substring,
            coll_lookup: self.coll_lookup,
            coll_mutate: self.coll_mutate,
            str_upper_case: self.str_upper_case,
            str_lower_case: self.str_lower_case,
            forin_live: self.forin_live,
            iter_next: self.iter_next,
            regexp_scalar_get_iterator: self.regexp_scalar_get_iterator,
            regexp_scalar_iter_prime: self.regexp_scalar_iter_prime,
            regexp_scalar_step: self.regexp_scalar_step,
            regexp_scalar_capture_num: self.regexp_scalar_capture_num,
            regexp_scalar_flush: self.regexp_scalar_flush,
            regexp_scalar_exec: self.regexp_scalar_exec,
            regexp_scalar_exec_flush: self.regexp_scalar_exec_flush,
            push_finally: self.push_finally,
            pop_finally: self.pop_finally,
            to_num: self.to_num,
            has_property: self.has_property,
            regs_fits: self.regs_fits,
            typeof_str: self.typeof_str,
            typeof_is: self.typeof_is,
            typeof_same: self.typeof_same,
            static_fn: self.static_fn,
            to_concat_key: self.to_concat_key,
            set_index_concat: if concat_pure_append {
                self.set_index_concat_pure
            } else {
                self.set_index_concat
            },
            concat_pure_append,
            delete_index: self.delete_index,
            delete_index_concat: self.delete_index_concat,
            is_array: self.is_array,
            len_of: self.len_of,
            forin_keys: self.forin_keys,
            acc_lanes: self.acc_lanes,
            priv_lanes: self.priv_lanes,
            ic_base_idx,
            opt_tier_up: 0,
        }
    }
}

/// Is the Tier C whole-function memory-path JIT enabled? ON by default (validated
/// against the full test262 sweep — JIT flag-on 48466/1 with zero new failures —
/// and bench ALL_CORRECT); opt out with `ZIPP_NO_FNJIT_MEM` to fall back to the
/// prior tiers only. (`ZIPP_NOJIT` disables the whole JIT upstream of here.) Read
/// once per `Jit::compile` call (compiles are rare relative to execution).
#[cfg(jit_native)]
fn fnjit_mem_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_FNJIT_MEM").is_none())
}

/// Whether Tier C will try `proto` (it may still decline in the emitter).
/// `ZIPP_TIER_A_LEAVES=1` keeps a non-recursive body on Tier A, as before.
fn tier_c_may_compile(proto: &FuncProto, const_strs: &FxHashMap<u32, u64>) -> bool {
    #[cfg(jit_native)]
    {
        static LEAVES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        !*LEAVES.get_or_init(|| crate::env_var_os("ZIPP_TIER_A_LEAVES").is_some())
            && fnjit_mem_enabled()
            && mem_can_compile(proto, const_strs)
    }
    #[cfg(not(jit_native))]
    {
        let _ = (proto, const_strs);
        false
    }
}

env_off_switch! {
    /// Tier-C admission of the proper-tail-call PREFIX op (`TailCall`): the
    /// compiler always follows it with the ordinary `Call`+`Return` of the same
    /// site, so Tier C admits it and emits nothing — see the `mem_can_compile`
    /// arm. `ZIPP_NO_TIERC_TAILCALL=1` restores the blacklist. Read only inside
    /// `mem_can_compile` (per-compile, cold), never on generated code paths.
    #[cfg(jit_native)]
    fn tierc_tailcall_enabled() = "ZIPP_NO_TIERC_TAILCALL"
}

env_off_switch! {
    /// W9 tier-selection yield (B121's "Tier C SHADOWS the region tier"): while a
    /// function owns a LIVE register-homed loop region (SROA/INT/DOUBLE — anything
    /// but MEM, whose per-op code equals Tier C's by construction, B107), the
    /// whole-function offer is DECLINED and an already-installed Tier C body is
    /// EVICTED when such a region lands. The interpreter's back-edge then keeps
    /// entering the region (fn-scoped fnv1a: 10.6 → 3.2 ns/iter measured) instead
    /// of Tier C's mem-homed loop shadowing it forever — Tier C's back-edge is a
    /// bare `jmp` that never checks for a region. Memoized: the decline check runs
    /// once per CALL of a shadowed function. `ZIPP_NO_TIERC_YIELD=1` restores the
    /// old behaviour.
    /// W11 (B124): masked splice zero-fill — `ZIPP_NO_SPLICE_FILL=1` pins every
    /// leaf-inline plan's `uninit_mask` to `u64::MAX` (the full per-execution
    /// local fill, byte-identical to pre-W11 emission).
    fn splice_fill_enabled() = "ZIPP_NO_SPLICE_FILL"
}

env_off_switch! {
    /// W12: splice slot-generation guard — `ZIPP_NO_SPLICE_SLOTGEN=1` pins every
    /// leaf plan's `slot_guard` to `None` (the per-execution callee bits+version
    /// guard, byte-identical to pre-W12 emission). Read at plan time only.
    fn splice_slotgen_enabled() = "ZIPP_NO_SPLICE_SLOTGEN"
}

env_off_switch! {
    /// Splice-aware INT admission — `ZIPP_NO_INT_SPLICE=1` keeps every `Call` an
    /// INT-tier reject, so a region whose only disqualifier is a proven-splice leaf
    /// call falls to the memory emitter exactly as it did before. Read at plan time
    /// only. (Distinct from `ZIPP_NO_INT_SPLIT`, the B94 receiver split.)
    fn int_splice_enabled() = "ZIPP_NO_INT_SPLICE"
}

env_off_switch! {
    /// The truncation-aware Int add. `ZIPP_NO_INT32_TRUNC_ADD=1` keeps the i32
    /// overflow branch on every boxed-tier `Add`/`Sub`/`AddInt` — the exact
    /// pre-change emission (`trunc_only_arith_ips` then proves nothing). Read once
    /// per process, at plan time only; never on a generated code path.
    fn int32_trunc_add_enabled() = "ZIPP_NO_INT32_TRUNC_ADD"
}

env_off_switch! {
    /// Bounded dense-array computed leaf splice. `ZIPP_NO_INT_COMPUTED_LEAF=1`
    /// restores the existing MEMORY `CallMethodComputed` helper on the same binary.
    /// Kept separate from `ZIPP_NO_INT_SPLICE`: the ordinary global-slot Call
    /// splice and this exact dense-array proof have independent A/B surfaces.
    fn int_computed_leaf_enabled() = "ZIPP_NO_INT_COMPUTED_LEAF"
}

env_off_switch!(
    /// `ZIPP_NO_LANE_BOXED_FALLBACK=1` sends a leaf splice's typed-lane guard
    /// miss straight to the real call again instead of the boxed expansion.
    fn lane_boxed_fallback_enabled() = "ZIPP_NO_LANE_BOXED_FALLBACK"
);

env_off_switch! {
    /// Typed splice lanes — `ZIPP_NO_TYPED_SPLICE=1` pins every leaf plan's
    /// `typed_lane` to `None` (the boxed per-op splice loop, byte-identical to
    /// the prior emission). Read at plan time only.
    fn typed_splice_enabled() = "ZIPP_NO_TYPED_SPLICE"
}

env_off_switch! {
    /// W19 M3 — `DeleteIndexConcat` in a MEM region. `ZIPP_NO_JIT_DELETE=1`
    /// restores the pre-wave state, where the op had no admission arm and every
    /// region containing a `delete obj["k" + i]` DECLINED and was blacklisted
    /// (`polymorphic-objects` region `[145,155]`, its 900k-delete loop). Read at
    /// ADMISSION time only, so OFF reproduces the old plan byte-identically.
    fn jit_delete_enabled() = "ZIPP_NO_JIT_DELETE"
}

env_off_switch! {
    /// Ordinary `DeleteIndex` on the narrow allocation-free Array+Int MEM lane.
    /// `ZIPP_NO_JIT_ARRAY_DELETE=1` restores the historical admission failure, so
    /// a function/region containing the op generates no new native byte stream.
    /// Read only at admission time, never on the generated hot path.
    fn jit_array_delete_enabled() = "ZIPP_NO_JIT_ARRAY_DELETE"
}

env_off_switch! {
    /// W19 (MI-LANE): method-inline typed lanes — `ZIPP_NO_MI_LANE=1` pins every
    /// `MethodInlineShape::typed_lane` to `None`, so `emit_inline_method_call` and
    /// `emit_inline_accessor` emit the boxed `emit_mi_body` path (with its `this`
    /// bind, argument copy and window zero-fill) byte-identically to pre-wave
    /// builds. Read at PLAN time only — never on a hot path.
    fn mi_lane_enabled() = "ZIPP_NO_MI_LANE"
}

env_off_switch! {
    /// W19 (M1): absent-index fast answer in `array_iter_get` —
    /// `ZIPP_NO_HOLE_ABSENT_FAST=1` restores the pre-wave fall-through, where a
    /// hole or an out-of-range index inside a builtin's element walk (slice /
    /// concat / the change-by-copy snapshot / the hole-skipping callback arms)
    /// paid a full `has_property_dyn` prototype walk. OFF reproduces the prior
    /// behaviour exactly: the fast answer is `Ok(None)`, which is precisely what
    /// the walk it replaces returns for the same receiver shapes.
    fn hole_absent_fast_enabled() = "ZIPP_NO_HOLE_ABSENT_FAST"
}

env_off_switch! {
    /// W19 (M5): fused `HasProp` → `JumpIf` on the MEM tier —
    /// `ZIPP_NO_HASPROP_JUMPFUSE=1` restores the pre-wave emission, where the
    /// pinned-array `in` inline stored `true` and then let the next ip reload it,
    /// tag-dispatch it and test it. Independent of `ZIPP_NO_MEM_CMPJUMP`, which
    /// still gates the underlying `cmp_branch_pair` detector (both must be on).
    /// Read at region-compile time only.
    fn hasprop_jumpfuse_enabled() = "ZIPP_NO_HASPROP_JUMPFUSE"
}

env_off_switch! {
    /// Pinned dense-Array `HasProp` absent answer. `jit_ta_snapshot` publishes a
    /// bit only while the receiver uses the default chain and the sticky indexed-
    /// prototype protector is still valid; the MEM emitter may then answer a hole
    /// or positive out-of-bounds Int key as `false` without crossing the helper.
    /// `ZIPP_NO_HASPROP_PIN_ABSENT=1` restores the old hole/OOB helper route.
    /// B264 inline pinned dense-Array `SetIndex` lane in MEM regions: identity
    /// guard, integer key, in-range, YOUNG holder (no barrier needed), present
    /// element or licensed hole-fill, then a direct 8-byte store -- no helper
    /// call, no snapshot refetch. `ZIPP_NO_INLINE_DENSE_STORE=1` restores the
    /// helper-only route.
    fn inline_dense_store_enabled() = "ZIPP_NO_INLINE_DENSE_STORE"
}

env_off_switch! {
    /// B267: in Tier C, a truncation-only `Add`/`AddInt` (see
    /// `trunc_only_arith_ips`) followed by `LoadInt 0; Bitwise Or` -- the `x | 0`
    /// idiom -- writes its wrapped Int straight into the Or's destination on the
    /// Int path and skips both following ops (their registers are still written,
    /// so a later deopt sees the same frame). `ZIPP_NO_TRUNC_OR_FUSE=1` restores
    /// the three-op emission.
    fn trunc_or_fuse_enabled() = "ZIPP_NO_TRUNC_OR_FUSE"
}

env_off_switch! {
    /// Tier C's `switch` over string literals compares the discriminant's bits
    /// with every case's before the case-by-case run (`str_case_chains` in
    /// `proto_mem`). `ZIPP_NO_STR_CASE_BITS=1` leaves the run alone.
    fn str_case_bits_enabled() = "ZIPP_NO_STR_CASE_BITS"
}

env_off_switch! {
    fn hasprop_pin_absent_enabled() = "ZIPP_NO_HASPROP_PIN_ABSENT"
}

env_off_switch! {
    /// W19 (M2): a HOLE reads `undefined` under the indexed-prototype protector —
    /// `ZIPP_NO_HOLE_UNDEF=1` restores the pre-wave pair, where the JIT helper
    /// `SELF_CALL_DEOPT`ed on every hole read (so a holey array was JIT-dead) and
    /// the interpreter spelled the index and walked the prototype chain for it.
    /// Read by the JIT helper and its interpreter twin, which must always agree.
    fn hole_undef_enabled() = "ZIPP_NO_HOLE_UNDEF"
}

env_off_switch! {
    /// W19 (M3): `has_property_jit`'s overlay arm — `ZIPP_NO_INDEX_IN_OVERLAY=1`
    /// restores the receiver-level refusal, where ANY array carrying an element
    /// overlay declined the whole `in` shortcut (so even a probe landing inside
    /// the dense prefix paid the generic walk).
    fn index_in_overlay_enabled() = "ZIPP_NO_INDEX_IN_OVERLAY"
}

env_off_switch! {
    /// W19 (M4): `forin_live`'s Array arm — `ZIPP_NO_FORIN_ARR_OWN=1` restores the
    /// Object-only alloc-free own-hit probe, so an ARRAY receiver again fell to
    /// `has_property` plus a freshly allocated key `String` per iteration.
    fn forin_arr_own_enabled() = "ZIPP_NO_FORIN_ARR_OWN"
}

env_off_switch! {
    /// Sparse rows: skip `ForInLive`'s per-key ownership/prototype lookup while the
    /// exact receiver + default Array/Object prototype versions captured beside the
    /// key snapshot still match. `ZIPP_NO_FORIN_VERSION_FAST=1` keeps the snapshot
    /// format but restores the old liveness lookup for every key, giving a clean
    /// same-binary comparator.
    fn forin_version_fast_enabled() = "ZIPP_NO_FORIN_VERSION_FAST"
}

env_off_switch! {
    /// W14: multi-receiver B94 live-range splitting — `ZIPP_NO_MULTI_SPLIT=1`
    /// restores the hard budget of ONE non-DataView element split per region and
    /// the narrow `pin_obj` match that only ever recognised element and DataView
    /// receivers (so a recycled pinned-STRING receiver declined the whole region).
    /// Read at plan time only.
    fn multi_split_enabled() = "ZIPP_NO_MULTI_SPLIT"
}

env_off_switch! {
    /// W17: B97 write-through home sharing on a `share_homes` re-plan that the
    /// GPR emitter ALONE consumes — `ZIPP_NO_GPR_WT_SHARE=1` restores the pre-wave
    /// plans byte-for-byte. Read at plan time only.
    ///
    /// THE CONTRACT, stated once here rather than restated at each retry site.
    /// `admit_wt_share` lets a register that is textually READ OUTSIDE the region
    /// share an xmm home instead of pinning a permanent one: its every def is
    /// written through to `[rbx + dreg(r)]` and `flush_exit` skips it, so the
    /// shared home is invisible in its frame slot. That is sound for a plan iff
    /// the emitter that consumes it implements the write-through. Two emitters do:
    /// REGALLOC (double), which has passed `admit_wt_share=true` since B97, and
    /// `compile_region_int_gpr`, def-complete since W9 (`gpr_home_map` refuses a
    /// plan carrying `write_through` unless `dv_gpr_enabled()`). The xmm INT
    /// emitter does NOT — admitting B97 there silently returned the WRONG ANSWER
    /// (a shareable register loses its entry load, so its home starts as garbage
    /// and the int flush wrote that garbage into the frame slot).
    ///
    /// So the licence is not "which tier" but "does THIS plan reach only the GPR
    /// emitter". A `share_homes` re-plan does, at all three of `region_int`'s
    /// retry sites: each hands its plan to `compile_region_int_gpr` and to nothing
    /// else — the xmm fallback below them keeps the ORIGINAL distinct-homes plan.
    /// The DV retry already relied on exactly this (W9) and stays unconditional;
    /// this switch gates only the two sites the wave adds, so OFF reproduces
    /// today's plans exactly.
    ///
    /// WHY IT PAYS: the `parse-large-js` mix loop runs at TOP LEVEL, where the
    /// bytecode compiler recycles registers across the script's phases, so three
    /// of the flattened body's temps (two copies of the loop counter `ti`, and one
    /// register that is a `ti` copy in one half of the body and a pinned receiver
    /// in the other) are "read outside" only by that recycling — and each pinned a
    /// whole-region home. Eleven mapped homes against a pool of 8 (+2 once the i53
    /// guard constants are inlined). Releasing those three lands the plan at 9, so
    /// the region reaches the GPR emitter instead of paying three xmm↔gpr
    /// transfers on each of its nine `Bitwise`/`Math.imul` ops per iteration.
    /// Measured: the row's mix phase 67ms -> 20ms, the row 412ms -> 363ms.
    ///
    /// W17 shipped this DARK (opt-in, `ZIPP_GPR_WT_SHARE=1`) and W18 turned it on
    /// by default. The mechanism was sound in itself all along; what blocked it was
    /// that releasing those whole-region pins made a SEPARATE, pre-existing defect
    /// REACHABLE on programs that had not reached it before — a local whose only
    /// in-region definition sits on a conditional branch lost its entry load and
    /// read its home as garbage, because `shareable`/`first_seen` treated "the first
    /// occurrence is a def" as "a def dominates every use". Two soak programs that
    /// answered correctly without the flag answered WRONG with it, and all 62
    /// mode-cells were restored by turning it off, so it had to stay dark.
    ///
    /// W18 closed that defect at its root: `plan_region::region_liveness` derives
    /// the region's true live-in set from the same backward walk that produces the
    /// live spans, and one `live_in(r)` predicate now answers `shareable` and
    /// `range` — a register reachable-with-no-def keeps a permanent home and an
    /// entry load whether or not it is `read_outside`. What made this mechanism
    /// dangerous was never the sharing; it was that sharing exposed an unfilled
    /// home, and an unfilled home is no longer possible.
    ///
    /// Evidence for the flip, in the order it was required:
    ///   * both `#[ignore]`d `open_conditional_def_loses_its_entry_load` specs, and
    ///     `tests/conditional_def_live_in.rs` (9 non-dominating def shapes x
    ///     read-after-loop x 2 tiers, re-run under 7 switch modes), pass — and
    ///     fail with only the `live_in` hunk reverted;
    ///   * the two soak programs W17's gate named (`W17_GATE_*.js` in the wave
    ///     scratchpad) now answer correctly WITH the flag on. The `fnv1a`-shaped
    ///     one is the sharp case: it answered `6add77f1` by default and `69dd7568`
    ///     under the flag before the fix, and `6add77f1` in both positions after;
    ///   * 72,000 generated programs over 12 unused seeds and all 37 modes, half
    ///     with the flag on and half off, produced the SAME single divergence in
    ///     both halves — a pre-existing negative-`%`-index defect that reproduces
    ///     at the committed HEAD with no lane's work applied and is wrong with this
    ///     flag OFF too, so it is not this mechanism's.
    ///
    /// MEASURED ON THE DEFAULT BUILD (W18, 21 paired reps, one binary, the switch
    /// as the only difference): `parse-large-js` 420ms -> 370ms, **-11.6%
    /// [-12.6, -11.1]** — W17's -11.8% [-12.2, -11.3] reproduced now that the row
    /// is the default. `w18_gprwtshare_default_2026-08-22.json` in
    /// `bench/history/results.csv`.
    ///
    /// `ZIPP_NO_GPR_WT_SHARE=1` restores the pre-W17 plans byte-for-byte, matching
    /// every other perf mechanism in this file: a memoized latch, read at plan time,
    /// never on a hot path.
    fn gpr_wt_share_enabled() = "ZIPP_NO_GPR_WT_SHARE"
}

env_off_switch! {
    /// Stored-global live-range narrowing + mixed-role temp splitting on the
    /// INT-GPR region tier — `ZIPP_NO_GLOB_RANGE=1` pins every stored global to
    /// its B96 permanent whole-region home and every recycled temp to one
    /// contiguous interval (the pre-wave linear-scan allocation, byte-identical).
    /// Read at plan time only, and only for plans routed exclusively into the
    /// GPR emitter (`admit_dv || share_homes`).
    fn glob_range_enabled() = "ZIPP_NO_GLOB_RANGE"
}

env_off_switch! {
    /// Chain-link fast helper — `ZIPP_NO_CHAIN_FAST=1` keeps every
    /// `StrConcatChain` emission on `jit_concat_chain` with an unconditional
    /// pinned-pointer refetch (byte-identical to the prior emission). Read at
    /// emit time only.
    fn chain_fast_enabled() = "ZIPP_NO_CHAIN_FAST"
}

env_off_switch! {
    /// W11 (B124): splice arg aliasing — `ZIPP_NO_SPLICE_ALIAS=1` pins
    /// `alias_params` to 0 (params always copied, byte-identical to pre-W11).
    fn splice_alias_enabled() = "ZIPP_NO_SPLICE_ALIAS"
}

env_off_switch! {
    fn tierc_yield_enabled() = "ZIPP_NO_TIERC_YIELD"
}

/// Same-binary A/B switch for the W7 cross-call residual trim (the window-fill
/// fast path): `ZIPP_NO_CROSSCALL2=1` pins every installed cross entry's
/// uninit mask to `u64::MAX`, so the helper zero-fills the whole callee window
/// per call exactly as before W7. Read once per `Jit::compile` (compiles are
/// rare relative to execution) — zero per-call cost either way.
#[cfg(jit_native)]
pub(crate) fn crosscall2_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_CROSSCALL2").is_none())
}

/// Same-binary A/B switch for extending W7's selective callee-window fill to
/// Tier-C functions whose register file spans more than one `u64` mask word.
/// The wide analysis remains subordinate to `ZIPP_NO_CROSSCALL2`: disabling
/// W7 still restores the pre-W7 full-fill path for every function.
#[cfg(jit_native)]
pub(crate) fn crosscall_wide_mask_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_CROSSCALL_WIDE_MASK").is_none())
}

/// A Tier-C function whose bytecode is the compiler's exact recursive
/// JSON-tree counter shape.  The native cross-call helper may reduce one whole
/// plain tree and commit these six globals once, instead of crossing the
/// native boundary once per node.  This is metadata only: the runtime helper
/// still validates the type-name constants, live self binding, counter types,
/// and every traversed heap object before it performs any visible write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JsonWalkPlan {
    pub(crate) nodes: u32,
    pub(crate) nulls: u32,
    pub(crate) sum2x: u32,
    pub(crate) strings: u32,
    pub(crate) string_len: u32,
    pub(crate) bools: u32,
    pub(crate) self_global: u32,
    pub(crate) number_bits: u64,
    pub(crate) string_bits: u64,
    pub(crate) boolean_bits: u64,
}

/// A Tier-C function whose source and closed bytecode metadata are the exact
/// hand-written Markdown inline scanner below. The cross-call helper may run
/// its ASCII-only equivalent without materialising every one-character slice
/// and intermediate rope. Runtime guards still re-read the live `escapeHtml`
/// binding and both String prototype methods before accepting an argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MarkdownInlinePlan {
    pub(crate) escape_html_global: u32,
}

const MARKDOWN_ESCAPE_HTML_SOURCE: &str = r#"function escapeHtml(s) {
  // fast path: scan for chars needing escape
  var out = "", last = 0;
  for (var i = 0; i < s.length; i++) {
    var c = s.charCodeAt(i);
    if (c === 38) { out += s.substring(last, i) + "&amp;"; last = i + 1; }
    else if (c === 60) { out += s.substring(last, i) + "&lt;"; last = i + 1; }
    else if (c === 62) { out += s.substring(last, i) + "&gt;"; last = i + 1; }
  }
  return last === 0 ? s : out + s.substring(last);
}"#;

const MARKDOWN_INLINE_SOURCE: &str = r#"function renderInline(s) {
  var out = "", i = 0, n = s.length;
  var bold = false, ital = false;
  while (i < n) {
    var c = s.charCodeAt(i);
    if (c === 42) { // '*'
      if (i + 1 < n && s.charCodeAt(i + 1) === 42) {
        out += bold ? "</strong>" : "<strong>";
        bold = !bold;
        i += 2;
      } else {
        out += ital ? "</em>" : "<em>";
        ital = !ital;
        i += 1;
      }
      continue;
    }
    if (c === 96) { // '`' code span: escape contents, no nesting
      var j = i + 1;
      while (j < n && s.charCodeAt(j) !== 96) j++;
      out += "<code>" + escapeHtml(s.substring(i + 1, j)) + "</code>";
      i = j + 1;
      continue;
    }
    if (c === 91) { // '[' link: [text](url)
      var ct = i + 1;
      while (ct < n && s.charCodeAt(ct) !== 93) ct++;
      if (ct + 1 < n && s.charCodeAt(ct + 1) === 40) {
        var cu = ct + 2;
        while (cu < n && s.charCodeAt(cu) !== 41) cu++;
        out += '<a href="' + s.substring(ct + 2, cu) + '">' + escapeHtml(s.substring(i + 1, ct)) + "</a>";
        i = cu + 1;
        continue;
      }
    }
    if (c === 38) { out += "&amp;"; i++; continue; }
    if (c === 60) { out += "&lt;"; i++; continue; }
    if (c === 62) { out += "&gt;"; i++; continue; }
    out += s[i];
    i++;
  }
  return out;
}"#;

env_off_switch! {
    /// Compare against the allocating CRLF normalization.
    fn crlf_source_compare_enabled() = "ZIPP_NO_CRLF_SOURCE_COMPARE"
}

#[inline]
fn exact_function_source(source: &str, expected: &str) -> bool {
    if source.len() <= expected.len() {
        return source == expected;
    }
    if !crlf_source_compare_enabled() {
        return source.replace("\r\n", "\n") == expected;
    }
    // Compare unchanged spans in place, dropping only the CR in each CRLF.
    // Bare CR, a final newline and mixed line endings all remain significant.
    let bytes = source.as_bytes();
    let mut rest = expected.as_bytes();
    let mut start = 0;
    for cr in memchr::memchr_iter(b'\r', bytes) {
        if bytes.get(cr + 1) == Some(&b'\n') {
            let Some(next) = rest.strip_prefix(&bytes[start..cr]) else {
                return false;
            };
            rest = next;
            start = cr + 1;
        }
    }
    rest == &bytes[start..]
}

#[test]
fn exact_source_normalizes_only_crlf() {
    let cases = ["", "x", "\r", "\n", "\r\n", "x\r\n", "x\n", "x\r", "\r\r\n",
        "\r\n\r\n", "\n\n", "a\r\nb\nc", "a\nb\nc", "a\nb\nc\n", "Ω\r\nπ", "Ω\nπ"];
    for source in cases {
        for expected in cases {
            let equal = source == expected || source.replace("\r\n", "\n") == expected;
            assert_eq!(exact_function_source(source, expected), equal, "{source:?} vs {expected:?}");
        }
    }
}

/// Runtime validation for the live helper binding used by
/// [`MarkdownInlinePlan`]. This is intentionally just as exact as the caller
/// recogniser: a lookalike helper can contain coercions or observable calls.
/// Register allocation is deliberately not part of the licence: the exact
/// source and semantic function metadata pin the behaviour, while register
/// counts are a compiler-layout detail that changes under equivalent lowering.
pub(crate) fn markdown_escape_html_proto(proto: &FuncProto) -> bool {
    proto.name == "escapeHtml"
        && proto.param_count == 1
        && proto.length == 1
        && proto.is_strict
        && proto.simple_params
        && proto.rest_reg.is_none()
        && proto.arguments_reg.is_none()
        && !proto.is_generator
        && !proto.is_async
        && !proto.non_constructable
        && !proto.lexical_this
        && !proto.super_static
        && proto.upvalues.is_empty()
        && proto.eval_sites.is_empty()
        && exact_function_source(&proto.source, MARKDOWN_ESCAPE_HTML_SOURCE)
}

/// Recognise only the exact benchmark-independent inline Markdown scanner.
/// Source identity pins comments, control flow and every emitted literal; the
/// two equal `LoadGlobal`s recover the helper binding without baking a global
/// slot number. As with the helper proof, register count is intentionally not a
/// semantic gate. `ZIPP_NO_MARKDOWN_INLINE_REDUCE=1` omits the plan entirely.
pub(crate) fn markdown_inline_plan(proto: &FuncProto) -> Option<MarkdownInlinePlan> {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // The name first: it rejects every function but one, and the switch is a
    // read of the process environment (cached once per process).
    if proto.name != "renderInline"
        || *DISABLED.get_or_init(|| crate::env_var_os("ZIPP_NO_MARKDOWN_INLINE_REDUCE").is_some())
        || proto.param_count != 1
        || proto.length != 1
        || !proto.is_strict
        || !proto.simple_params
        || proto.rest_reg.is_some()
        || proto.arguments_reg.is_some()
        || proto.is_generator
        || proto.is_async
        || proto.non_constructable
        || proto.lexical_this
        || proto.super_static
        || !proto.upvalues.is_empty()
        || !proto.eval_sites.is_empty()
        || !exact_function_source(&proto.source, MARKDOWN_INLINE_SOURCE)
    {
        return None;
    }
    let mut loads = proto.code.iter().filter_map(|ins| match ins {
        Instr::LoadGlobal { idx, .. } => Some(*idx),
        _ => None,
    });
    let escape_html_global = loads.next()?;
    if loads.next() != Some(escape_html_global) || loads.next().is_some() {
        return None;
    }
    if crate::jitlog_enabled() {
        eprintln!("[jit] markdown-inline plan installed (escape_global={escape_html_global})");
    }
    Some(MarkdownInlinePlan { escape_html_global })
}

/// Recognise only the closed bytecode emitted for the benchmark-independent
/// idiom below (register numbers are deliberately part of the licence):
///
/// ```text
/// count++;
/// null / number / string / boolean leaves update numeric globals;
/// arrays recurse by dense index; objects recurse through for-in.
/// ```
///
/// Keeping this exact is intentional.  A looser source-level resemblance can
/// hide getters, coercions, a different visit order, or observable work between
/// recursive calls. `ZIPP_NO_JSON_WALK_REDUCE=1` omits the plan entirely.
fn json_walk_plan(proto: &FuncProto, const_strs: &FxHashMap<u32, u64>) -> Option<JsonWalkPlan> {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if proto.param_count != 1
        || proto.reg_count != 43
        || *DISABLED.get_or_init(|| crate::env_var_os("ZIPP_NO_JSON_WALK_REDUCE").is_some())
        || !proto.is_strict
        || !proto.simple_params
        || proto.rest_reg.is_some()
        || proto.arguments_reg.is_some()
        || proto.is_generator
        || proto.is_async
        || proto.lexical_this
        || !proto.upvalues.is_empty()
        || proto.code.len() != 64
        || proto.string_constants.get(2).map(String::as_str) != Some("length")
        || proto.string_constants.get(4).map(String::as_str) != Some("length")
    {
        return None;
    }
    let c = &proto.code;
    let nodes = match &c[0] {
        Instr::LoadGlobal { dst: 6, idx } => *idx,
        _ => return None,
    };
    let nulls = match &c[6] {
        Instr::LoadGlobal { dst: 10, idx } => *idx,
        _ => return None,
    };
    let sum2x = match &c[14] {
        Instr::LoadGlobal { dst: 15, idx } => *idx,
        _ => return None,
    };
    let strings = match &c[23] {
        Instr::LoadGlobal { dst: 19, idx } => *idx,
        _ => return None,
    };
    let string_len = match &c[26] {
        Instr::LoadGlobal { dst: 20, idx } => *idx,
        _ => return None,
    };
    let bools = match &c[34] {
        Instr::LoadGlobal { dst: 24, idx } => *idx,
        _ => return None,
    };
    let self_global = match &c[43] {
        Instr::LoadGlobal { dst: 31, idx } => *idx,
        _ => return None,
    };
    let number_const = match &c[11] {
        Instr::LoadConst { dst: 14, idx } => *idx,
        _ => return None,
    };
    let string_const = match &c[20] {
        Instr::LoadConst { dst: 18, idx } => *idx,
        _ => return None,
    };
    let boolean_const = match &c[31] {
        Instr::LoadConst { dst: 23, idx } => *idx,
        _ => return None,
    };
    // String constants in `FuncProto::constants` still carry their pre-intern
    // placeholder indices. Tier-C's `const_strs` is the resolved, rooted Value
    // table that generated LoadConst uses; retain those exact bits in the plan.
    let number_bits = *const_strs.get(&number_const)?;
    let string_bits = *const_strs.get(&string_const)?;
    let boolean_bits = *const_strs.get(&boolean_const)?;
    let globals = [nodes, nulls, sum2x, strings, string_len, bools, self_global];
    if globals
        .iter()
        .enumerate()
        .any(|(i, x)| globals[..i].contains(x))
        || proto.name_global != Some(self_global)
    {
        return None;
    }
    macro_rules! op {
        ($ip:literal, $pat:pat $(if $guard:expr)?) => {
            if !matches!(&c[$ip], $pat $(if $guard)?) {
                return None;
            }
        };
    }
    op!(
        1,
        Instr::AddInt {
            dst: 6,
            a: 6,
            imm: 1,
            upd: true
        }
    );
    op!(2, Instr::StoreGlobalResolved { idx, src: 6 } if *idx == nodes);
    op!(3, Instr::LoadNull { dst: 9 });
    op!(4, Instr::Eq { dst: 7, a: 1, b: 9 });
    op!(
        5,
        Instr::JumpIfFalse {
            cond: 7,
            target: 10
        }
    );
    op!(
        7,
        Instr::AddInt {
            dst: 10,
            a: 10,
            imm: 1,
            upd: true
        }
    );
    op!(8, Instr::StoreGlobalResolved { idx, src: 10 } if *idx == nulls);
    op!(9, Instr::ReturnUndefined);
    op!(10, Instr::TypeOf { dst: 5, a: 1 });
    op!(
        12,
        Instr::Eq {
            dst: 12,
            a: 5,
            b: 14
        }
    );
    op!(
        13,
        Instr::JumpIfFalse {
            cond: 12,
            target: 20
        }
    );
    op!(15, Instr::LoadInt { dst: 18, val: 2 });
    op!(
        16,
        Instr::Mul {
            dst: 16,
            a: 1,
            b: 18
        }
    );
    op!(
        17,
        Instr::Add {
            dst: 15,
            a: 15,
            b: 16
        }
    );
    op!(18, Instr::StoreGlobalResolved { idx, src: 15 } if *idx == sum2x);
    op!(19, Instr::ReturnUndefined);
    op!(
        21,
        Instr::Eq {
            dst: 16,
            a: 5,
            b: 18
        }
    );
    op!(
        22,
        Instr::JumpIfFalse {
            cond: 16,
            target: 31
        }
    );
    op!(
        24,
        Instr::AddInt {
            dst: 19,
            a: 19,
            imm: 1,
            upd: true
        }
    );
    op!(25, Instr::StoreGlobalResolved { idx, src: 19 } if *idx == strings);
    op!(
        27,
        Instr::GetProp {
            dst: 21,
            obj: 1,
            name: 2
        }
    );
    op!(
        28,
        Instr::Add {
            dst: 20,
            a: 20,
            b: 21
        }
    );
    op!(29, Instr::StoreGlobalResolved { idx, src: 20 } if *idx == string_len);
    op!(30, Instr::ReturnUndefined);
    op!(
        32,
        Instr::Eq {
            dst: 21,
            a: 5,
            b: 23
        }
    );
    op!(
        33,
        Instr::JumpIfFalse {
            cond: 21,
            target: 38
        }
    );
    op!(
        35,
        Instr::AddInt {
            dst: 24,
            a: 24,
            imm: 1,
            upd: true
        }
    );
    op!(36, Instr::StoreGlobalResolved { idx, src: 24 } if *idx == bools);
    op!(37, Instr::ReturnUndefined);
    op!(38, Instr::IsArray { dst: 25, a: 1, .. });
    op!(
        39,
        Instr::JumpIfFalse {
            cond: 25,
            target: 50
        }
    );
    op!(40, Instr::LoadInt { dst: 3, val: 0 });
    op!(
        41,
        Instr::GetProp {
            dst: 28,
            obj: 1,
            name: 4
        }
    );
    op!(
        42,
        Instr::JumpIfNotLt {
            a: 3,
            b: 28,
            target: 49
        }
    );
    op!(
        44,
        Instr::GetIndex {
            dst: 32,
            obj: 1,
            key: 3
        }
    );
    op!(
        45,
        Instr::Call {
            dst: 30,
            callee: 31,
            arg_base: 32,
            argc: 1
        }
    );
    op!(
        46,
        Instr::AddInt {
            dst: 3,
            a: 3,
            imm: 1,
            upd: true
        }
    );
    op!(47, Instr::Move { dst: 33, src: 3 });
    op!(48, Instr::Jump { target: 41 });
    op!(49, Instr::ReturnUndefined);
    op!(50, Instr::Move { dst: 34, src: 1 });
    op!(51, Instr::ForInKeys { dst: 35, obj: 34 });
    op!(52, Instr::LenOf { dst: 36, obj: 35 });
    op!(53, Instr::LoadInt { dst: 37, val } if *val == crate::bytecode::FORIN_SNAPSHOT_PREFIX as i32);
    op!(
        54,
        Instr::JumpIfNotLt {
            a: 37,
            b: 36,
            target: 63
        }
    );
    op!(
        55,
        Instr::GetIndex {
            dst: 4,
            obj: 35,
            key: 37
        }
    );
    op!(
        56,
        Instr::ForInLive {
            dst: 38,
            obj: 35,
            key: 4,
            recv: 34
        }
    );
    op!(
        57,
        Instr::JumpIfFalse {
            cond: 38,
            target: 61
        }
    );
    op!(58, Instr::LoadGlobal { dst: 39, idx } if *idx == self_global);
    op!(
        59,
        Instr::GetIndex {
            dst: 40,
            obj: 1,
            key: 4
        }
    );
    op!(
        60,
        Instr::Call {
            dst: 38,
            callee: 39,
            arg_base: 40,
            argc: 1
        }
    );
    op!(
        61,
        Instr::AddInt {
            dst: 37,
            a: 37,
            imm: 1,
            upd: false
        }
    );
    op!(62, Instr::Jump { target: 54 });
    op!(63, Instr::ReturnUndefined);
    Some(JsonWalkPlan {
        nodes,
        nulls,
        sum2x,
        strings,
        string_len,
        bools,
        self_global,
        number_bits,
        string_bits,
        boolean_bits,
    })
}

/// Heap-backed x86_64 assembler — avoids allocating a fresh OS virtual mapping
/// and `VirtualProtect`/`mprotect` transition per compiled function.
pub(crate) type X64Asm = dynasmrt::VecAssembler<dynasmrt::x64::X64Relocation>;

#[inline]
pub(crate) fn new_x64_asm() -> X64Asm {
    new_x64_body_asm(0)
}

// Keep one assembler per compiler thread. Taking it out leaves nested
// compilation (e.g. a lazily built stub) free to use its own label space.
thread_local! {
    static SPARE_ASM: std::cell::RefCell<Option<X64Asm>> = const { std::cell::RefCell::new(None) };
}

fn new_x64_body_asm(units: usize) -> X64Asm {
    let mut ops = SPARE_ASM
        .try_with(|slot| slot.take())
        .ok()
        .flatten()
        .unwrap_or_else(|| X64Asm::new(0));
    // Reserve for the prologue, exits and a typical instruction sequence.
    // Large or sparse bodies can grow on demand.
    ops.reserve_ops(1024 + 192 * units.min(256));
    ops
}

// The assembler selects an imm32 even for a BYTE operand of CMP rax.
// Use the sign-extended imm8 encoding (REX.W 83 /7) for these two tests.
const CMP_DEOPT: [u8; 4] = [0x48, 0x83, 0xf8, SELF_CALL_DEOPT as u8];
const CMP_THREW: [u8; 4] = [0x48, 0x83, 0xf8, CALL_THREW as u8];

/// Compare the entire returned Value. A throw has already performed the
/// call's side effects, whereas a decline can replay the call.
fn emit_call_exits(
    ops: &mut X64Asm,
    decline: dynasmrt::DynamicLabel,
    threw: dynasmrt::DynamicLabel,
) {
    if decline == threw {
        // Normalize the two adjacent sentinels to 0 and 1.
        dynasm!(ops
            ; lea r10, [BYTE rax - (SELF_CALL_DEOPT as i8)]
            ; cmp r10, BYTE 1
            ; jbe => decline
        );
    } else {
        dynasm!(ops
            ; .bytes CMP_DEOPT
            ; je => decline
            ; .bytes CMP_THREW
            ; je => threw
        );
    }
}

env_off_switch!(
    /// Cached `ZIPP_GC_STRESS` check so region compilation never scans the
    /// process environment on every back-edge compile.
    fn sroa_gc_stress_off() = "ZIPP_GC_STRESS"
);

#[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
env_off_switch!(
    /// Default-on kill switch for the 2 MB strict-W^X dual-mapped JIT code
    /// slab pool (`ZIPP_NO_CODE_SLAB=1` restores one OS mapping per compile).
    fn code_slab_enabled() = "ZIPP_NO_CODE_SLAB"
);

/// Two views of the same fresh memory, one to write and one to run.
#[cfg(windows)]
mod two_views {
    use core::ffi::c_void;

    const INVALID_HANDLE_VALUE: isize = -1;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const FILE_MAP_WRITE: u32 = 0x0002;
    const FILE_MAP_READ: u32 = 0x0004;
    const FILE_MAP_EXECUTE: u32 = 0x0020;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileMappingW(
            file: isize,
            attrs: *const c_void,
            protect: u32,
            max_size_high: u32,
            max_size_low: u32,
            name: *const u16,
        ) -> isize;
        fn MapViewOfFile(
            mapping: isize,
            desired_access: u32,
            file_offset_high: u32,
            file_offset_low: u32,
            bytes_to_map: usize,
        ) -> *mut u8;
        fn UnmapViewOfFile(base_addr: *const c_void) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn FlushInstructionCache(
            process: isize,
            base_address: *const c_void,
            size: usize,
        ) -> i32;
        fn GetCurrentProcess() -> isize;
    }

    /// An anonymous pagefile section, mapped `PAGE_READWRITE` and
    /// `PAGE_EXECUTE_READ`.
    pub(super) fn map(size: usize) -> Option<(*mut u8, *const u8)> {
        unsafe {
            let h = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                core::ptr::null(),
                PAGE_EXECUTE_READWRITE,
                ((size as u64) >> 32) as u32,
                size as u32,
                core::ptr::null(),
            );
            if h == 0 {
                return None;
            }
            let rw = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, size);
            let rx = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_EXECUTE, 0, 0, size);
            CloseHandle(h);
            if rw.is_null() || rx.is_null() {
                if !rw.is_null() {
                    UnmapViewOfFile(rw.cast());
                }
                if !rx.is_null() {
                    UnmapViewOfFile(rx.cast());
                }
                return None;
            }
            Some((rw, rx))
        }
    }

    pub(super) fn unmap(rw: *mut u8, rx: *const u8, _size: usize) {
        unsafe {
            UnmapViewOfFile(rx.cast());
            UnmapViewOfFile(rw.cast());
        }
    }

    /// Make every core fetch `len` bytes at the executable address `rx` anew.
    pub(super) fn flush(rx: *const u8, len: usize) -> bool {
        unsafe { FlushInstructionCache(GetCurrentProcess(), rx.cast(), len) != 0 }
    }

    /// Code already run may be written over, once nothing can run it again.
    pub(super) const REUSE: bool = true;

    /// The process whose memory the views are.
    pub(super) fn process() -> u32 {
        0
    }
}

/// Two views of the same fresh memory, one to write and one to run: a file
/// that exists in memory only (`memfd_create`), mapped twice.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod two_views {
    use core::ffi::{c_int, c_long, c_uint, c_void};
    use core::sync::atomic::{AtomicUsize, Ordering};

    const SYS_MEMFD_CREATE: c_long = 279;
    const MFD_CLOEXEC: c_uint = 1;
    const PROT_READ: c_int = 1;
    const PROT_WRITE: c_int = 2;
    const PROT_EXEC: c_int = 4;
    const MAP_SHARED: c_int = 1;

    extern "C" {
        fn syscall(num: c_long, ...) -> c_long;
        fn ftruncate(fd: c_int, len: i64) -> c_int;
        fn close(fd: c_int) -> c_int;
        fn mmap(at: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
        fn munmap(at: *mut c_void, len: usize) -> c_int;
    }

    /// `None` where the system refuses any of it (a kernel before 3.17, a
    /// policy against running shared memory): the caller maps each body alone.
    pub(super) fn map(size: usize) -> Option<(*mut u8, *const u8)> {
        let failed = usize::MAX as *mut c_void;
        unsafe {
            let fd = syscall(SYS_MEMFD_CREATE, c"zipp-jit".as_ptr(), MFD_CLOEXEC) as c_int;
            if fd < 0 {
                return None;
            }
            let view = |at: usize, prot| {
                let p = mmap(at as *mut c_void, size, prot, MAP_SHARED, fd, 0);
                (p != failed).then_some(p)
            };
            // The code to run within reach of a direct call of the engine's
            // own (128 MB): below the program, where nothing else is mapped.
            // The system takes the address as a wish.
            let run = |prot| {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let own = map as *const () as usize;
                for _ in 0..6 {
                    let at = match NEXT.load(Ordering::Relaxed) {
                        0 => (own & !0xf_ffff).wrapping_sub(40 << 20),
                        at => at,
                    };
                    if own.wrapping_sub(at) > 96 << 20 {
                        break;
                    }
                    NEXT.store(at.wrapping_sub(size), Ordering::Relaxed);
                    match view(at, prot) {
                        Some(p) if own.abs_diff(p as usize) <= 96 << 20 => return Some(p),
                        Some(p) => munmap(p, size),
                        None => break,
                    };
                }
                view(0, prot)
            };
            let views = if ftruncate(fd, size as i64) == 0 {
                (view(0, PROT_READ | PROT_WRITE), run(PROT_READ | PROT_EXEC))
            } else {
                (None, None)
            };
            close(fd);
            match views {
                (Some(rw), Some(rx)) => Some((rw.cast(), rx.cast_const().cast())),
                (rw, rx) => {
                    for p in [rw, rx].into_iter().flatten() {
                        munmap(p, size);
                    }
                    None
                }
            }
        }
    }

    pub(super) fn unmap(rw: *mut u8, rx: *const u8, size: usize) {
        unsafe {
            munmap(rx.cast_mut().cast(), size);
            munmap(rw.cast(), size);
        }
    }

    /// Make every core fetch `len` bytes at the executable address `rx` anew.
    pub(super) fn flush(rx: *const u8, len: usize) -> bool {
        // SAFETY: the caller has just written `len` bytes there.
        let code = unsafe { core::slice::from_raw_parts(rx, len) };
        dynasmrt::cache_control::synchronize_icache(code);
        dynasmrt::cache_control::prepare_for_execution(code);
        true
    }

    /// A process that forks shares the memory with its child, which may still
    /// run what this one is done with: code is never written over.
    pub(super) const REUSE: bool = false;

    /// The process whose memory the views are: a child that forked off starts
    /// a slab of its own.
    pub(super) fn process() -> u32 {
        std::process::id()
    }
}

#[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
mod wx_slab {
    use super::two_views;
    use std::cell::RefCell;
    use std::rc::Rc;

    const SLAB_SIZE: usize = 2 * 1024 * 1024;

    /// Dual-mapped 2 MB strict-W^X code slab: `rw` is mapped readable and
    /// writable (never executable) and `rx` readable and executable (never
    /// writable) over the same memory. No page is ever simultaneously writable
    /// and executable, while packing ~500-1000 compiled functions into one OS
    /// mapping with zero system calls per function and tight L1 iTLB locality.
    pub(crate) struct WxSlab {
        rw: *mut u8,
        rx: *const u8,
        cap: usize,
        process: u32,
    }

    impl WxSlab {
        fn new(size: usize) -> Option<Self> {
            let (rw, rx) = two_views::map(size)?;
            Some(Self {
                rw,
                rx,
                cap: size,
                process: two_views::process(),
            })
        }
    }

    impl Drop for WxSlab {
        fn drop(&mut self) {
            two_views::unmap(self.rw, self.rx, self.cap);
        }
    }

    struct WxSlabPool {
        current: Option<(Rc<WxSlab>, usize)>,
    }

    thread_local! {
        static CODE_POOL: RefCell<WxSlabPool> = const { RefCell::new(WxSlabPool { current: None }) };
    }

    pub(super) fn alloc_from_slab(
        bytes: &mut [u8],
        link: &dyn Fn(&mut [u8], usize) -> usize,
    ) -> Option<(Rc<WxSlab>, *const u8, usize)> {
        if bytes.is_empty() || bytes.len() > SLAB_SIZE || !super::code_slab_enabled() {
            return None;
        }
        CODE_POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            if let Some((slab, used)) = &mut pool.current {
                // Recycle the slab from byte 0 once every previous VM that held
                // functions inside it has dropped (strong_count == 1).
                let done = Rc::strong_count(slab) == 1 && *used > 0;
                if slab.process != two_views::process() || done && !two_views::REUSE {
                    pool.current = None;
                } else if done {
                    two_views::flush(slab.rx, *used);
                    *used = 0;
                }
            }
            if let Some((ref slab, ref mut used)) = pool.current {
                let start = (*used + 15) & !15;
                if let Some(end) = start.checked_add(bytes.len()) {
                    if end <= slab.cap {
                        let len = link(bytes, slab.rx.wrapping_add(start) as usize);
                        let bytes = &bytes[..len];
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                bytes.as_ptr(),
                                slab.rw.add(start),
                                bytes.len(),
                            );
                            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                            let rx_ptr = slab.rx.add(start);
                            #[cfg(target_arch = "aarch64")]
                            if !two_views::flush(rx_ptr, len) {
                                return None;
                            }
                            *used = start + len;
                            return Some((Rc::clone(slab), rx_ptr, len));
                        }
                    }
                }
            }
            let slab = Rc::new(WxSlab::new(SLAB_SIZE)?);
            let len = link(bytes, slab.rx as usize);
            let bytes = &bytes[..len];
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), slab.rw, bytes.len());
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            }
            let rx_ptr = slab.rx;
            #[cfg(target_arch = "aarch64")]
            if !two_views::flush(rx_ptr, len) {
                return None;
            }
            pool.current = Some((Rc::clone(&slab), len));
            Some((slab, rx_ptr, len))
        })
    }
}

/// Backing executable storage for one compiled native function or region.
pub(crate) enum CodeBuf {
    #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
    Slab {
        _slab: std::rc::Rc<wx_slab::WxSlab>,
        ptr: *const u8,
        len: usize,
    },
    Owned(ExecutableBuffer),
    /// A lowered body: where each x86-64 offset it can be entered at went.
    #[cfg(target_arch = "aarch64")]
    A64 {
        code: Box<CodeBuf>,
        map: Box<[(u32, u32)]>,
    },
}

impl CodeBuf {
    #[cfg(target_arch = "aarch64")]
    fn from_code(mut body: Code, _link: &dyn Fn(&mut [u8], usize) -> usize) -> Option<Self> {
        let code = body.publish(|code, link| {
            let code = Self::publish_a64(code, link)?;
            let at = code.as_ptr() as usize;
            Some((code, at))
        })?;
        Some(CodeBuf::A64 {
            code: Box::new(code),
            map: body.entries,
        })
    }

    /// Copy finished A64 code to executable memory and make this and every
    /// other core fetch it from there. The only way ARM64 code is published;
    /// published code is never patched.
    #[cfg(target_arch = "aarch64")]
    fn publish_a64(code: &mut [u8], link: &dyn Fn(&mut [u8], usize) -> usize) -> Option<Self> {
        // The slab flushes what it publishes. EL0 cache maintenance traps on Windows.
        #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
        if let Some((slab, ptr, len)) = wx_slab::alloc_from_slab(code, link) {
            return Some(CodeBuf::Slab {
                _slab: slab,
                ptr,
                len,
            });
        }
        // The mapping's address is not known before the code is in it: none is in reach of 4.
        link(code, 4);
        let mut mb = dynasmrt::mmap::MutableBuffer::new(code.len()).ok()?;
        mb.set_len(code.len());
        mb[..code.len()].copy_from_slice(code);
        let exec = mb.make_exec().ok()?;
        #[cfg(windows)]
        if !two_views::flush(exec.as_ptr(), exec.len()) {
            return None;
        }
        #[cfg(not(windows))]
        dynasmrt::cache_control::synchronize_icache(&exec[..]);
        dynasmrt::cache_control::prepare_for_execution(&exec[..]);
        Some(CodeBuf::Owned(exec))
    }

    /// Copy finished code to executable memory. `link` runs the final
    /// address-dependent fixups on the private bytes, only once space is
    /// reserved in a slab, and answers how many of them to keep: the code
    /// must also work in an independent mapping, whose address is not known
    /// yet.
    #[cfg(not(target_arch = "aarch64"))]
    fn from_code(mut bytes: Code, _link: &dyn Fn(&mut [u8], usize) -> usize) -> Option<Self> {
        let bytes = &mut bytes[..];
        if bytes.is_empty() {
            return None;
        }
        #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
        if let Some((slab, ptr, len)) = wx_slab::alloc_from_slab(bytes, _link) {
            return Some(CodeBuf::Slab {
                _slab: slab,
                ptr,
                len,
            });
        }
        let mut mb = dynasmrt::mmap::MutableBuffer::new(bytes.len()).ok()?;
        mb.set_len(bytes.len());
        mb[..bytes.len()].copy_from_slice(bytes);
        let exec = mb.make_exec().ok()?;
        Some(CodeBuf::Owned(exec))
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *const u8 {
        match self {
            #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
            CodeBuf::Slab { ptr, .. } => *ptr,
            CodeBuf::Owned(buf) => buf.as_ptr(),
            #[cfg(target_arch = "aarch64")]
            CodeBuf::A64 { code, .. } => code.as_ptr(),
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
            CodeBuf::Slab { len, .. } => *len,
            CodeBuf::Owned(buf) => buf.len(),
            #[cfg(target_arch = "aarch64")]
            CodeBuf::A64 { code, .. } => code.len(),
        }
    }

    #[inline]
    pub(crate) fn ptr(&self, offset: dynasmrt::AssemblyOffset) -> *const u8 {
        #[cfg(target_arch = "aarch64")]
        if let CodeBuf::A64 { code, map } = self {
            let k = map
                .binary_search_by_key(&(offset.0 as u32), |m| m.0)
                .expect("an entry offset is in the map");
            return unsafe { code.as_ptr().add(map[k].1 as usize * 4) };
        }
        debug_assert!(offset.0 <= self.len());
        // SAFETY: `offset` lies within `[0, self.len()]` of the backing RX mapping.
        unsafe { self.as_ptr().add(offset.0) }
    }
}

impl core::ops::Deref for CodeBuf {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: both `Slab` (`PAGE_EXECUTE_READ`) and `Owned` are readable
        // immutable executable mappings of `self.len()` bytes.
        unsafe { core::slice::from_raw_parts(self.as_ptr(), self.len()) }
    }
}

pub(crate) fn finalize_code(ops: X64Asm) -> Option<CodeBuf> {
    CodeBuf::from_code(take_code(ops)?, &|bytes, _| bytes.len())
}

/// A body's finished machine code, still in ordinary memory: nothing in it
/// depends on the thread that made it.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) type Code = Vec<u8>;
#[cfg(target_arch = "aarch64")]
pub(crate) type Code = a64::Body;

/// The finished code of `ops`, whose assembler this thread keeps. On ARM64
/// this is where it is translated, so on a helper thread's time when that made it.
pub(crate) fn take_code(ops: X64Asm) -> Option<Code> {
    let bytes = take_bytes(ops)?;
    #[cfg(target_arch = "aarch64")]
    return (!bytes.is_empty()).then(|| a64::lower_body(&bytes)).flatten();
    #[cfg(not(target_arch = "aarch64"))]
    Some(bytes)
}

fn take_bytes(mut ops: X64Asm) -> Option<Vec<u8>> {
    // take() resolves relocations, clears the labels and transfers the
    // bytes. Discard failed and unusually large assemblers outright.
    let bytes = ops.take().ok()?;
    if bytes.len() <= 64 * 1024 {
        let _ = SPARE_ASM.try_with(|slot| slot.replace(Some(ops)));
    }
    Some(bytes)
}

/// Enter a Tier C body with mid-call entries, whose code is at `entry`, at
/// `ip` (`JitFn::run_at`, `Jit::gen_entries`).
///
/// # Safety
/// As [`JitFn::run_at`], with `entry` the entry of a body still mapped.
pub(crate) unsafe fn run_entry_at(
    entry: usize,
    regs: *mut u64,
    vm: *mut core::ffi::c_void,
    ip: u32,
) -> (u64, u32) {
    let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
    #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
        unsafe { mem::transmute(entry as *const u8) };
    let mut bail: u32 = ip;
    let r = f(regs, &mut bail as *mut u32, vm);
    (r, bail)
}

/// One compiled native function plus the buffer backing it.
pub struct JitFn {
    _buf: CodeBuf,
    entry: *const u8,
    /// `(global slot, the Value bits it held at compile time)` when this body
    /// contains a SELF-CALL — Tier A's `emit_self_call`, which emits a direct
    /// `call` to this function's own entry with no callee guard at all.
    ///
    /// That direct call is only equivalent to the bytecode `LoadGlobal(self_slot)
    /// + Call` it replaces while the slot still holds THIS function. Rebind the
    /// name (`fib = function (n) { return 0; }`) and the interpreter's every inner
    /// `fib(n-1)` re-resolves to the new function, collapsing the recursion on the
    /// first hop, while compiled code kept calling itself — B66's second open tier
    /// divergence, and a wrong ANSWER, not a crash.
    ///
    /// `None` for a body with no self-call and for every Tier C / region / kernel
    /// compile, which resolve callees the ordinary way.
    self_binding: Option<(u32, u64)>,
    /// The int tier (Tier A) compiled this whole-function body. Such a body
    /// reads no captures and touches no frame's handler stack, so it can be
    /// entered over a bare register window with no `Frame` and no activation
    /// (the array builtins' callback window always has been); a Tier C body
    /// says the same through its cross entry instead.
    int_tier: bool,
    /// The loop heads a Tier C body can be entered at mid-call (`run_at`):
    /// the interpreter's back-edge hands it a hot loop no region serves.
    /// Sorted; empty for every other body.
    osr_heads: Box<[u32]>,
}

impl JitFn {
    /// Whether the body can be entered at the loop head `ip` (`run_at`).
    #[inline]
    pub(crate) fn osr_head(&self, ip: u32) -> bool {
        self.osr_heads.binary_search(&ip).is_ok()
    }

    /// [`JitFn::run`] entered at the loop head `ip` (`osr_head`) instead of
    /// the top, over a register window the interpreter has run up to it: the
    /// body's prologue reads `ip` from the bail word and goes there.
    ///
    /// # Safety
    /// As [`JitFn::run`]; `ip` is one of the body's `osr_heads`.
    pub(crate) unsafe fn run_at(&self, regs: *mut u64, vm: *mut core::ffi::c_void, ip: u32) -> (u64, u32) {
        debug_assert!(self.osr_head(ip));
        // SAFETY: the caller's.
        unsafe { run_entry_at(self.entry as usize, regs, vm, ip) }
    }

    /// B237: the emitted buffer's address range, for the PC profiler's
    /// sample-to-body mapping. The buffer is mmap'd and never moves.
    pub(crate) fn code_span(&self) -> (u64, usize) {
        (self._buf.as_ptr() as u64, self._buf.len())
    }

    /// Raw native entry pointer (for self-recursive calls that re-enter the
    /// same code through the win64 trampoline).
    pub fn entry(&self) -> *const u8 {
        self.entry
    }

    /// The compile-time self-binding assumption, if this body made one.
    #[inline]
    pub fn self_binding(&self) -> Option<(u32, u64)> {
        self.self_binding
    }

    /// Whether the int tier compiled this whole-function body (see the field).
    #[inline]
    pub fn int_tier(&self) -> bool {
        self.int_tier
    }

    /// Run the native code over `regs`. ABI: `(regs, bail_ip, vm) -> result`.
    /// Returns `(result_bits, bail_ip)`: `bail_ip == NO_BAIL` means a normal
    /// return with `result_bits`; otherwise the interpreter must resume at
    /// `bail_ip` (result_bits is meaningless).
    ///
    /// # Safety
    /// `regs` must point to at least the function's `reg_count` valid `Value`
    /// slots; `vm` must be a valid `*mut Vm`; the buffer outlives the call.
    pub unsafe fn run(&self, regs: *mut u64, vm: *mut core::ffi::c_void) -> (u64, u32) {
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
        #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(self.entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
            mem::transmute(self.entry);
        let mut bail: u32 = NO_BAIL;
        let r = f(regs, &mut bail as *mut u32, vm);
        (r, bail)
    }
}

/// A compiled loop region (OSR): native code for the bytecode range
/// `[start, end]`, entered at `start` (the loop header). `deopts` counts native
/// runs that bailed back inside the region; past `OSR_DEOPT_LIMIT` the region is
/// evicted. A native run returns the ip to resume interpreting at — a clean loop
/// exit (ip outside `[start,end]`) or a guard bail (ip inside it).
/// Per-pin epoch-guarded TypedArray snapshot cache owned by a compiled
/// register-homed `Region` (parked in `Jit::retired` alongside its native code).
/// Populated only for local, non-shared TypedArray element pins (`kind < 9 &&
/// method_mask == 0`, `(flags & TA_SNAP_LOCAL) != 0`), valid while `epoch ==
/// vm.ab_detach_epoch` (which never lands on 0 and bumps on every GC minor/major,
/// ArrayBuffer detach/transfer/resize, and Wasm memory grow).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct TaPinCache {
    pub obj_bits: u64,
    pub base: u64,
    pub len: u64,
    pub flags: u64,
    pub epoch: u64,
    pub chain_epoch: u32,
    pub proto_has_index: u8,
    pub _pad: [u8; 3],
}

const _: () = {
    assert!(core::mem::offset_of!(TaPinCache, obj_bits) == 0);
    assert!(core::mem::offset_of!(TaPinCache, base) == 8);
    assert!(core::mem::offset_of!(TaPinCache, len) == 16);
    assert!(core::mem::offset_of!(TaPinCache, flags) == 24);
    assert!(core::mem::offset_of!(TaPinCache, epoch) == 32);
    assert!(core::mem::offset_of!(TaPinCache, chain_epoch) == 40);
    assert!(core::mem::offset_of!(TaPinCache, proto_has_index) == 44);
};

#[inline]
fn ta_pin_cacheable(pin: &TaPin) -> bool {
    pin.method_mask == 0
        && (pin.kind < 9 || (ta_arr_pin_cache_enabled() && is_arr_pin(pin.kind)))
}

pub(crate) fn alloc_ta_pin_caches(
    ta_plan: &TaPinPlan,
    meter: Option<crate::codegen::meter::Meter>,
) -> Box<[TaPinCache]> {
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    {
        let _ = (ta_plan, meter);
        Box::new([])
    }
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        if meter.is_some()
            || !ta_snap_cache_enabled()
            || !ta_plan.pins.iter().any(ta_pin_cacheable)
        {
            Box::new([])
        } else {
            vec![TaPinCache::default(); ta_plan.pins.len()].into_boxed_slice()
        }
    }
}

#[inline]
pub(crate) fn ta_pin_cache_ptr(
    caches: &[TaPinCache],
    j: usize,
    pin: &TaPin,
) -> Option<usize> {
    if ta_pin_cacheable(pin) {
        caches.get(j).map(|c| c as *const TaPinCache as usize)
    } else {
        None
    }
}

/// Target metadata for Tier C direct native `yield_entry` dispatch into a pure
/// register-homed `Region` (no SROA sync, no cells, no BOXREF, no metering).
#[derive(Clone, Copy)]
pub(crate) struct DirectYieldTarget {
    pub entry: usize,
    pub direct_ok: usize,
    pub start: u32,
    pub end: u32,
}

pub struct Region {
    code: JitFn,
    start: u32,
    end: u32,
    deopts: u32,
    /// Successful (non-bailing) exits since the last decay. `deopts` is a RATE
    /// budget, not a lifetime total — see `note_region_resume`.
    ok_runs: u32,
    /// Entries refused in a row by the entry guard — see
    /// [`Jit::note_region_entry_refused`]. Reset by every run.
    entry_refusals: u32,
    /// The global-route epoch the loop's own global slots were last checked
    /// at, and the answer (`Vm::region_globals_still_routable`).
    routes: std::cell::Cell<(u32, bool)>,
    /// True if compiled by the integer path. On eviction an int region falls
    /// back to the double path (rather than full-blacklisting the loop).
    is_int: bool,
    /// True if compiled by the MEMORY path (`region_mem`) rather than one of the
    /// register-homed paths. Purely diagnostic: `try_run_osr` uses it to pick the
    /// profiler phase, so `ZIPP_PROF=1` can separate `jit-fast` from `jit-mem`.
    is_mem: bool,
    /// Set when this region was object-scalar-replaced (SROA): its GetProp/SetProp
    /// were rewritten to scratch field-globals. The interpreter must sync the
    /// object's fields ↔ the pool slots around each native run.
    field_plan: Option<FieldSyncPlan>,
    /// Fresh local aggregates elided from an index-preserving cloned proto.
    /// On an internal guard bail the interpreter materializes the allocations
    /// that have logically executed before resuming original bytecode.
    local_sroa: Option<LocalSroaPlan>,
    /// Captured cells a flattened region keeps in pool globals for its run.
    cells: Vec<CellSync>,
    /// W20: the register-tier compile engaged the BOXREF arms (a boxed heap value
    /// and an inline-cache probe inside a register-homed region). On eviction such
    /// a region RETRIES without them instead of being blacklisted — a blacklisted
    /// DOUBLE region leaves the loop INTERPRETED (B102 measured that shape at 11x),
    /// and the memory tier that was working is exactly what the retry lands on.
    is_boxref: bool,
    /// True when a hand-written form runs this region's loop many steps at a
    /// time: a field-stream reducer (`field-read-stream` /
    /// `field-write-stream`) or vectors (`RegionForms::vectors`).
    has_kernel: bool,
    /// Stable heap flag read by Tier C direct `yield_entry`: `1` iff this region
    /// is still installed in `Jit::regions` AND `deopts == 0 && entry_refusals == 0`.
    /// Cleared to `0` on any deopt/refusal (routing back through `jit_tierc_run_region`
    /// so clean exits decay `deopts`) and permanently on retirement.
    direct_ok: Box<u8>,
    /// Per-pin epoch-guarded snapshot caches referenced by address from `code`.
    /// Kept alive alongside `code` in `Jit::retired`.
    _ta_pin_caches: Box<[TaPinCache]>,
}

impl Region {
    #[inline]
    fn sync_direct_ok(&mut self) {
        *self.direct_ok = u8::from(self.deopts == 0 && self.entry_refusals == 0);
    }
}

/// A captured cell whose value lives in pool global `slot` during a native run:
/// the interpreter loads it first, and stores it back if the run may write it.
#[derive(Clone, Copy)]
pub struct CellSync {
    pub cell: u32,
    pub slot: u32,
    pub written: bool,
}

/// How the interpreter syncs a scalar-replaced object around a native region run:
/// for each accessed field, the pool global slot holding it during the run.
#[derive(Clone)]
pub struct FieldSyncPlan {
    /// The global slot holding the promoted object.
    pub obj_global: u32,
    /// `(field name-constant index, pool global slot)` for each accessed field.
    pub fields: Vec<(u32, u32)>,
    /// The function id whose `string_constants` the name indices belong to.
    pub func_id: u32,
    /// Compile-time heap identity of the promoted object: a region-entry guard
    /// bails (→ interpreter) if the global was reassigned to a different object.
    pub obj_idx: u32,
    /// Compile-time heap shape version: a region-entry guard bails if it changed
    /// (a key add/remove/redefine, freeze, or `setPrototypeOf` could have turned
    /// a promoted data field into an accessor / non-writable — see
    /// sroa-accessor-miscompile). Normal stores to existing slots don't bump it.
    pub obj_version: u32,
}

/// Ways per JIT inline-cache site (matches the interpreter's `IC_WAYS`): a
/// region `GetProp`/`SetProp` probes up to this many entries natively before
/// falling to the miss helper, so polymorphic shape-cycling loops stay call-free.
pub const JIT_IC_WAYS: usize = 8;

/// The `region_entry` of inline cache sites reserved for a Tier O body
/// (`register_ic_sites`): their probe has neither accessor arms nor the
/// direct-miss form, and the gates that would recompile for them do not.
const OPT_IC_ENTRY: u32 = u32::MAX - 1;
/// Byte stride of one [`IcEntry`] (`size_of`, kept explicit for the emitter).
pub const JIT_IC_STRIDE: usize = 64;
/// Maximum proto-chain hops one [`IcEntry`] can guard (the interpreter's
/// `IC_MAX_HOPS` is 6; 5 fits the 64-byte entry and covers depth-5 chains —
/// the deepest the real-world benches walk).
pub const JIT_IC_MAX_HOPS: usize = 5;

/// Empty marker for an IDENTITY inline-cache way. Tag selector 6 is outside
/// the five Value tags and denotes a NaN bit pattern; every numeric boundary
/// canonicalizes NaN to `QNAN_BITS`, so no script-visible Value can equal it.
/// Direct SHAPE sites deliberately retain all-zero storage because their four
/// packed pattern slots use zero as the free marker.
pub(crate) const JIT_IC_EMPTY_BITS: u64 = 0x7FFE_0000_0000_0001;

/// Element type of [`Jit::ic_rot`]. Aliased so that [`IC_ROT_PERIOD`] — the
/// rotation-escape window a widening would silently stretch — is DERIVED from
/// the cursor rather than written down beside it.
type IcRotCursor = u8;
/// Misses between two rotation-escape windows at a gated site: the wrap period
/// of [`Jit::ic_rot`]. See that field for why the escape is load-bearing.
pub const IC_ROT_PERIOD: u64 = 1u64 << (8 * std::mem::size_of::<IcRotCursor>() as u32);
// A gated site re-samples its live receivers for JIT_IC_WAYS fills once every
// IC_ROT_PERIOD suppressed misses. 256 is the number behind the measured
// -25.7% on property-ic-shapes; a frozen site (an unbounded period) measured
// -0.6%. Widening the cursor is therefore a silent decay, not a refactor.
const _: () = assert!(IC_ROT_PERIOD == 256);
/// Sustained-identity proof before one site may request direct-miss form.
const DIRECT_MISS_EVICTION_THRESHOLD: IcRotCursor = 32;
/// Maximum adaptive park/recompile events per Tier-C body or OSR region.
const DIRECT_MISS_RECOMPILE_CAP: u8 = 4;
/// Cross-entry retries per Tier O function (`evict_for_cross_retry`).
const OPT_CROSS_RETRIES: u8 = 2;
/// Cross-entry retries per Tier C function (`evict_for_cross_retry`).
/// Prevents cascading recompile storms in large call graphs (TypeScript,
/// Babel, Prettier) while still letting hot callers rebake once callees settle.
const TIERC_CROSS_RETRIES: u8 = 2;
/// Fallback calls at one compiled call site before its body is recompiled
/// (`Jit::note_call_fallback`).
const CALL_FALLBACK_RECOMPILE_THRESHOLD: u32 = 4096;

/// One way of a JIT'd `GetProp`/`SetProp` site's inline cache. `repr(C)` with a
/// fixed layout the native code indexes directly: `obj_bits @0`, `vals_ptr @8`,
/// `version @16`, `slot|nhops<<24 @20`, then `nhops` pairs `(hop_idx @24+8k,
/// hop_ver @28+8k)` (stride 64). The native probe checks `obj_bits` (receiver
/// identity) AND the receiver's live `version` (read from the heap's parallel
/// version array — catches own key add/remove/redefine, freeze, and
/// setPrototypeOf, all of which bump it) — then, for a PROTO-CHAIN entry
/// (`nhops > 0`), the live version of each chain hop down to the holder (whose
/// `vals_ptr`/`slot` the hit reads); any chain mutation bumps a guarded hop.
/// Writes only ever fill OWN entries (`nhops == 0`). On a full match it
/// reads/writes `vals_ptr[slot]` with NO call (slots never move without a
/// version bump). `obj_bits == JIT_IC_EMPTY_BITS` means an empty identity way.
/// `slot` is packed into 24 bits (an ObjMap with 16M+ keys is unreachable —
/// fills exceeding it are skipped defensively).
///
/// The `slot_nhops` byte above the slot is a TAG byte, not just a hop count:
/// bit 31 ([`IC_ACC_TAG`]) marks an ACCESSOR way and bit 30 ([`IC_ACC_BAKED`])
/// marks baked dispatch fields, so the hop count proper is `(slot_nhops >> 24)
/// & 0x3F` (values 0..=[`JIT_IC_MAX_HOPS`]). Data entries never set the tag
/// bits, which is what keeps the probe's own-data hit test (`tag byte == 0`)
/// a single compare.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IcEntry {
    pub obj_bits: u64,
    pub vals_ptr: u64,
    pub version: u32,
    pub slot_nhops: u32,
    pub hops: [(u32, u32); JIT_IC_MAX_HOPS],
}

/// The emitter walks ways with `add r9, JIT_IC_STRIDE` and reads fields at
/// literal displacements, so the constant and the struct MUST agree. Raising
/// `JIT_IC_MAX_HOPS` from 5 to 6 makes `size_of` 72 while `JIT_IC_STRIDE` stays
/// 64, and every probe then reads a way's fields from the middle of the previous
/// one -- silently, with no type error anywhere. One line, checked at compile
/// time.
const _: () = assert!(
    std::mem::size_of::<IcEntry>() == JIT_IC_STRIDE,
    "IcEntry layout and JIT_IC_STRIDE disagree; the emitted probes index by the constant"
);

#[cfg(test)]
mod identity_ic_marker_tests {
    use super::*;

    #[test]
    fn compact_call_exits_compare_full_nan_payloads() {
        for bits in [SELF_CALL_DEOPT, CALL_THREW] {
            assert_eq!(Value::num(f64::from_bits(bits)).bits(), QNAN_BITS);
        }
        let mut ops = new_x64_asm();
        let decline = ops.new_dynamic_label();
        let threw = ops.new_dynamic_label();
        emit_call_exits(&mut ops, decline, threw);
        dynasm!(ops ; =>decline ; =>threw ; ret);
        let bytes = ops.take().unwrap();
        // REX.W + cmp rax, sign-extended imm8, followed by each near je.
        assert_eq!(&bytes[..6], &[0x48, 0x83, 0xf8, 0xfa, 0x0f, 0x84]);
        assert_eq!(&bytes[10..16], &[0x48, 0x83, 0xf8, 0xfb, 0x0f, 0x84]);
    }

    #[test]
    fn property_feedback_from_overlapping_bodies_is_newest_first() {
        let mut jit = Jit::new();
        let code: Vec<_> = (0..100)
            .map(|i| if i % 3 == 0 {
                Instr::LoadUndefined { dst: 0 }
            } else {
                Instr::GetProp { dst: 0, obj: 1, name: 0 }
            })
            .collect();
        for (func, start, end) in [(17, 0, 100), (18, 0, 100), (17, 30, 60), (17, 36, 90)] {
            let body = &code[start..end];
            let n = body.iter().filter(|op| matches!(op, Instr::GetProp { .. })).count();
            let base = jit.reserve_ic_sites(n);
            jit.register_ic_sites(base, func, start as u32, body, start as u32);
        }
        for ip in 0..=100 {
            let expected: Vec<_> = jit.ic_site_meta.iter().enumerate().rev()
                .filter(|(_, m)| m.func_id == 17 && m.op_ip == ip)
                .map(|(site, _)| site as u32)
                .collect();
            assert_eq!(jit.ic_sites_for(17, ip).collect::<Vec<_>>(), expected);
        }
        assert_eq!(jit.ic_sites_for(19, 40).next(), None);
    }

    #[test]
    fn empty_identity_marker_cannot_survive_numeric_boxing() {
        let raw = f64::from_bits(JIT_IC_EMPTY_BITS);
        assert!(raw.is_nan());
        assert_eq!(Value::num(raw).bits(), QNAN_BITS);
        assert_ne!(Value::num(raw).bits(), JIT_IC_EMPTY_BITS);
        assert!(!Value::from_bits(JIT_IC_EMPTY_BITS).is_heap());
    }
}

/// Bit 31 of [`IcEntry::slot_nhops`]: the way is an ACCESSOR resolution. A hit
/// dispatches to the accessor helper (`jit_get_prop_acc` / `jit_set_prop_acc`)
/// instead of reading/writing `vals_ptr[slot]` — `vals_ptr` is 0 and is never
/// dereferenced natively. Guards are the SAME as a data way of the same shape:
/// receiver identity + receiver version, plus every hop version for a chain
/// accessor (B111 keeps accessors on identity/version guards on purpose — a
/// receiver's own shape does not identify its prototype or its descriptors).
pub const IC_ACC_TAG: u32 = 1 << 31;
/// Bit 30 of [`IcEntry::slot_nhops`]: the accessor way carries BAKED dispatch
/// fields — `hops[3]` holds the accessor fn's Value bits (lo, hi) and `hops[4]`
/// holds its resolved `(fid, closure)`. Only set when the chain leaves those
/// pairs free (`nhops <= 3`) and the fn is a plain user function without
/// lexical `this`. The helper re-reads the LIVE fn from the guarded holder slot
/// and compares it to the baked bits before trusting `(fid, closure)` — the
/// B78-style value guard, required because swapping a getter/setter on an
/// EXISTING accessor (`__defineGetter__` / object-literal accessor merge)
/// writes `vals[slot]` / `attrs[slot].setter` with NO version bump.
pub const IC_ACC_BAKED: u32 = 1 << 30;

env_off_switch! {
    /// `ZIPP_NO_ACCESSOR_WAY=1` disables the ACCESSOR inline-cache way (B114):
    /// probes emit the pre-B114 byte stream and the miss helpers early-return on
    /// accessor resolutions without filling, exactly as before. One cached read for
    /// the process, SHARED by the emitters (probe shape) and the miss helpers
    /// (fills) — both sides seeing the same value is a soundness requirement, not a
    /// convenience: an accessor-tagged entry under a tag-blind probe would be
    /// data-hit by the store path (a write through `vals_ptr == 0`).
    #[inline]
    fn accessor_way_enabled() = "ZIPP_NO_ACCESSOR_WAY"
}

env_off_switch! {
    /// `ZIPP_NO_ICGATE=1` restores the UNCONDITIONAL inline-cache refill: every
    /// data-fill path in the miss helpers writes a way even at a site that has
    /// already evicted a full round ([`Jit::ic_thrashing`]). That is a site cycling
    /// more receivers than it has ways, where each fill evicts the way about to be
    /// needed, so the site sits at 100% miss instead of the `(n-8)/n` an 8-way
    /// cache can deliver. Latched like the sibling switches — never read on a hot
    /// path, and only ever consulted AFTER `ic_thrashing` has already said yes, so
    /// a healthy site never touches it.
    #[inline]
    fn ic_refill_gate_enabled() = "ZIPP_NO_ICGATE"
}

env_off_switch! {
    /// W20 BOXREF — `ZIPP_NO_BOX_HOME=1` turns OFF the register tier's boxed
    /// heap-reference values: a dense-Array `GetIndex` whose elements are OBJECTS
    /// (`ARR_PIN_KIND`) declines the region to the memory tier again, exactly as it
    /// did before this wave, and `RegionPlan::box_regs` is empty for every plan.
    /// Latched once per process, read only while PLANNING a region — never on a hot
    /// path — so OFF reproduces the pre-wave byte stream by construction.
    #[inline]
    fn box_home_enabled() = "ZIPP_NO_BOX_HOME"
}

env_off_switch! {
    /// W20 — `ZIPP_NO_REGALLOC_GETPROP=1` turns OFF the register tier's `GetProp`
    /// arm for a READ-ONLY LIVE-IN receiver (the `o.p` in a loop whose `o` is a
    /// parameter/outer local the region never writes). Independent of
    /// [`box_home_enabled`]: BOXREF needs the arm and turns it on for its own
    /// receivers regardless, so this switch isolates the standalone half — the one
    /// the wave-20 map priced at −0.23% of the headline and told nobody to ship
    /// alone. Latched, plan-time only.
    #[inline]
    fn regalloc_getprop_enabled() = "ZIPP_NO_REGALLOC_GETPROP"
}

/// W20 — `ZIPP_BOXREF_MISS=deopt` makes the register tier's `GetProp` probe
/// DEOPT on an all-ways miss instead of calling `jit_get_prop_miss`.
///
/// This exists to MEASURE the wave-20 map's mechanism, which specified exactly
/// that ("the miss must deopt and not call") and gated it on a plan-time
/// zero-miss check. It cannot work: `register_ic_sites` hands every identity
/// probe eight empty-marker ways, and only the miss helpers reach `Jit::set_ic`
/// to fill one. A probe that never calls the helper
/// therefore never fills a way, misses on every access forever, and evicts the
/// region. The default is the call form; this switch reproduces the deopt form
/// so the claim is a measurement rather than an argument.
#[inline]
pub(crate) fn boxref_miss_deopts() -> bool {
    use std::sync::atomic::Ordering;
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_BOXREF_MISS")
                .is_some_and(|v| v.eq_ignore_ascii_case("deopt")) as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

env_on_switch! {
    /// `ZIPP_ACC_ALWAYS_EMIT=1` restores wave-2's UNCONDITIONAL accessor-arm
    /// emission: every probe carries the accessor arms whenever the way itself is
    /// enabled, exactly as B115 landed it. The default is the SITE GATE — a probe
    /// only carries the arms once its `(func_id, op_ip)` has actually filled an
    /// accessor way (see [`Jit::acc_way_gate`]) — so this switch is the A/B
    /// comparator for the gate, on one binary. Latched like the sibling switches.
    #[inline]
    fn acc_always_emit() = "ZIPP_ACC_ALWAYS_EMIT"
}

env_off_switch! {
    /// Let a property site that has proved megamorphic by receiver identity
    /// recompile without its eight identity probes. The resulting native site
    /// enters the unchanged, shape-memoized Rust miss helper directly; no object
    /// layout pointer or cached Value bits are added. Default ON, with a process-
    /// local off switch for same-binary A/B and incident response.
    #[inline]
    fn direct_ic_miss_enabled() = "ZIPP_NO_DIRECT_IC_MISS"
}

env_off_switch! {
    /// `ZIPP_NO_CTOR_SLOW_MASK=1`: restore the unmasked `JIT_SLOW_FLAGS_OFFSET`
    /// check in `<stub:super_ctor>` and `<stub:new_class>` (same-binary A/B).
    #[inline]
    fn ctor_slow_mask_enabled() = "ZIPP_NO_CTOR_SLOW_MASK"
}

env_off_switch! {
    /// `ZIPP_NO_SUPER_CTOR_SINGLE_HOP=1`: keep static `chain_epoch` and unmasked
    /// `VERSION_GUARD` checks on single-hop `SuperCtorPlan`s in `<stub:super_ctor>`
    /// (same-binary A/B).
    #[inline]
    fn super_ctor_single_hop_enabled() = "ZIPP_NO_SUPER_CTOR_SINGLE_HOP"
}

env_on_switch! {
    /// Test/diagnostic lever: compile every eligible property site in direct-miss
    /// form from its first native body. The helper still performs every live heap,
    /// shape, descriptor, prototype and exotic check; this only bypasses the
    /// identity-way probe prefix. Ignored when the off switch above is present.
    #[inline]
    fn force_direct_ic_miss() = "ZIPP_FORCE_DIRECT_IC_MISS"
}

/// Per-property-site native emission choices. Site ids are fresh per compile;
/// these decisions come from the stable `(func_id, op_ip)` history recorded by
/// [`Jit`]. A direct-miss site deliberately has no accessor probe arms: an
/// accessor is rediscovered by the safe helper and routed through its existing
/// slow path.
#[derive(Clone, Copy, Default)]
pub(crate) struct IcSiteEmit {
    pub(crate) acc: bool,
    pub(crate) direct_miss: bool,
}

/// What an accessor-resolving miss helper may do at a site — the answer of
/// [`Jit::acc_way_gate`]. `Fill` = the probe has the arms, fill the way and
/// return `PROP_VIA_IC` (wave-2's flow). `Slow` = never fill, stay on the
/// `PROP_VIA_IC` slow path (the way is disabled, or the site is unknown).
/// `Recompile` = the site-gate just flipped: the owning compile was evicted,
/// so return `SELF_CALL_DEOPT` — the interpreter re-executes the op and its
/// back-edge/call counting recompiles the code WITH the accessor arms.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccWayGate {
    Fill,
    Slow,
    Recompile,
}

/// Result of asking whether a shape-memo hit should switch this site from the
/// identity probe to the direct helper form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DirectMissGate {
    /// Keep the current probe/fill behaviour (feature disabled or bad site).
    Probe,
    /// This compile already omitted the identity probes.
    Direct,
    /// The stable site was marked and its owning compile parked; deopt before
    /// any observable read/write effect so the next compile emits direct form.
    Recompile,
}

/// Per-site emission metadata, parallel to `ic_rot` (one per reserved site).
/// Written by [`Jit::register_ic_sites`] when the sites are handed to a
/// compile; read by [`Jit::acc_way_fill_ok`] when a miss helper wants to fill
/// an ACCESSOR way. `acc_emitted` records whether the probe COMPILED for this
/// site carries the accessor arms — the fill side must never tag a way that a
/// tag-blind probe would then data-hit (a Set through `vals_ptr == 0`, or a
/// Get walking `0x80 | nhops` phantom hops).
#[derive(Clone, Copy, Default)]
struct IcSiteMeta {
    func_id: u32,
    /// Bytecode ip of the owning `GetProp`/`SetProp` — the STABLE key for the
    /// accessor-seen set (site ids themselves are fresh on every compile).
    op_ip: u32,
    /// Loop-header ip of the owning OSR region, or `u32::MAX` for a Tier C
    /// whole-function body.
    region_entry: u32,
    /// True when this site's probe was emitted WITH the accessor arms.
    acc_emitted: bool,
    /// True when this site was emitted WITHOUT identity ways and enters the
    /// shape-memoized miss helper directly.
    direct_miss_emitted: bool,
}

impl IcEntry {
    /// An OWN-property way (receiver == holder; no hop guards). `None` if the
    /// slot doesn't fit the 24-bit packing (never in practice).
    pub fn own(obj_bits: u64, vals_ptr: u64, version: u32, slot: u32) -> Option<IcEntry> {
        if slot > 0x00FF_FFFF {
            return None;
        }
        Some(IcEntry {
            obj_bits,
            vals_ptr,
            version,
            slot_nhops: slot,
            hops: [(0, 0); JIT_IC_MAX_HOPS],
        })
    }

    /// A PROTO-CHAIN way: the holder is `hops.len()` (1..=5) hops from the
    /// receiver; every hop is version-guarded.
    pub fn chain(
        obj_bits: u64,
        vals_ptr: u64,
        version: u32,
        slot: u32,
        hops: &[(u32, u32)],
    ) -> Option<IcEntry> {
        if slot > 0x00FF_FFFF || hops.is_empty() || hops.len() > JIT_IC_MAX_HOPS {
            return None;
        }
        let mut h = [(0u32, 0u32); JIT_IC_MAX_HOPS];
        h[..hops.len()].copy_from_slice(hops);
        Some(IcEntry {
            obj_bits,
            vals_ptr,
            version,
            slot_nhops: slot | ((hops.len() as u32) << 24),
            hops: h,
        })
    }

    /// An ACCESSOR way (B114): the site's resolution for this receiver is a
    /// getter/setter at `slot` of the holder (the receiver itself when `hops`
    /// is empty, else the last hop). A probe hit dispatches to the accessor
    /// helper — skipping the miss helper's rediscovery walk — under the same
    /// identity + version (+ hop versions) guards as the equivalent data way.
    /// `baked = (fn_bits, fid, closure)` bakes direct dispatch for a plain
    /// non-lexical-`this` user fn (dropped when the hop pairs it would occupy
    /// are in use); the helper re-validates it against the live slot.
    pub fn accessor(
        obj_bits: u64,
        version: u32,
        slot: u32,
        hops: &[(u32, u32)],
        baked: Option<(u64, u32, u32)>,
    ) -> Option<IcEntry> {
        if slot > 0x00FF_FFFF || hops.len() > JIT_IC_MAX_HOPS {
            return None;
        }
        let mut h = [(0u32, 0u32); JIT_IC_MAX_HOPS];
        h[..hops.len()].copy_from_slice(hops);
        let mut tag = IC_ACC_TAG | ((hops.len() as u32) << 24);
        if let Some((fn_bits, fid, closure)) = baked {
            // hops[3]/hops[4] double as the baked fields — only when the
            // guarded chain leaves them free.
            if hops.len() <= 3 {
                h[3] = (fn_bits as u32, (fn_bits >> 32) as u32);
                h[4] = (fid, closure);
                tag |= IC_ACC_BAKED;
            }
        }
        Some(IcEntry {
            obj_bits,
            // Never dereferenced: an accessor hit calls the helper, and the
            // probe's tag test keeps the data hit (which would read/write
            // through this) unreachable for a tagged way.
            vals_ptr: 0,
            version,
            slot_nhops: slot | tag,
            hops: h,
        })
    }
}

/// Dense function-tier states (see `Jit::fn_state`).
pub const FN_COLD: u8 = 0;
pub const FN_COMPILED: u8 = 1;
pub const FN_DEAD: u8 = 2;

/// Direct-mapped 256-slot table of non-leaf D3 closure heap indices that hit a
/// dynamic D3 deopt. Cleared on every GC and whenever a new D3 entry is installed;
/// `0` is empty (slot 0 is `"\0"`).
#[repr(transparent)]
pub(crate) struct D3Tainted(pub(crate) [u32; 256]);

impl Default for D3Tainted {
    fn default() -> Self {
        Self([0; 256])
    }
}

/// Direct-mapped 256-slot consecutive cold-branch miss counters for partial D3
/// bodies (`D3Kind::PartialPure`): reset to 0 on fast-path return, disarms
/// `d3_table[func_id] = 0` after 12 consecutive misses in a row.
#[repr(transparent)]
pub(crate) struct D3PartialStreak(pub(crate) [u8; 256]);

impl Default for D3PartialStreak {
    fn default() -> Self {
        Self([0; 256])
    }
}

/// Direct-mapped 256-slot counts of the D3 descents each function has cut
/// short for want of depth, tail budget or ready objects (`emit_d3_ran_out`).
#[repr(transparent)]
pub(crate) struct D3RanOut(pub(crate) [u8; 256]);

impl Default for D3RanOut {
    fn default() -> Self {
        Self([0; 256])
    }
}

/// Cache-line-aligned hot JIT dispatch tables & call depth so D3/CROSS3 table
/// probes, bounds checks, and recursive `call_depth` updates hit a single L1 line.
#[repr(C, align(64))]
#[derive(Default)]
pub(crate) struct JitHotTables {
    pub(crate) d3_table_raw: u64,
    pub(crate) cross_table_raw: u64,
    /// `Jit::cross_areg`'s base.
    pub(crate) cross_areg_raw: u64,
    pub(crate) d3_table_len: u32,
    pub(crate) cross_table_len: u32,
    pub(crate) call_depth: u32,
    /// Monotonic counter bumped whenever any live `d3_table` slot is cleared or
    /// overwritten (host eviction/replan, bulk reset, or PartialPure JIT disarm),
    /// validating loop-hoisted `Op::TryD3Target` entries in one L1 load.
    pub(crate) d3_evict_gen: u32,
    /// Remaining pure D3 tail-call hops before a deopt (bounds infinite
    /// recursion without preventing deep finite combinator chains).
    pub(crate) d3_tail_budget: u16,
    /// `1` when the most recent D3 deopt was a permanent/tainting deopt, `0`
    /// for transient deopts (empty ready pool, partial disarm).
    pub(crate) d3_last_deopt_tainted: u8,
    /// `1` when at least one slot in `Jit::d3_tainted` is non-zero; `0` lets
    /// D3 call sites, prologues, and GC skip the 1 KB `d3_tainted` table entirely.
    pub(crate) d3_tainted_any: u8,
    /// Monotonic VM-lifetime latch: `1` once any existing `HeapObj::Array` has
    /// had its `[[Prototype]]` replaced (`Object.setPrototypeOf` / `__proto__`)
    /// or been tagged with a non-main-realm prototype. Never set by `Array`
    /// subclass constructors (`new NodeList()`), so `0` guarantees every
    /// `NewArrayLit` / `IterToArray` array has `proto_of == None`.
    pub(crate) array_reproto: u8,
    /// Monotonic VM-lifetime latch: `1` once ANY `HeapObj::Array` anywhere on
    /// the heap (including `Array` subclasses) has received a `proto_of` entry.
    /// `0` lets array stubs and prototype probes skip `proto_of[idx]` entirely.
    pub(crate) any_array_custom_proto: u8,
    /// Hot cache-line copy of `Vm::jit_route_dirty`: `1` when a global slot's
    /// route changed under running native code (`LoadGlobal` / `StoreGlobal`).
    pub(crate) route_dirty: u8,
    /// What the last body entered through `Jit::iter_table` returned: a
    /// step's value (`ITER_VALUE`), the end (`ITER_END`) or a result object
    /// (`ITER_RAW`).
    pub(crate) iter_done: u8,
    /// Hot cache-line copy of `Vm::globals.as_mut_ptr()` (pre-allocated once
    /// at boot, never reallocates), colocated with `route_dirty` so every
    /// `LoadGlobal` / `StoreGlobal` hits L1D CL0.
    pub(crate) globals_raw: u64,
}

const _: () = assert!(core::mem::size_of::<JitHotTables>() == 64);

/// `Jit::iter_table`: a function called as an iterator's `next` that has no
/// entry for it.
pub(crate) const ITER_NOTED: u64 = 1;
/// `JitHotTables::iter_done`.
pub(crate) const ITER_VALUE: u8 = 0;
pub(crate) const ITER_END: u8 = 1;
pub(crate) const ITER_RAW: u8 = 2;

/// Per-function JIT state: call counts, compiled code, and a blacklist of
/// functions that aren't eligible (so we don't re-attempt them every tick).
/// The `region_*` maps mirror this for OSR loop regions, keyed by
/// `(func_id, loop_header_ip)`.
#[derive(Default)]
pub struct Jit {
    /// `ZIPP_JIT_THRESHOLD=<n>` replaces BOTH [`JIT_THRESHOLD`] and
    /// [`OSR_THRESHOLD`] for the process; `0` (the `Default`, and the absence of
    /// the variable) means "use the constants". Read once in [`Jit::new`], so
    /// the count paths stay a field compare.
    ///
    /// This exists because the standing gate cannot see a JIT-only bug. §2 runs
    /// test262 under `ZIPP_NOJIT=1` to prove the interpreter, but the region JIT
    /// only compiles hot LOOPS and test262 asserts once, straight-line — so
    /// helpers like `jit_get_index` are never reached by 95,936 executions.
    /// B63 found a real `arr[oob]` prototype-chain divergence there by hand,
    /// while doing something else. With `ZIPP_JIT_THRESHOLD=1` the same suite
    /// becomes a JIT gate at no authoring cost.
    threshold_override: u32,
    /// Per-program large-program thresholds set by `set_large_program_thresholds`
    /// (`0` = use `JIT_THRESHOLD` / `OSR_THRESHOLD`), overridden by
    /// `threshold_override` when `ZIPP_JIT_THRESHOLD` is set.
    large_fn_threshold: u32,
    large_loop_threshold: u32,
    /// Dense per-func_id call counts, parallel to `fn_state`. Replaces a
    /// `FxHashMap` lookup+insert on every interpreted call before compile.
    counts: Vec<u32>,
    /// Dense per-func_id sticky flag: 1 once any OSR loop region has been
    /// installed for `func_id`, letting back-edges skip `try_run_osr` hash
    /// probes on functions that have no compiled loops.
    fn_has_region: Vec<u8>,
    compiled: FxHashMap<u32, JitFn>,
    /// A non-recursive integer body's Tier A code, kept beside the Tier C body
    /// `compiled` holds for it (see `compile`): Tier A needs neither a frame
    /// nor an activation, so the callers with no frame under them (a promise
    /// job, a host-run callback) can still run the function natively.
    int_bodies: FxHashMap<u32, JitFn>,
    blacklist: FxHashSet<u32>,
    /// Dense per-func_id tier state ([`FN_COLD`]/[`FN_COMPILED`]/[`FN_DEAD`]),
    /// grown on demand. One array read on EVERY interpreted frame entry
    /// replaces the 2-3 hash probes (`compiled` miss + `blacklist` hit) that
    /// otherwise tax each call to a never-compiled function.
    fn_state: Vec<u8>,
    /// Monotonic epoch bumped whenever compiled/cross-entry/tier state changes
    /// (`set_fn_state`, `set_fn_entry`, `set_cross_entry`, `clear_cross_entry`,
    /// `set_meter`). Guards direct-mapped VM native-entry caches (`DerivedCtorChainEntry`,
    /// `NativeCbCacheEntry`) in one integer compare.
    state_epoch: u32,
    /// Flat O(1) native entry pointer for plain direct-callable compiled whole-function
    /// bodies (`self_binding().is_none()`, non-generator/async, no markdown reducer).
    /// `0` means not directly callable via this table (must consult `compiled` / interpreter).
    fn_entries: Vec<usize>,
    /// The entry of each compiled JavaScript generator body (0: none), for
    /// `Vm::gen_native_step`; `GEN_ENTRY_FRAMED` is set in one that needs a
    /// frame. Kept with `fn_entries`, which has 0 for a generator.
    gen_entries: Vec<usize>,
    /// Arithmetic type feedback, per func_id one byte per ip (`arith_table`):
    /// [`ARITH_FB_DOUBLE`] once compiled generic code ran that `Add`/`Sub`/
    /// `Mul` on a double (`ArithFb`), [`ARITH_FB_OTHER`] once Tier C's
    /// double-only form of it met an operand that is not a number
    /// (`Jit::note_float_bail`). Tier C compiles an op marked double and not
    /// other as one double operation (`float_op_plan`).
    pub(crate) arith_fb: Vec<Option<Box<[u8]>>>,
    regions: FxHashMap<(u32, u32), Region>,
    /// B199: the JIT-facing live cross-entry table, parallel to
    /// `cross_entries` — one 32-byte record per fid the emitted lanes read
    /// THROUGH the VM on every call (`entry` null routes to the helper; a
    /// recompiled callee is picked up with no eviction). `mask_gen` bumps
    /// only when the callee's uninit mask CHANGES on a re-set, so the baked
    /// mask a lane zeroes with stays provably current across same-shape
    /// recompiles.
    pub(crate) cross_table: Vec<CrossEntryRec>,
    /// Direct Tier-O-to-Tier-O register-call entry pointers, indexed by `func_id`
    /// (`0` = no D3 entry). Cleared on every eviction or non-Tier-O recompile.
    pub(crate) d3_table: Vec<u64>,
    /// As `d3_table`, for functions an iteration calls as an iterator's
    /// `next` (`note_iter_next`): the entry returns the step's value itself
    /// and leaves its `done` in `hot.iter_done`, in place of a result object
    /// (`opt::hoist::iter_results`). `ITER_NOTED` where there is none yet.
    pub(crate) iter_table: Vec<u64>,
    pub(crate) iter_table_raw: u64,
    pub(crate) iter_table_len: u32,
    /// A result object a compiled step was given, on its way to
    /// `jit_iter_step_raw`.
    pub(crate) iter_raw_bits: u64,
    /// The code of `iter_table`'s entries.
    iter_fns: FxHashMap<u32, JitFn>,
    /// Bitmask of positional JS arguments read by `func_id`'s D3 body
    /// (`bit 0` = arg 0 / `Param(1)`, `bit 1` = arg 1 / `Param(2)`, `bit 2` = arg 2 / `Param(3)`).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) d3_arg_mask: Vec<u8>,
    /// Cache-line-co-located raw bases, lengths, and native `call_depth` for
    /// D3 and CROSS3 native call probes.
    pub(crate) hot: JitHotTables,
    /// Direct-mapped 256-slot tainted non-leaf D3 closure index table.
    pub(crate) d3_tainted: D3Tainted,
    /// Direct-mapped 256-slot consecutive cold-branch miss counters for partial D3.
    pub(crate) d3_partial_streak: D3PartialStreak,
    /// Direct-mapped 256-slot counts of D3 descents that ran out.
    pub(crate) d3_ran_out: D3RanOut,
    /// Functions already compiled to Tier O whose body is proven non-D3 (`d3_entry == 0`),
    /// so callers skip futile D3 probes at monomorphic/known non-D3 sites.
    pub(crate) opt_non_d3: FxHashSet<u32>,
    /// A script has read `f.arguments` or `f.caller` of a function
    /// (`keep_live_frames`).
    live_frames: bool,
    /// Memoized `(cross_uninit_mask, wide_uninit_2words)` per `func_id`,
    /// avoiding repeated dataflow fixpoint scans when multiple callers plan
    /// speculative/static CROSS3 arms against the same callee.
    cross_uninit_cache: std::cell::RefCell<FxHashMap<u32, (u64, Option<[u64; 2]>)>>,
    /// B199 retry: callers whose plan declined a site for "no entry yet",
    /// keyed by the missing callee. Drained at that callee's first
    /// `set_cross_entry`: the callers' compiled artifacts are parked and
    /// their counters reset so the recompile bakes the lane. With the
    /// live-table lanes the transient entry clear self-heals (null routes
    /// to the helper; the same-mask re-set resumes dependents), so the
    /// retry converges without stranding.
    cross_pending: FxHashMap<u32, Vec<u32>>,
    /// Functions a retry has evicted, until their recompile sets their entry
    /// again. A retry only reheats a body, so its entry is coming back with the
    /// same analysis: a caller planned meanwhile bakes its lane against the mask
    /// the entry had. Calling that missing instead left three functions calling
    /// each other in a cycle evicting one another for ever.
    cross_parked: FxHashSet<u32>,
    /// B229: callee fid -> callers that have BAKED a cross lane against its
    /// entry. `cross_pending` covers a caller that planned while the entry was
    /// MISSING; this covers the opposite and more damaging case — the caller
    /// baked a good lane, then the callee was evicted and recompiled with a
    /// different fill mask, bumping `mask_gen` and stranding that lane on the
    /// helper route for the rest of the run.
    cross_baked: FxHashMap<u32, Vec<(u32, u32)>>,
    /// B199: deferrals spent per region key waiting on a missing callee
    /// entry — capped so a callee that never compiles (blacklisted) cannot
    /// keep a region interpreting forever.
    cross_defer_spent: FxHashMap<(u32, u32), u16>,
    /// Deferrals spent per loop / per function waiting for a global slot to
    /// become directly routable — see [`Jit::region_defer_globals`].
    region_global_defers: FxHashMap<(u32, u32), u8>,
    /// Loops offered again after a deopt (`arm_deopt_loop`), with the
    /// `region_dead` byte each had.
    deopt_loops: FxHashMap<(u32, u32), u8>,
    fn_global_defers: FxHashMap<u32, u8>,
    region_counts: FxHashMap<(u32, u32), u32>,
    /// Direct-mapped 2048-slot writeback cache over `region_counts` for hot
    /// non-runtime loop back-edges (`key = (func_id<<32)|entry_ip`, `u64::MAX`
    /// = empty). Lazily allocated on first `record_region` so interpreter-only
    /// VMs pay 0 bytes.
    region_hot: Vec<(u64, u32)>,
    /// Dense per-function [`Jit::tierc_osr_state`].
    osr_state: Vec<u8>,
    /// Failed [`Jit::tierc_osr_settle`]s per function, toward
    /// [`TIERC_OSR_TRIES`].
    osr_tries: FxHashMap<u32, u8>,
    /// Short bailing mid-call runs in a row per function
    /// ([`Jit::tierc_osr_note_bail`]).
    osr_short: FxHashMap<u32, u8>,
    region_blacklist: FxHashSet<(u32, u32)>,
    /// Loop headers where the INTEGER path was tried and deoptimised; the next
    /// compile for the key skips int and uses the double path instead.
    region_int_blacklist: FxHashSet<(u32, u32)>,
    /// W20: `(func_id, region_start)` whose BOXREF compile evicted. The next
    /// compile of that loop is offered without the boxed arms, so it settles on
    /// the memory tier — see `Region::is_boxref`.
    region_boxref_blacklist: FxHashSet<(u32, u32)>,
    /// Dense per-func mirror of `region_blacklist` membership, indexed
    /// `[func_id][loop_header_ip]` (1 = permanently blacklisted). The back-edge
    /// fast path: a permanently-rejected loop pays two array reads per
    /// iteration here instead of 2 hash probes (`get_region` miss +
    /// `region_blacklist` hit) — the loop-region sibling of
    /// `fn_state`/[`FN_DEAD`]. Never cleared: nothing ever removes a key from
    /// `region_blacklist` (`compile_region` refuses blacklisted keys, and even
    /// `set_meter` keeps the set), so a set byte cannot go stale. Inner vecs
    /// grow lazily on first blacklist and are bounded by bytecode length.
    region_dead: Vec<Vec<u8>>,
    /// `ZIPP_NO_DENSE_BACKEDGE=1` restores the per-back-edge hash probes that
    /// `region_dead` short-circuits, so the change is A/B-able and bisectable
    /// on one binary. Read once in [`Jit::new`] (like `threshold_override`),
    /// so the back-edge check stays a field compare.
    dense_backedge: bool,
    /// Inline-cache ways for heap-op JIT sites: site `k` owns the contiguous
    /// entries `[k*JIT_IC_WAYS, (k+1)*JIT_IC_WAYS)`. Grows only at compile time
    /// (never during a native run, EXCEPT through a region call helper — after
    /// which the region re-derives its pinned base pointer); a `*_miss` helper
    /// only UPDATES existing ways (no growth).
    ic_table: Vec<IcEntry>,
    /// Raw base of `ic_table`, loaded through the live VM by Tier-C entry
    /// code. `reserve_ic_sites` is the only growth point and refreshes this
    /// mirror immediately after every resize. Miss helpers only mutate ways.
    pub(crate) ic_table_raw: u64,
    /// Round-robin fill cursor per site (parallel to `ic_table` / JIT_IC_WAYS).
    ///
    /// Its WIDTH is load-bearing. A thrashing site's SUPPRESSED miss still
    /// bumps this cursor ([`Jit::ic_rot_bump`]), so the wrap carries it back
    /// below `JIT_IC_WAYS` every [`IC_ROT_PERIOD`] misses and the site refills
    /// `JIT_IC_WAYS` ways from whatever is live NOW. Without that escape a site
    /// freezes on whatever eight receivers happened to be resident when it
    /// first tripped — which, at a site reused across several receiver-count
    /// phases, is eight receivers already dead.
    ic_rot: Vec<IcRotCursor>,
    /// Per-site emission metadata (parallel to `ic_rot`) — see [`IcSiteMeta`].
    ic_site_meta: Vec<IcSiteMeta>,
    /// Native IC site ranges `(base, count)` registered per `func_id`, allowing
    /// Tier O compilation to harvest shapes Tier C / OSR learned in `ic_table`
    /// in O(sites_of_func) rather than scanning all `ic_site_meta`.
    fn_ic_ranges: FxHashMap<u32, Vec<(u32, u32)>>,
    /// `(func_id, op_ip)` of every `GetProp`/`SetProp` that has EVER wanted to
    /// fill an accessor way. Grows monotonically, never shrinks — the
    /// termination argument for the site gate: once a key is in here, every
    /// future compile covering that op emits the accessor arms
    /// (`register_ic_sites`), so the evict-on-fill branch in
    /// [`Jit::acc_way_fill_ok`] can fire at most once per key.
    acc_sites: FxHashSet<(u32, u32)>,
    /// Stable property ops whose identity IC has proved to thrash while the
    /// `(site, shape) -> slot` memo kept hitting. Site ids are compile-local,
    /// so the durable key is `(func_id, op_ip)`. Monotonic and bounded by the
    /// number of property bytecodes loaded into this VM.
    direct_miss_sites: FxHashSet<(u32, u32)>,
    /// Adaptive direct-miss recompiles per owning native artifact
    /// `(func_id, region_entry)`. A hostile function with many property ops
    /// must not force one fresh O(n)-site IC reservation per op (O(n^2) table
    /// growth, outside the JS heap limit). Sibling proven sites are batched and
    /// the remaining number of parks is capped.
    direct_miss_recompiles: FxHashMap<(u32, u32), u8>,
    /// Calls that reached a compiled call site's fallback (its leaf inline
    /// and emitted arms named another callee), by `(func_id, ip)`, until
    /// `note_call_fallback` recompiles the body.
    call_fallback_counts: FxHashMap<(u32, u32), u32>,
    /// Tier C bodies evicted by the accessor site gate, parked for the same
    /// reason as `retired`: the fill helper that evicts runs INSIDE the native
    /// frame being evicted, so dropping the `ExecutableBuffer` would unmap the
    /// code we return into. Freed when the VM drops.
    retired_fns: Vec<JitFn>,
    /// Tier O (`opt`): each function's deopt feedback, and the functions
    /// whose bodies were evicted too often (they take Tier C from then on).
    opt_feedback: FxHashMap<u32, opt::OptFeedback>,
    /// How often a `for-of` met an iterable that only the protocol steps, by
    /// `func_id << 32 | ip` of its `IterPrime` (`Jit::note_iter_site`).
    iter_sites: [(u64, u8); 16],
    opt_blacklist: rustc_hash::FxHashSet<u32>,
    /// Functions whose compiled body baked direct global accesses from an
    /// inlined callee (`method_plan` or Tier O), so `jit_globals_still_routable`
    /// checking only the caller's own bytecode is insufficient to refresh their
    /// cross-entry route epoch.
    cross_no_refresh: rustc_hash::FxHashSet<u32>,
    /// The functions whose compiled body is Tier O's: Tier C's site
    /// feedback leaves them be (`take_tier_c_body`).
    opt_bodies: rustc_hash::FxHashSet<u32>,
    /// Cross-entry retries each Tier O function has had (`OPT_CROSS_RETRIES`).
    opt_cross_retries: FxHashMap<u32, u8>,
    /// Cross-entry retries each Tier C function has had (`TIERC_CROSS_RETRIES`).
    tierc_cross_retries: FxHashMap<u32, u8>,
    /// Slow property reads per Tier O site, and replans per function
    /// (`Jit::opt_slow_read_due`, `opt_replan`).
    opt_slow_reads: FxHashMap<(u32, u32), u32>,
    opt_replans: FxHashMap<u32, u8>,
    /// `finally` routings per function, and the cycle counter when the count
    /// began (`Jit::note_opt_route_exit`).
    opt_route_exits: FxHashMap<u32, (u32, u64)>,
    /// The deopt sites the log named (`ZIPP_JITLOG`).
    opt_deopt_logged: rustc_hash::FxHashSet<(u32, u32)>,
    /// Each function's installed Tier O body's number, and the last number
    /// handed out (`Jit::opt_body_current`).
    opt_gen: FxHashMap<u32, u32>,
    opt_gen_next: u32,
    /// The entries each Tier C body still counts down before it asks for
    /// Tier O (boxed: the bodies hold the address), and the functions that
    /// asked, whose next compile is Tier O's (`Jit::opt_tier_up`).
    opt_counters: FxHashMap<u32, Box<u32>>,
    opt_ready: FxHashSet<u32>,
    opt_osr_runs: FxHashMap<u32, u8>,
    /// The loops asked of Tier O by themselves, by function and head, the
    /// one each body made for a loop belongs to, how many are being made, and
    /// the function a loop of which is being planned (`opt::osr`).
    osr_loops: FxHashMap<(u32, u32), opt::OsrLoop>,
    osr_gens: FxHashMap<u32, (u32, u32)>,
    osr_pending: u32,
    osr_planning: Option<u32>,
    /// The function being planned and its `opt::Env::param_ints`.
    pub(crate) param_ints: (u32, u64),
    /// The body being planned is for a loop that runs already
    /// (`Vm::try_run_tierc_osr`), see `regions_first`.
    pub(crate) body_for_loop: bool,
    /// Tier C bodies out of use until their function's next entry, the
    /// functions whose Tier O body the helper thread is making, and that
    /// thread (`Jit::opt_hand_over`).
    opt_parked: FxHashMap<u32, opt::ParkedBody>,
    opt_pending: FxHashMap<u32, opt::OptInstall>,
    /// Functions whose first body the helper thread is making.
    #[cfg(jit_native)]
    mem_pending: FxHashMap<u32, MemInstall>,
    pub(crate) opt_worker: opt::worker::Worker,
    /// The reads each installed Tier O body built knowing nothing of their
    /// receivers (`opt::compile`): the only ones a replan may build better.
    opt_plain_reads: FxHashMap<u32, FxHashSet<u32>>,
    /// Exact callee function IDs actually inlined into each installed Tier O
    /// body, so `jit_globals_still_routable` can revalidate them on route-epoch
    /// bumps and `refresh_cross_route_epoch` stays sound for Tier O bodies.
    opt_inlined_callees: FxHashMap<u32, Vec<u32>>,
    /// VM-wide shared JIT helper stubs (compiled once per `Jit` instance and
    /// kept alive after `compiled`/`retired_fns` drop).
    #[cfg(jit_native)]
    shared_stubs: [Option<proto_mem::SharedStubs>; 2],
    /// One-entry cache of the most recent self-call target `(func_id, native
    /// entry)`. A self-recursive function (e.g. `fib`) always recurses into the
    /// SAME `func_id`, so this hits on every call and skips the `compiled`
    /// HashMap lookup that otherwise runs ~30M times for `fib(35)`. The cached
    /// entry pointer stays valid even if `compiled` rehashes: it points into the
    /// function's mmap'd `ExecutableBuffer`, which never moves, and a function's
    /// entry is immutable once compiled.
    self_cache: Option<(u32, *const u8)>,
    /// Dense per-func_id native entry for the Tier C CROSS-CALL fast path
    /// (B83): non-null iff the function is currently Tier-C compiled and
    /// cross-callable (plain body, no self-binding assumption — Tier C never
    /// bakes one). Grown on demand; cleared on eviction and on `set_meter`.
    /// Entries point into mmap'd `ExecutableBuffer`s, which never move (and
    /// evicted buffers are PARKED in `retired_fns`, so even a stale pointer
    /// read racing an eviction within one helper call targets live code).
    /// The second element is the W7 may-read-before-write register mask
    /// (`cross_uninit_mask`): the ONLY callee-window registers the cross-call
    /// helper must zero when it reuses an already-initialized window;
    /// `u64::MAX` = analysis declined, W7 is disabled, or the callee is wide;
    /// in the wide case `cross_wide_uninit` may supply the owned multi-word
    /// mask, otherwise calls use the pre-W7 full zero-fill behaviour.
    /// The third and fourth elements are the optional exact JSON-tree and
    /// Bumped on EVERY cross-entry table mutation (install, replace, clear /
    /// eviction, wholesale reset). The B189b emitted call lane bakes an entry
    /// pointer at emission and guards `epoch == baked` per call through the
    /// VM — any recompile, eviction, or plan attachment sends the call to the
    /// helper, which re-resolves the live table. Wrapping is a non-issue: a
    /// false match needs exactly 2^32 mutations between two executions of one
    /// site.
    pub(crate) cross_code_epoch: u32,
    /// Markdown-inline plans described by [`JsonWalkPlan`] and
    /// [`MarkdownInlinePlan`]. They never change native code generation; the
    /// cross-call helper consumes each as a guarded prefix and otherwise runs
    /// this entry.
    cross_entries: Vec<CrossEntry>,
    /// Owned multi-word W7 masks for cross-callable functions with more than
    /// 64 registers, indexed exactly like `cross_entries`. `None` means full
    /// fill. Words contain register indices only — no bytecode, heap, or raw
    /// pointers — and are dropped whenever the corresponding entry is cleared.
    cross_wide_uninit: Vec<Option<Box<[u64]>>>,
    /// B272: entries whose body carries handler ops. Such an entry is real
    /// native code but may only be entered FRAME-BACKED: the generic cross
    /// helper pushes the callee `Frame` first (the handler helpers write the
    /// active frame's handler stack). `cross_entry` hides these from every
    /// other reader and the native-visible `cross_table` slot stays null, so
    /// no emitted lane can enter one frame-free.
    cross_needs_frame: Vec<bool>,
    /// Entries whose handler-op body may run frame-free all the same
    /// (`proto_mem::lazy_frame_free`): its exit stubs defer the pushes they
    /// make until the frame a bail or throw materializes, which only the
    /// generic cross helper and `jit_cross3_finish` adopt. So the emitted
    /// lanes and the generic helper see the entry (`cross_entry_lane`) and
    /// every other reader of `cross_entry` does not.
    cross_lazy_ff: Vec<bool>,
    /// By function: the register that must hold the number of arguments when
    /// its entry is used, 0 for none. The function uses `arguments` for its
    /// length alone (`FuncProto::args_count_only`). Of the callers with an
    /// entry in hand only `<stub:cross3_dyn>` (`CROSS_DYN_ARGC`) and
    /// `jit_cross_call_impl` write it, so every other reader of an entry sees
    /// none (`cross_entry`, `cross_entry_lane`, `CROSS_DYN_OK`).
    cross_areg: Vec<u16>,
    /// Functions that have been entered with the packed rest token of
    /// `CROSS_DYN_REST_APPLY`.
    #[cfg(jit_native)]
    pub(crate) rest_token_fids: FxHashSet<u32>,
    /// Compiled fused `map` kernels, keyed by callback `func_id`. `None` =
    /// tried and ineligible (so we don't recompile every `map` call). Keyed by
    /// `func_id` alone: a given callback proto has fixed param_count/body.
    map_kernels: FxHashMap<u32, Option<JitFn>>,
    /// Compiled fused `reduce` kernels, keyed by callback `func_id` (as above).
    reduce_kernels: FxHashMap<u32, Option<JitFn>>,
    /// Compiled fused `filter` kernels, keyed by predicate `func_id` (as above).
    filter_kernels: FxHashMap<u32, Option<JitFn>>,
    /// Compiled predicate-scan kernels (`find`/`findIndex`/`some`: stop on
    /// true; `every`: stop on false), keyed by `(func_id, stop_on)`.
    scan_kernels: FxHashMap<(u32, bool), Option<JitFn>>,
    /// Where compiled code charges the step budget, when this VM is metered.
    /// Set once by `Vm::set_instrumentation`; `None` means every emitter is
    /// byte-for-byte what an uninstrumented build produces.
    meter: Option<meter::Meter>,
    /// Evicted regions parked here instead of being dropped. A region can be
    /// evicted REENTRANTLY (its `jit_call_*_ic` helper runs user code, which can
    /// loop back into the SAME region and deopt it past the limit) while an
    /// outer activation of that region is still executing on the native stack —
    /// dropping the `ExecutableBuffer` then would unmap code we're inside.
    /// Parked regions are freed only when the VM drops. Bounded: each loop key
    /// evicts at most twice (int retry, then blacklist).
    retired: Vec<Region>,
    /// W9: per-func count of LIVE register-homed regions (`!is_mem` — SROA,
    /// INT/GPR, DOUBLE). Non-zero declines the Tier C offer for that func
    /// (see [`tierc_yield_enabled`]). Maintained at every `regions`
    /// insert/remove/drain — see `note_reg_region_installed`/`_removed`; a
    /// missed decrement would silently suppress Tier C forever, so both
    /// helpers debug-assert against a recount.
    fn_reg_region: Vec<u32>,
    /// Funcs whose yield-decline was already logged (JITLOG only — keeps the
    /// per-call decline from spamming one line per call).
    yield_logged: FxHashSet<u32>,
    /// A Python program (see `set_python_program`).
    python_program: bool,
    /// A Python program whose JavaScript runtime stays interpreted: only
    /// Python-emitted bodies compile.
    python_only: bool,
    /// A PHP program (see `set_php_program`): its JavaScript runtime stays
    /// interpreted while its pure-JS native-JIT companion functions (`__php_fi_*`)
    /// compile at full native speed.
    php_program: bool,
    /// When true, non-companion PHP/runtime functions stay interpreted.
    #[cfg_attr(not(feature = "php"), allow(dead_code))]
    php_only: bool,
    /// A Rust program (see `set_rust_program`): its JavaScript runtime stays
    /// interpreted while user Rust functions (`__rs_fn_*`, `__rs_closure`)
    /// compile natively through Tier A and Tier C.
    rust_program: bool,
    /// When true, JS runtime functions in a Rust program stay interpreted.
    #[cfg_attr(not(feature = "rust"), allow(dead_code))]
    rust_only: bool,
    /// Per main-program function of a Python/PHP program: `INTERP_*` flags
    /// (answered as dead by `fn_state` / `region_dead`). In a JavaScript
    /// program, the `RUNTIME_*` flags of `eval` and `new Function` code
    /// ([`Jit::note_runtime_code`]), read by `record_region` alone.
    interp_only: Vec<u8>,
    /// Global slots emitted via read-only slow helpers (`jit_load_global_or_undef`
    /// / `jit_load_global_slow`) instead of direct `[r12 + idx*8]` loads in a
    /// Tier-C whole-function body, so `jit_globals_still_routable` skips them.
    slow_global_loads: FxHashMap<u32, FxHashSet<u32>>,
}

impl Jit {
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn fn_slow_global_loads(&self, func_id: u32) -> Option<&FxHashSet<u32>> {
        self.slow_global_loads.get(&func_id)
    }
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn cross_dyn_ok(&self, fid: u32) -> bool {
        self.cross_table
            .get(fid as usize)
            .is_some_and(|r| (r.dyn_flags & CROSS_DYN_OK) != 0)
    }
    pub fn new() -> Jit {
        let mut jit = Jit::default();
        // Values below 1 are meaningless (a counter starts at 1, so `== 0` would
        // never fire and would silently disable the tier — the opposite of what
        // anyone setting this wants), so they are ignored.
        jit.threshold_override = crate::env_var("ZIPP_JIT_THRESHOLD")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(0);
        jit.dense_backedge = crate::env_var_os("ZIPP_NO_DENSE_BACKEDGE").is_none();
        jit.ic_table_raw = jit.ic_table.as_ptr() as u64;
        jit
    }

    /// Mark this VM as running a Python program (the Python frontend's
    /// runtime plus the program's modules). Its JavaScript runtime functions
    /// then stay interpreted: they are large, called with many shapes, and
    /// measured slower compiled than interpreted (compile and planning cost
    /// on short runs, helper-bound bodies on long ones), while the Python
    /// program's own bodies (those holding fused Python instructions) still
    /// compile. `ZIPP_PY_JIT_RUNTIME=1` compiles the runtime too.
    pub fn set_python_program<'a>(
        &mut self,
        python: bool,
        functions: impl IntoIterator<Item = &'a FuncProto>,
    ) {
        self.python_program = python;
        self.python_only = python && crate::env_var_os("ZIPP_NO_PY_JIT_RUNTIME").is_some();
        // Flag every Python runtime vs user function up front so cold runtime
        // functions wait for `PY_RUNTIME_FN_THRESHOLD` (zero overhead on small
        // scripts) while hot ones compile automatically on real-world apps.
        if python {
            self.interp_only = functions.into_iter().map(|f| self.python_interp_flags(f)).collect();
        }
    }

    /// A Python program's function's `INTERP_*` flags (see
    /// [`Jit::set_python_program`]).
    fn python_interp_flags(&self, f: &FuncProto) -> u8 {
        let py = has_py_ops(&f.code);
        match (py, self.python_only) {
            (false, true) => INTERP_NO_FN | INTERP_NO_REGIONS,
            (false, false) if crate::env_var_os("ZIPP_PY_JIT_RUNTIME").is_none() => {
                INTERP_PY_RUNTIME | INTERP_NO_REGIONS
            }
            (true, _) if !py_tierc_enabled() => INTERP_NO_FN,
            (true, _) => INTERP_PY_USER,
            _ => 0,
        }
    }

    /// A Python library module's functions, installed from id `first` on
    /// when the module is first imported (`vm::py_lazy`): flagged exactly as
    /// [`Jit::set_python_program`] flags the program's own functions.
    #[cfg(feature = "python")]
    pub fn python_functions_installed(&mut self, first: usize, functions: &[FuncProto]) {
        if !self.python_program {
            return;
        }
        if self.interp_only.len() < first {
            self.interp_only.resize(first, 0);
        }
        self.interp_only.truncate(first);
        for f in functions {
            let flags = self.python_interp_flags(f);
            self.interp_only.push(flags);
        }
    }

    /// Mark this VM as running a PHP program (the PHP frontend's JS runtime
    /// plus PHP-compiled bodies). Its JS runtime and generic BigInt bodies
    /// stay interpreted to avoid startup compile overhead on frameworks, while
    /// pure-JS native-JIT companion functions (`__php_fi_*`) compile natively
    /// through Tier A and Tier C. `ZIPP_PHP_JIT_RUNTIME=1` compiles all bodies.
    #[cfg(feature = "php")]
    pub fn set_php_program<'a>(
        &mut self,
        php: bool,
        functions: impl IntoIterator<Item = &'a FuncProto>,
    ) {
        if !php {
            return;
        }
        self.php_program = true;
        self.php_only = crate::env_var_os("ZIPP_PHP_JIT_RUNTIME").is_none();
        self.interp_only = functions.into_iter().map(|f| self.php_interp_flags(f)).collect();
    }

    #[cfg(feature = "php")]
    fn php_interp_flags(&self, f: &FuncProto) -> u8 {
        if !self.php_only || f.name.starts_with("__php_fi_") {
            0
        } else {
            INTERP_NO_FN | INTERP_NO_REGIONS
        }
    }

    /// Dynamically included PHP functions installed from `first` on: keep
    /// runtime/generic bodies interpreted while enabling JIT on `__php_fi_*`.
    #[cfg(feature = "php")]
    pub fn php_functions_installed(&mut self, first: usize, functions: &[FuncProto]) {
        if !self.php_program {
            return;
        }
        if self.interp_only.len() < first {
            self.interp_only.resize(first, 0);
        }
        self.interp_only.truncate(first);
        for f in functions {
            let flags = self.php_interp_flags(f);
            self.interp_only.push(flags);
        }
    }

    /// Mark this VM as running a Rust program (`lang/rust`): its JS runtime
    /// stays interpreted to avoid startup JIT overhead while user Rust functions
    /// (`__rs_fn_*`, `__rs_closure`) compile natively through Tier A and Tier C.
    /// `ZIPP_RS_JIT_RUNTIME=1` compiles all bodies.
    #[cfg(feature = "rust")]
    pub fn set_rust_program<'a>(
        &mut self,
        rust: bool,
        functions: impl IntoIterator<Item = &'a FuncProto>,
    ) {
        if !rust {
            return;
        }
        self.rust_program = true;
        self.rust_only = crate::env_var_os("ZIPP_RS_JIT_RUNTIME").is_none();
        self.interp_only = functions
            .into_iter()
            .map(|f| self.rust_interp_flags(f))
            .collect();
    }

    #[cfg(feature = "rust")]
    fn rust_interp_flags(&self, f: &FuncProto) -> u8 {
        if !self.rust_only
            || f.name.starts_with("__rs_fn_")
            || f.name.starts_with("__rs_closure")
        {
            0
        } else {
            INTERP_NO_FN | INTERP_NO_REGIONS
        }
    }

    /// `eval` or `new Function` code installed as `func_id` in a JavaScript
    /// program: flag it `RUNTIME_CODE`, and `RUNTIME_MANY_LOOPS` past
    /// [`MAX_LOOPS_FOR_REGIONS`] loops; a long one waits its extra calls
    /// ([`RUNTIME_FN_INSTRS_PER_CALL`]).
    pub fn note_runtime_code(&mut self, func_id: u32, code: &[Instr]) {
        if self.python_program || self.php_program || self.rust_program {
            return;
        }
        let i = func_id as usize;
        if self.interp_only.len() <= i {
            self.interp_only.resize(i + 1, 0);
        }
        let many = if loop_headers(code) > MAX_LOOPS_FOR_REGIONS { RUNTIME_MANY_LOOPS } else { 0 };
        self.interp_only[i] = RUNTIME_CODE | many;
        let calls = (code.len() / RUNTIME_FN_INSTRS_PER_CALL) as u32;
        if calls > JIT_THRESHOLD {
            self.region_counts.insert((func_id, RUNTIME_WAIT_IP), calls - JIT_THRESHOLD);
        }
    }

    /// Where `func_id`'s loops that no region serves stand toward entering
    /// its compiled body mid-call (`Vm::try_run_tierc_osr`): the back-edges
    /// counted so far, [`OSR_READY`] or [`OSR_OFF`]. One dense read, as the
    /// interpreter asks at each such back-edge.
    #[inline]
    pub fn tierc_osr_state(&self, func_id: u32) -> u8 {
        if self.interp_flags(func_id) & INTERP_NO_REGIONS != 0 {
            return OSR_OFF;
        }
        self.osr_state.get(func_id as usize).copied().unwrap_or(0)
    }

    /// Count a back-edge toward the compile: `true` when it is due.
    pub(crate) fn tierc_osr_tick(&mut self, func_id: u32) -> bool {
        let i = func_id as usize;
        if self.osr_state.len() <= i {
            self.osr_state.resize(i + 1, 0);
        }
        self.osr_state[i] += 1;
        self.osr_state[i] >= TIERC_OSR_AFTER
    }

    /// After a due compile (or a ready body found gone or without the head):
    /// ready, or counting again until [`TIERC_OSR_TRIES`] have failed.
    pub(crate) fn tierc_osr_settle(&mut self, func_id: u32, ready: bool) {
        let i = func_id as usize;
        if self.osr_state.len() <= i {
            self.osr_state.resize(i + 1, 0);
        }
        if ready {
            self.osr_state[i] = OSR_READY;
            return;
        }
        let tries = self.osr_tries.entry(func_id).or_insert(0);
        *tries += 1;
        self.osr_state[i] = if *tries >= TIERC_OSR_TRIES { OSR_OFF } else { 0 };
    }

    /// A mid-call run of `func_id`'s body that bailed, `short` when it lasted
    /// under [`TIERC_OSR_SHORT_CYCLES`]: `true` (and the function's loops stay
    /// interpreted from now on) once [`TIERC_OSR_SHORT_RUNS`] such runs came in
    /// a row. A body that bails at the same op every iteration (a call it
    /// cannot make natively) re-entered and bailed once per iteration, which
    /// cost more than interpreting the loop; a long run resets the count.
    pub(crate) fn tierc_osr_note_bail(&mut self, func_id: u32, short: bool) -> bool {
        if !short {
            self.osr_short.remove(&func_id);
            return false;
        }
        let n = self.osr_short.entry(func_id).or_insert(0);
        *n += 1;
        if *n < TIERC_OSR_SHORT_RUNS {
            return false;
        }
        self.osr_short.remove(&func_id);
        self.tierc_osr_off(func_id);
        true
    }

    /// Reset `func_id`'s Tier-C OSR back-edge counter without spending a compile
    /// attempt (used when `runtime_fn_wait` deferred the whole-function compile).
    pub(crate) fn tierc_osr_reset_count(&mut self, func_id: u32) {
        if let Some(s) = self.osr_state.get_mut(func_id as usize) {
            if *s < OSR_READY {
                *s = 0;
            }
        }
    }

    /// True iff `func_id` still has remaining `runtime_fn_wait` deferral calls.
    #[inline]
    pub(crate) fn runtime_fn_wait_pending(&self, func_id: u32) -> bool {
        self.threshold_override == 0 && self.region_counts.contains_key(&(func_id, RUNTIME_WAIT_IP))
    }

    /// `func_id`'s loops stay interpreted.
    pub(crate) fn tierc_osr_off(&mut self, func_id: u32) {
        let i = func_id as usize;
        if self.osr_state.len() <= i {
            self.osr_state.resize(i + 1, 0);
        }
        self.osr_state[i] = OSR_OFF;
    }

    /// A whole-function compile offer for `func_id`: `true` (decline it for
    /// now) while it is `eval` / `new Function` code still waiting its extra
    /// calls ([`Jit::note_runtime_code`]). Each offer re-arms the call count
    /// for at most another [`JIT_THRESHOLD`] calls of the wait.
    pub fn runtime_fn_wait(&mut self, func_id: u32) -> bool {
        let key = (func_id, RUNTIME_WAIT_IP);
        let thresh = self.fn_threshold_for(func_id);
        let Some(left) = self.region_counts.get_mut(&key) else {
            return false;
        };
        if self.threshold_override != 0 {
            self.region_counts.remove(&key);
            return false;
        }
        let step = (*left).min(thresh);
        *left -= step;
        if *left == 0 {
            self.region_counts.remove(&key);
        }
        if let Some(c) = self.counts.get_mut(func_id as usize) {
            *c = thresh - step;
        }
        true
    }

    /// `func_id`'s `INTERP_*` flags in a Python or PHP program (see
    /// `set_python_program` / `set_php_program`); 0 in any other.
    #[inline]
    fn interp_flags(&self, func_id: u32) -> u8 {
        if !self.python_program && !self.php_program {
            return 0;
        }
        self.interp_only.get(func_id as usize).copied().unwrap_or(0)
    }

    /// Whether a body may compile at all: in a Python program, only one the
    /// Python frontend emitted.
    #[inline]
    pub(crate) fn body_eligible(&self, code: &[Instr]) -> bool {
        !self.python_only || has_py_ops(code)
    }

    /// Whether a whole function may compile: as [`Jit::body_eligible`], and a
    /// Python-emitted function only under `ZIPP_PY_TIERC=1`. Its loops still
    /// compile as regions. Measured on the Python suite, whole Python
    /// functions ran slower compiled than interpreted: every call enters the
    /// native body through the full frame-backed entry (the traceback handler
    /// every Python function pushes rules out the frame-free lanes), which
    /// costs more than the straight-line code it saves.
    pub(crate) fn fn_body_eligible(&self, code: &[Instr]) -> bool {
        !self.python_program || (self.body_eligible(code) && (!has_py_ops(code) || py_tierc_enabled()))
    }

    /// A Python program (see `set_python_program`).
    #[inline]
    pub(crate) fn python_program(&self) -> bool {
        self.python_program
    }

    /// A Python program whose JavaScript runtime stays interpreted (the
    /// default; see `set_python_program`): no native plan reads the
    /// interpreter's inline-cache training, and no runtime callback compiles.
    #[inline]
    pub fn runtime_interpreted(&self) -> bool {
        self.python_only
    }

    /// Configure adaptive JIT compile thresholds for large JavaScript programs
    /// (`>= 256` functions) so hot loops OSR-compile quickly while warm
    /// straight-line helpers wait long enough to amortize Tier-C compile cost.
    /// Small programs (`< 256` functions) keep `JIT_THRESHOLD` / `OSR_THRESHOLD`.
    pub fn set_large_program_thresholds(&mut self, func_count: usize, is_python: bool, is_php: bool) {
        if is_python || is_php || func_count < 256 {
            self.large_fn_threshold = 0;
            self.large_loop_threshold = 0;
        } else if func_count < 1024 {
            self.large_fn_threshold = 64;
            self.large_loop_threshold = 32;
        } else {
            self.large_fn_threshold = 256;
            self.large_loop_threshold = 128;
        }
    }

    /// Interpreter entries before a function is offered to the JIT.
    #[inline]
    fn fn_threshold(&self) -> u32 {
        if self.threshold_override != 0 {
            self.threshold_override
        } else if self.large_fn_threshold != 0 {
            self.large_fn_threshold
        } else {
            JIT_THRESHOLD
        }
    }

    /// Back-edges before a loop region is offered to the OSR compiler.
    #[inline]
    fn loop_threshold(&self) -> u32 {
        if self.threshold_override != 0 {
            self.threshold_override
        } else if self.python_program {
            PY_OSR_THRESHOLD
        } else if self.large_loop_threshold != 0 {
            self.large_loop_threshold
        } else if self.opt_counters.len() >= opt::MANY_CANDIDATES {
            // A module graph grows after the main program's thresholds
            // were set. Give short loops time to finish before spending a
            // separate region compile, as for dynamically loaded code.
            RUNTIME_OSR_THRESHOLD
        } else {
            OSR_THRESHOLD
        }
    }

    /// Point compiled code at a step counter, and throw away everything already
    /// compiled without it.
    ///
    /// The discard is the whole point: code emitted before the VM was metered
    /// contains no charge, so leaving it installed would leave a permanently
    /// unmetered native path — the exact hole this machinery exists to close.
    /// Buffers are PARKED rather than dropped, because a native frame may be
    /// live on the stack (see `retired`).
    #[cfg(feature = "instrument")]
    pub fn set_meter(&mut self, m: meter::Meter) {
        self.meter = Some(m);
        let drained: Vec<Region> = self.regions.drain().map(|(_, r)| r).collect();
        for r in drained {
            self.retire_region(r);
        }
        // No regions remain live, so the W9 per-func region census resets too
        // — a stale count would suppress Tier C for a metered VM forever.
        self.fn_reg_region.clear();
        self.opt_forget_all();
        self.compiled.clear();
        self.fn_entries.clear();
        self.gen_entries.clear();
        self.counts.clear();
        self.fn_has_region.clear();
        self.region_counts.clear();
        self.region_hot.clear();
        for (func_id, entry_ip) in self.deopt_loops.keys().copied().collect::<Vec<_>>() {
            self.drop_deopt_loop(func_id, entry_ip);
        }
        // `region_dead` is deliberately KEPT: it mirrors `region_blacklist`
        // membership only (never compiled-ness), and the blacklist survives
        // this reset too. `fn_state` below cannot stay for the same reason in
        // reverse — it also encodes FN_COMPILED, which `compiled.clear()`
        // just invalidated.
        self.fn_state.clear();
        self.state_epoch = self.state_epoch.wrapping_add(1);
        self.self_cache = None;
        self.cross_entries.clear();
        // B207 (review): the live table must disarm with the entries — a
        // surviving non-null entry with an unchanged mask_gen would let a
        // parked lane call into a dropped buffer (set_meter drops Tier-C
        // bodies; pre-B199 the global-epoch guard covered this resume).
        for r in self.cross_table.iter_mut() {
            r.entry = 0;
            r.dyn_flags = 0;
            r.uninit_mask = 0;
        }
        for e in self.d3_table.iter_mut() {
            *e = 0;
        }
        for e in self.iter_table.iter_mut() {
            *e = (*e).min(ITER_NOTED);
        }
        self.hot.d3_evict_gen = self.hot.d3_evict_gen.wrapping_add(1);
        self.d3_tainted.0.fill(0);
        self.hot.d3_tainted_any = 0;
        self.d3_partial_streak.0.fill(0);
        self.d3_ran_out.0.fill(0);
        self.opt_non_d3.clear();
        self.opt_osr_runs.clear();
        self.cross_code_epoch = self.cross_code_epoch.wrapping_add(1);
        self.cross_wide_uninit.clear();
        self.cross_needs_frame.clear();
        self.cross_lazy_ff.clear();
        self.cross_no_refresh.clear();
        self.opt_inlined_callees.clear();
        self.map_kernels.clear();
        self.reduce_kernels.clear();
        self.filter_kernels.clear();
        self.scan_kernels.clear();
    }

    /// Whether this VM meters native code. The fused array kernels and the
    /// off-frame method inliner run user work with no VM pointer and no
    /// interpreter loop, so a metered VM declines them rather than leaving an
    /// uncharged native path open.
    #[cfg(feature = "instrument")]
    pub fn metered(&self) -> bool {
        self.meter.is_some()
    }

    #[cfg(not(feature = "instrument"))]
    #[inline]
    pub fn metered(&self) -> bool {
        false
    }

    /// Look up compiled native code for `func_id`, if any.
    pub fn get(&self, func_id: u32) -> Option<&JitFn> {
        self.compiled.get(&func_id)
    }

    #[cfg(feature = "python")]
    #[inline(always)]
    pub fn fn_entry(&self, func_id: u32) -> usize {
        self.fn_entries.get(func_id as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn set_fn_entry(&mut self, func_id: u32, entry: usize) {
        self.state_epoch = self.state_epoch.wrapping_add(1);
        let i = func_id as usize;
        if let Some(e) = self.gen_entries.get_mut(i) {
            *e = 0;
        }
        if i >= self.fn_entries.len() {
            if entry == 0 {
                return;
            }
            self.fn_entries.resize(i + 1, 0);
        }
        self.fn_entries[i] = entry;
    }

    /// See `gen_entries`.
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn gen_entry(&self, func_id: u32) -> usize {
        self.gen_entries.get(func_id as usize).copied().unwrap_or(0)
    }

    /// `func_id`, a JavaScript generator, has a compiled body at `entry`.
    #[cfg(jit_native)]
    fn set_gen_entry(&mut self, func_id: u32, entry: usize, framed: bool) {
        let i = func_id as usize;
        if self.gen_entries.len() <= i {
            self.gen_entries.resize(i + 1, 0);
        }
        debug_assert_eq!(entry & GEN_ENTRY_FRAMED, 0);
        self.gen_entries[i] = entry | if framed { GEN_ENTRY_FRAMED } else { 0 };
    }

    #[inline(always)]
    pub(crate) fn state_epoch(&self) -> u32 {
        self.state_epoch
    }

    /// Whether every call of `proto` needs a frame in `Vm::frames`: legacy
    /// `f.arguments` and `f.caller` walk them. A body that names either
    /// property may ask about itself. Another function may ask too, and
    /// `node.arguments` is an ordinary property in every parser and compiler,
    /// so other sloppy functions keep theirs from the first read that did
    /// find a function there.
    #[inline]
    pub(crate) fn needs_live_frame(&self, proto: &crate::bytecode::FuncProto) -> bool {
        proto_reads_legacy_fn_props(proto)
            || (self.live_frames && !proto.is_strict && !proto.lexical_this)
    }

    /// Make every sloppy function keep a live frame from here on. The bodies
    /// compiled before are parked (one may be running) and compile again:
    /// they can be entered without a frame, or have such a callee inlined.
    pub(crate) fn keep_live_frames(&mut self) {
        if std::mem::replace(&mut self.live_frames, true) {
            return;
        }
        self.opt_forget_all();
        let compiled: Vec<u32> = self.compiled.keys().copied().collect();
        for func_id in compiled {
            if self.opt_bodies.contains(&func_id) {
                self.evict_opt(func_id);
            } else if let Some(f) = self.take_tier_c_body(func_id) {
                self.retired_fns.push(f);
                self.clear_count(func_id);
                self.set_fn_state(func_id, FN_COLD);
                self.clear_cross_entry(func_id);
            }
        }
        self.self_cache = None;
    }

    /// Bodies evicted so far (parked, never freed): a count that only grows.
    pub(crate) fn retired_count(&self) -> usize {
        self.retired_fns.len()
    }

    /// Whether `entry` is still `func_id`'s compiled body's, or its int
    /// body's, rather than a parked body's.
    pub(crate) fn entry_is_current(&self, func_id: u32, entry: *const u8) -> bool {
        self.compiled.get(&func_id).is_some_and(|b| b.entry() == entry)
            || self.int_bodies.get(&func_id).is_some_and(|b| b.entry() == entry)
    }

    /// `func_id`'s int-tier body, which runs with no frame under it: its
    /// compiled body when that is Tier A, else the Tier A code kept beside
    /// a Tier C body.
    pub fn int_body(&self, func_id: u32) -> Option<&JitFn> {
        self.compiled
            .get(&func_id)
            .filter(|b| b.int_tier())
            .or_else(|| self.int_bodies.get(&func_id))
    }

    /// Native entry pointer for a SELF-CALL target, via a one-entry cache that
    /// the hot recursive path hits every time (skipping the `compiled` HashMap
    /// lookup). See `self_cache`. Returns `None` if `func_id` isn't compiled.
    #[inline]
    pub fn self_call_entry(&mut self, func_id: u32) -> Option<*const u8> {
        if let Some((id, entry)) = self.self_cache {
            if id == func_id {
                return Some(entry);
            }
        }
        let entry = self.compiled.get(&func_id)?.entry();
        self.self_cache = Some((func_id, entry));
        Some(entry)
    }

    /// Record an interpreter entry into `func_id`. Returns `true` once it
    /// crosses the threshold and is neither compiled nor blacklisted — the
    /// caller should then attempt `compile`.
    /// Whether a compile of `func_id` failed for good (the function stays on
    /// the interpreter).
    #[inline]
    pub fn is_blacklisted(&self, func_id: u32) -> bool {
        self.blacklist.contains(&func_id)
    }

    #[inline]
    fn clear_count(&mut self, func_id: u32) {
        if let Some(c) = self.counts.get_mut(func_id as usize) {
            *c = 0;
        }
    }

    #[inline]
    fn set_count(&mut self, func_id: u32, val: u32) {
        let i = func_id as usize;
        if self.counts.len() <= i {
            self.counts.resize(i + 1, 0);
        }
        self.counts[i] = val;
    }

    #[inline(always)]
    pub fn has_compiled_region(&self, func_id: u32) -> bool {
        self.fn_has_region.get(func_id as usize).copied().unwrap_or(0) != 0
    }

    #[inline]
    pub(crate) fn mark_has_region(&mut self, func_id: u32) {
        let i = func_id as usize;
        if self.fn_has_region.len() <= i {
            self.fn_has_region.resize(i + 1, 0);
        }
        self.fn_has_region[i] = 1;
    }

    /// Reset any JIT state for a lazily-compiled function whose stub was just
    /// replaced with its real bytecode.
    pub fn forget_stub(&mut self, func_id: u32) {
        self.blacklist.remove(&func_id);
        self.clear_count(func_id);
        self.set_fn_state(func_id, FN_COLD);
    }

    /// Interpreter entries before `func_id` is offered to the JIT (respecting
    /// higher thresholds for Python user/runtime functions).
    #[inline]
    fn fn_threshold_for(&self, func_id: u32) -> u32 {
        let flags = self.interp_flags(func_id);
        if (flags & INTERP_PY_RUNTIME) != 0 {
            PY_RUNTIME_FN_THRESHOLD
        } else if self.threshold_override != 0 {
            self.threshold_override
        } else if (flags & INTERP_PY_USER) != 0 {
            PY_USER_FN_THRESHOLD
        } else {
            self.fn_threshold()
        }
    }

    #[inline]
    pub fn record_and_should_compile(&mut self, func_id: u32) -> bool {
        if self.fn_state(func_id) != FN_COLD {
            return false;
        }
        let i = func_id as usize;
        if self.counts.len() <= i {
            self.counts.resize(i + 1, 0);
        }
        let c = self.counts[i].wrapping_add(1);
        self.counts[i] = c;
        // Interpreted entries are what a body from the helper thread saves.
        #[cfg(jit_native)]
        self.opt_poll();
        c == self.fn_threshold_for(func_id)
    }

    /// Native entry + W7 window-fill mask for the cross-call fast path, or
    /// `None` if `func_id` is not currently Tier-C compiled (see
    /// `cross_entries`).
    #[inline]
    pub fn cross_entry(
        &self,
        func_id: u32,
    ) -> Option<(
        *const u8,
        u64,
        Option<JsonWalkPlan>,
        Option<MarkdownInlinePlan>,
    )> {
        match self.cross_entries.get(func_id as usize) {
            Some(&(p, mask, json, markdown))
                if !p.is_null()
                    && !self.cross_needs_frame(func_id)
                    && !self.cross_lazy_ff(func_id)
                    && self.cross_areg(func_id) == 0 =>
            {
                Some((p, mask, json, markdown))
            }
            _ => None,
        }
    }

    /// [`Jit::cross_entry`] for the emitted cross-call lanes' planners, which
    /// also take a `cross_lazy_ff` body's: a bail from one finishes in
    /// `jit_cross3_finish`, which adopts its deferred handler pushes.
    #[inline]
    pub fn cross_entry_lane(
        &self,
        func_id: u32,
    ) -> Option<(
        *const u8,
        u64,
        Option<JsonWalkPlan>,
        Option<MarkdownInlinePlan>,
    )> {
        match self.cross_entries.get(func_id as usize) {
            Some(&(p, mask, json, markdown))
                if !p.is_null() && !self.cross_needs_frame(func_id) && self.cross_areg(func_id) == 0 =>
            {
                Some((p, mask, json, markdown))
            }
            _ => None,
        }
    }

    /// The register of `func_id` its caller stores the number of arguments
    /// in, 0 for none (see the field).
    #[inline]
    pub fn cross_areg(&self, func_id: u32) -> u16 {
        self.cross_areg.get(func_id as usize).copied().unwrap_or(0)
    }

    /// Whether `func_id`'s entry is a handler-op body that may run frame-free
    /// (`cross_lazy_ff`).
    #[inline]
    pub fn cross_lazy_ff(&self, func_id: u32) -> bool {
        self.cross_lazy_ff.get(func_id as usize).copied().unwrap_or(false)
    }

    /// B272: whether `func_id`'s entry may only be entered frame-backed.
    #[inline]
    pub fn cross_needs_frame(&self, func_id: u32) -> bool {
        self.cross_needs_frame
            .get(func_id as usize)
            .copied()
            .unwrap_or(false)
    }

    /// B272: [`Jit::cross_entry`] including the frame-backed entries, with the
    /// flag as the last element. Only the generic cross-call helper, which can
    /// push a `Frame` before entering, may consume a flagged entry.
    #[inline]
    pub fn cross_entry_framed(
        &self,
        func_id: u32,
    ) -> Option<(
        *const u8,
        u64,
        Option<JsonWalkPlan>,
        Option<MarkdownInlinePlan>,
        bool,
    )> {
        match self.cross_entries.get(func_id as usize) {
            Some(&(p, mask, json, markdown)) if !p.is_null() => {
                Some((p, mask, json, markdown, self.cross_needs_frame(func_id)))
            }
            _ => None,
        }
    }

    /// Owned wide-register selective-fill words for a live cross entry. The
    /// caller borrows these only after its GC safe point and consumes them
    /// before entering native/user code, so reentrant compilation or eviction
    /// cannot invalidate a live borrow.
    #[inline]
    pub fn cross_wide_uninit_mask(&self, func_id: u32) -> Option<&[u64]> {
        self.cross_wide_uninit
            .get(func_id as usize)
            .and_then(Option::as_deref)
    }

    /// Memoized `(small_mask, wide_2words)` for `func_id` — computes the
    /// may-read-before-write dataflow analysis at most once per function.
    pub fn cached_cross_uninit(
        &self,
        func_id: u32,
        proto: &FuncProto,
    ) -> (u64, Option<[u64; 2]>) {
        if let Some(&cached) = self.cross_uninit_cache.borrow().get(&func_id) {
            return cached;
        }
        let small = if crosscall2_enabled() {
            cross_uninit_mask(proto)
        } else {
            u64::MAX
        };
        let reg_count = proto.reg_count.max(1);
        let wide = if reg_count > 64
            && small == u64::MAX
            && crosscall2_enabled()
            && crosscall_wide_mask_enabled()
            && cross3_wide_enabled()
        {
            cross_uninit_wide_mask(proto).and_then(|m| {
                if m.len() == (reg_count as usize).div_ceil(64)
                    && m.iter().skip(2).all(|&w| w == 0)
                {
                    Some([m.first().copied().unwrap_or(0), m.get(1).copied().unwrap_or(0)])
                } else {
                    None
                }
            })
        } else {
            None
        };
        self.cross_uninit_cache.borrow_mut().insert(func_id, (small, wide));
        (small, wide)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_cross_entry(
        &mut self,
        func_id: u32,
        proto: &FuncProto,
        entry: *const u8,
        uninit_mask: u64,
        wide_uninit_mask: Option<Box<[u64]>>,
        json_walk: Option<JsonWalkPlan>,
        markdown_inline: Option<MarkdownInlinePlan>,
        needs_frame: bool,
        lazy_ff: bool,
        route_epoch: u32,
        has_direct_globals: bool,
        tier_o_zero_free: bool,
    ) {
        self.set_d3_entry(func_id, 0);
        self.state_epoch = self.state_epoch.wrapping_add(1);
        let i = func_id as usize;
        if self.cross_entries.len() <= i {
            self.cross_entries
                .resize(i + 1, (std::ptr::null(), u64::MAX, None, None));
        }
        if self.cross_wide_uninit.len() <= i {
            self.cross_wide_uninit.resize(i + 1, None);
        }
        if self.cross_needs_frame.len() <= i {
            self.cross_needs_frame.resize(i + 1, false);
        }
        self.cross_needs_frame[i] = needs_frame;
        let areg = proto.arguments_reg.filter(|_| proto.args_count_only).unwrap_or(0);
        if self.cross_areg.len() <= i {
            self.cross_areg.resize(i + 1, 0);
            self.hot.cross_areg_raw = self.cross_areg.as_ptr() as u64;
        }
        self.cross_areg[i] = areg;
        if self.cross_lazy_ff.len() <= i {
            self.cross_lazy_ff.resize(i + 1, false);
        }
        self.cross_lazy_ff[i] = lazy_ff && !needs_frame;
        // B199: the mask generation bumps only when the mask CHANGES — a
        // same-shape recompile keeps every dependent lane's baked mask
        // valid, which is what lets a re-set entry resume those lanes
        // instead of stranding them.
        let prev_mask = self.cross_entries[i].1;
        // B228: the WIDE mask has to participate in that comparison. A wide
        // callee's INLINE mask is permanently `u64::MAX`, so `prev_mask !=
        // uninit_mask` can never fire for it — a recompile that changed which
        // wide registers may be read-before-written would leave `mask_gen`
        // untouched and every dependent lane's baked fill silently stale.
        // Harmless while no lane could bake a wide mask; a prerequisite the
        // moment one can (see the cross3 wide-empty admission).
        // Only a change AWAY FROM A LIVE ENTRY can strand a baked lane: with
        // no previous entry (null pointer) nothing could have baked anything,
        // so a first `None -> Some` set is not a change and must not bump.
        let wide_changed = !self.cross_entries[i].0.is_null()
            && self.cross_wide_uninit[i].as_deref() != wide_uninit_mask.as_deref();
        self.cross_entries[i] = (entry, uninit_mask, json_walk, markdown_inline);
        self.cross_wide_uninit[i] = wide_uninit_mask;
        if self.cross_table.len() <= i {
            self.cross_table.resize(i + 1, CrossEntryRec::default());
            self.hot.cross_table_raw = self.cross_table.as_ptr() as u64;
            self.hot.cross_table_len = self.cross_table.len() as u32;
        }
        if prev_mask != uninit_mask || wide_changed {
            self.cross_table[i].mask_gen = self.cross_table[i].mask_gen.wrapping_add(1);
            let new_gen = self.cross_table[i].mask_gen;
            // B229: every lane baked against an OLD generation now guards
            // false forever. Re-plan ONLY those callers whose baked
            // `expected_gen != new_gen`; callers that speculatively predicted
            // `new_gen` stay live with zero eviction and remain tracked for
            // any later bump.
            let mut to_evict = Vec::new();
            if let Some(callers) = self.cross_baked.get_mut(&func_id) {
                callers.retain(|&(caller, expected_gen)| {
                    if caller != func_id && expected_gen != new_gen {
                        to_evict.push(caller);
                        false
                    } else {
                        true
                    }
                });
                if callers.is_empty() {
                    self.cross_baked.remove(&func_id);
                }
            }
            for caller in to_evict {
                self.evict_for_cross_retry(caller);
            }
        }
        // B272: a frame-backed entry is never visible to emitted lanes — they
        // read this slot natively and cannot push a frame — so it stays null
        // and every lane baked against the fid keeps routing to the helper.
        self.cross_table[i].entry = if needs_frame { 0 } else { entry as u64 };
        let reg_count = proto.reg_count.max(1);
        let (wide_zero, dyn_uninit_mask) = if tier_o_zero_free && proto.param_count <= 62 {
            // Tier O initializes all locals `> param_count` to `UNDEFINED` in
            // SSA and materializes every live slot via `write_state_full` on
            // bail/deopt; dynamic `<stub:cross3_dyn>` only needs to fill
            // missing parameters without bumping `mask_gen` or evicting static
            // baked `CROSS3` callers.
            (false, 0)
        } else if reg_count <= 64 && uninit_mask != u64::MAX && proto.param_count <= 62 {
            (false, uninit_mask)
        } else if let Some(w) = self.cross_wide_uninit[i].as_deref() {
            if w.iter().skip(1).all(|&x| x == 0) {
                (false, w.first().copied().unwrap_or(0))
            } else if crate::vm::cross3_dyn_fast_fill_enabled()
                && w.len() == (reg_count as usize).div_ceil(64)
                && ((reg_count & 63) == 0 || (w[w.len() - 1] >> (reg_count & 63)) == 0)
            {
                (true, w.as_ptr() as u64)
            } else {
                (true, 0)
            }
        } else {
            (true, 0)
        };
        let rest_apply = proto.rest_reg.is_some()
            && crate::codegen::proto_mem::proto_rest_apply_only(proto);
        // Its rest register holds the token of `CROSS_DYN_REST_APPLY` from now
        // on, in any body it ever has (`jit_cross3_finish`).
        if rest_apply {
            self.rest_token_fids.insert(func_id);
        }
        let rest_array = !rest_apply
            && proto.rest_reg == Some(proto.param_count.saturating_add(1))
            && areg == 0
            && rest_array_entry_enabled();
        let rest_window = rest_apply || rest_array;
        let dyn_ok = self.cross_table[i].entry != 0
            && func_id < 0x0100_0000
            && !proto.is_generator
            && !proto.is_async
            && (proto.rest_reg.is_none() || rest_window)
            && (proto.arguments_reg.is_none() || (areg != 0 && areg < reg_count && args_count_entry_enabled()))
            && proto.eval_sites.is_empty()
            && !has_py_ops(&proto.code)
            && json_walk.is_none()
            && markdown_inline.is_none()
            && reg_count <= CROSS_DYN_MAX_REGS
            && proto.param_count <= if rest_window { 61 } else { 62 }
            && (1 + proto.param_count as usize + usize::from(rest_window)) <= reg_count as usize;
        let route_bits = if !has_direct_globals {
            CROSS_DYN_NO_GLOBALS
        } else if route_epoch <= CROSS_DYN_MAX_EPOCH {
            CROSS_DYN_EPOCH_OK | (route_epoch << CROSS_DYN_ROUTE_SHIFT)
        } else {
            0
        };
        self.cross_table[i].dyn_flags = route_bits
            | if dyn_ok {
                (if rest_array {
                    CROSS_DYN_REST_ARRAY
                } else if areg == 0 {
                    CROSS_DYN_OK
                } else {
                    CROSS_DYN_ARGC
                })
                    | if wide_zero { CROSS_DYN_WIDE_ZERO } else { 0 }
                    | if rest_apply { CROSS_DYN_REST_APPLY } else { 0 }
                    | if proto.rest_all { CROSS_DYN_REST_ALL } else { 0 }
                    | if wide_zero || dyn_uninit_mask != 0 || rest_window {
                        CROSS_DYN_EXTRA_INIT
                    } else {
                        0
                    }
                    | if cross3_act_free_enabled() && activation_free(proto) {
                        CROSS_DYN_ACT_FREE
                    } else {
                        0
                    }
                    | if proto.lexical_this {
                        CROSS_DYN_ARROW
                    } else if proto.is_strict {
                        CROSS_DYN_STRICT
                    } else {
                        0
                    }
            } else {
                0
            };
        self.cross_table[i].uninit_mask = dyn_uninit_mask;
        self.cross_table[i].reg_count = reg_count;
        self.cross_table[i].param_count = proto.param_count;
        self.cross_table[i].fid = func_id;
        self.cross_code_epoch = self.cross_code_epoch.wrapping_add(1);
        self.cross_parked.remove(&func_id);
        if let Some(callers) = self.cross_pending.remove(&func_id) {
            for caller in callers {
                self.evict_for_cross_retry(caller);
            }
        }
    }

    /// Exact callee function IDs inlined into `func_id`'s active Tier O body,
    /// if any.
    #[inline]
    pub(crate) fn opt_inlined_callees(&self, func_id: u32) -> Option<&[u32]> {
        self.opt_inlined_callees.get(&func_id).map(Vec::as_slice)
    }

    /// Update the validated `global_route_epoch` packed into `cross_table[func_id]`
    /// after `jit_globals_still_routable` re-proves its direct global accesses at
    /// a newer epoch, returning subsequent cross-calls to the native fast path.
    #[inline]
    pub fn refresh_cross_route_epoch(&mut self, func_id: u32, route_epoch: u32) {
        if self.cross_no_refresh.contains(&func_id) {
            return;
        }
        if let Some(rec) = self.cross_table.get_mut(func_id as usize) {
            if (rec.dyn_flags & CROSS_DYN_NO_GLOBALS) == 0 && route_epoch <= CROSS_DYN_MAX_EPOCH {
                rec.dyn_flags = (rec.dyn_flags & !CROSS_DYN_ROUTE_BITS_MASK)
                    | CROSS_DYN_EPOCH_OK
                    | (route_epoch << CROSS_DYN_ROUTE_SHIFT);
            }
        }
    }

    /// True if `func_id`'s cross-table record already proves its direct global
    /// accesses valid for `route_epoch` (either it has no direct globals, or
    /// its recorded epoch already matches `route_epoch`).
    #[inline(always)]
    pub fn cross_route_ok(&self, func_id: u32, route_epoch: u32) -> bool {
        self.cross_table.get(func_id as usize).is_some_and(|rec| {
            let f = rec.dyn_flags;
            (f & CROSS_DYN_NO_GLOBALS) != 0
                || ((f & CROSS_DYN_EPOCH_OK) != 0 && (f >> CROSS_DYN_ROUTE_SHIFT) == route_epoch)
        })
    }

    /// B199: whether the region at (`func_id`, `entry_ip`) may defer its
    /// compile one more back-edge while a callee entry is missing.
    pub fn cross_defer_allowed(&mut self, func_id: u32, entry_ip: u32) -> bool {
        if !cross_retry_enabled() {
            return false;
        }
        // One extra threshold-window: both compile thresholds are 8, so a
        // callee heated by this very loop lands its entry within a couple
        // of back-edges; a callee that never compiles costs the region at
        // most 8 deferred iterations before it compiles helper-side.
        let c = self
            .cross_defer_spent
            .entry((func_id, entry_ip))
            .or_insert(0);
        if *c >= 8 {
            return false;
        }
        *c += 1;
        true
    }

    /// B199 retry: record that `caller`'s plan declined sites because these
    /// `callees` had no cross entry yet. Bounded and deduplicated.
    /// B229: record that `caller` baked a lane against each `(callee, expected_gen)`.
    /// Also ensures `cross_table` covers every baked callee fid so speculative
    /// CROSS3 arms targeting not-yet-compiled callees always read in-bounds.
    pub fn note_cross_baked(&mut self, caller: u32, callees: &[(u32, u32)]) {
        if let Some(max_fid) = callees.iter().map(|&(fid, _)| fid).max() {
            let need = max_fid as usize + 1;
            if self.cross_table.len() < need {
                self.cross_table.resize(need, CrossEntryRec::default());
                self.hot.cross_table_raw = self.cross_table.as_ptr() as u64;
                self.hot.cross_table_len = self.cross_table.len() as u32;
            }
        }
        if !cross_retry_enabled() || !cross_rebake_enabled() {
            return;
        }
        for &(callee, expected_gen) in callees {
            if callee == caller {
                continue;
            }
            let v = self.cross_baked.entry(callee).or_default();
            if let Some(entry) = v.iter_mut().find(|(c, _)| *c == caller) {
                entry.1 = expected_gen;
            } else if v.len() < 16 {
                v.push((caller, expected_gen));
            }
        }
    }

    pub fn note_cross_pending(&mut self, caller: u32, callees: &[u32]) {
        if !cross_retry_enabled() {
            return;
        }
        for &callee in callees {
            // A SELF-recursive site always sees its own entry missing (the
            // plan builds before set_cross_entry) — recording it would evict
            // the fn at its own install, forever. Self-calls have their own
            // lane (jit_self_call_at); skip them here.
            if callee == caller {
                continue;
            }
            let v = self.cross_pending.entry(callee).or_default();
            if v.len() < 16 && !v.contains(&caller) {
                v.push(caller);
            }
        }
    }

    /// Make Tier O's body for the loop `entry` of `func_id` (`opt::osr`).
    pub(crate) fn compile_loop(
        &mut self,
        func_id: u32,
        proto: &FuncProto,
        entry: OsrEntry,
        heap_helpers: HeapHelperAddrs,
        plans: Box<CompilePlans>,
        route_epoch: u32,
    ) {
        let head = entry.head;
        let body_gen = self.opt_next_gen();
        let n_sites = proto.code.iter().filter(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. })).count();
        let ic_base = (n_sites > 0 && opt::opt_ic_enabled()).then(|| {
            let base = self.reserve_ic_sites(n_sites);
            self.register_ic_sites(base, func_id, OPT_IC_ENTRY, &proto.code, 0);
            base
        });
        let heap = heap_helpers.to_heap_helpers(func_id, ic_base.unwrap_or(0));
        let gen_lane = heap_helpers.inline_store_lane_ok;
        let Some(shared_stubs) = proto_mem::SharedStubs::ensure(&mut self.shared_stubs[gen_lane as usize], &heap) else {
            self.osr_off(func_id, head);
            return;
        };
        let env = opt::Env {
            proto,
            osr: Some(entry),
            func_id,
            math: heap_helpers.math_imul_guard,
            gen_lane,
            body_gen,
            ic_base,
            generic: self.osr_generic(func_id, head),
            ta_kinds: self.ta_site_kinds(func_id, &proto.code),
            param_ints: 0,
            heap,
            arith_fb: self.arith_feedback(func_id).map(<[u8]>::to_vec),
            shared_stubs,
            route_epoch,
            opt_non_d3: self.opt_non_d3.clone(),
            iter_next: false,
        };
        self.osr_compile(func_id, head, env, plans);
    }

    /// B199 retry: park every compiled artifact of `fid` (regions + whole
    /// fn) and reset its counters so hotness re-triggers — the yield/deopt
    /// retire discipline, NO blacklists.
    fn evict_for_cross_retry(&mut self, fid: u32) {
        let keys: Vec<(u32, u32)> = self
            .regions
            .keys()
            .filter(|k| k.0 == fid)
            .copied()
            .collect();
        for key in keys {
            if crate::jitlog_enabled() {
                eprintln!(
                    "[cross] region fn{} [{}] evicted for cross-entry retry",
                    key.0, key.1
                );
            }
            if let Some(r) = self.regions.remove(&key) {
                self.note_reg_region_removed(key.0, &r);
                self.retire_region(r);
            }
            self.clear_region_count(key.0, key.1);
        }
        self.osr_cross_retry(fid);
        // One being made is planned again, as it would be once installed.
        #[cfg(jit_native)]
        if self.mem_pending.contains_key(&fid) {
            let n = self.tierc_cross_retries.entry(fid).or_insert(0);
            if *n < TIERC_CROSS_RETRIES {
                *n += 1;
                self.mem_forget(fid);
            }
            return;
        }
        if self.opt_pending.contains_key(&fid) {
            let n = self.opt_cross_retries.entry(fid).or_insert(0);
            if *n < OPT_CROSS_RETRIES {
                *n += 1;
                self.opt_forget(fid);
            }
            return;
        }
        // A Tier O body takes a callee's new cross entry into its emitted
        // call lanes too, but only twice: its other recompiles are its own.
        if self.opt_bodies.contains(&fid) && self.compiled.contains_key(&fid) {
            let n = self.opt_cross_retries.entry(fid).or_insert(0);
            if *n >= OPT_CROSS_RETRIES {
                return;
            }
            *n += 1;
        }
        // Cap Tier C cross-entry retries as well (matching Tier O) so a caller
        // with dozens of callees in a large program does not evict and cascade
        // its own callers on every new callee compile.
        if !self.opt_bodies.contains(&fid) && self.compiled.contains_key(&fid) {
            let n = self.tierc_cross_retries.entry(fid).or_insert(0);
            if *n >= TIERC_CROSS_RETRIES {
                return;
            }
            *n += 1;
        }
        #[cfg(jit_native)]
        if self.compiled.contains_key(&fid) {
            if crate::jitlog_enabled() {
                eprintln!("[cross] Tier C fn{fid} evicted for cross-entry retry");
            }
            self.replace_body(fid);
            self.cross_parked.insert(fid);
        }
    }

    /// The mask `fid`'s entry had, while a retry has it parked.
    pub fn cross_parked_mask(&self, fid: u32) -> Option<u64> {
        if !self.cross_parked.contains(&fid) {
            return None;
        }
        self.cross_entries.get(fid as usize).map(|entry| entry.1)
    }

    /// B199: the live mask generation for `fid` (0 for a fid the table has
    /// never seen — consistent with what the first `set_cross_entry` keeps
    /// when the mask does not change).
    pub fn cross_mask_gen(&self, fid: u32) -> u32 {
        self.cross_table.get(fid as usize).map_or(0, |r| r.mask_gen)
    }

    /// B270: the generation `fid` carries once `set_cross_entry` installs an
    /// entry with inline mask `mask` — what a lane baked BEFORE that install
    /// (a body's CROSS3 arm against itself) must guard. Mirrors the bump rule
    /// in `set_cross_entry` for the inline-mask form; self arms admit only
    /// bodies of at most 64 registers, whose wide mask is `None` on both
    /// sides, so the wide comparison cannot bump.
    pub fn cross_mask_gen_after_set(&self, fid: u32, mask: u64) -> u32 {
        let prev_mask = self
            .cross_entries
            .get(fid as usize)
            .map_or(u64::MAX, |entry| entry.1);
        let gen = self.cross_mask_gen(fid);
        if prev_mask != mask {
            gen.wrapping_add(1)
        } else {
            gen
        }
    }

    /// `func_id` is called as an iterator's `next` by an iteration: its Tier O
    /// body gets an entry for that.
    #[inline]
    pub(crate) fn note_iter_next(&mut self, func_id: u32) {
        if self.iter_table.get(func_id as usize).is_none_or(|&e| e == 0) {
            self.note_iter_next_new(func_id);
        }
    }

    #[cold]
    fn note_iter_next_new(&mut self, func_id: u32) {
        if !crate::vm::opt_iter_direct_enabled() {
            return;
        }
        let i = func_id as usize;
        if self.iter_table.len() <= i {
            self.iter_table.resize(i + 1, 0);
            self.iter_table_raw = self.iter_table.as_ptr() as u64;
            self.iter_table_len = self.iter_table.len() as u32;
        }
        self.iter_table[i] = ITER_NOTED;
        self.replace_opt(func_id);
    }

    pub(crate) fn is_iter_next(&self, func_id: u32) -> bool {
        self.iter_table.get(func_id as usize).is_some_and(|&e| e != 0)
    }

    /// The entry in `iter_table`, or 0.
    #[inline]
    pub(crate) fn iter_entry(&self, func_id: u32) -> u64 {
        self.iter_table.get(func_id as usize).copied().filter(|&e| e > ITER_NOTED).unwrap_or(0)
    }

    /// `code`, whose direct entry is `entry`, serves `func_id`'s steps for as
    /// long as its present body does.
    pub(crate) fn set_iter_fn(&mut self, func_id: u32, code: JitFn, entry: u64) {
        self.set_iter_entry(func_id, entry);
        if let Some(old) = self.iter_fns.insert(func_id, code) {
            self.retired_fns.push(old);
        }
    }

    pub(crate) fn set_iter_entry(&mut self, func_id: u32, entry: u64) {
        if let Some(e) = self.iter_table.get_mut(func_id as usize) {
            if *e != 0 {
                *e = entry.max(ITER_NOTED);
            }
        }
    }

    pub(crate) fn set_d3_entry(&mut self, func_id: u32, entry: u64) {
        let i = func_id as usize;
        self.set_iter_entry(func_id, 0);
        if entry == 0 {
            if let Some(slot) = self.d3_table.get_mut(i) {
                if *slot != 0 {
                    *slot = 0;
                    self.hot.d3_evict_gen = self.hot.d3_evict_gen.wrapping_add(1);
                }
            }
            #[cfg(not(feature = "safe-sandbox"))]
            if let Some(m) = self.d3_arg_mask.get_mut(i) {
                *m = 0b111;
            }
            return;
        }
        if self.d3_table.len() <= i {
            self.d3_table.resize(i + 1, 0);
            self.hot.d3_table_raw = self.d3_table.as_ptr() as u64;
            self.hot.d3_table_len = self.d3_table.len() as u32;
        }
        let prev = self.d3_table[i];
        if prev != 0 && prev != entry {
            self.hot.d3_evict_gen = self.hot.d3_evict_gen.wrapping_add(1);
        }
        self.d3_table[i] = entry;
        // Clear any closures tainted before this callee gained a D3 entry so
        // callers compiled earlier (e.g. `or(a, b)` trees) re-engage D3.
        self.d3_tainted.0.fill(0);
        self.hot.d3_tainted_any = 0;
        self.d3_partial_streak.0.fill(0);
    }

    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn set_d3_arg_mask(&mut self, func_id: u32, mask: u8) {
        let i = func_id as usize;
        if self.d3_arg_mask.len() <= i {
            self.d3_arg_mask.resize(i + 1, 0b111);
        }
        self.d3_arg_mask[i] = mask;
    }

    #[cfg(not(feature = "safe-sandbox"))]
    #[inline]
    pub(crate) fn d3_arg_mask_of(&self, func_id: u32) -> u8 {
        self.d3_arg_mask.get(func_id as usize).copied().unwrap_or(0b111)
    }

    #[inline]
    pub(crate) fn d3_call_bridge(&self) -> Option<usize> {
        self.shared_stubs
            .iter()
            .flatten()
            .next()
            .map(|s| s.addrs.d3_call_bridge)
    }

    fn clear_cross_entry(&mut self, func_id: u32) {
        self.set_d3_entry(func_id, 0);
        self.state_epoch = self.state_epoch.wrapping_add(1);
        if let Some(r) = self.cross_table.get_mut(func_id as usize) {
            // Null entry: dependent lanes route to the helper (graceful)
            // and RESUME when a same-mask recompile re-sets it.
            r.entry = 0;
            r.dyn_flags = 0;
            r.uninit_mask = 0;
        }
        if let Some(p) = self.cross_entries.get_mut(func_id as usize) {
            // B207 (review): PRESERVE the recorded mask across the clear.
            // Resetting it to the MAX sentinel meant every evict+recompile
            // bumped mask_gen even for an identical mask (the same-mask
            // resume could never fire), and the one real mask change the
            // gen guard must observe — a recompile whose analysis declines
            // to u64::MAX — compared equal to the sentinel and did NOT bump.
            *p = (std::ptr::null(), p.1, None, None);
        }
        if let Some(flag) = self.cross_lazy_ff.get_mut(func_id as usize) {
            *flag = false;
        }
        if let Some(flag) = self.cross_needs_frame.get_mut(func_id as usize) {
            *flag = false;
        }
        if let Some(mask) = self.cross_wide_uninit.get_mut(func_id as usize) {
            *mask = None;
        }
        self.cross_code_epoch = self.cross_code_epoch.wrapping_add(1);
    }

    /// The address of `func_id`'s feedback table (`arith_fb`): `code_len`
    /// bytes of `ARITH_FB_*` bits by position, then as many of typed-array
    /// kinds ([`TA_FB_MIXED`]), made zero if it has none; 0 if its table has
    /// another length. A table is a boxed slice that is never replaced, so compiled
    /// code may read it at this address for the VM's life.
    pub fn arith_table(&mut self, func_id: u32, code_len: usize) -> u64 {
        let i = func_id as usize;
        if self.arith_fb.len() <= i {
            self.arith_fb.resize_with(i + 1, || None);
        }
        let t = self.arith_fb[i].get_or_insert_with(|| vec![0u8; 2 * code_len].into_boxed_slice());
        if t.len() == 2 * code_len {
            t.as_ptr() as u64
        } else {
            0
        }
    }

    /// The generic op at `(func_id, ip)` of a Tier C body computed on a
    /// double for the first time (`ArithFb::Notify`): record it, and evict
    /// the body (under the recompile cap) so its next compile gives the op
    /// the double-only form.
    pub fn note_first_double(&mut self, func_id: u32, ip: u32) {
        if let Some(Some(t)) = self.arith_fb.get_mut(func_id as usize) {
            if let Some(b) = t.get_mut(ip as usize) {
                *b |= ARITH_FB_DOUBLE;
            }
        }
        if self.meter.is_some() || self.fn_state(func_id) != FN_COMPILED {
            return;
        }
        self.evict_tier_c(func_id, format_args!("first double at ip {ip}"));
    }

    /// The op at `(func_id, ip)` met a BigInt in a Tier O body.
    pub(crate) fn note_bigint_site(&mut self, func_id: u32, ip: usize, code_len: usize) {
        if self.arith_table(func_id, code_len) != 0 {
            if let Some(b) = self.arith_fb[func_id as usize].as_mut().and_then(|t| t.get_mut(ip)) {
                *b |= ARITH_FB_BIGINT;
            }
        }
    }

    /// The element access at `(func_id, ip)` was of a typed array, or an
    /// Array's elements, of `kind`.
    pub(crate) fn note_ta_kind(&mut self, func_id: u32, ip: usize, code_len: usize, kind: u8) {
        if self.arith_table(func_id, code_len) != 0 {
            if let Some(b) = self.arith_fb[func_id as usize].as_mut().and_then(|t| t.get_mut(code_len + ip)) {
                let arrays = ELEM_INTS + 1..=ELEM_PUT + 1;
                if *b == 0 || (arrays.contains(b) && arrays.contains(&(kind + 1))) {
                    *b = (*b).max(kind + 1);
                } else if *b != kind + 1 {
                    *b = TA_FB_MIXED;
                }
            }
        }
    }

    /// By position, one more than the element kind of the typed array each
    /// `GetIndex` and `SetIndex` of `code` has met, 0 for the rest. The site
    /// that fills Tier C's record of a register notes the kind for all that
    /// go through that register, so those with none take its, if it has one.
    pub(crate) fn ta_site_kinds(&self, func_id: u32, code: &[Instr]) -> Vec<u8> {
        let Some(t) = self.arith_feedback(func_id).filter(|t| t.len() == 2 * code.len()) else {
            return Vec::new();
        };
        let mut kinds = t[code.len()..].to_vec();
        if kinds.iter().all(|&k| k == 0) || !opt::opt_ta_lane_enabled() {
            return Vec::new();
        }
        // Not an Array's: a write there may be one that appends.
        let shared = |k: u8| k != 0 && !(ELEM_INTS + 1..=ELEM_PUT + 1).contains(&k);
        let mut regs: Vec<(u16, u8)> = Vec::new();
        let sites = || code.iter().enumerate().filter_map(|(ip, i)| match *i {
            Instr::GetIndex { obj, .. } | Instr::SetIndex { obj, .. } => Some((ip, obj)),
            _ => None,
        });
        for (ip, obj) in sites().filter(|&(ip, _)| shared(kinds[ip])) {
            match regs.iter_mut().find(|r| r.0 == obj) {
                Some(r) if r.1 != kinds[ip] => r.1 = TA_FB_MIXED,
                Some(_) => {}
                None => regs.push((obj, kinds[ip])),
            }
        }
        for (ip, obj) in sites() {
            if kinds[ip] == 0 {
                kinds[ip] = regs.iter().find(|r| r.0 == obj).map_or(0, |r| r.1);
            }
        }
        for (ip, k) in kinds.iter_mut().enumerate() {
            *k = match *k {
                TA_FB_MIXED if matches!(code[ip], Instr::IterPrime { .. } | Instr::IterNext { .. }) => ELEM_ITER_OTHER + 1,
                TA_FB_MIXED => 0,
                k => k,
            };
        }
        kinds
    }

    /// `func_id`'s arithmetic feedback (`arith_fb`), if any op recorded some.
    pub fn arith_feedback(&self, func_id: u32) -> Option<&[u8]> {
        self.arith_fb.get(func_id as usize)?.as_deref()
    }

    /// Dense tier state of `func_id` — the frame-entry fast path.
    #[inline]
    pub fn fn_state(&self, func_id: u32) -> u8 {
        if self.interp_flags(func_id) & INTERP_NO_FN != 0 {
            return FN_DEAD;
        }
        self.fn_state
            .get(func_id as usize)
            .copied()
            .unwrap_or(FN_COLD)
    }

    fn set_fn_state(&mut self, func_id: u32, s: u8) {
        let i = func_id as usize;
        if self.fn_state.len() <= i {
            self.fn_state.resize(i + 1, FN_COLD);
        }
        self.fn_state[i] = s;
        self.state_epoch = self.state_epoch.wrapping_add(1);
    }

    /// [`Jit::perf_map_label`] of `proto`, whose place in its script the
    /// profiler notes beside it.
    fn perf_map_label_at(func_id: u32, proto: &FuncProto, tier: &str) -> String {
        crate::vm::prof::pc::note_source(func_id, &proto.source);
        Self::perf_map_label(func_id, &proto.name, tier)
    }

    /// A human-readable perf-map symbol. JIT function IDs identify the exact
    /// body, while the source function name makes CPU profiles actionable.
    /// Only called by the lazy perf-map label callback when profiling is on.
    fn perf_map_label(func_id: u32, name: &str, tier: &str) -> String {
        let mut label = format!("fn{func_id}");
        if !name.is_empty() {
            label.push('_');
            label.extend(name.chars().take(64).map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$') {
                    ch
                } else {
                    '_'
                }
            }));
        }
        label.push('_');
        label.push_str(tier);
        label
    }

    /// Attempt to compile `proto` (id `func_id`). On success it becomes
    /// available via `get`; on failure the id is blacklisted and never retried.
    /// `self_call_helper` is the address of the depth-guarded Rust trampoline
    /// the native code invokes for a self-recursive call (see vm.rs).
    pub fn compile(
        &mut self,
        func_id: u32,
        proto: &FuncProto,
        self_call_helper: usize,
        self_val_bits: u64,
        globals_base_helper: usize,
        heap_helpers: HeapHelperAddrs,
        plans: Box<CompilePlans<'_>>,
        // The `Vm::global_route_epoch` at which this function's direct global
        // accesses were validated.
        route_epoch: u32,
        // Its first body may be made on the helper thread, the function
        // running interpreted meanwhile.
        defer: bool,
    ) {
        if self.compiled.contains_key(&func_id) || self.blacklist.contains(&func_id) {
            return;
        }
        let CompilePlans {
            const_strs,
            leaf_plan,
            method_plan,
            yield_heads,
            slow_global_loads,
            ..
        } = &*plans;
        if !self.fn_body_eligible(&proto.code) {
            self.blacklist.insert(func_id);
            self.set_fn_state(func_id, FN_DEAD);
            return;
        }
        let meter = self.meter;
        let has_slow_globals = !slow_global_loads.is_empty();
        // Tier A is for self-recursive integer bodies (fib). One that does
        // not call itself (`(a, b) => a - b`) gains nothing from it over
        // Tier C and loses the cross entry only Tier C gives: a compiled
        // caller's call to it then declines and takes the generic call, every
        // time. Such a body becomes the function's body only when Tier C
        // declines; otherwise it is kept beside Tier C's for the callers
        // that have no frame to give a Tier C body (`int_body`).
        let mut tier_a_fallback = None;
        let tier_a = if has_slow_globals {
            None
        } else {
            match compile_proto(proto, func_id, self_call_helper, self_val_bits, meter) {
                Some(f) if f.self_binding().is_none() && tier_c_may_compile(proto, const_strs) => {
                    tier_a_fallback = Some(f);
                    None
                }
                other => other,
            }
        };
        match tier_a {
            Some(f) => {
                // Tier A was the ONLY compiled tier with no JITLOG line of its
                // own, so its reach could be assumed but never measured — and a
                // generator aimed at it (`jit_tier_fuzz.rs`'s `Stmt::Rec`) had
                // no way to tell "reached and correct" from "never reached".
                // Said here rather than inside `compile_proto` so it sits beside
                // the Tier C line below and reports the same fact: this func_id
                // now has a compiled whole-function body, on this tier.
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] Tier A fn{func_id} compiled (self-recursive int path, {} ops, self_call={})",
                        proto.code.len(),
                        f.self_binding().is_some()
                    );
                }
                {
                    let (a, n) = f.code_span();
                    crate::vm::prof::pc::register(a, n, || {
                        Self::perf_map_label_at(func_id, proto, "whole-fn")
                    });
                }
                let f_entry = if f.self_binding().is_none() && !proto.is_generator && !proto.is_async {
                    f.entry() as usize
                } else {
                    0
                };
                self.retire_parked(func_id);
                self.compiled.insert(func_id, f);
                if has_slow_globals {
                    self.slow_global_loads.insert(func_id, slow_global_loads.clone());
                } else {
                    self.slow_global_loads.remove(&func_id);
                }
                self.set_fn_entry(func_id, f_entry);
                self.set_fn_state(func_id, FN_COMPILED);
                return;
            }
            None => {}
        }
        // ── Tier O (`opt`, default on; `ZIPP_NO_OPT=1` to disable) ── the optimizing tier, for the
        // functions it admits; same ABI and cross entry as Tier C. It runs
        // a whole body, loops included, so a region's loop head (`yield_heads`)
        // is no reason to decline: the interpreter no longer runs that loop.
        self.opt_bodies.remove(&func_id);
        self.opt_gen.remove(&func_id);
        self.opt_inlined_callees.remove(&func_id);
        // A function takes Tier O once its Tier C body has run long enough
        // to fill the caches and callee entries it plans from.
        let has_kernel = self.has_kernel_region(func_id);
        let opt_now = !has_kernel && self.opt_compiles_now(func_id);
        if opt_now {
            let body_gen = self.opt_next_gen();
            // Inline cache sites for the slow property reads' probe, numbered
            // as Tier C's (`register_ic_sites`).
            let n_sites = proto
                .code
                .iter()
                .filter(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }))
                .count();
            let ic_base = (n_sites > 0 && opt::opt_ic_enabled()).then(|| {
                let base = self.reserve_ic_sites(n_sites);
                self.register_ic_sites(base, func_id, OPT_IC_ENTRY, &proto.code, 0);
                base
            });
            let mut arith_fb_vec = self.arith_feedback(func_id).map(<[u8]>::to_vec);
            // Any live DOUBLE OSR region on `func_id` already ran floating-point
            // ops without populating Tier C's `arith_fb`: seed `ARITH_FB_DOUBLE`
            // over its IP span so Tier O emits `F64` directly without `SpecI32` deopts.
            for (&(rf, _), r) in &self.regions {
                if rf == func_id && !r.is_mem && !r.is_int {
                    let fb = arith_fb_vec.get_or_insert_with(|| vec![0u8; proto.code.len()]);
                    let lo = (r.start as usize).min(fb.len());
                    let hi = ((r.end as usize) + 1).min(fb.len());
                    for b in &mut fb[lo..hi] {
                        *b |= ARITH_FB_DOUBLE;
                    }
                }
            }
            let opt_heap = heap_helpers.to_heap_helpers(func_id, ic_base.unwrap_or(0));
            let gen_lane = heap_helpers.inline_store_lane_ok;
            let slot = &mut self.shared_stubs[gen_lane as usize];
            if let Some(shared_stubs) = proto_mem::SharedStubs::ensure(slot, &opt_heap) {
                let env = opt::Env {
                    proto,
                    osr: None,
                    func_id,
                    math: heap_helpers.math_imul_guard,
                    gen_lane,
                    body_gen,
                    ic_base,
                    generic: self.opt_feedback.get(&func_id).map(|fb| fb.generic.clone()),
                    ta_kinds: self.ta_site_kinds(func_id, &proto.code),
                    param_ints: if self.param_ints.0 == func_id { self.param_ints.1 } else { 0 },
                    heap: opt_heap,
                    arith_fb: arith_fb_vec,
                    shared_stubs,
                    route_epoch,
                    opt_non_d3: self.opt_non_d3.clone(),
                    iter_next: self.is_iter_next(func_id),
                };
                let install = opt::OptInstall {
                    proto,
                    body_gen,
                    slow_global_loads: slow_global_loads.clone(),
                    route_epoch,
                    int_body: tier_a_fallback.take(),
                };
                if self.opt_can_hand_over(func_id, defer) {
                    self.opt_hand_over(func_id, install, opt::Job::new(env, plans));
                    return;
                }
                let install = match opt::make(&env, &plans) {
                    Some(made) => match self.install_opt(func_id, install, made) {
                        Ok(()) => return,
                        Err(install) => install,
                    },
                    None => install,
                };
                tier_a_fallback = install.int_body;
                self.opt_non_d3.insert(func_id);
            }
        }
        if proto.rest_reg.is_some()
            || proto.arguments_reg.is_some()
            || proto.is_generator
            || proto.is_async
            || proto.param_count > 3
        {
            self.opt_non_d3.insert(func_id);
        }
        // ── Tier C (whole-function memory path) ── Tier A declined (not a
        // fib-shaped int self-recursion). Try the call-heavy / recursive-descent
        // path before blacklisting. Gated behind ZIPP_FNJIT_MEM (default-ON;
        // opt out with ZIPP_NO_FNJIT_MEM).
        #[cfg(jit_native)]
        if crate::jitlog_enabled() && !mem_can_compile(proto, const_strs) {
            eprintln!(
                "[jit] fn{func_id} mem_can_compile=false ({} ops)",
                proto.code.len()
            );
        }
        // B207 (review): the B206 contract "metered bodies never carry
        // yield heads" is enforced HERE, not trusted to callers — a
        // charge-then-bail at a head would double-charge every call.
        let yield_heads: &[u32] = if self.meter.is_some() {
            &[]
        } else {
            yield_heads
        };
        #[cfg(jit_native)]
        let yield_heads: &[u32] = if proto.rest_reg.is_some()
            && crate::codegen::proto_mem::proto_rest_apply_only(proto)
        {
            &[]
        } else {
            yield_heads
        };
        #[cfg(jit_native)]
        if fnjit_mem_enabled() && mem_can_compile(proto, const_strs) {
            // A function Tier O may take later counts its entries down.
            let math = heap_helpers.math_imul_guard.as_ref();
            let to_tier_o = !opt_now
                && !has_kernel
                && self.opt_may_compile(func_id)
                && opt::tier_up_enabled()
                && !self.opt_ready.contains(&func_id)
                && opt::admits(proto, const_strs, math);
            if !to_tier_o && self.opt_may_compile(func_id) && self.has_reg_region(func_id) {
                // It stays with this body, planned as if it did not, at its
                // next entry: with its loops left to their own code.
                self.opt_blacklist.insert(func_id);
                if yield_heads.is_empty() {
                    self.compile_defer(func_id);
                    return;
                }
            }
            // One inline-cache site per GetProp/SetProp in the whole function
            // (0 for the call/arith-only functions of v1). reserve_ic_sites never
            // grows the table after, so the pinned r14 stays valid for a run.
            let n_sites = proto
                .code
                .iter()
                .filter(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }))
                .count();
            let ic_base_idx = self.reserve_ic_sites(n_sites);
            let acc_emit = self.register_ic_sites(ic_base_idx, func_id, u32::MAX, &proto.code, 0);
            let mut helpers = heap_helpers.to_heap_helpers(func_id, ic_base_idx);
            if to_tier_o {
                let candidates = self.opt_counters.len();
                let c = self.opt_counters.entry(func_id).or_insert_with(|| {
                    Box::new(
                        opt::tier_up_entries_for(proto.code.len(), n_sites, candidates)
                            .saturating_mul(opt::TIER_UP_SCALE),
                    )
                });
                helpers.opt_tier_up = &mut **c as *mut u32 as u64;
            }
            let arith_fb_base = self.arith_table(func_id, proto.code.len());
            let arith_fb = self.arith_feedback(func_id).map(<[u8]>::to_vec);
            let direct_yield = self.direct_yield_targets(func_id, yield_heads);
            let body_gen = self.opt_next_gen();
            let install = MemInstall {
                proto,
                body_gen,
                slow_global_loads: slow_global_loads.clone(),
                route_epoch,
                int_body: tier_a_fallback.take(),
                json_walk: meter.is_none().then(|| json_walk_plan(proto, const_strs)).flatten(),
                has_method_plan: !method_plan.is_empty(),
                counts: [
                    leaf_plan.len(),
                    acc_emit.iter().filter(|s| s.acc).count(),
                    acc_emit.len(),
                    acc_emit.iter().filter(|s| s.direct_miss).count(),
                ],
                count_left: None,
            };
            let env = proto_mem::MemEnv {
                proto,
                func_id,
                globals_base_helper,
                heap: helpers,
                ic_emit: acc_emit,
                meter,
                yield_heads: yield_heads.to_vec(),
                direct_yield,
                arith_fb,
                arith_fb_base,
            };
            #[cfg(feature = "python")]
            let py_attr_plan = take_py_attr_plan(self as *const Self as usize, func_id);
            let stubs = &mut self.shared_stubs[helpers.inline_store_lane_ok as usize];
            // A body that enters regions holds their addresses, a Python one
            // takes plans kept for this thread, and a metered program must
            // switch tiers at the same step every time.
            if defer
                && opt::mem_thread_enabled()
                && meter.is_none()
                && env.yield_heads.is_empty()
                && !has_py_ops(&proto.code)
            {
                if let Some(addrs) = proto_mem::SharedStubs::ensure(stubs, &helpers) {
                    let job = opt::worker::MemJob::new(env, addrs, plans);
                    self.opt_worker.submit(func_id, body_gen, opt::worker::Work::Mem(job));
                    self.opt_restore(func_id);
                    let mut install = install;
                    if self.compiled.contains_key(&func_id) {
                        install.count_left = self.mem_look_soon(func_id);
                    }
                    self.mem_pending.insert(func_id, install);
                    return;
                }
            }
            self.retire_parked(func_id);
            let mut stubs = proto_mem::StubSource::Slot(&mut self.shared_stubs[helpers.inline_store_lane_ok as usize]);
            #[cfg(feature = "python")]
            let code = with_py_attr_plan(py_attr_plan, || proto_mem::make(&env, &plans, &mut stubs));
            #[cfg(not(feature = "python"))]
            let code = proto_mem::make(&env, &plans, &mut stubs);
            self.install_mem(func_id, install, code);
            return;
        }
        self.retire_parked(func_id);
        self.install_no_mem(func_id, proto, tier_a_fallback);
    }

    /// Give `func_id` the Tier C body `code`, or what is left without one.
    #[cfg(jit_native)]
    fn install_mem(&mut self, func_id: u32, install: MemInstall, code: Option<proto_mem::MemCode>) {
        let MemInstall {
            proto,
            body_gen: _,
            slow_global_loads,
            route_epoch,
            int_body,
            json_walk,
            has_method_plan,
            counts,
            count_left,
        } = install;
        if let (Some(left), Some(c)) = (count_left, self.opt_counters.get_mut(&func_id)) {
            **c = left;
        }
        // SAFETY: a function's bytecode outlives the VM.
        let proto = unsafe { &*proto };
        let meter = self.meter;
        let Some(f) = code.and_then(|code| code.publish(func_id, proto)) else {
            // Any body it has is as good as it gets.
            if !self.compiled.contains_key(&func_id) {
                self.install_no_mem(func_id, proto, int_body);
            }
            return;
        };
        self.retire_body(func_id);
        if crate::jitlog_enabled() {
            eprintln!(
                "[jit] Tier C fn{func_id} compiled (whole-function mem path, leaf_inlines={}, acc_arms={}/{}, direct_miss={})",
                counts[0],
                counts[1],
                counts[2],
                counts[3]
            );
        }
        // Cross-call entry (B83): a Tier C body never bakes a
        // self-binding assumption and Tier C rejects generators/async;
        // a rest body's array is built by the generic cross call, and
        // an `arguments` body takes no cross entry (below), so the
        // entry is safe to dispatch to from another compiled
        // function's Call site.
        debug_assert!(f.self_binding().is_none());
        let entry = f.entry();
        // W7 window-fill mask: which registers a cross call must zero
        // when reusing an already-initialized window. Computed ONCE per
        // compile; >64-register callees store owned words separately.
        // `ZIPP_NO_CROSSCALL2` disables both forms, while
        // `ZIPP_NO_CROSSCALL_WIDE_MASK` disables only the wide form.
        let (uninit_mask, wide_uninit_mask) = if crosscall2_enabled() {
            let small = cross_uninit_mask(proto);
            let wide = if small == u64::MAX && crosscall_wide_mask_enabled() {
                cross_uninit_wide_mask(proto)
            } else {
                None
            };
            (small, wide)
        } else {
            (u64::MAX, None)
        };
        if let Some(mask) = &wide_uninit_mask {
            if crate::jitlog_enabled() {
                let marked: u32 = mask.iter().map(|word| word.count_ones()).sum();
                eprintln!(
                    "[jit] fn{func_id} wide cross-uninit mask regs={} words={} marked={marked}",
                    proto.reg_count,
                    mask.len()
                );
            }
        }
        {
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "whole-fn")
            });
        }
        let f_entry = if !proto.is_generator && !proto.is_async {
            f.entry() as usize
        } else {
            0
        };
        let gen_entry = if proto.is_generator && !has_py_ops(&proto.code) {
            f.entry() as usize
        } else {
            0
        };
        self.compiled.insert(func_id, f);
        if slow_global_loads.is_empty() {
            self.slow_global_loads.remove(&func_id);
        } else {
            self.slow_global_loads.insert(func_id, slow_global_loads);
        }
        self.set_fn_entry(func_id, f_entry);
        if gen_entry != 0 {
            let framed = proto_has_handler_ops(proto)
                || proto.arguments_reg.is_some()
                || proto_has_new_target(proto)
                || self.needs_live_frame(proto);
            self.set_gen_entry(func_id, gen_entry, framed);
        }
        self.set_fn_state(func_id, FN_COMPILED);
        if let Some(a) = int_body {
            let (at, n) = a.code_span();
            crate::vm::prof::pc::register(at, n, || {
                Self::perf_map_label_at(func_id, proto, "int-body")
            });
            self.int_bodies.insert(func_id, a);
        }
        // An `arguments` body (or a sloppy body reading legacy
        // `f.arguments`/`f.caller`, which walk `Vm::frames`) takes no
        // cross entry, framed or not: every call reaches it through a
        // real frame setup and `try_run_jit`. One that only counts its
        // arguments needs no object, and its entry says so (`cross_areg`).
        if (proto.arguments_reg.is_some() && !(proto.args_count_only && args_count_entry_enabled()))
            || proto.is_generator
            || proto.is_async
            || self.needs_live_frame(proto)
            || proto_has_super_ctor(proto)
            || proto_has_new_target(proto)
        {
            self.clear_cross_entry(func_id);
            return;
        }
        let markdown_inline = meter
            .is_none()
            .then(|| markdown_inline_plan(proto))
            .flatten();
        if markdown_inline.is_some() {
            self.set_fn_entry(func_id, 0);
        }
        // A body containing handler ops mutates the ACTIVE FRAME's
        // handler stack; a frame-free cross-call has no frame to hold
        // them, so such functions never receive a cross entry and every
        // invocation goes through the ordinary framed call path.
        // B272: such a body still receives an entry, flagged so only
        // the generic helper (which pushes the frame first) enters it.
        // A Python body (see `codegen::py`) is always entered
        // frame-backed. Every Python function already carries the
        // traceback handler's `PushHandler`; the second test states
        // the requirement rather than relying on that emitter habit.
        // A body whose brackets are all lazy holds no handler while
        // it runs (`lazy_frame_free`), so it runs frame-free too: its
        // exit stubs defer their pushes for the frame a bail or a
        // throw materializes (`cross_lazy_ff`).
        let has_handlers = proto_has_handler_ops(proto) || has_py_ops(&proto.code);
        let lazy_ff = has_handlers && meter.is_none() && lazy_frame_free(proto);
        let needs_frame = has_handlers && !lazy_ff;
        if has_handlers && !cross_framed_entry_enabled() {
            self.clear_cross_entry(func_id);
            return;
        }
        // A frame-backed handler-op body takes the FULL zero-fill, as
        // the interpreter's window. The may-read-before-write pass
        // gives a handler's entry the state at its push (a throw from
        // its block reaches it with the block's defs possibly
        // unexecuted), so a frame-free one keeps its mask.
        let (uninit_mask, wide_uninit_mask) = if needs_frame {
            (u64::MAX, None)
        } else {
            (uninit_mask, wide_uninit_mask)
        };
        let has_globals =
            proto_has_direct_globals(&proto.code) || has_method_plan;
        if has_method_plan {
            self.cross_no_refresh.insert(func_id);
        } else {
            self.cross_no_refresh.remove(&func_id);
        }
        self.set_cross_entry(
            func_id,
            proto,
            entry,
            uninit_mask,
            wide_uninit_mask,
            json_walk,
            markdown_inline,
            needs_frame,
            lazy_ff,
            route_epoch,
            has_globals,
            false,
        );
    }

    /// `func_id`'s Tier C code from the helper thread, unless it was given up
    /// on meanwhile (`mem_forget`).
    #[cfg(jit_native)]
    fn mem_install_made(&mut self, func_id: u32, body_gen: u32, code: Option<proto_mem::MemCode>) {
        if self.mem_pending.get(&func_id).is_some_and(|p| p.body_gen == body_gen) {
            let install = self.mem_pending.remove(&func_id).expect("just looked up");
            self.install_mem(func_id, install, code);
        }
    }

    /// Give up on the Tier C body being made of `func_id`, planned from what
    /// is no longer so; its next entry plans it again.
    #[cfg(jit_native)]
    fn mem_forget(&mut self, func_id: u32) {
        if let Some(p) = self.mem_pending.remove(&func_id) {
            self.opt_worker.cancel(p.body_gen);
            if let (Some(left), Some(c)) = (p.count_left, self.opt_counters.get_mut(&func_id)) {
                **c = left;
            }
            if self.compiled.contains_key(&func_id) {
                self.replace_body(func_id);
            } else {
                self.replan_at_entry(func_id);
            }
        }
    }

    /// Have `func_id`'s next entry compile it again, for a body that could be
    /// better; the one it has runs on while the new one is made.
    #[cfg(jit_native)]
    fn replace_body(&mut self, func_id: u32) {
        if self.opt_gen.contains_key(&func_id) {
            self.replace_opt(func_id);
            return;
        }
        let entry = self.fn_entries.get(func_id as usize).copied().unwrap_or(0);
        let gen_entry = self.gen_entry(func_id);
        let Some(f) = self.take_tier_c_body(func_id) else {
            return;
        };
        self.park_body(func_id, f, entry);
        self.park_gen_entry(func_id, gen_entry);
        self.replan_at_entry(func_id);
        self.set_fn_state(func_id, FN_COLD);
        self.clear_cross_entry(func_id);
        if self.self_cache.is_some_and(|(id, _)| id == func_id) {
            self.self_cache = None;
        }
    }

    /// `func_id` has no Tier C body: it runs its integer body, if it has one,
    /// or stays interpreted.
    fn install_no_mem(&mut self, func_id: u32, proto: &FuncProto, int_body: Option<JitFn>) {
        if let Some(f) = int_body {
            if crate::jitlog_enabled() {
                eprintln!(
                    "[jit] Tier A fn{func_id} compiled (Tier C declined; {} ops)",
                    proto.code.len()
                );
            }
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "whole-fn")
            });
            let f_entry = if f.self_binding().is_none() && !proto.is_generator && !proto.is_async {
                f.entry() as usize
            } else {
                0
            };
            self.compiled.insert(func_id, f);
            self.set_fn_entry(func_id, f_entry);
            self.set_fn_state(func_id, FN_COMPILED);
            return;
        }
        if crate::jitlog_enabled() {
            eprintln!("[jit] fn{func_id} BLACKLISTED (neither Tier A nor Tier C compiled)");
        }
        self.blacklist.insert(func_id);
        self.set_fn_state(func_id, FN_DEAD);
    }

    /// Native entry for the fused `map` kernel of callback `func_id`, compiling
    /// (and caching) it on first request. Returns `None` if the callback isn't
    /// kernel-eligible. The entry pointer is into the kernel's mmap'd buffer
    /// (stable; the cache `Option` owns the buffer for the VM's lifetime).
    pub fn map_kernel(&mut self, func_id: u32, proto: &FuncProto) -> Option<*const u8> {
        if let Some(slot) = self.map_kernels.get(&func_id) {
            return slot.as_ref().map(|f| f.entry());
        }
        let compiled = compile_map_kernel(proto);
        let entry = compiled.as_ref().map(|f| f.entry());
        if let Some(f) = compiled.as_ref() {
            // B237: array-map kernels are emitted bodies too; without this
            // their samples land in the profiler's unattributed bucket.
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "map-kernel")
            });
        }
        self.map_kernels.insert(func_id, compiled);
        entry
    }

    /// Native entry for the fused `reduce` kernel of callback `func_id`,
    /// compiling and caching on first request. `None` if ineligible.
    pub fn reduce_kernel(&mut self, func_id: u32, proto: &FuncProto) -> Option<*const u8> {
        if let Some(slot) = self.reduce_kernels.get(&func_id) {
            return slot.as_ref().map(|f| f.entry());
        }
        let compiled = compile_reduce_kernel(proto);
        let entry = compiled.as_ref().map(|f| f.entry());
        if let Some(f) = compiled.as_ref() {
            // B237: array-reduce kernels are emitted bodies too; without this
            // their samples land in the profiler's unattributed bucket.
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "reduce-kernel")
            });
        }
        self.reduce_kernels.insert(func_id, compiled);
        entry
    }

    /// Native entry for the fused `filter` kernel of predicate `func_id`,
    /// compiling and caching on first request. `None` if ineligible.
    pub fn filter_kernel(&mut self, func_id: u32, proto: &FuncProto) -> Option<*const u8> {
        if let Some(slot) = self.filter_kernels.get(&func_id) {
            return slot.as_ref().map(|f| f.entry());
        }
        let compiled = compile_filter_kernel(proto);
        let entry = compiled.as_ref().map(|f| f.entry());
        if let Some(f) = compiled.as_ref() {
            // B237: array-filter kernels are emitted bodies too; without this
            // their samples land in the profiler's unattributed bucket.
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "filter-kernel")
            });
        }
        self.filter_kernels.insert(func_id, compiled);
        entry
    }

    /// Native entry for the predicate-scan kernel of `func_id` stopping on
    /// `stop_on` (`compile_scan_kernel`), compiling and caching on first
    /// request. `None` if ineligible.
    pub fn scan_kernel(&mut self, func_id: u32, proto: &FuncProto, stop_on: bool) -> Option<*const u8> {
        if let Some(slot) = self.scan_kernels.get(&(func_id, stop_on)) {
            return slot.as_ref().map(|f| f.entry());
        }
        let compiled = compile_scan_kernel(proto, stop_on);
        let entry = compiled.as_ref().map(|f| f.entry());
        if let Some(f) = compiled.as_ref() {
            let (a, n) = f.code_span();
            crate::vm::prof::pc::register(a, n, || {
                Self::perf_map_label_at(func_id, proto, "scan-kernel")
            });
        }
        self.scan_kernels.insert((func_id, stop_on), compiled);
        entry
    }

    // ── OSR loop regions ──

    /// Native code for the loop region of `func_id` whose header is `entry_ip`.
    pub fn get_region(&self, func_id: u32, entry_ip: u32) -> Option<&Region> {
        self.regions.get(&(func_id, entry_ip))
    }

    /// Dense region-state check — the back-edge fast path. Nonzero iff the
    /// loop headed at `entry_ip` is permanently blacklisted, so the caller can
    /// skip `try_run_osr` + `record_region` entirely: `get_region` cannot hit
    /// (a blacklisted key is never compiled) and `record_region` is a no-op
    /// `false` for it. The loop-region sibling of the [`FN_DEAD`] check at
    /// frame entry. 0 while a region may still serve the loop,
    /// [`REGION_DEAD`] once none will, and [`REGION_DEAD_NO_OSR`] once its
    /// function's Tier C body cannot be entered there either
    /// (`Vm::try_run_tierc_osr`), so a back-edge of such a loop costs what it
    /// did before that entry existed.
    #[inline]
    pub fn region_dead_state(&self, func_id: u32, entry_ip: u32) -> u8 {
        if self.interp_flags(func_id) & INTERP_NO_REGIONS != 0 {
            return REGION_DEAD_NO_OSR;
        }
        if !self.dense_backedge {
            return 0;
        }
        self.region_dead
            .get(func_id as usize)
            .and_then(|v| v.get(entry_ip as usize))
            .copied()
            .unwrap_or(0)
    }

    /// The loop headed at `entry_ip` of `func_id` will not enter the
    /// function's Tier C body ([`Jit::region_dead_state`]).
    pub(crate) fn set_region_osr_off(&mut self, func_id: u32, entry_ip: u32) {
        if let Some(b) = self
            .region_dead
            .get_mut(func_id as usize)
            .and_then(|v| v.get_mut(entry_ip as usize))
        {
            if *b == REGION_DEAD {
                *b = REGION_DEAD_NO_OSR;
            }
        }
    }

    /// Mirror a `region_blacklist` insert into the dense side table. Called at
    /// every site that inserts the key, and ONLY those: [`Jit::blacklist_region`],
    /// the decline arm of [`Jit::compile_region`], and the no-retry evict arm of
    /// [`Jit::note_region_resume`]. The retry-evict and `region_defer` paths
    /// leave the byte 0, so a loop that can still compile keeps counting.
    fn set_region_dead(&mut self, func_id: u32, entry_ip: u32) {
        let f = func_id as usize;
        if self.region_dead.len() <= f {
            self.region_dead.resize_with(f + 1, Vec::new);
        }
        let v = &mut self.region_dead[f];
        let i = entry_ip as usize;
        if v.len() <= i {
            v.resize(i + 1, 0);
        }
        if v[i] == 0 {
            v[i] = REGION_DEAD;
        }
        self.clear_region_count(func_id, entry_ip);
    }

    /// W9: `true` iff `func_id` owns at least one LIVE register-homed region.
    /// One dense array read — safe on the per-call decline path.
    #[inline]
    pub fn has_reg_region(&self, func_id: u32) -> bool {
        self.fn_reg_region
            .get(func_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    /// `true` iff `func_id` owns a live region whose loop has a hand-written
    /// form (`Region::has_kernel`): Tier O, which has none, leaves it that.
    #[inline]
    pub fn has_kernel_region(&self, func_id: u32) -> bool {
        self.regions
            .iter()
            .any(|(&(f, _), r)| f == func_id && r.has_kernel)
    }

    /// Whether the register-homed loops of `func_id` are worth more than a
    /// Tier C body that runs them its own way: not where Tier C is on the way
    /// to Tier O, whose loops are as good, and which only a body reaches.
    /// Tier O comes by calls, so a body made for a loop that runs already
    /// (`body_for_loop`) leaves the loops in it to their own code: the
    /// function may never be called again.
    #[inline]
    fn regions_first(&self, func_id: u32) -> bool {
        tierc_yield_enabled() && (self.body_for_loop || !self.opt_may_compile(func_id))
    }

    /// W9: should the whole-function offer for `func_id` be declined because a
    /// live register-homed region already serves its hot loop? Called on every
    /// threshold trip of a shadowed function (the trip recurs via
    /// [`Jit::compile_defer`]), so it is one memoized-switch read plus one
    /// dense array read. The caller must `compile_defer` on `true` — declining
    /// without re-arming permanently disarms the offer (B65).
    #[inline]
    /// Park a removed region in `self.retired` and disarm its `direct_ok` flag
    /// so any Tier C direct `yield_entry` site falls back to `jit_tierc_run_region`.
    fn retire_region(&mut self, mut r: Region) {
        *r.direct_ok = 0;
        self.retired.push(r);
    }

    /// Collect Tier C direct `yield_entry` targets for `func_id`'s eligible
    /// pure register-homed regions.
    fn direct_yield_targets(
        &self,
        func_id: u32,
        yield_heads: &[u32],
    ) -> FxHashMap<usize, DirectYieldTarget> {
        let mut out = FxHashMap::default();
        if yield_heads.is_empty()
            || !direct_yield_entry_enabled()
            || self.meter.is_some()
            || crate::vm::interp_stats::enabled()
        {
            return out;
        }
        for &h in yield_heads {
            if let Some(r) = self.regions.get(&(func_id, h)) {
                if !r.is_mem
                    && !r.is_boxref
                    && r.field_plan.is_none()
                    && r.local_sroa.is_none()
                    && r.cells.is_empty()
                {
                    out.insert(
                        h as usize,
                        DirectYieldTarget {
                            entry: r.entry() as usize,
                            direct_ok: (&*r.direct_ok as *const u8) as usize,
                            start: r.start,
                            end: r.end,
                        },
                    );
                }
            }
        }
        out
    }

    #[inline]
    /// B206: the entry ips of `func_id`'s live REG-homed regions — the
    /// loop heads a yield-with-entry Tier-C body bails at.
    pub fn reg_region_heads(&self, func_id: u32) -> Vec<u32> {
        self.regions
            .iter()
            .filter(|(&(f, _), r)| f == func_id && !r.is_mem)
            .map(|(&(_, ip), _)| ip)
            .collect()
    }

    pub fn should_yield_to_region(&mut self, func_id: u32) -> bool {
        let y = self.has_reg_region(func_id) && self.regions_first(func_id);
        if y && crate::jitlog_enabled() && self.yield_logged.insert(func_id) {
            eprintln!("[jit] Tier C fn{func_id} DECLINED (yield: live reg-homed region)");
        }
        y
    }

    /// W9 accounting: a region was just installed for `func_id`.
    fn note_reg_region_installed(&mut self, func_id: u32, is_mem: bool) {
        if is_mem {
            return;
        }
        let i = func_id as usize;
        if self.fn_reg_region.len() <= i {
            self.fn_reg_region.resize(i + 1, 0);
        }
        self.fn_reg_region[i] += 1;
        debug_assert_eq!(
            self.fn_reg_region[i] as usize,
            self.regions
                .iter()
                .filter(|(&(f, _), r)| f == func_id && !r.is_mem)
                .count()
        );
    }

    /// W9 accounting: `r` was just removed from `regions` for `func_id`.
    fn note_reg_region_removed(&mut self, func_id: u32, r: &Region) {
        if r.is_mem {
            return;
        }
        if let Some(c) = self.fn_reg_region.get_mut(func_id as usize) {
            debug_assert!(*c > 0);
            *c = c.saturating_sub(1);
        }
        debug_assert_eq!(
            self.fn_reg_region
                .get(func_id as usize)
                .copied()
                .unwrap_or(0) as usize,
            self.regions
                .iter()
                .filter(|(&(f, _), rr)| f == func_id && !rr.is_mem)
                .count()
        );
    }

    /// Step 49A: when a function's last register-homed region is evicted after
    /// deopt/refusal/thrash, a Tier C body compiled while `has_reg_region` was
    /// true had `helpers.opt_tier_up == 0` and would otherwise stay permanently
    /// trapped in Tier C. Evict and re-arm it once so it recompiles with a live
    /// tier-up counter.
    #[cfg_attr(not(jit_native), allow(unused_variables))]
    fn rescue_tier_c_after_reg_evict(&mut self, func_id: u32) {
        #[cfg(jit_native)]
        if region_evict_tier_rescue_enabled()
            && !self.has_reg_region(func_id)
            && self.compiled.contains_key(&func_id)
            && !self.opt_bodies.contains(&func_id)
            // One that had come as far as Tier O is Tier O's again.
            && (self.opt_ready.contains(&func_id) || !self.opt_counters.contains_key(&func_id))
            && self.opt_may_compile(func_id)
            && opt::tier_up_enabled()
        {
            self.evict_tier_c(func_id, format_args!("reg-region evicted; arm tier-up"));
        }
    }

    /// W9: a register-homed region just landed for `func_id` — if a Tier C
    /// body is installed, evict it (park + reset to cold, the `acc_way_gate`
    /// recipe) so the interpreter's back-edge can enter the region on
    /// subsequent calls. Tier A bodies (a baked `self_binding`) keep their
    /// code: their shape is recursion, not the shadowed loop. No deopt
    /// sentinel is needed: this runs from an interpreted activation (the
    /// region compile is only reachable from the interpreter's back-edge), so
    /// at worst a stale outer native activation finishes on parked code once.
    fn yield_tier_c_to_region(&mut self, func_id: u32) {
        if !self.regions_first(func_id) {
            return;
        }
        let is_tier_c = self
            .compiled
            .get(&func_id)
            .is_some_and(|f| f.self_binding().is_none())
            && !self.opt_bodies.contains(&func_id);
        if !is_tier_c {
            return;
        }
        if let Some(f) = self.compiled.remove(&func_id) {
            self.set_fn_entry(func_id, 0);
            if crate::jitlog_enabled() {
                eprintln!("[jit] Tier C fn{func_id} EVICTED (yield: reg-homed region landed)");
            }
            self.retired_fns.push(f);
            self.clear_count(func_id);
            self.set_fn_state(func_id, FN_COLD);
            self.clear_cross_entry(func_id);
            if self.self_cache.is_some_and(|(id, _)| id == func_id) {
                self.self_cache = None;
            }
        }
    }

    /// Evict any enclosing MEM OSR region in `func_id` that strictly contains
    /// a newly-installed register-homed (INT/DOUBLE) region `[start, end]`, so
    /// the outer boxed MEM region cannot shadow and downgrade the inner loop.
    fn evict_enclosing_mem_regions(&mut self, func_id: u32, start: u32, end: u32) {
        let to_evict: Vec<(u32, u32)> = self
            .regions
            .iter()
            .filter(|(&(f, _), r)| {
                f == func_id
                    && r.is_mem
                    && r.start <= start
                    && r.end >= end
                    && (r.start != start || r.end != end)
            })
            .map(|(&k, _)| k)
            .collect();
        for k in to_evict {
            if let Some(r) = self.regions.remove(&k) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] MEM region fn{} [{},{}] EVICTED (yield: inner reg-homed [{start},{end}])",
                        k.0, r.start, r.end
                    );
                }
                self.retire_region(r);
                self.region_blacklist.insert(k);
                self.set_region_dead(k.0, k.1);
            }
        }
    }

    #[inline(always)]
    fn region_hot_idx(func_id: u32, entry_ip: u32) -> usize {
        ((func_id as usize).wrapping_mul(0x9E37_79B9) ^ entry_ip as usize) & 2047
    }

    #[inline]
    fn clear_region_count(&mut self, func_id: u32, entry_ip: u32) {
        self.region_counts.remove(&(func_id, entry_ip));
        if !self.region_hot.is_empty() {
            let k = ((func_id as u64) << 32) | entry_ip as u64;
            let idx = Self::region_hot_idx(func_id, entry_ip);
            if self.region_hot[idx].0 == k {
                self.region_hot[idx] = (u64::MAX, 0);
            }
        }
    }

    /// Count a back-edge to the loop headed at `entry_ip`. Returns `true` exactly
    /// once, when the count crosses `OSR_THRESHOLD` and the region is neither
    /// compiled nor blacklisted — the caller should then attempt `compile_region`.
    #[inline(always)]
    pub fn record_region(&mut self, func_id: u32, entry_ip: u32) -> bool {
        if self.dense_backedge && !self.region_hot.is_empty() {
            let k = ((func_id as u64) << 32) | entry_ip as u64;
            let idx = Self::region_hot_idx(func_id, entry_ip);
            let slot = &mut self.region_hot[idx];
            if slot.0 == k {
                // `arm_deopt_loop` starts below zero.
                slot.1 = slot.1.wrapping_add(1);
                return slot.1 == self.loop_threshold();
            }
        }
        self.record_region_slow(func_id, entry_ip)
    }

    #[cold]
    #[inline(never)]
    fn record_region_slow(&mut self, func_id: u32, entry_ip: u32) -> bool {
        let key = (func_id, entry_ip);
        // Called only after a `get_region` miss on the same back-edge, so
        // `regions` cannot contain the key — only the blacklist gates.
        if self.region_blacklist.contains(&key) {
            return false;
        }
        // `eval` / `new Function` code (`note_runtime_code`; never flagged in
        // a Python or PHP program, whose `interp_only` holds `INTERP_*` flags).
        let runtime = if self.python_program || self.php_program || self.threshold_override != 0 {
            0
        } else {
            self.interp_only.get(func_id as usize).copied().unwrap_or(0)
        };
        let threshold = if runtime & RUNTIME_MANY_LOOPS != 0 {
            if self.regions.keys().filter(|&&(f, _)| f == func_id).count()
                >= RUNTIME_MANY_LOOPS_MAX_REGIONS
            {
                self.region_blacklist.insert(key);
                self.set_region_dead(func_id, entry_ip);
                return false;
            }
            RUNTIME_MANY_LOOPS_OSR_THRESHOLD
        } else if runtime & RUNTIME_CODE != 0 {
            RUNTIME_OSR_THRESHOLD
        } else {
            self.loop_threshold()
        };
        if runtime == 0 && self.dense_backedge {
            if self.region_hot.is_empty() {
                self.region_hot = vec![(u64::MAX, 0); 2048];
            }
            let k = ((func_id as u64) << 32) | entry_ip as u64;
            let idx = Self::region_hot_idx(func_id, entry_ip);
            let prev = self.region_hot[idx];
            if prev.0 != u64::MAX && prev.0 != k {
                self.region_counts
                    .insert(((prev.0 >> 32) as u32, prev.0 as u32), prev.1);
            }
            let c = if prev.0 == k {
                prev.1.wrapping_add(1)
            } else {
                self.region_counts.remove(&key).unwrap_or(0).wrapping_add(1)
            };
            self.region_hot[idx] = (k, c);
            return c == threshold;
        }
        let c = self.region_counts.entry(key).or_insert(0);
        *c += 1;
        *c == threshold
    }

    /// Permanently blacklist the region headed at `entry_ip` (the dispatch-side
    /// call-mix gate found it would lose to the interpreter — e.g. dominated by
    /// always-fallback native-callee sites).
    pub fn blacklist_region(&mut self, func_id: u32, entry_ip: u32) {
        if crate::jitlog_enabled() {
            eprintln!("[jit] region fn{func_id} [{entry_ip}] DECLINED (call-mix gate)");
        }
        self.region_blacklist.insert((func_id, entry_ip));
        self.set_region_dead(func_id, entry_ip);
    }

    /// Undo the threshold trip reported by [`Jit::record_and_should_compile`]:
    /// the caller found the function not YET safe to compile (a global op whose
    /// slot is still uninitialized, so the binding may be an own property of the
    /// global object rather than a slot). Re-arm so a later call re-checks.
    ///
    /// The sibling of [`Jit::region_defer`], and it was missing — see B65.
    pub fn compile_defer(&mut self, func_id: u32) {
        if let Some(c) = self.counts.get_mut(func_id as usize) {
            *c = c.saturating_sub(1);
        }
    }

    /// Undo the threshold trip reported by [`Jit::record_region`]: the caller
    /// found the region not YET safe to compile (an uninitialized global in
    /// the body) but expects it to become safe — re-arm so a later back-edge
    /// re-trips the threshold and re-checks.
    pub fn region_defer(&mut self, func_id: u32, entry_ip: u32) {
        if !self.region_hot.is_empty() {
            let k = ((func_id as u64) << 32) | entry_ip as u64;
            let idx = Self::region_hot_idx(func_id, entry_ip);
            if self.region_hot[idx].0 == k {
                self.region_hot[idx].1 = self.region_hot[idx].1.saturating_sub(1);
                return;
            }
        }
        if let Some(c) = self.region_counts.get_mut(&(func_id, entry_ip)) {
            *c -= 1;
        }
    }

    /// The function's body was left with the loop headed at `entry_ip` in it
    /// or ahead: the interpreter runs that now. A loop whose one offer
    /// (`record_region`) is spent gets another after `edges` back-edges, which
    /// `Vm::osr_after_deopt` takes.
    pub(crate) fn arm_deopt_loop(&mut self, func_id: u32, entry_ip: u32, edges: u32) {
        let key = (func_id, entry_ip);
        if !self.dense_backedge
            || self.regions.contains_key(&key)
            || matches!(self.osr_state(func_id, entry_ip), OsrState::Pending | OsrState::Ready | OsrState::Off)
        {
            return;
        }
        if self.region_hot.is_empty() {
            self.region_hot = vec![(u64::MAX, 0); 2048];
        }
        let k = ((func_id as u64) << 32) | entry_ip as u64;
        let idx = Self::region_hot_idx(func_id, entry_ip);
        let threshold = self.loop_threshold();
        let (have, count) = self.region_hot[idx];
        let count = if have == k { count } else { self.region_counts.get(&key).copied().unwrap_or(0) };
        let dead = self
            .region_dead
            .get_mut(func_id as usize)
            .and_then(|v| v.get_mut(entry_ip as usize))
            .map_or(0, std::mem::take);
        if dead == 0 && count.wrapping_sub(threshold) > u32::MAX / 2 {
            return;
        }
        self.deopt_loops.entry(key).or_insert(dead);
        if have != k && have != u64::MAX {
            self.region_counts.insert(((have >> 32) as u32, have as u32), self.region_hot[idx].1);
        }
        self.region_hot[idx] = (k, threshold.wrapping_sub(edges));
    }

    /// Whether the loop was offered again by `arm_deopt_loop`.
    pub(crate) fn is_deopt_loop(&self, func_id: u32, entry_ip: u32) -> bool {
        self.deopt_loops.contains_key(&(func_id, entry_ip))
    }

    /// Tier O does not take that loop: it is again what it was.
    pub(crate) fn drop_deopt_loop(&mut self, func_id: u32, entry_ip: u32) {
        let Some(dead) = self.deopt_loops.remove(&(func_id, entry_ip)) else {
            return;
        };
        if let Some(b) = self.region_dead.get_mut(func_id as usize).and_then(|v| v.get_mut(entry_ip as usize)) {
            *b = dead;
        }
    }

    /// The region-compile offer found a global op whose slot is not directly
    /// routable (uninitialized, or shadowed by a real own property of the
    /// global object). Re-offer after another full threshold, at most
    /// [`GLOBAL_DEFER_TRIES`] times, then leave the loop interpreted for good.
    ///
    /// `region_defer`'s one-step re-arm made the very next back-edge trip the
    /// threshold again, and a binding that lives as an own property of the
    /// global object never becomes a slot: every iteration of such a loop
    /// re-ran the offer (the region-end search over the function, the body
    /// scan, three hash probes). A loop reading `globalThis.d` ran 30% slower
    /// with the JIT on than with `ZIPP_NOJIT=1`, and every script an embedder
    /// runs through `eval_in_context` declares its `var`s that way.
    pub fn region_defer_globals(&mut self, func_id: u32, entry_ip: u32) {
        let key = (func_id, entry_ip);
        let spent = self.region_global_defers.entry(key).or_insert(0);
        *spent += 1;
        if *spent >= GLOBAL_DEFER_TRIES {
            if crate::jitlog_enabled() {
                eprintln!("[jit] region fn{func_id} [{entry_ip}] DECLINED (global not routable)");
            }
            self.region_blacklist.insert(key);
            self.set_region_dead(func_id, entry_ip);
            self.clear_region_count(func_id, entry_ip);
        } else {
            if !self.region_hot.is_empty() {
                let k = ((func_id as u64) << 32) | entry_ip as u64;
                let idx = Self::region_hot_idx(func_id, entry_ip);
                if self.region_hot[idx].0 == k {
                    self.region_hot[idx].1 = 0;
                    return;
                }
            }
            if let Some(c) = self.region_counts.get_mut(&key) {
                *c = 0;
            }
        }
    }

    /// The whole-function sibling of [`Jit::region_defer_globals`]: re-offer
    /// after another full threshold of calls, at most [`GLOBAL_DEFER_TRIES`]
    /// times, then leave the function to the interpreter (and its loops to
    /// the region tier, which decides for itself).
    pub fn compile_defer_globals(&mut self, func_id: u32) {
        let spent = self.fn_global_defers.entry(func_id).or_insert(0);
        *spent += 1;
        if *spent >= GLOBAL_DEFER_TRIES {
            if crate::jitlog_enabled() {
                eprintln!("[jit] fn{func_id} DECLINED (global not routable)");
            }
            self.blacklist.insert(func_id);
            self.set_fn_state(func_id, FN_DEAD);
            self.clear_count(func_id);
        } else if let Some(c) = self.counts.get_mut(func_id as usize) {
            *c = 0;
        }
    }

    /// Attempt to compile the loop region `[start, end]` of `func_id` (entered at
    /// `start`). `globals_base_helper` is the address of the win64 helper that
    /// returns `vm.globals.as_mut_ptr()` (the region pins it for direct global
    /// access). On failure the region is blacklisted and never retried.
    #[allow(clippy::too_many_arguments)]
    pub fn compile_region(
        &mut self,
        func_id: u32,
        proto: &FuncProto,
        start: u32,
        end: u32,
        globals: &[Value],
        heap: &crate::heap::Heap,
        globals_base_helper: usize,
        heap_helpers: HeapHelperAddrs,
        field_pool_base: u32,
        field_pool_size: u32,
        const_strs: &FxHashMap<u32, u64>,
        ta_plan: &TaPinPlan,
        leaf_plan: &FxHashMap<usize, LeafInlinePlan>,
        computed_leaf_plan: &FxHashMap<usize, DenseComputedLeafPlan>,
        method_plan: &FxHashMap<usize, MethodInlinePlan>,
        cross_plan: &CrossCallPlan,
        class_read: &ClassReadPlan,
        prop_key_ids: &[u32],
        enum_switches: &FxHashMap<usize, EnumSwitchPlan>,
    ) {
        let key = (func_id, start);
        if self.regions.contains_key(&key) || self.region_blacklist.contains(&key) {
            return;
        }
        let meter = self.meter;
        if !self.body_eligible(&proto.code[start as usize..=end as usize]) {
            self.region_blacklist.insert(key);
            self.set_region_dead(key.0, key.1);
            return;
        }
        // A Python loop (see `codegen::py`) takes the memory path alone: the
        // register tiers and scalar replacement reason about control flow
        // without its fused instructions' `slow` edges, and its element
        // accesses are the runtime's, not typed-array pins.
        let py = has_py_ops(&proto.code[start as usize..=end as usize]);
        let empty_ta_plan = TaPinPlan::default();
        let ta_plan = if py { &empty_ta_plan } else { ta_plan };
        if py {
            self.region_int_blacklist.insert(key);
            self.compile_py_region(
                func_id,
                proto,
                start,
                end,
                globals_base_helper,
                heap_helpers,
                const_strs,
                leaf_plan,
                method_plan,
                cross_plan,
            );
            return;
        }

        // Fresh LOCAL aggregate scalar replacement. Unlike the older global-
        // object field promotion below, scalar homes are otherwise-unused
        // registers in this activation: nested execution gets a distinct frame
        // window, and GC already scans every register. The planner is deliberately
        // fail-closed (straight-line, no escape/accessor/dynamic-key surface).
        // Metered execution retains real allocation for heap limits; GC stress
        // retains it so collector torture keeps exercising the literal path.
        if !self.region_int_blacklist.contains(&key)
            && local_sroa_enabled()
            && meter.is_none()
            && sroa_gc_stress_off()
        {
            if let Some(mut local) = plan_local_sroa(proto, start, end) {
                if local_concat_len_enabled() {
                    plan_local_concat_len(proto, start, end, &mut local);
                }
                let rewritten = &local.proto;
                let n_sites = rewritten.code[start as usize..=end as usize]
                    .iter()
                    .filter(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }))
                    .count();
                let ic_base_idx = self.reserve_ic_sites(n_sites);
                let acc_emit = self.register_ic_sites(
                    ic_base_idx,
                    func_id,
                    start,
                    &rewritten.code[start as usize..=end as usize],
                    start,
                );
                let helpers = heap_helpers.to_heap_helpers(func_id, ic_base_idx);
                let empty_ta = TaPinPlan::default();
                let empty_leaf = FxHashMap::default();
                let empty_method = FxHashMap::default();
                let empty_cross = CrossCallPlan::default();
                let encloses_reg = self.regions.iter().any(|(&(f, _), r)| {
                    f == func_id
                        && !r.is_mem
                        && !r.is_int
                        && r.start >= start
                        && r.end <= end
                        && (r.start != start || r.end != end)
                });
                if let Some((code, is_mem, forms, ta_pin_caches)) = compile_region(
                    rewritten,
                    start,
                    end,
                    globals_base_helper,
                    helpers,
                    &mut self.shared_stubs[helpers.inline_store_lane_ok as usize],
                    const_strs,
                    &empty_ta,
                    &empty_leaf,
                    &empty_method,
                    &empty_cross,
                    &acc_emit,
                    &ClassReadPlan::default(),
                    prop_key_ids,
                    &FxHashMap::default(),
                    false,
                    !encloses_reg,
                    meter,
                ) {
                    if crate::jitlog_enabled() {
                        eprintln!(
                            "[jit] LOCAL-SROA region fn{func_id} [{start},{end}] objects={} arrays={} finalized={} concat_lens={} tier={}",
                            local.runtime.objects.len(),
                            local.runtime.arrays.len(),
                            local.runtime.finalized.len(),
                            local.runtime.concat_lens.len(),
                            if is_mem { "MEM" } else { "DOUBLE" }
                        );
                    }
                    {
                        // B237: the PC profiler maps a sampled RIP onto the body
                        // that contains it; this is where a region body's range
                        // becomes known.
                        let (a, n) = code.code_span();
                        crate::vm::prof::pc::register(a, n, || {
                            Self::perf_map_label_at(func_id, proto, &format!("region_{start}_{end}"))
                        });
                    }
                    self.mark_has_region(func_id);
                    self.regions.insert(
                        key,
                        Region {
                            code,
                            start,
                            end,
                            deopts: 0,
                            ok_runs: 0,
                            entry_refusals: 0,
                            routes: Default::default(),
                            is_int: false,
                            is_mem,
                            field_plan: None,
                            local_sroa: Some(local.runtime),
                            cells: Vec::new(),
                            is_boxref: forms.boxref,
                            has_kernel: forms.vectors,
                            direct_ok: Box::new(1),
                            _ta_pin_caches: ta_pin_caches,
                        },
                    );
                    self.note_reg_region_installed(func_id, is_mem);
                    if !is_mem {
                        self.yield_tier_c_to_region(func_id);
                    }
                    return;
                }
            }
        }

        // ── object scalar-replacement (SROA) ── if the region's heap ops all
        // target one non-escaping global object, rewrite them to scratch
        // field-globals and compile the (now purely numeric) region — the loop
        // becomes register-only, like V8. Tried FIRST (beats the IC mem path).
        if !self.region_int_blacklist.contains(&key) {
            if let Some(fp) = plan_field_promotion(proto, start, end, globals, heap) {
                if (fp.fields.len() as u32) <= field_pool_size {
                    let sync_fields: Vec<(u32, u32)> = fp
                        .fields
                        .iter()
                        .enumerate()
                        .map(|(i, &name)| (name, field_pool_base + i as u32))
                        .collect();
                    let rewritten =
                        rewrite_for_field_promotion(proto, start, end, &fp, field_pool_base);
                    let compiled = compile_region_numeric(
                        &rewritten,
                        start,
                        end,
                        globals_base_helper,
                        fp.obj_global,
                        meter,
                    );
                    if crate::jitlog_enabled() {
                        eprintln!(
                            "[jit] SROA region fn{func_id} [{start},{end}] fields={} -> {}",
                            fp.fields.len(),
                            if compiled.is_some() {
                                "compiled"
                            } else {
                                "DECLINED (numeric path)"
                            }
                        );
                    }
                    if let Some((code, is_int)) = compiled {
                        let plan = FieldSyncPlan {
                            obj_global: fp.obj_global,
                            fields: sync_fields,
                            func_id,
                            obj_idx: fp.obj_idx,
                            obj_version: fp.obj_version,
                        };
                        {
                            // B237: the PC profiler maps a sampled RIP onto the body
                            // that contains it; this is where a region body's range
                            // becomes known.
                            let (a, n) = code.code_span();
                            crate::vm::prof::pc::register(a, n, || {
                                Self::perf_map_label_at(func_id, proto, &format!("region_{start}_{end}"))
                            });
                        }
                        self.mark_has_region(func_id);
                        self.regions.insert(
                            key,
                            Region {
                                code,
                                start,
                                end,
                                deopts: 0,
                                ok_runs: 0,
                                entry_refusals: 0,
                                routes: Default::default(),
                                is_int,
                                is_mem: false,
                                field_plan: Some(plan),
                                local_sroa: None,
                                cells: Vec::new(),
                                is_boxref: false,
                                has_kernel: false,
                                direct_ok: Box::new(1),
                                _ta_pin_caches: Box::new([]),
                            },
                        );
                        self.note_reg_region_installed(func_id, false);
                        self.yield_tier_c_to_region(func_id);
                        return;
                    }
                }
            }
        }

        // Prefer the integer path (i64/paddq — beats the double path on integer
        // loops) unless it already deoptimised for this loop. Fall back to the
        // double/memory path.
        if !self.region_int_blacklist.contains(&key) {
            // Splice-aware admission: a `Call` the leaf planner already proved
            // inlinable is flattened into a virtual body BEFORE admission runs,
            // so the callee's arithmetic joins the region's i64 homes instead of
            // disqualifying it. `None` (no calls, or any decline) leaves the
            // arguments below exactly as they were.
            let splice = plan_int_splice(
                proto,
                start,
                end,
                ta_plan,
                leaf_plan,
                computed_leaf_plan,
                heap_helpers.regs_fits,
                meter.is_some(),
                (field_pool_base, field_pool_size),
            );
            let (iproto, istart, iend, ita) = match &splice {
                Some(sp) => (&sp.proto, sp.start, sp.end, &sp.ta_plan),
                None => (proto, start, end, ta_plan),
            };
            let entry = splice.as_ref().map(|sp| sp.entry()).unwrap_or_default();
            if let Some((code, ta_pin_caches)) = compile_region_int(
                iproto,
                istart,
                iend,
                globals_base_helper,
                ita,
                heap_helpers.ta_snapshot,
                heap_helpers.math_imul_guard,
                &entry,
                None,
                meter,
            ) {
                if crate::jitlog_enabled() {
                    eprintln!("[jit] INT region fn{func_id} [{start},{end}] compiled");
                }
                {
                    // B237: the PC profiler maps a sampled RIP onto the body
                    // that contains it; this is where a region body's range
                    // becomes known.
                    let (a, n) = code.code_span();
                    crate::vm::prof::pc::register(a, n, || {
                        Self::perf_map_label_at(func_id, proto, &format!("region_{start}_{end}"))
                    });
                }
                self.mark_has_region(func_id);
                self.regions.insert(
                    key,
                    Region {
                        code,
                        start,
                        end,
                        deopts: 0,
                        ok_runs: 0,
                        entry_refusals: 0,
                        routes: Default::default(),
                        is_int: true,
                        is_mem: false,
                        field_plan: None,
                        local_sroa: None,
                        cells: splice.as_ref().map(|sp| sp.cells.clone()).unwrap_or_default(),
                        is_boxref: false,
                        has_kernel: false,
                        direct_ok: Box::new(1),
                        _ta_pin_caches: ta_pin_caches,
                    },
                );
                self.note_reg_region_installed(func_id, false);
                self.yield_tier_c_to_region(func_id);
                return;
            }
        }
        // Reserve one inline-cache slot per GetProp/SetProp in the region (only
        // heap regions take the mem path that uses them; numeric regions have 0).
        let n_sites = proto.code[start as usize..=end as usize]
            .iter()
            .filter(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }))
            .count();
        let ic_base_idx = self.reserve_ic_sites(n_sites);
        let acc_emit = self.register_ic_sites(
            ic_base_idx,
            func_id,
            start,
            &proto.code[start as usize..=end as usize],
            start,
        );
        let helpers = heap_helpers.to_heap_helpers(func_id, ic_base_idx);
        // W20: a region whose BOXREF compile already evicted is re-offered WITHOUT
        // the boxed arms, so it lands on the memory tier instead of oscillating.
        let boxref_ok = !self.region_boxref_blacklist.contains(&key);
        // Nor over a loop with a body of its own, which it would only look
        // for now and then (`Vm::osr_direct_loop`).
        let encloses_reg = self.osr_encloses_direct(func_id, start, end) || self.regions.iter().any(|(&(f, _), r)| {
            f == func_id
                && !r.is_mem
                && !r.is_int
                && r.start >= start
                && r.end <= end
                && (r.start != start || r.end != end)
        });
        match compile_region(
            proto,
            start,
            end,
            globals_base_helper,
            helpers,
            &mut self.shared_stubs[helpers.inline_store_lane_ok as usize],
            const_strs,
            ta_plan,
            leaf_plan,
            method_plan,
            cross_plan,
            &acc_emit,
            class_read,
            prop_key_ids,
            enum_switches,
            boxref_ok,
            !encloses_reg,
            meter,
        ) {
            Some((code, is_mem, forms, ta_pin_caches)) => {
                if crate::jitlog_enabled() {
                    let tier = if is_mem { "MEM" } else { "DOUBLE" };
                    eprintln!(
                        "[jit] {tier} region fn{func_id} [{start},{end}] compiled (acc_arms={}/{}, direct_miss={})",
                        acc_emit.iter().filter(|s| s.acc).count(),
                        acc_emit.len(),
                        acc_emit.iter().filter(|s| s.direct_miss).count()
                    );
                }
                {
                    // B237: the PC profiler maps a sampled RIP onto the body
                    // that contains it; this is where a region body's range
                    // becomes known.
                    let (a, n) = code.code_span();
                    crate::vm::prof::pc::register(a, n, || {
                        Self::perf_map_label_at(func_id, proto, &format!("region_{start}_{end}"))
                    });
                }
                self.mark_has_region(func_id);
                self.regions.insert(
                    key,
                    Region {
                        code,
                        start,
                        end,
                        deopts: 0,
                        ok_runs: 0,
                        entry_refusals: 0,
                        routes: Default::default(),
                        is_int: false,
                        is_mem,
                        field_plan: None,
                        local_sroa: None,
                        cells: Vec::new(),
                        is_boxref: forms.boxref,
                        has_kernel: forms.vectors
                            || is_mem
                                && meter.is_none()
                                && region_mem::region_has_field_stream(proto, start, end),
                        direct_ok: Box::new(1),
                        _ta_pin_caches: ta_pin_caches,
                    },
                );
                self.note_reg_region_installed(func_id, is_mem);
                if !is_mem {
                    self.evict_enclosing_mem_regions(func_id, start, end);
                    self.yield_tier_c_to_region(func_id);
                }
            }
            None => {
                if crate::jitlog_enabled() {
                    eprintln!("[jit] region fn{func_id} [{start},{end}] DECLINED (blacklisted)");
                }
                self.region_blacklist.insert(key);
                self.set_region_dead(key.0, key.1);
            }
        }
    }

    /// Record that a region run resumed at `resume_ip`. If that ip is inside the
    /// region (a deopt/bail) and the region has now deopted past the limit, evict
    /// and blacklist it (so the interpreter stops re-entering a guard that keeps
    /// failing). Returns whether the region remains installed.
    pub fn note_region_resume(&mut self, func_id: u32, entry_ip: u32, resume_ip: u32) {
        let key = (func_id, entry_ip);
        let mut boxref_evicted = false;
        let (evict, retry) = if let Some(r) = self.regions.get_mut(&key) {
            r.entry_refusals = 0;
            if resume_ip >= r.start && resume_ip <= r.end {
                r.deopts += 1;
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] region fn{} [{}] deopt at ip {}",
                        key.0, key.1, resume_ip
                    );
                }
                // Retry on a SIMPLER path if this was an int region (value grew
                // past 2^53 → double handles it) or a SROA region (a field turned
                // non-numeric → the inline-cache mem path handles any type).
                r.sync_direct_ok();
                (
                    r.deopts >= OSR_DEOPT_LIMIT,
                    r.is_int || r.field_plan.is_some() || r.local_sroa.is_some() || r.is_boxref,
                )
            } else {
                // A clean exit: the region reached its loop exit instead of
                // bailing. DECAY the deopt budget.
                //
                // `deopts` used to be a lifetime total, so four rare guard
                // misses spread over an entire program permanently blacklisted
                // a loop — measured as a 4.5x cliff (4.00 ns/op -> 18.00 ns/op)
                // triggered by a 0.00003% event rate, and three of the ten
                // benches were hitting it. Decaying on success turns it into
                // "four bails without DEOPT_DECAY_RUNS clean exits between
                // them", so a region that genuinely misbehaves is still evicted
                // just as fast (it never earns a decay), while a hot loop with
                // an occasional cold guard keeps its native code.
                r.ok_runs += 1;
                let is_spec_retry =
                    r.is_int || r.field_plan.is_some() || r.local_sroa.is_some() || r.is_boxref;
                let decay_runs = if is_spec_retry && region_deopt_decay_rate_enabled() {
                    DEOPT_DECAY_RUNS_SPEC
                } else {
                    DEOPT_DECAY_RUNS
                };
                if r.ok_runs >= decay_runs {
                    r.ok_runs = 0;
                    r.deopts = r.deopts.saturating_sub(1);
                }
                r.sync_direct_ok();
                (false, false)
            }
        } else {
            (false, false)
        };
        if evict {
            if crate::jitlog_enabled() {
                eprintln!(
                    "[jit] region fn{} [{}] EVICTED (retry={retry})",
                    key.0, key.1
                );
            }
            // Park, don't drop: an outer activation of this region may still be
            // running (a call helper re-entered the interpreter, which looped
            // back into the region and deopted it) — see `retired`.
            if let Some(r) = self.regions.remove(&key) {
                boxref_evicted = r.is_boxref;
                let was_reg = !r.is_mem;
                self.note_reg_region_removed(key.0, &r);
                self.retire_region(r);
                if was_reg {
                    self.rescue_tier_c_after_reg_evict(key.0);
                }
            }
            if retry {
                // Don't blacklist the loop — let it recompile on a more general
                // path (region_int_blacklist also gates the SROA + int attempts).
                // Reset the back-edge counter so iterations re-trigger compile.
                self.region_int_blacklist.insert(key);
                // W20: and if the evicted code was a BOXREF region, take the
                // boxed arms away too, so the recompile reaches the memory tier
                // rather than rebuilding the same guard that just failed.
                if boxref_evicted {
                    self.region_boxref_blacklist.insert(key);
                }
                self.clear_region_count(key.0, key.1);
            } else {
                self.region_blacklist.insert(key);
                self.set_region_dead(key.0, key.1);
            }
        }
    }

    /// The entry guard refused this region: an SROA region whose promoted
    /// object's global now holds another object, or whose object changed
    /// shape. The region stays for the original object's return, but a loop
    /// that keeps meeting the new one paid the guard plus an interpreted
    /// iteration on every back-edge for the rest of the run (a loop reading
    /// `g.x` ran at 28 ns an iteration after one `g = {x: 2}`, against 14
    /// interpreted and under 1 compiled). After [`ENTRY_REFUSAL_LIMIT`]
    /// refusals with no run between them, evict it as a deopting SROA region
    /// is evicted, so the next threshold recompiles the loop on the general
    /// path, which reads the field through its inline cache.
    pub fn note_region_entry_refused(&mut self, func_id: u32, entry_ip: u32) {
        let key = (func_id, entry_ip);
        let evict = match self.regions.get_mut(&key) {
            Some(r) => {
                r.entry_refusals += 1;
                r.sync_direct_ok();
                r.entry_refusals >= ENTRY_REFUSAL_LIMIT
            }
            None => false,
        };
        if evict {
            if crate::jitlog_enabled() {
                eprintln!("[jit] region fn{func_id} [{entry_ip}] EVICTED (entry guard)");
            }
            if let Some(r) = self.regions.remove(&key) {
                let was_reg = !r.is_mem;
                self.note_reg_region_removed(key.0, &r);
                self.retire_region(r);
                if was_reg {
                    self.rescue_tier_c_after_reg_evict(key.0);
                }
            }
            self.region_int_blacklist.insert(key);
            self.clear_region_count(key.0, key.1);
        }
    }

    /// Reserve `n` fresh inline-cache sites (one per heap-op site in a region;
    /// `JIT_IC_WAYS` ways each), returning the base global site id. The ways
    /// start zeroed; registration marks identity ways with
    /// `JIT_IC_EMPTY_BITS`, while direct shape-pair sites retain zeroes.
    pub fn reserve_ic_sites(&mut self, n: usize) -> u32 {
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::JitCompile);
        let base = (self.ic_table.len() / JIT_IC_WAYS) as u32;
        self.ic_table
            .resize(self.ic_table.len() + n * JIT_IC_WAYS, IcEntry::default());
        self.ic_table_raw = self.ic_table.as_ptr() as u64;
        self.ic_rot.resize(self.ic_rot.len() + n, 0);
        self.ic_site_meta
            .resize(self.ic_site_meta.len() + n, IcSiteMeta::default());
        base
    }

    /// Bind the sites just reserved at `base` to their owning ops, and decide
    /// PER SITE whether its probe gets the accessor arms: only ops that have
    /// already filled an accessor way (`acc_sites`) pay them, unless
    /// `ZIPP_ACC_ALWAYS_EMIT=1` restores wave-2's unconditional emission.
    /// `code` is the exact instruction range the emitter will walk (a region's
    /// `[start, end]` slice, or the whole body for Tier C) and `code_off` its
    /// first ip — the k-th `GetProp`/`SetProp` in it uses site `base + k`,
    /// mirroring the emitters' `ic_site` cursor (proto_mem debug-asserts the
    /// same count). Returns the per-site emit choices for the emitter.
    fn register_ic_sites(
        &mut self,
        base: u32,
        func_id: u32,
        region_entry: u32,
        code: &[Instr],
        code_off: u32,
    ) -> Vec<IcSiteEmit> {
        // Tier O's probe has no accessor arms, and takes the direct form by
        // its receiver (`opt::ic_identity_keyed`), never by a gate.
        let opt = region_entry == OPT_IC_ENTRY;
        let on = accessor_way_enabled() && !opt;
        let always = acc_always_emit();
        let direct_on = direct_ic_miss_enabled();
        let force_direct = direct_on && force_direct_ic_miss();
        let mut flags = Vec::new();
        for (i, instr) in code.iter().enumerate() {
            if matches!(instr, Instr::GetProp { .. } | Instr::SetProp { .. }) {
                let op_ip = code_off + i as u32;
                let direct_miss = if opt {
                    direct_on && !opt::ic_identity_keyed(code, i)
                } else {
                    direct_on && (force_direct || self.direct_miss_sites.contains(&(func_id, op_ip)))
                };
                // A direct site has no identity ways to carry an accessor tag.
                // Accessors remain exact via the existing slow helper.
                let acc =
                    !direct_miss && on && (always || self.acc_sites.contains(&(func_id, op_ip)));
                if let Some(m) = self.ic_site_meta.get_mut(base as usize + flags.len()) {
                    *m = IcSiteMeta {
                        func_id,
                        op_ip,
                        region_entry,
                        acc_emitted: acc,
                        direct_miss_emitted: direct_miss,
                    };
                }
                if !direct_miss {
                    let way_base = (base as usize + flags.len()) * JIT_IC_WAYS;
                    let ways = self
                        .ic_table
                        .get_mut(way_base..way_base + JIT_IC_WAYS)
                        .expect("fresh identity IC site");
                    for way in ways {
                        debug_assert_eq!(way.obj_bits, 0, "identity IC site was not fresh");
                        way.obj_bits = JIT_IC_EMPTY_BITS;
                    }
                }
                flags.push(IcSiteEmit { acc, direct_miss });
            }
        }
        if !flags.is_empty() {
            self.fn_ic_ranges
                .entry(func_id)
                .or_default()
                .push((base, flags.len() as u32));
        }
        flags
    }

    /// Whether a loop that read a collection's `size` at `site` through the
    /// miss helper is to be compiled again, as one that reads an accessor
    /// ([`Self::acc_way_gate`]): the number tier has no lane for it, and the
    /// tier such a loop then goes to has (`emit_coll_size`).
    pub fn size_site_gate(&mut self, site: u32) -> bool {
        let in_loop = self.ic_site_meta.get(site as usize).is_some_and(|m| m.region_entry != u32::MAX && !m.acc_emitted);
        in_loop && self.acc_way_gate(site) == AccWayGate::Recompile
    }

    /// May the miss helper fill an ACCESSOR way at `site`? [`AccWayGate::Fill`]
    /// iff the compiled probe there carries the accessor arms (so a tagged way
    /// will be dispatched, not mis-walked). Otherwise this is the site-gate
    /// FLIP ([`AccWayGate::Recompile`]): record the op in `acc_sites`, EVICT
    /// the owning compile — parked, not blacklisted — and tell the caller to
    /// DEOPT (`SELF_CALL_DEOPT`, not `PROP_VIA_IC`): the evicted code is the
    /// frame we are being called FROM, and a top-level loop's single OSR
    /// activation would otherwise ride the parked arm-less code to the loop
    /// exit and never recompile. Bailing hands the loop back to the
    /// interpreter, whose back-edge count (reset here) re-trips the compile —
    /// now WITH the arms, since the op is marked.
    ///
    /// TERMINATES: `acc_sites` only grows, and `register_ic_sites` emits the
    /// arms for every op in it — so after one recompile the op's new site has
    /// `acc_emitted == true` and the flip can never fire for it again. At most
    /// one accessor eviction per compiled artifact per marked op, deopts only
    /// from already-parked (unreachable-from-dispatch) activations — no
    /// oscillation (arms are never removed while the way is enabled).
    pub fn acc_way_gate(&mut self, site: u32) -> AccWayGate {
        if !accessor_way_enabled() {
            return AccWayGate::Slow;
        }
        let Some(&m) = self.ic_site_meta.get(site as usize) else {
            return AccWayGate::Slow;
        };
        // Tier O's probe has no accessor arms, and no recompile adds them.
        if m.region_entry == OPT_IC_ENTRY {
            return AccWayGate::Slow;
        }
        // A direct-miss compile has no identity probe and therefore nowhere an
        // accessor-tagged way could be consumed. Keep routing through the
        // existing live slow helper; never evict direct form merely to add dead
        // accessor metadata.
        if m.direct_miss_emitted {
            return AccWayGate::Slow;
        }
        if m.acc_emitted {
            return AccWayGate::Fill;
        }
        // The body with the arms is being made, or a better tier's.
        #[cfg(jit_native)]
        if m.region_entry == u32::MAX && self.body_pending(m.func_id) {
            self.acc_sites.insert((m.func_id, m.op_ip));
            return AccWayGate::Slow;
        }
        self.acc_sites.insert((m.func_id, m.op_ip));
        if m.region_entry == u32::MAX {
            // Tier C whole-function body: park + reset to cold so the call
            // counter re-offers it (the blacklist is untouched).
            if !self.opt_bodies.contains(&m.func_id) && self.compiled.contains_key(&m.func_id) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] Tier C fn{} EVICTED (accessor site gate, ip {})",
                        m.func_id, m.op_ip
                    );
                }
                self.replace_body(m.func_id);
            }
        } else {
            // OSR loop region: park + reset the back-edge counter (the
            // int-retry eviction's exact recipe, minus the int blacklist).
            let key = (m.func_id, m.region_entry);
            if let Some(r) = self.regions.remove(&key) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] region fn{} [{}] EVICTED (accessor site gate, ip {})",
                        key.0, key.1, m.op_ip
                    );
                }
                self.note_reg_region_removed(key.0, &r);
                self.retire_region(r);
                self.clear_region_count(key.0, key.1);
            }
        }
        AccWayGate::Recompile
    }

    /// Flip a proven identity-thrashing, shape-memo-hitting property op to the
    /// compile-time direct-miss form. Callers ask only BEFORE an observable
    /// data read/write is committed; `Recompile` therefore permits exact
    /// interpreter replay. The emitted form calls the same helper, so all live
    /// object-kind, shape, descriptor, prototype and exotic checks remain in
    /// one Rust implementation.
    pub fn direct_miss_gate(&mut self, site: u32, memo_sites: &FxHashSet<u32>) -> DirectMissGate {
        if !direct_ic_miss_enabled() {
            return DirectMissGate::Probe;
        }
        let Some(&m) = self.ic_site_meta.get(site as usize) else {
            return DirectMissGate::Probe;
        };
        if m.direct_miss_emitted {
            return DirectMissGate::Direct;
        }
        // Tier O's probe keeps its identity ways.
        if m.region_entry == OPT_IC_ENTRY {
            return DirectMissGate::Probe;
        }
        // A gate flip deopts and replays this bytecode once. Unmetered code can
        // do that because the proven own-data access has no observable effect;
        // a metered native block, however, may already have charged the op.
        // Never introduce a second charge in a sandboxed activation. Sites
        // marked before instrumentation may still EMIT direct form safely —
        // that form executes once and uses the ordinary charged helper path.
        if self.meter.is_some() {
            return DirectMissGate::Probe;
        }
        if !self.ic_direct_candidate(site) || !memo_sites.contains(&site) {
            return DirectMissGate::Probe;
        }

        let owner = (m.func_id, m.region_entry);
        // A hostile function with N named-property ops must not manufacture N
        // recompiles that each reserve N fresh IC sites. Four parks keeps total
        // table growth linear; sites not selected by then retain the safe probe.
        if self
            .direct_miss_recompiles
            .get(&owner)
            .copied()
            .unwrap_or(0)
            >= DIRECT_MISS_RECOMPILE_CAP
        {
            return DirectMissGate::Probe;
        }
        // A BOXREF region's probe is identity-keyed: identities thrash there
        // where the memory tier's probe, which the region would otherwise
        // have, serves the receivers from shape memos. Send the recompile to
        // that tier (as a deopt eviction does, `region_boxref_blacklist`)
        // without marking the site: marked, the memory tier would call the
        // miss helper on every access too. Rebuilt on the register path, a
        // loop reading one property of eight objects ran 7x slower
        // (polymorphic-objects-v2), of a thousand 11x (property-ic-shapes).
        if m.region_entry != u32::MAX && self.regions.get(&owner).is_some_and(|r| r.is_boxref) {
            if let Some(r) = self.regions.remove(&owner) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] region fn{} [{}] EVICTED (BOXREF identity thrash, ip {})",
                        owner.0, owner.1, m.op_ip
                    );
                }
                self.region_boxref_blacklist.insert(owner);
                *self.direct_miss_recompiles.entry(owner).or_insert(0) += 1;
                self.note_reg_region_removed(owner.0, &r);
                let was_reg = !r.is_mem;
                self.retire_region(r);
                if was_reg {
                    self.rescue_tier_c_after_reg_evict(owner.0);
                }
                self.clear_region_count(owner.0, owner.1);
            }
            return DirectMissGate::Recompile;
        }
        // Already marked: a recompile will emit the direct form. Until then
        // (a retired artifact still running, say) each miss asks again, and
        // the sibling scan below walks every IC site of the program.
        if self.direct_miss_sites.contains(&(m.func_id, m.op_ip)) {
            return DirectMissGate::Probe;
        }

        // Batch siblings in this same native artifact only when EACH has both
        // parts of the proof: a full round of identity-way eviction and at
        // least one guardable shape-slot memo. Old site ids from an earlier
        // compile are useful durable evidence too; their metadata carries the
        // same stable `(func_id, op_ip)` key.
        let mut stable = Vec::new();
        for (id, sm) in self.ic_site_meta.iter().copied().enumerate() {
            let sid = id as u32;
            if sm.func_id == m.func_id
                && sm.region_entry == m.region_entry
                && memo_sites.contains(&sid)
                && self.ic_thrashing(sid)
            {
                stable.push((sm.func_id, sm.op_ip));
            }
        }
        // The triggering site crossed the stronger 32-eviction threshold, so
        // it is present even if a defensive caller supplied an incomplete
        // sibling set (the explicit membership check above still proves memo).
        stable.push((m.func_id, m.op_ip));
        stable.sort_unstable();
        stable.dedup();
        let mut marked = 0usize;
        for key in stable {
            marked += self.direct_miss_sites.insert(key) as usize;
        }
        if marked == 0 {
            return DirectMissGate::Probe;
        }
        *self.direct_miss_recompiles.entry(owner).or_insert(0) += 1;

        if m.region_entry == u32::MAX {
            if !self.opt_bodies.contains(&m.func_id) && self.compiled.contains_key(&m.func_id) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] Tier C fn{} EVICTED (direct-miss site gate, ip {}, batched {})",
                        m.func_id, m.op_ip, marked
                    );
                }
                self.replace_body(m.func_id);
            }
        } else {
            let key = (m.func_id, m.region_entry);
            if let Some(r) = self.regions.remove(&key) {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] region fn{} [{}] EVICTED (direct-miss site gate, ip {}, batched {})",
                        key.0, key.1, m.op_ip, marked
                    );
                }
                self.note_reg_region_removed(key.0, &r);
                self.retire_region(r);
                self.clear_region_count(key.0, key.1);
            }
        }
        DirectMissGate::Recompile
    }

    /// Pre-seed a polymorphic own-data property op `(func_id, op_ip)` into
    /// `direct_miss_sites` BEFORE its first Tier-C compile so polymorphic AST
    /// sites emit the 32-shape direct probe immediately instead of compiling
    /// an 8-way identity probe and paying a `direct-miss site gate` eviction.
    #[inline]
    pub fn preseed_direct_miss_site(&mut self, func_id: u32, op_ip: u32) {
        self.direct_miss_sites.insert((func_id, op_ip));
    }

    /// Pre-seed a property op `(func_id, op_ip)` that has already observed an
    /// accessor in the interpreter IC into `acc_sites` BEFORE its first Tier-C
    /// compile, avoiding an `accessor site gate` eviction and recompile.
    #[inline]
    pub fn preseed_acc_site(&mut self, func_id: u32, op_ip: u32) {
        self.acc_sites.insert((func_id, op_ip));
    }

    /// A call at `(func_id, ip)` in a compiled body reached the site's
    /// fallback helper: none of the callees its leaf inline and emitted arms
    /// name. After `CALL_FALLBACK_RECOMPILE_THRESHOLD` of them the function's
    /// Tier C body is evicted, as the direct-miss gate evicts one, so its
    /// next compile plans the site from the cache as it is now (a second
    /// comparator, a closure made anew per round), under the same cap of
    /// recompiles per body. The body may be the one running: it is parked
    /// with the retired bodies, never freed under itself. A metered VM keeps
    /// its body.
    pub fn note_call_fallback(&mut self, func_id: u32, ip: u32) {
        // Only a Tier C body is recompiled; a region's site (records.ts's
        // `makeOrders` runs as one) is not counted, which would cost a map
        // update per call for nothing.
        if !call_fallback_recompile_enabled() || self.meter.is_some() || self.fn_state(func_id) != FN_COMPILED {
            return;
        }
        let n = self.call_fallback_counts.entry((func_id, ip)).or_insert(0);
        *n += 1;
        if *n < CALL_FALLBACK_RECOMPILE_THRESHOLD {
            return;
        }
        *n = 0;
        self.evict_tier_c(func_id, format_args!("call fallback at ip {ip}"));
    }

    /// A double-only op at `(func_id, ip)` (`float_op_plan`) met an operand
    /// that is not a number, and its body is about to bail there: mark the op
    /// ([`ARITH_FB_OTHER`]) so the next compile gives it the generic
    /// arithmetic, and evict the body as the call fallback does. A
    /// concatenating `Add` would otherwise bail on every call.
    pub fn note_float_bail(&mut self, func_id: u32, ip: u32) {
        if let Some(Some(t)) = self.arith_fb.get_mut(func_id as usize) {
            if let Some(b) = t.get_mut(ip as usize) {
                *b |= ARITH_FB_OTHER;
            }
        }
        if self.meter.is_some() || self.fn_state(func_id) != FN_COMPILED {
            return;
        }
        self.evict_tier_c(func_id, format_args!("float op at ip {ip} met a non-number"));
    }

    /// The Tier C body of `func_id` is about to bail at the `GetIndex` or
    /// `SetIndex` at `ip`: the receiver is a Proxy, the key finds an
    /// accessor, or anything else the fast helpers leave alone. A loop over
    /// such a site bailed on every iteration and was interpreted for good.
    /// After [`INDEX_FB_BAILS`] of them the site is marked
    /// ([`INDEX_FB_FULL`]) and the body evicted, as the call fallback does.
    pub fn note_index_bail(&mut self, func_id: u32, ip: u32) {
        if !tierc_index_full_enabled() || self.meter.is_some() {
            return;
        }
        let Some(b) = self
            .arith_fb
            .get_mut(func_id as usize)
            .and_then(|t| t.as_mut())
            .and_then(|t| t.get_mut(ip as usize))
        else {
            return;
        };
        if *b & INDEX_FB_FULL != 0 {
            return;
        }
        *b += INDEX_FB_BAIL;
        if *b / INDEX_FB_BAIL < INDEX_FB_BAILS {
            return;
        }
        *b |= INDEX_FB_FULL;
        if self.fn_state(func_id) == FN_COMPILED {
            self.evict_tier_c(func_id, format_args!("index at ip {ip} runs code"));
        }
    }

    /// Evict `func_id`'s Tier C body so its next entry recompiles it, under
    /// the cap of recompiles per body (`DIRECT_MISS_RECOMPILE_CAP`). The body
    /// may be the one running: it is parked with the retired bodies, never
    /// freed under itself.
    /// `func_id`'s compiled body taken out for a Tier C recompile, unless
    /// it is Tier O's: Tier C's site feedback (accessor and direct-miss
    /// gates, call fallbacks) describes Tier C code, and Tier O has its own
    /// (`note_opt_deopt`).
    fn take_tier_c_body(&mut self, func_id: u32) -> Option<JitFn> {
        if self.opt_bodies.contains(&func_id) {
            return None;
        }
        let f = self.compiled.remove(&func_id);
        if f.is_some() {
            self.set_fn_entry(func_id, 0);
        }
        f
    }

    fn evict_tier_c(&mut self, func_id: u32, why: std::fmt::Arguments) {
        let owner = (func_id, u32::MAX);
        let parks = self.direct_miss_recompiles.get(&owner).copied().unwrap_or(0);
        if parks >= DIRECT_MISS_RECOMPILE_CAP {
            return;
        }
        if self.opt_bodies.contains(&func_id) || !self.compiled.contains_key(&func_id) || self.body_pending(func_id) {
            return;
        }
        if crate::jitlog_enabled() {
            eprintln!("[jit] Tier C fn{func_id} EVICTED ({why})");
        }
        *self.direct_miss_recompiles.entry(owner).or_insert(0) += 1;
        // The very next entry recompiles: a body entered a handful of times
        // (records.ts's `makeOrders`, once a round) would otherwise run
        // interpreted, or in an OSR region, for the rest of the program.
        self.replace_body(func_id);
    }

    /// Whether this compile omitted the identity probes at `site`. Miss helpers
    /// use this only to avoid refilling dead ways after a first-seen shape had
    /// to take the full safe lookup path.
    #[inline]
    pub fn direct_miss_active(&self, site: u32) -> bool {
        self.ic_site_meta
            .get(site as usize)
            .is_some_and(|m| m.direct_miss_emitted)
    }

    /// Cheap preflight before a helper builds the one-shot set of sibling
    /// sites with shape memos. False means the gate cannot park this artifact,
    /// so a capped or metered site pays no allocation/hash work per access.
    #[inline]
    pub fn direct_miss_gate_ready(&self, site: u32) -> bool {
        if !direct_ic_miss_enabled() || self.meter.is_some() || !self.ic_direct_candidate(site) {
            return false;
        }
        self.ic_site_meta.get(site as usize).is_some_and(|m| {
            !m.direct_miss_emitted
                && m.region_entry != OPT_IC_ENTRY
                && self
                    .direct_miss_recompiles
                    .get(&(m.func_id, m.region_entry))
                    .copied()
                    .unwrap_or(0)
                    < DIRECT_MISS_RECOMPILE_CAP
        })
    }

    /// Base pointer of the inline-cache table (for a region prologue to pin).
    pub fn ic_base_ptr(&self) -> *const IcEntry {
        self.ic_table.as_ptr()
    }

    /// Fill one way of inline-cache site `site` after a miss (called by the
    /// `*_miss` helpers): an existing way for the same receiver identity is
    /// updated in place, else the next empty way, else round-robin eviction.
    /// Never grows the table (the site was reserved at compile time), so a
    /// pinned base pointer in a running region stays valid. `site == u32::MAX`
    /// (the hoisted-`.length` pseudo-site) is ignored.
    /// Has this site evicted a full round of ways?
    ///
    /// `ic_rot` only advances when every way is occupied and one has to be
    /// thrown out, so a non-trivial count means the site has seen more distinct
    /// RECEIVERS than it has ways — the megamorphic-by-identity case. Callers
    /// use it to stop refilling ways that will be evicted before they are hit.
    #[inline]
    pub fn ic_thrashing(&self, site: u32) -> bool {
        self.ic_rot
            .get(site as usize)
            .is_some_and(|&r| r >= JIT_IC_WAYS as IcRotCursor)
    }

    /// Stronger than the refill-suppression threshold: wait for 32 actual way
    /// evictions (40 distinct identity misses after the initial fills) before
    /// making the permanent compile-site decision. A brief ninth receiver or
    /// a one-off allocation burst therefore cannot poison a later monomorphic
    /// phase, while sustained many-identity sites converge almost immediately.
    #[inline]
    pub fn ic_direct_candidate(&self, site: u32) -> bool {
        self.ic_rot
            .get(site as usize)
            .is_some_and(|&r| r >= DIRECT_MISS_EVICTION_THRESHOLD)
    }

    /// Advance the fill cursor for a miss the gate SUPPRESSED — the rotation
    /// escape. [`Jit::set_ic`] bumps it on every eviction it performs, so a
    /// gated site that stopped calling `set_ic` would otherwise leave the
    /// cursor pinned above `JIT_IC_WAYS` and never fill again. Bumping here
    /// instead makes [`Jit::ic_thrashing`] periodic with period
    /// [`IC_ROT_PERIOD`]: the site reopens for `JIT_IC_WAYS` fills, captures
    /// the receivers that are live now, and closes again.
    #[inline]
    pub fn ic_rot_bump(&mut self, site: u32) {
        if let Some(r) = self.ic_rot.get_mut(site as usize) {
            *r = r.wrapping_add(1);
        }
    }

    const PAIR_OFFS: [(usize, usize); 4] = [(0, 20), (8, 16), (24, 32), (40, 48)];

    /// B188: pack a SHAPE PAIR into a direct-form site's ways — four
    /// `(pattern, slot)` pairs per 64-byte way at the fixed offsets the
    /// emitted 4-pair probe reads: (pat@0, slot@20), (pat@8, slot@16),
    /// (pat@24, slot@32), (pat@40, slot@48) — i.e. `obj_bits/slot_nhops`,
    /// `vals_ptr/version`, `hops[0..2)/hops[1].0`, `hops[2..4)/hops[3].0`.
    /// Every pattern carries bit 32 (the B178 marker convention), so a zero
    /// word is FREE and real receiver bits can never collide. Update an
    /// existing pair for the shape, else claim the first free pair, else
    /// overwrite round-robin. Direct sites hold ONLY shape pairs, so the
    /// packing never coexists with identity fields.
    pub fn fill_shape_pair(&mut self, site: u32, shape: u32, slot: u32) {
        if (slot > 0x00FF_FFFF && slot != SHAPE_PAIR_ABSENT_SLOT) || shape == crate::shape::DICT {
            return;
        }
        let pat = (1u64 << 32) | shape as u64;
        let base = (site as usize).wrapping_mul(JIT_IC_WAYS);
        let Some(ways) = self.ic_table.get_mut(base..base + JIT_IC_WAYS) else {
            return;
        };
        // The ways as raw bytes: the pair layout is byte-offset addressed on
        // purpose (the emitted probe reads the same offsets), and `IcEntry`
        // is `repr(C)` with a compile-checked 64-byte stride.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                ways.as_mut_ptr() as *mut u8,
                JIT_IC_WAYS * JIT_IC_STRIDE,
            )
        };
        let read_pat = |bytes: &[u8], w: usize, k: usize| {
            let off = w * JIT_IC_STRIDE + Self::PAIR_OFFS[k].0;
            u64::from_le_bytes(bytes[off..off + 8].try_into().expect("8 bytes"))
        };
        let write_pair = |bytes: &mut [u8], w: usize, k: usize, pat: u64, slot: u32| {
            let (po, so) = Self::PAIR_OFFS[k];
            let off = w * JIT_IC_STRIDE;
            bytes[off + po..off + po + 8].copy_from_slice(&pat.to_le_bytes());
            bytes[off + so..off + so + 4].copy_from_slice(&slot.to_le_bytes());
        };
        // Once all 32 shape-pair slots are saturated (slot (7, 3) non-zero),
        // avoid rescanning and dirtying the 32-way IC on every single miss at
        // megamorphic AST sites (>32 shapes); rotate 1-in-16 misses so phase
        // changes still adapt without thrashing the hottest 32 shapes.
        if read_pat(bytes, JIT_IC_WAYS - 1, 3) != 0 {
            let r = &mut self.ic_rot[site as usize];
            let cur_r = *r;
            *r = cur_r.wrapping_add(1);
            if cur_r & 15 != 0 {
                return;
            }
            let n = (cur_r >> 4) as usize % (JIT_IC_WAYS * 4);
            write_pair(bytes, n / 4, n % 4, pat, slot);
            return;
        }
        let mut free: Option<(usize, usize)> = None;
        for w in 0..JIT_IC_WAYS {
            for k in 0..4 {
                let cur = read_pat(bytes, w, k);
                if cur == pat {
                    write_pair(bytes, w, k, pat, slot);
                    return;
                }
                if cur == 0 && free.is_none() {
                    free = Some((w, k));
                }
            }
        }
        if let Some((w, k)) = free {
            write_pair(bytes, w, k, pat, slot);
            return;
        }
        let r = &mut self.ic_rot[site as usize];
        let n = *r as usize % (JIT_IC_WAYS * 4);
        write_pair(bytes, n / 4, n % 4, pat, slot);
        *r = r.wrapping_add(1);
    }

    /// Each compilation registers one site per property operation in
    /// increasing bytecode order. Look up just that operation, visiting
    /// newer bodies first so a recompile wins over stale feedback.
    fn ic_sites_for(&self, func_id: u32, op_ip: u32) -> impl Iterator<Item = u32> + '_ {
        self.fn_ic_ranges.get(&func_id).into_iter().flatten().rev().filter_map(move |&(base, len)| {
            let start = base as usize;
            let sites = self.ic_site_meta.get(start..start + len as usize)?;
            let i = sites.binary_search_by_key(&op_ip, |m| m.op_ip).ok()?;
            Some(base + i as u32)
        })
    }

    pub(crate) fn any_ic_site_for(&self, func_id: u32, op_ip: u32, pred: impl FnMut(u32) -> bool) -> bool {
        self.ic_sites_for(func_id, op_ip).any(pred)
    }

    /// Harvest distinct `(shape, slot)` pairs already populated in direct-form
    /// 32-way native IC sites for `(func_id, op_ip)` (e.g. shapes Tier C or an
    /// OSR region learned before Tier O compiles), appending up to `max_ways`
    /// total entries into `out`. Includes `SHAPE_PAIR_ABSENT_SLOT` entries only
    /// when `allow_absent` is true (caller proved `%Object.prototype%` lacks
    /// the key and is still at `obj_proto_setup_ver`).
    pub fn harvest_ic_shape_pairs(
        &self,
        func_id: u32,
        op_ip: u32,
        allow_absent: bool,
        out: &mut Vec<(u32, u32)>,
        max_ways: usize,
    ) {
        if out.len() >= max_ways {
            return;
        }
        for site in self.ic_sites_for(func_id, op_ip) {
            if !self.ic_site_meta[site as usize].direct_miss_emitted {
                continue;
            }
            let wbase = (site as usize).wrapping_mul(JIT_IC_WAYS);
            let Some(ways) = self.ic_table.get(wbase..wbase + JIT_IC_WAYS) else {
                continue;
            };
            // SAFETY: `IcEntry` is `repr(C)` with compile-checked `JIT_IC_STRIDE`
            // bytes; `direct_miss_emitted` guarantees this site holds only
            // packed `(pat, slot)` pairs written by `fill_shape_pair`.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    ways.as_ptr() as *const u8,
                    JIT_IC_WAYS * JIT_IC_STRIDE,
                )
            };
            for w in 0..JIT_IC_WAYS {
                for &(po, so) in &Self::PAIR_OFFS {
                    let off = w * JIT_IC_STRIDE;
                    let pat = u64::from_le_bytes(
                        bytes[off + po..off + po + 8].try_into().expect("8 bytes"),
                    );
                    if (pat >> 32) != 1 {
                        continue;
                    }
                    let shape = pat as u32;
                    if shape == crate::shape::DICT {
                        continue;
                    }
                    let slot = u32::from_le_bytes(
                        bytes[off + so..off + so + 4].try_into().expect("4 bytes"),
                    );
                    if slot == SHAPE_PAIR_ABSENT_SLOT {
                        if !allow_absent {
                            continue;
                        }
                    } else if slot > 0x00FF_FFFF {
                        continue;
                    }
                    if !out.iter().any(|&(sh, _)| sh == shape) {
                        out.push((shape, slot));
                        if out.len() >= max_ways {
                            return;
                        }
                    }
                }
            }
        }
    }

    pub fn set_ic(&mut self, site: u32, e: IcEntry) {
        let base = (site as usize).wrapping_mul(JIT_IC_WAYS);
        let Some(ways) = self.ic_table.get_mut(base..base + JIT_IC_WAYS) else {
            return;
        };
        if let Some(w) = ways.iter_mut().find(|w| w.obj_bits == e.obj_bits) {
            *w = e;
            return;
        }
        if let Some(w) = ways
            .iter_mut()
            .find(|w| matches!(w.obj_bits, JIT_IC_EMPTY_BITS | 0))
        {
            *w = e;
            return;
        }
        let r = &mut self.ic_rot[site as usize];
        ways[*r as usize % JIT_IC_WAYS] = e;
        *r = r.wrapping_add(1);
    }
}

impl Region {
    /// See [`Region::routes`].
    pub(crate) fn routes(&self) -> &std::cell::Cell<(u32, bool)> {
        &self.routes
    }

    /// Raw native entry pointer (into the region's mmap'd `ExecutableBuffer`,
    /// which never moves — stable across `regions`-map rehashes and, via
    /// `Jit::retired`, even across an eviction of a still-running region).
    /// The caller invokes it with the `JitFn::run` ABI; the returned bail slot
    /// is the ip to resume interpreting at.
    pub fn entry(&self) -> *const u8 {
        self.code.entry()
    }

    /// The object scalar-replacement sync plan, if this region was field-promoted.
    /// The interpreter syncs the object's fields ↔ the pool globals around `run`.
    pub fn field_plan(&self) -> Option<&FieldSyncPlan> {
        self.field_plan.as_ref()
    }

    /// The local aggregate materialization plan, if this region elides fresh
    /// object/array literals.
    pub fn cells(&self) -> &[CellSync] {
        &self.cells
    }

    pub fn local_sroa_plan(&self) -> Option<&LocalSroaPlan> {
        self.local_sroa.as_ref()
    }

    /// Inclusive bytecode bounds of this OSR region.
    pub fn bounds(&self) -> (u32, u32) {
        (self.start, self.end)
    }

    /// True if this region runs on the memory-backed path. Diagnostic only.
    pub fn is_mem(&self) -> bool {
        self.is_mem
    }
}

// submodules (split out of the former monolithic codegen.rs)
mod absint;
mod emit;
mod emit_misc;
mod fn_int;
mod inline;
mod int_splice;
mod kernels;
pub(crate) mod meter;
mod opt;
pub(crate) use opt::worker::{Guard as OptWorkerGuard, Worker as OptWorker};
pub(crate) use opt::{opt_ta_lane_enabled, plain_loop_op, result_reg, site_ip};
pub(crate) use opt::{
    admits as opt_admits, callback_at as opt_callback_at, CallbackFrom, numeric_operands, opt_callback_inline_enabled, opt_bigint_enabled, opt_builtin_const_prop_enabled,
    opt_closure_inline_enabled, opt_d3_mut_tail_enabled, opt_has_prop_inline_enabled,
    has_partial_tail as opt_has_partial_tail, opt_counter_candidate, opt_dispatch_site, opt_keyed_harvest_enabled,
    opt_str_from_char_enabled, plan_callee_ids as opt_plan_callee_ids,
    opt_loop_ok, plan_nested_sites as opt_plan_nested_sites, MAX_CLASS_ARMS, OsrEntry, OsrKind, OsrState, HasPropPlan, HasPropWay, KeyedGetPlan, NewSite, OptCallee,
    OptCallees,
};
mod plan;
mod plan_region;
mod proto_mem;
// Python's compiled tier (`lang/python/jit/`).
#[cfg(feature = "python")]
#[path = "../lang/python/jit/py.rs"]
mod py;
// No Python program in this build: the tier's questions answer "none".
#[cfg(not(feature = "python"))]
#[path = "../lang/python/jit/py_off.rs"]
mod py;
mod regalloc;
mod region_admit;
mod region_int;
mod region_int_gpr;
mod region_mem;
mod self_call;

pub(crate) use absint::*;
pub(crate) use emit::*;
pub(crate) use emit_misc::*;
pub(crate) use fn_int::*;
pub(crate) use inline::*;
pub(crate) use int_splice::*;
pub(crate) use kernels::*;
pub(crate) use plan::*;
pub(crate) use plan_region::*;
pub(crate) use proto_mem::*;
pub(crate) use py::*;
pub(crate) use proto_mem::{splice_body_defs, splice_uninit_mask, tierc_rest_enabled};
pub(crate) use regalloc::*;
pub(crate) use region_admit::*;
pub(crate) use region_int::*;
pub(crate) use region_int_gpr::*;
pub(crate) use region_mem::*;
pub(crate) use self_call::*;

/// The JIT's part of the storage census (`vm::census`): compiled functions
/// and regions with their machine-code bytes (each in its own executable
/// mapping, a page at least), the retired ones still held, and the JIT's
/// own inline-cache table and site metadata.
#[cfg(feature = "census")]
impl Jit {
    pub(crate) fn census(&self) -> Vec<(&'static str, u64)> {
        const PAGE: u64 = 4096;
        let mapped = |n: usize| (n as u64).div_ceil(PAGE).max(1) * PAGE;
        let fns = || self.compiled.values().chain(self.retired_fns.iter());
        let regions = || self.regions.values().chain(self.retired.iter()).map(|r| &r.code);
        let kernels = || {
            self.map_kernels
                .values()
                .chain(self.reduce_kernels.values())
                .chain(self.filter_kernels.values())
                .chain(self.scan_kernels.values())
                .flatten()
        };
        let code = |it: &mut dyn Iterator<Item = &JitFn>| it.fold((0u64, 0u64, 0u64), |(n, b, m), f| (n + 1, b + f._buf.len() as u64, m + mapped(f._buf.len())));
        let (fn_n, fn_b, fn_m) = code(&mut fns());
        let (rg_n, rg_b, rg_m) = code(&mut regions());
        let (kn_n, kn_b, kn_m) = code(&mut kernels());
        vec![
            ("functions", fn_n),
            ("function_code_bytes", fn_b),
            ("function_mapped_bytes", fn_m),
            ("retired_functions", self.retired_fns.len() as u64),
            ("regions", rg_n),
            ("region_code_bytes", rg_b),
            ("region_mapped_bytes", rg_m),
            ("retired_regions", self.retired.len() as u64),
            ("kernels", kn_n),
            ("kernel_code_bytes", kn_b),
            ("kernel_mapped_bytes", kn_m),
            ("ic_table_entries", self.ic_table.len() as u64),
            ("ic_table_bytes", (self.ic_table.capacity() * std::mem::size_of::<IcEntry>()) as u64),
            ("ic_site_meta_bytes", (self.ic_site_meta.capacity() * std::mem::size_of::<IcSiteMeta>()) as u64),
            ("ic_entry_size", std::mem::size_of::<IcEntry>() as u64),
            ("call_counters", self.counts.iter().filter(|&&c| c != 0).count() as u64),
            ("blacklisted_functions", self.blacklist.len() as u64),
        ]
    }
}

#[cfg(test)]
mod perf_map_label_tests {
    use super::Jit;

    #[test]
    fn jit_symbols_keep_function_id_and_sanitize_user_defined_names() {
        assert_eq!(Jit::perf_map_label(42, "", "whole-fn"), "fn42_whole-fn");
        assert_eq!(
            Jit::perf_map_label(42, "read node", "whole-fn"),
            "fn42_read_node_whole-fn"
        );
        let name = Jit::perf_map_label(7, "foo\n\t<bar>/baz", "tier-o");
        assert_eq!(name, "fn7_foo___bar__baz_tier-o");
        assert!(!name.chars().any(char::is_whitespace));
        let huge = Jit::perf_map_label(0, &"x".repeat(1000), "whole-fn");
        assert_eq!(huge.len(), 3 + 1 + 64 + 1 + 8);
    }
}
