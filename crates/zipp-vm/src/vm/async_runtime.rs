#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

/// How a SYNC generator is being resumed (`gen_resume`). Kept separate from the
/// async `Resume` enum so the async drive paths are entirely unaffected.
enum GenResumeMode {
    /// `gen.next(v)` — deliver `v` at the yield point.
    Next(Value),
    /// `gen.throw(e)` — throw `e` at the yield point (into try/catch/finally).
    Throw(Value),
    /// `gen.return(v)` — return `v`, running any `finally` on the way out.
    Return(Value),
}

/// One step of a sync generator before it becomes an iterator result
/// (`gen_resume_step`): `gen_resume` wraps `Yield`/`Done` in a fresh
/// `{value, done}` and passes `Raw` through; a raw consumer reads them as is.
pub(crate) enum GenStep {
    /// Suspended at a plain `yield` of this value (`done: false`).
    Yield(Value),
    /// Completed with this value (`done: true`).
    Done(Value),
    /// A `yield*` step: the inner iterator's result object, verbatim.
    Raw(Value),
}

/// `ZIPP_ASYNCSTATS=1` -- how many activation re-parks reused the buffer the
/// resume detached, and how many had to grow it. Exists because "the allocation
/// is gone" is not a performance result on its own and this file's standing rule
/// is that a mechanism must be shown to have fired.
///
/// Off, this costs one relaxed atomic load per suspension (against ~400ns of
/// await round-trip), so it is left compiled in rather than behind a feature.
mod asyncstats {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    static REPARKS: AtomicU64 = AtomicU64::new(0);
    static REUSED: AtomicU64 = AtomicU64::new(0);
    static GREW: AtomicU64 = AtomicU64::new(0);
    static VALUES: AtomicU64 = AtomicU64::new(0);
    static INLINE_AWAITS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub(super) fn enabled() -> bool {
        match ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::env_var_os("ZIPP_ASYNCSTATS").is_some() as u8;
                ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    /// `had` is the recycled buffer's capacity BEFORE the copy, `want` the window
    /// length being parked. `had >= want` is the reuse we are buying.
    #[inline]
    pub(super) fn repark(had: usize, want: usize) {
        if !enabled() {
            return;
        }
        REPARKS.fetch_add(1, Ordering::Relaxed);
        if had >= want {
            REUSED.fetch_add(1, Ordering::Relaxed);
        } else {
            GREW.fetch_add(1, Ordering::Relaxed);
        }
        VALUES.fetch_add(want as u64, Ordering::Relaxed);
    }

    static SUB_INLINE: AtomicU64 = AtomicU64::new(0);
    static SUB_SPILLED: AtomicU64 = AtomicU64::new(0);

    /// One promise SUBSCRIPTION. `inline` means it became `Reactions::One` and
    /// allocated nothing; the old two-`Vec` layout allocated TWICE here
    /// regardless. Counted at the two registration sites rather than inside
    /// `Reactions::push` so `heap.rs` stays free of instrumentation.
    #[inline]
    pub(super) fn subscribe(inline: bool) {
        if !enabled() {
            return;
        }
        if inline {
            SUB_INLINE.fetch_add(1, Ordering::Relaxed);
        } else {
            SUB_SPILLED.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn inline_await() {
        if enabled() {
            INLINE_AWAITS.fetch_add(1, Ordering::Relaxed);
        }
    }

    static JOB_WINDOW_CALLS: AtomicU64 = AtomicU64::new(0);

    /// One reaction job run over the shared job window (`run_job_windowed`).
    #[cfg_attr(not(jit_native), allow(dead_code))]
    #[inline]
    pub(super) fn job_window_call() {
        if enabled() {
            JOB_WINDOW_CALLS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn dump_job_window_calls() -> u64 {
        JOB_WINDOW_CALLS.load(Ordering::Relaxed)
    }

    static REUSE_ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);

    /// `ZIPP_NO_BUF_REUSE=1` restores `Vec::split_off` at every suspension --
    /// the rollback switch, and the two sides of the one-binary A/B (fat LTO
    /// makes a two-binary comparison a layout confound; see B77).
    #[inline]
    pub(super) fn reuse_enabled() -> bool {
        match REUSE_ON.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => {
                let v = crate::env_var_os("ZIPP_NO_BUF_REUSE").is_none() as u8;
                REUSE_ON.store(v, Ordering::Relaxed);
                v == 1
            }
        }
    }

    /// `(reparks, reused, grew, values_copied, subs_inline, subs_spilled)`
    pub fn dump() -> (u64, u64, u64, u64, u64, u64) {
        (
            REPARKS.load(Ordering::Relaxed),
            REUSED.load(Ordering::Relaxed),
            GREW.load(Ordering::Relaxed),
            VALUES.load(Ordering::Relaxed),
            SUB_INLINE.load(Ordering::Relaxed),
            SUB_SPILLED.load(Ordering::Relaxed),
        )
    }

    pub fn dump_inline_awaits() -> u64 {
        INLINE_AWAITS.load(Ordering::Relaxed)
    }
}

pub use asyncstats::dump as async_stats;
pub use asyncstats::dump_inline_awaits as async_inline_await_stats;
pub use asyncstats::dump_job_window_calls as async_job_window_stats;

env_off_switch! {
    /// `ZIPP_NO_PRIMITIVE_AWAIT_DIRECT=1`: a suspended `await` of a primitive
    /// allocates the fulfilled promise PromiseResolve makes and subscribes to
    /// it (`to_promise` + `settle_subscribe`), instead of queueing the resume
    /// job that subscription queues.
    fn primitive_await_direct_enabled() = "ZIPP_NO_PRIMITIVE_AWAIT_DIRECT"
}

env_off_switch! {
    /// Collapse the next already-settled await job into the current AsyncResume job
    /// when no older microtask is waiting. A bounded trampoline preserves FIFO job
    /// ordering while avoiding register-window parking and heap-state churn.
    #[inline]
    fn async_settled_trampoline_enabled() = "ZIPP_NO_ASYNC_SETTLED_TRAMPOLINE"
}

env_off_switch! {
    /// `await` of a call that is waiting itself runs the call's next jobs in
    /// place while they are the next in the queue (`await_callee_in_place`).
    #[inline]
    fn await_callee_enabled() = "ZIPP_NO_AWAIT_CALLEE"
}

env_off_switch! {
    /// Record intrinsic Promise.all fulfillments eagerly while retaining
    /// the observable result settlement in the correct FIFO position.
    #[inline]
    fn eager_combinator_enabled() = "ZIPP_NO_EAGER_COMB"
}

env_off_switch! {
    /// Use the intrinsic Promise.all element job instead of allocating an
    /// individual CombinatorResolver callback for each element.
    #[inline]
    fn promise_all_direct_enabled() = "ZIPP_NO_PROMISE_ALL_DIRECT"
}

env_off_switch! {
    /// `ZIPP_NO_PROMISE_RESOLVE_DIRECT=1` restores the historical
    /// allocate-pending-then-settle sequence. The direct form is valid only for a
    /// fresh intrinsic promise wrapping a non-heap primitive: no thenable lookup,
    /// adoption, user code, reaction, or old-to-young edge can exist in that gap.
    #[inline]
    fn promise_resolve_direct_enabled() = "ZIPP_NO_PROMISE_RESOLVE_DIRECT"
}

env_off_switch! {
    /// `ZIPP_NO_PROMISE_CAPABILITY_DIRECT=1` makes NewPromiseCapability(%Promise%)
    /// construct the promise through its executor again (see
    /// `intrinsic_promise_capability`). The two sides of a one-binary A/B.
    #[inline]
    fn promise_capability_direct_enabled() = "ZIPP_NO_PROMISE_CAPABILITY_DIRECT"
}

env_off_switch! {
    /// `ZIPP_NO_COMBINATOR_LEAN=1` restores the per-call work of the intrinsic
    /// combinators that this switch's paths skip when it cannot be observed:
    /// GetIterator's `@@iterator` Get on a plain array, GetPromiseResolve's Get of
    /// `%Promise%.resolve`, and the call of the result capability's own resolve
    /// function when the result settles. The two sides of a one-binary A/B.
    #[inline]
    fn combinator_lean_enabled() = "ZIPP_NO_COMBINATOR_LEAN"
}

env_off_switch! {
    /// `ZIPP_NO_JOB_WINDOW=1` runs every reaction job through `run_current_microtask`
    /// again (see `Vm::run_job_windowed`). The two sides of a one-binary A/B.
    #[cfg(jit_native)]
    #[inline]
    fn job_window_enabled() = "ZIPP_NO_JOB_WINDOW"
}

/// The register window a run of reaction jobs calling one compiled callback
/// shares (`Vm::run_job_windowed`): the callback, its native entry and where
/// the window starts in the register file. The entry is kept as the
/// `Option` `run_cb_elem` takes, always `Some`, and each job passes it by
/// reference: rebuilt per job, the 72-byte entry was copied twice, which the
/// PGO build (its training runs no job window) did with two `rep movsq`, a
/// sixth of a promise chain's drain.
#[derive(Clone, Copy)]
#[cfg_attr(not(jit_native), allow(dead_code))]
struct JobWindow {
    callee: Value,
    native: Option<super::misc_methods::NativeCb>,
    at: usize,
}

/// What one round of unhandled-rejection reports did (`Vm::notify_rejections`).
enum Notified {
    /// Nothing that could queue a job: the checkpoint is over.
    Quiet,
    /// The hook ran: drain what it queued and look again.
    RanScript,
    /// A rejection ended the program.
    Fatal,
}

/// The pristine-%Promise.prototype% proof, resolved to SLOT INDICES. The full
/// proof (`promise_pristine_resolve_slots`) re-found `then`/`constructor`/
/// `@@species` with 2-4 linear `pos()` scans plus 3-4 `heap.get`s on EVERY
/// `.then` / `await` / `Promise.all` element; the slots cannot move without a
/// version bump, so once resolved the warm re-proof is version compares plus
/// direct slot reads.
///
/// Guarded by the heap's index-parallel `versions` array — the same
/// invalidation the JIT inline cache rides: a key add/delete, any
/// `defineProperty`, a whole-object `Heap::replace`, and GC slot reuse all
/// bump the owning object's version. What a version does NOT guard (B110's
/// audit: a plain in-place `vals[i] = v` data write bumps nothing) is never
/// trusted from the cache — the accessor bit and the value identity at each
/// slot are re-read on every call. On any guard mismatch the full proof
/// re-runs and re-resolves the slots: conservative fallback, never a wrong
/// answer.
#[derive(Clone, Copy)]
pub(crate) struct PromisePristineSlots {
    /// `heap.versions[promise_proto]` when the slots were resolved.
    proto_version: u32,
    /// `heap.versions[promise_ctor_intrinsic]` when the slots were resolved.
    ctor_version: u32,
    /// Slots of `then` / `constructor` in %Promise.prototype%'s `ObjMap`.
    then_slot: u32,
    ctor_slot: u32,
    /// An own @@species accessor is required. Its getter was proven
    /// intrinsic at fill time and the getter version pins that identity.
    species_slot: u32,
    getter_version: u32,
    /// The exact value BITS the proof read at `then_slot` / `ctor_slot` /
    /// the @@species slot. The warm re-check compares a slot's
    /// live `Value` against these in one `u64` compare instead of unpacking
    /// `is_heap()`/`heap_index()`; stored rather than rebuilt from the index
    /// so the compare is "unchanged since the proof" regardless of how a heap
    /// `Value`'s payload is encoded.
    then_val: Value,
    ctor_val: Value,
    species_val: Value,
}

env_off_switch! {
    /// `ZIPP_NO_PROMISE_SLOT_CACHE=1` makes `promise_proto_pristine` run the
    /// original full scan on every call, bypassing the slot cache entirely — the
    /// rollback switch and the two sides of a one-binary A/B (`tools/bench.py
    /// --ab-env`, no fat-LTO layout confound). Same idiom as
    /// `ZIPP_NO_PROMISE_PRISTINE` / `ZIPP_NO_ENUM_HOIST`.
    #[inline]
    fn promise_slot_cache_enabled() = "ZIPP_NO_PROMISE_SLOT_CACHE"
}

env_off_switch! {
    /// ZIPP_NO_PRISTINE_LEAN=1 restores the original name, attribute and
    /// heap identity checks instead of comparing the cached value bits.
    #[inline]
    fn pristine_lean_enabled() = "ZIPP_NO_PRISTINE_LEAN"
}

/// What a generator's compiled body did with a step (`Vm::gen_native_step`).
#[cfg(jit_native)]
pub(crate) enum GenNative {
    /// Nothing was done: the interpreter runs the step.
    NotRun,
    /// It is suspended again, with this value.
    Yield(Value),
    /// It is suspended again in a `yield*`, with the inner iterator's own
    /// result object.
    Raw(Value),
    /// It returned this value, and has completed.
    Done(Value),
    /// It left compiled code: its frame is on top, and its `ip` is where the
    /// interpreter goes on, unless a throw is pending there.
    Left,
    /// It threw `pending_throw`, and has completed.
    Threw,
}

/// A generator suspended in a `yield*` while the generator it delegates to is
/// stepped in its stead (`Vm::gen_native_delegate`).
#[cfg(jit_native)]
#[derive(Clone, Copy)]
pub(crate) struct GenDelegating {
    /// The generator (heap index), marked running.
    pub gen: u32,
    /// Its `YieldDelegate`, where it is suspended.
    pub yield_ip: u32,
    /// Its `IterDelegate`, where the step is made.
    pub step_ip: u32,
    /// The frames below it, for a stack trace.
    pub depth: u32,
}

/// The `done_dst` of a generator step `Vm::gen_enter_inline` runs for a
/// `g.next(v)` call: the step's result object goes into the call's
/// destination register (`value_dst`).
pub(crate) const GEN_STEP_OBJECT: u16 = u16::MAX;

/// `ZIPP_NO_GEN_INLINE=1` runs every generator step in a nested loop again
/// (`Vm::gen_enter_inline`). Read once; the two sides of a one-binary A/B.
/// Same idiom as `ZIPP_NO_PROMISE_SLOT_CACHE`.
#[inline]
fn gen_inline_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_GEN_INLINE").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

/// `ZIPP_NO_GEN_FAST_PIPELINE=1`: revert Step 51D generator pipeline fast paths
/// (16-entry `gen_next_memo`, in-place `copy_from_slice` park, `iter_result_shape` unwrap).
#[inline]
pub(crate) fn gen_fast_pipeline_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_GEN_FAST_PIPELINE").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

/// `ZIPP_NO_GEN_DISPATCH_INLINE=1`: disable Step 53A inline `Instr::Yield` in
/// `dispatch_body`, single-match `IterNext` array/generator dispatch, hoisted
/// `interp_fuse_ok`, and single-lookup `gen_enter_inline`.
#[inline]
pub(crate) fn gen_dispatch_inline_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_GEN_DISPATCH_INLINE").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}

/// The most entries a combinator reserves ahead of stepping a dense array
/// (see `promise_combine_rooted`): 4,096 results and flags are 36 KiB.
const COMBINATOR_PRESIZE_MAX: usize = 4096;

impl<'p> Vm<'p> {
    /// Park the live register window `[new_base..]` back onto a suspended
    /// activation, REUSING `buf` -- the buffer this resume detached from that
    /// same activation with `mem::take`.
    ///
    /// The obvious spelling is `self.regs.split_off(new_base)`, and that is what
    /// every suspension point used to do. `split_off` allocates a fresh Vec sized
    /// to the tail and memcpys into it; the detached buffer then went out of scope
    /// and was freed. Since the two are the same size in steady state -- an
    /// activation's window length is fixed by its `reg_count` -- the pair was a
    /// malloc and a free per await for no reason. `clear` + `extend_from_slice`
    /// keeps the capacity and does the identical memcpy.
    ///
    /// The length is taken from the live file rather than from `buf`, because a
    /// `finally` that runs between two suspension points can leave the window at
    /// a different height than the one that was restored.
    #[inline(always)]
    fn repark_window(&mut self, buf: Vec<Value>, new_base: usize) -> Vec<Value> {
        let mut buf = crate::vm::move_vec(buf);
        if !asyncstats::reuse_enabled() {
            return self.regs.split_off(new_base);
        }
        let want = self.regs.len() - new_base;
        asyncstats::repark(buf.capacity(), want);
        crate::vm::park_window(&mut buf, &self.regs[new_base..]);
        self.regs.truncate(new_base);
        crate::vm::settle_vec(buf)
    }

    /// OrdinaryCreateFromConstructor for generator `g` made by `gen_callee`:
    /// the instance's [[Prototype]] is the callee's `prototype` object (a
    /// replaced g.prototype flows through); the HeapObj::Generator fallback
    /// stays %GeneratorProto%. A REALM-BORN generator function with a
    /// NON-OBJECT `prototype` falls back to GetFunctionRealm's
    /// %GeneratorPrototype% image instead (the main realm keeps the dynamic
    /// fallback).
    fn gen_link_proto(&mut self, g: u32, gen_callee: Value) {
        if let Some(p) = self.prototype_of(gen_callee) {
            self.proto_of.insert(g, p);
        } else if !self.realm_global_objs.is_empty() {
            if let Some(rp) = self.realm_proto_fallback(gen_callee, self.gen_proto) {
                self.proto_of.insert(g, Value::heap(rp));
            }
        }
    }

    /// Calling a `function*` does NOT run its body — it allocates a suspended
    /// Generator whose DETACHED register window holds `this` + the bound args
    /// (incl. a rest array). Resumed later by `generator_method`.
    pub(crate) fn alloc_generator(
        &mut self,
        func_id: u32,
        closure: u32,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        let gen_callee = std::mem::replace(&mut self.pending_gen_callee, Value::UNDEFINED);
        let proto = self.func(func_id as usize);
        let reg_count = (proto.reg_count as usize).max(1);
        let param_count = proto.param_count as usize;
        let rest_reg = proto.rest_reg;
        let arguments_reg = proto.arguments_reg;
        // OrdinaryCallBindThis: a SLOPPY (non-arrow) generator/async invoked
        // with a nullish `this` binds the global object; a primitive boxes.
        let this = if !proto.lexical_this
            && !proto.is_strict
            && this.is_nullish()
            && self.global_this != 0
        {
            Value::heap(self.global_this)
        } else if !proto.lexical_this
            && !proto.is_strict
            && !self.is_object_value(this)
            && self.global_this != 0
        {
            self.to_object(this).unwrap_or(this)
        } else {
            this
        };
        let mut regs = self.take_activation_regs(reg_count);
        regs[0] = this;
        let n = args.len().min(param_count);
        regs[1..1 + n].copy_from_slice(&args[..n]);
        if let Some(rr) = rest_reg {
            let extra = self.rest_elements(args, self.func(func_id as usize).rest_from())?;
            regs[rr as usize] = Value::heap(self.heap.alloc(HeapObj::Array(extra)));
        }
        // `arguments` (a generator that references it) — the spec-shaped object,
        // MAPPED for a sloppy callee with simple params (aliases the formal
        // registers; re-linked to the live window on every resume).
        let (is_strict, simple) = {
            let p = self.func(func_id as usize);
            (p.is_strict, p.simple_params)
        };
        let new_base = self.regs.len();
        let mut args_obj = u32::MAX;
        if let Some(areg) = arguments_reg {
            let mapinfo =
                (!is_strict && simple).then(|| (self.frames.len(), new_base, param_count));
            let list = self.copy_arguments(args)?;
            let arr = self.build_arguments_object(list, gen_callee, is_strict, mapinfo);
            regs[areg as usize] = arr;
            if mapinfo.is_some() {
                args_obj = arr.heap_index();
            }
        }
        // A body that starts at its `GenStart` has no prologue: the window
        // built above is the one the marker would park, so it is parked as
        // it is, without the nested run loop that pushed its frame, entered
        // the dispatch loop and popped the frame at its first instruction,
        // on every call of a generator function. Not with a mapped
        // `arguments` object (re-linked to a live window), nor while a
        // recorder counts the marker's step.
        #[cfg(feature = "instrument")]
        let counted = self.instr_rec.is_some();
        #[cfg(not(feature = "instrument"))]
        let counted = false;
        if args_obj == u32::MAX
            && !counted
            && matches!(self.func(func_id as usize).code.first(), Some(Instr::GenStart))
        {
            let g = self.heap.alloc_built(|| {
                HeapObj::Generator(Box::new(crate::heap::GeneratorData {
                    func: func_id,
                    closure,
                    state: GenState::Suspended(0),
                    regs: crate::vm::move_vec(regs),
                    handlers: Vec::new(),
                    callee: gen_callee,
                }))
            });
            self.gen_link_proto(g, gen_callee);
            return Ok(Value::heap(g));
        }
        // FunctionDeclarationInstantiation runs eagerly at CALL time: splice the
        // window onto the live register file and run the parameter prologue
        // (defaults + destructuring) up to the `GenStart` body-entry marker. A
        // destructuring throw or a default's side effect therefore happens at the
        // call, per spec — not at the first `.next()`. The generator is then parked
        // AT the marker; the first `.next()` resumes just past it to run the body.
        if self.regs_would_overflow(new_base + reg_count) {
            return Err(Thrown::from_static(
                "RangeError: Maximum call stack size exceeded",
            ));
        }
        self.regs.extend_from_slice(&regs);
        self.bump_regs_hw(new_base + reg_count);
        let stop = self.frames.len();
        self.frames.push(Frame {
            super_done: false,
            args_obj,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: 0,
            closure,
            handlers: Vec::new(),
            new_target: Value::UNDEFINED,
            callee: gen_callee,
        });
        let outcome = {
            #[cfg(jit_native)]
            if args_obj == u32::MAX
                && self.jit_enabled
                && self.jit_recurse_depth == 0
                && !self.jit.metered()
                && !self.at_call_cap()
                && self.jit.get(func_id).is_some()
                && self.jit_func_eligible(func_id)
            {
                if let Some((_val, bail)) = self.try_run_gen_jit(func_id, 0, new_base) {
                    if (bail & crate::codegen::GEN_YIELD_BIT) != 0 {
                        let genstart_ip = (bail & !crate::codegen::GEN_YIELD_BIT) as usize;
                        let f = self.frames.pop().unwrap();
                        let back = self.repark_window(regs, new_base);
                        let g = self.heap.alloc(HeapObj::Generator(Box::new(
                            crate::heap::GeneratorData {
                                func: func_id,
                                closure,
                                state: GenState::Suspended(genstart_ip),
                                regs: back,
                                handlers: f.handlers,
                                callee: gen_callee,
                            },
                        )));
                        self.gen_link_proto(g, gen_callee);
                        if f.eval_scope != u32::MAX {
                            self.heap.clear_leaf(g);
                            self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, g, f.eval_scope);
                        }
                        return Ok(Value::heap(g));
                    }
                    if bail == crate::codegen::NO_BAIL {
                        if let Some(mut f) = self.frames.pop() {
                            if f.handlers.capacity() != 0 {
                                crate::vm::handler_pool::give(
                                    &mut self.handler_pool,
                                    std::mem::take(&mut f.handlers),
                                );
                            }
                        }
                        self.regs.truncate(new_base);
                        self.give_activation_regs(regs);
                        let g = self.heap.alloc(HeapObj::Generator(Box::new(
                            crate::heap::GeneratorData {
                                func: func_id,
                                closure,
                                state: GenState::Completed,
                                regs: Vec::new(),
                                handlers: Vec::new(),
                                callee: gen_callee,
                            },
                        )));
                        self.gen_link_proto(g, gen_callee);
                        return Ok(Value::heap(g));
                    }
                    self.frames[stop].ip = bail as usize;
                    if let Some(e) = self.pending_throw.take() {
                        if self.unwind_to_handler(e, stop) {
                            self.run_loop(stop)
                        } else {
                            self.pending_throw = Some(e);
                            Err(Thrown(self.throw_message(e)))
                        }
                    } else {
                        self.run_loop(stop)
                    }
                } else {
                    self.run_loop(stop)
                }
            } else {
                self.run_loop(stop)
            }
            #[cfg(not(jit_native))]
            self.run_loop(stop)
        };
        if let Some((_v, genstart_ip)) = self.pending_yield.take() {
            // Suspended at `GenStart`: the post-prologue window is live at the top.
            // Reuse `regs` in-place via `repark_window` instead of `split_off`
            // (avoids a second Vec malloc + free on every generator creation).
            let back = self.repark_window(regs, new_base);
            let handlers = std::mem::take(&mut self.pending_yield_handlers);
            let esc = std::mem::replace(&mut self.pending_yield_eval_scope, u32::MAX);
            let g = self.heap.alloc(HeapObj::Generator(Box::new(crate::heap::GeneratorData {
                func: func_id,
                closure,
                state: GenState::Suspended(genstart_ip),
                regs: back,
                handlers,
                callee: gen_callee,
            })));
            self.gen_link_proto(g, gen_callee);
            if args_obj != u32::MAX {
                // Mapped arguments: each resume re-links the [[ParameterMap]]
                // to the freshly spliced window.
                self.args_follow_state(g, args_obj);
            }
            // A param-prologue direct eval created a dynamic EvalScope on the
            // (now-parked) frame: keep it resolvable across suspensions.
            if esc != u32::MAX {
                self.heap.clear_leaf(g);
                self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, g, esc);
            }
            return Ok(Value::heap(g));
        }
        // No marker was reached — either the prologue threw (propagate at the call
        // site) or, defensively (a proto with no `GenStart`), the body ran to
        // completion. Either way the window is reclaimed.
        self.regs.truncate(new_base);
        match outcome {
            Ok(_) => Ok(Value::heap(self.heap.alloc(HeapObj::Generator(Box::new(crate::heap::GeneratorData {
                func: func_id,
                closure,
                state: GenState::Completed,
                regs: Vec::new(),
                handlers: Vec::new(),
                callee: gen_callee,
            }))))),
            Err(t) => Err(t),
        }
    }

    /// Resume / query a generator (`gen.next(v)` / `gen.return(v)` / `gen.throw(e)`).
    /// Returns an iterator-result object `{value, done}` (or propagates a throw).
    pub(crate) fn generator_method(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let (state, fid, closure) = match self.heap.get(idx) {
            HeapObj::Generator(g) => (g.state, g.func, g.closure),
            _ => return Ok(None),
        };
        match name {
            "return" => match state {
                // A completed generator just echoes {value, done:true}.
                GenState::Completed => Ok(Some(self.iter_result(arg0, true))),
                GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
                // Resume the suspended body with a RETURN completion so any `finally`
                // spanning the yield runs (and a `finally { yield }` can re-suspend).
                GenState::Suspended(ip) => {
                    self.gen_resume(idx, fid, closure, ip, GenResumeMode::Return(arg0))
                }
            },
            "throw" => match state {
                // Throwing into a completed generator re-throws the EXACT value at
                // the call site (pending_throw preserves its identity — `iter.throw(
                // new E())` must surface that E instance, not a synthesized Error).
                GenState::Completed => {
                    self.pending_throw = Some(arg0);
                    Err(Thrown(self.throw_message(arg0)))
                }
                GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
                // Resume the suspended body, injecting the throw at the yield point so
                // an enclosing `try`/`catch` (whose handlers we parked) can catch it.
                GenState::Suspended(ip) => {
                    self.gen_resume(idx, fid, closure, ip, GenResumeMode::Throw(arg0))
                }
            },
            "next" => match state {
                GenState::Completed => Ok(Some(self.iter_result(Value::UNDEFINED, true))),
                GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
                GenState::Suspended(ip) => {
                    self.gen_resume(idx, fid, closure, ip, GenResumeMode::Next(arg0))
                }
            },
            _ => Ok(None),
        }
    }

    /// IteratorClose of a sync generator whose `return` is the intrinsic:
    /// `generator_method(idx, "return", [])`, whose result object nobody sees.
    pub(crate) fn generator_close(&mut self, idx: u32) -> Result<(), Thrown> {
        let (state, fid, closure) = match self.heap.get(idx) {
            HeapObj::Generator(g) => (g.state, g.func, g.closure),
            _ => return Ok(()),
        };
        match state {
            GenState::Completed => Ok(()),
            GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
            GenState::Suspended(ip) => {
                let input = GenResumeMode::Return(Value::UNDEFINED);
                self.gen_resume_step(idx, fid, closure, ip, input).map(|_| ())
            }
        }
    }

    /// `generator_method(idx, "next", [undefined])` as a [`GenStep`], without
    /// the iterator-result object (`None`: `idx` is not a sync generator).
    pub(crate) fn generator_next_step(&mut self, idx: u32) -> Result<Option<GenStep>, Thrown> {
        self.generator_send_step(idx, Value::UNDEFINED)
    }

    /// `generator_method(idx, "next", [sent])` as a [`GenStep`], without
    /// the iterator-result object (`None`: `idx` is not a sync generator).
    pub(crate) fn generator_send_step(&mut self, idx: u32, sent: Value) -> Result<Option<GenStep>, Thrown> {
        let (state, fid, closure) = match self.heap.get(idx) {
            HeapObj::Generator(g) => (g.state, g.func, g.closure),
            _ => return Ok(None),
        };
        match state {
            GenState::Completed => Ok(Some(GenStep::Done(Value::UNDEFINED))),
            GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
            GenState::Suspended(ip) => {
                self.gen_resume_step(idx, fid, closure, ip, GenResumeMode::Next(sent))
            }
        }
    }

    /// One `next(sent)` step of a `yield*` whose inner iterator is the sync
    /// generator `iter` with the intrinsic `next` (`gen_method_pristine`):
    /// the generator run as that call would run it, but as a [`GenStep`]. A
    /// plain yield stays a value: the result object `next` would have made
    /// for it is seen only by the delegating generator, which forwards it
    /// unread but for `done`, so whichever consumer finally takes the value
    /// makes it (a `for-of` makes none). A raw step (the inner itself
    /// forwarding a user iterator's result) stays raw. `None` for anything
    /// else, which `IterDelegate` steps through the protocol.
    pub(crate) fn generator_delegate_step(&mut self, iter: Value, sent: Value) -> Result<Option<GenStep>, Thrown> {
        if !iter.is_heap() {
            return Ok(None);
        }
        let idx = iter.heap_index();
        let (state, fid, closure) = match self.heap.get(idx) {
            HeapObj::Generator(g) => (g.state, g.func, g.closure),
            _ => return Ok(None),
        };
        if !self.gen_method_pristine(idx, "next") {
            return Ok(None);
        }
        match state {
            GenState::Completed => Ok(Some(GenStep::Done(Value::UNDEFINED))),
            GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
            GenState::Suspended(ip) => self.gen_resume_step(idx, fid, closure, ip, GenResumeMode::Next(sent)),
        }
    }

    /// [`Self::gen_resume_step`] with its step as the iterator result
    /// `generator_method` returns.
    fn gen_resume(
        &mut self,
        idx: u32,
        fid: u32,
        closure: u32,
        resume_ip: usize,
        input: GenResumeMode,
    ) -> Result<Option<Value>, Thrown> {
        Ok(match self.gen_resume_step(idx, fid, closure, resume_ip, input)? {
            None => None,
            Some(step) => Some(self.gen_step_object(step)),
        })
    }

    /// A step as `next()` answers it: the iterator result object.
    #[inline]
    pub(crate) fn gen_step_object(&mut self, step: GenStep) -> Value {
        match step {
            GenStep::Yield(y) => self.iter_result(y, false),
            GenStep::Done(v) => self.iter_result(v, true),
            GenStep::Raw(r) => r,
        }
    }

    /// Splice a suspended generator's saved register window back onto the live
    /// register file, RESTORE its parked `try` handlers, and resume it with one of
    /// three completions at the yield point: `Next(v)` delivers a sent value (from
    /// `gen.next(v)`); `Throw(e)` throws a value in there (`gen.throw(e)`), which
    /// unwinds through the body's try/catch/finally; `Return(v)` injects a return
    /// completion (`gen.return(v)`), running any `finally` on the way out. On a
    /// further yield it re-parks the window + handlers; on completion or an
    /// uncaught throw it clears them. Returns the step (see [`GenStep`]).
    fn gen_resume_step(
        &mut self,
        idx: u32,
        fid: u32,
        closure: u32,
        resume_ip: usize,
        input: GenResumeMode,
    ) -> Result<Option<GenStep>, Thrown> {
        #[cfg(jit_native)]
        if let GenResumeMode::Next(v) = input {
            if let Some(step) = self.gen_native_step_done(idx, v) {
                return step.map(Some);
            }
        }
        // A `return` with no `try` open where the body stopped, nor a `yield*`
        // there to forward it to, runs none of the body: the generator is
        // complete, without its window going back onto the register file.
        if let GenResumeMode::Return(v) = input {
            if matches!(self.heap.get(idx), HeapObj::Generator(g) if g.handlers.is_empty())
                && !matches!(self.func(fid as usize).code.get(resume_ip), Some(Instr::YieldDelegate { .. }))
                && (self.gen_args_obj.is_empty() || !self.gen_args_obj.contains_key(&idx))
            {
                self.gen_complete(idx);
                return Ok(Some(GenStep::Done(v)));
            }
        }
        let (saved, saved_handlers, gen_callee) = match self.heap.get_mut(idx) {
            HeapObj::Generator(g) => {
                let crate::heap::GeneratorData {
                    state,
                    regs,
                    handlers,
                    callee,
                    ..
                } = &mut **g;
                *state = GenState::Running;
                (std::mem::take(regs), std::mem::take(handlers), *callee)
            }
            _ => return Ok(None),
        };
        let reg_count = saved.len();
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + reg_count) {
            if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                *state = GenState::Suspended(resume_ip);
                *regs = saved;
                *handlers = saved_handlers;
            }
            return Err(Thrown::from_static(
                "RangeError: Maximum call stack size exceeded",
            ));
        }
        self.regs.extend_from_slice(&saved);
        self.bump_regs_hw(new_base + reg_count);
        let stop = self.frames.len();
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: fid,
            base: new_base,
            ip: 0, // set below per resume kind
            ret_dst: 0,
            closure,
            handlers: saved_handlers,
            new_target: Value::UNDEFINED,
            // The creating call's function value (named fn-expression
            // self-name identity survives suspension).
            callee: gen_callee,
        });
        // Restore the activation's dynamic EvalScope (created by a direct eval
        // in the param prologue or an earlier resume), parked on the generator.
        if let Some(&sc) = self.closure_eval_scope.get(&idx) {
            self.frames[stop].eval_scope = sc;
        }
        // A mapped `arguments` object aliases this resumption's register window.
        self.relink_mapped_args(idx, stop, new_base);
        // A `yield*` suspension point (YieldDelegate) consumes ALL three resume
        // modes by DELIVERING (mode-code, value) into the loop's registers — the
        // loop then forwards next/throw/return to the inner iterator. This must NOT
        // inject a body throw/finally (that's a plain Yield's behaviour).
        let resumes_delegate = matches!(
            self.func(fid as usize).code.get(resume_ip),
            Some(Instr::YieldDelegate { .. })
        );
        let outcome = if resumes_delegate {
            if let Instr::YieldDelegate {
                mode_dst, val_dst, ..
            } = self.func(fid as usize).code[resume_ip]
            {
                let (m, v) = match input {
                    GenResumeMode::Next(v) => (0, v),
                    GenResumeMode::Throw(v) => (1, v),
                    GenResumeMode::Return(v) => (2, v),
                };
                self.regs[new_base + mode_dst as usize] = Value::int(m);
                self.regs[new_base + val_dst as usize] = v;
            }
            self.frames[stop].ip = resume_ip + 1;
            self.run_loop(stop)
        } else {
            match input {
                GenResumeMode::Next(v) => {
                    // First next() runs from ip 0 (legacy proto with no marker); a later
                    // one resumes just past the Yield/GenStart, delivering the sent value
                    // into a Yield's dst (GenStart delivers nothing).
                    let ip = if resume_ip == usize::MAX {
                        0
                    } else {
                        if let Instr::Yield { dst, .. } = self.func(fid as usize).code[resume_ip] {
                            self.regs[new_base + dst as usize] = v;
                        }
                        resume_ip + 1
                    };
                    self.frames[stop].ip = ip;
                    #[cfg(jit_native)]
                    if self.jit_enabled
                        && self.jit_recurse_depth == 0
                        && !self.jit.metered()
                        && self.frames[stop].eval_scope == u32::MAX
                        && self.frames[stop].args_obj == u32::MAX
                        && !self.at_call_cap()
                        && self.jit_func_eligible(fid)
                    {
                        if let Some((val, bail)) = self.try_run_gen_jit(fid, ip as u32, new_base) {
                            if bail == crate::codegen::NO_BAIL {
                                if let Some(mut f) = self.frames.pop() {
                                    if f.handlers.capacity() != 0 {
                                        crate::vm::handler_pool::give(
                                            &mut self.handler_pool,
                                            std::mem::take(&mut f.handlers),
                                        );
                                    }
                                }
                                self.regs.truncate(new_base);
                                if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                                    let crate::heap::GeneratorData { state, regs, handlers, .. } =
                                        &mut **g;
                                    *state = GenState::Completed;
                                    handlers.clear();
                                    regs.clear();
                                }
                                self.give_activation_regs(saved);
                                return Ok(Some(GenStep::Done(val)));
                            }
                            if (bail & crate::codegen::GEN_YIELD_BIT) != 0 {
                                let yield_ip = (bail & !crate::codegen::GEN_YIELD_BIT) as usize;
                                let raw = std::mem::replace(&mut self.pending_yield_raw, false);
                                let f = self.frames.pop().unwrap();
                                let back = self.repark_window(saved, new_base);
                                if f.eval_scope != u32::MAX {
                                    self.heap.clear_leaf(idx);
                                    self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, idx, f.eval_scope);
                                }
                                self.heap.write_barrier(idx);
                                if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                                    let crate::heap::GeneratorData { state, regs, handlers, .. } =
                                        &mut **g;
                                    *state = GenState::Suspended(yield_ip);
                                    *regs = back;
                                    *handlers = f.handlers;
                                }
                                return Ok(Some(if raw { GenStep::Raw(val) } else { GenStep::Yield(val) }));
                            }
                            self.frames[stop].ip = bail as usize;
                            if let Some(e) = self.pending_throw.take() {
                                if self.unwind_to_handler(e, stop) {
                                    self.run_loop(stop)
                                } else {
                                    self.pending_throw = Some(e);
                                    Err(Thrown(self.throw_message(e)))
                                }
                            } else {
                                self.run_loop(stop)
                            }
                        } else {
                            self.run_loop(stop)
                        }
                    } else {
                        self.run_loop(stop)
                    }
                    #[cfg(not(jit_native))]
                    self.run_loop(stop)
                }
                GenResumeMode::Throw(e) => {
                    // Throw at the suspension point: unwind into the body's handlers.
                    // The frame is at the suspension point for an unwinder
                    // that reads it (a Python frame's line, `vm::py_rt`).
                    #[cfg(feature = "python")]
                    if resume_ip != usize::MAX {
                        self.frames[stop].ip = resume_ip;
                    }
                    self.pending_throw = Some(e);
                    if self.unwind_to_handler(e, stop) {
                        self.pending_throw = None;
                        self.run_loop(stop)
                    } else {
                        // Uncaught in the body: unwind_to_handler already popped the frame
                        // and truncated its window. Complete the generator and surface the
                        // throw at the `gen.throw(e)` call site (value via pending_throw).
                        let spare = if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                            let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                            *state = GenState::Completed;
                            handlers.clear();
                            std::mem::take(regs)
                        } else {
                            Vec::new()
                        };
                        self.give_activation_regs(spare);
                        return Err(Thrown(self.throw_message(e)));
                    }
                }
                GenResumeMode::Return(v) => {
                    // Return completion at the suspension point: run any `finally` that
                    // spans the yield (route_through_finally, kind 1=return), exactly as
                    // a `return` statement in the body would. EndFinally then completes
                    // the return (or an outer finally), and a `finally { yield }` makes
                    // the generator re-suspend below.
                    if let Some(target) = self.route_through_finally(1, v) {
                        self.frames[stop].ip = target as usize;
                        self.run_loop(stop)
                    } else {
                        // No `finally` pending: discard the spliced window/frame and
                        // complete the generator with the return value.
                        let args = self.frames[stop].args_obj;
                        if args != u32::MAX {
                            self.args_frame_ends(args);
                        }
                        self.frames.pop();
                        self.regs.truncate(new_base);
                        let spare = if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                            let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                            *state = GenState::Completed;
                            handlers.clear();
                            std::mem::take(regs)
                        } else {
                            Vec::new()
                        };
                        self.give_activation_regs(spare);
                        return Ok(Some(GenStep::Done(v)));
                    }
                }
            }
        };
        self.gen_nested_end(idx, new_base, saved, outcome).map(Some)
    }

    /// The end of a generator's step run in a loop of its own (`outcome`),
    /// its window at `new_base`: park it at the `yield` it reached, or
    /// complete it. `saved` is the buffer its window was parked in.
    fn gen_nested_end(
        &mut self,
        idx: u32,
        new_base: usize,
        saved: Vec<Value>,
        outcome: Result<Value, Thrown>,
    ) -> Result<GenStep, Thrown> {
        if let Some((y, yield_ip)) = self.pending_yield.take() {
            // Re-suspended at another yield: park the window AND the live handlers.
            let raw = std::mem::replace(&mut self.pending_yield_raw, false);
            let back = self.repark_window(saved, new_base);
            let parked = std::mem::take(&mut self.pending_yield_handlers);
            let esc = std::mem::replace(&mut self.pending_yield_eval_scope, u32::MAX);
            if esc != u32::MAX {
                self.heap.clear_leaf(idx);
                self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, idx, esc);
            }
            // Nursery barrier: the re-parked window may hold young values and
            // the generator may be old (holder-grain — the window is a batch).
            self.heap.write_barrier(idx);
            if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                *state = GenState::Suspended(yield_ip);
                *regs = back;
                *handlers = parked;
            }
            // A `yield*` delegation step forwards the inner iterator's result
            // object VERBATIM (spec GeneratorYield(innerResult)); a plain yield
            // wraps the value in a fresh `{value, done: false}`.
            if raw {
                return Ok(GenStep::Raw(y));
            }
            return Ok(GenStep::Yield(y));
        }
        match outcome {
            Ok(ret) => {
                let spare = if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                    let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                    *state = GenState::Completed;
                    handlers.clear();
                    std::mem::take(regs)
                } else {
                    Vec::new()
                };
                self.give_activation_regs(spare);
                Ok(GenStep::Done(ret))
            }
            Err(t) => {
                self.regs.truncate(new_base);
                let spare = if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                    let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                    *state = GenState::Completed;
                    handlers.clear();
                    std::mem::take(regs)
                } else {
                    Vec::new()
                };
                self.give_activation_regs(spare);
                Err(t)
            }
        }
    }

    /// Step the suspended generator `idx` by its compiled body
    /// (`next(sent)`): its window spliced onto the register file, the body
    /// entered at its resume point, and the window parked again at the next
    /// `yield`. A body with no handler ops runs with no frame of its own, as a
    /// compiled function that a compiled caller calls does.
    ///
    /// `inline_to`: the step registers and kind of a frame that the running
    /// loop is to go on with if the body leaves compiled code
    /// (`gen_enter_inline`); `None` marks that frame for a loop of its own.
    ///
    /// The caller has polled the collector, or holds nothing outside a window.
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn gen_native_step(
        &mut self,
        idx: u32,
        sent: Value,
        inline_to: Option<(u16, u16, bool)>,
    ) -> GenNative {
        let HeapObj::Generator(g) = self.heap.get(idx) else {
            return GenNative::NotRun;
        };
        let GenState::Suspended(resume_ip) = g.state else {
            return GenNative::NotRun;
        };
        let dst = match self.func(g.func as usize).code.get(resume_ip) {
            Some(&Instr::Yield { dst, .. }) => dst,
            // The start, or past a step of a `yield*` that another generator
            // has just completed (`gen_chain_unwind`).
            Some(Instr::GenStart | Instr::IterDelegate { .. }) => u16::MAX,
            Some(Instr::YieldDelegate { .. }) => return self.gen_native_delegate(idx, sent, inline_to),
            _ => return GenNative::NotRun,
        };
        self.gen_native_run(idx, resume_ip, (dst, u16::MAX), sent, inline_to)
    }

    /// [`Self::gen_native_step`] of a generator suspended in a `yield*`.
    ///
    /// While the iterator it delegates to is itself a suspended generator with
    /// the intrinsic `next`, all that its own body does with a step is to pass
    /// `sent` in and the value out, so the innermost generator is stepped in
    /// its stead, whatever the depth (a tree walked by a recursive `yield*`
    /// resumed a body per level for each value). The generators in between
    /// are marked running, as they are, and keep their parked windows: only
    /// the delegation's own registers differ from what their bodies would
    /// have left there, and those are written again before they are read.
    #[cfg(jit_native)]
    #[inline(never)]
    fn gen_native_delegate(
        &mut self,
        idx: u32,
        sent: Value,
        inline_to: Option<(u16, u16, bool)>,
    ) -> GenNative {
        // A metered VM charges for the bodies in between.
        if !self.jit_enabled || self.jit.metered() || !crate::codegen::js_gen_enabled() || self.at_call_cap() {
            return GenNative::NotRun;
        }
        let start = self.gen_chain.len();
        let depth = self.frames.len() as u32;
        let mut cur = idx;
        let found = loop {
            let HeapObj::Generator(g) = self.heap.get(cur) else {
                break None;
            };
            let GenState::Suspended(ip) = g.state else {
                break None;
            };
            let code = &self.func(g.func as usize).code;
            let (val_dst, mode_dst) = match code.get(ip) {
                Some(&Instr::Yield { dst, .. }) => break Some((ip, (dst, u16::MAX))),
                Some(Instr::GenStart) => break Some((ip, (u16::MAX, u16::MAX))),
                Some(&Instr::YieldDelegate { val_dst, mode_dst, .. }) => (val_dst, mode_dst),
                _ => break None,
            };
            // `YieldDelegate; Jump back; ..; IterDelegate`, as `yield*` compiles.
            let step = match code.get(ip + 1) {
                Some(&Instr::Jump { target }) => match code.get(target as usize) {
                    Some(&Instr::IterDelegate { iter, .. }) => {
                        g.regs.get(iter as usize).filter(|v| v.is_heap()).map(|v| (v.heap_index(), target))
                    }
                    _ => None,
                },
                _ => None,
            };
            match step {
                Some((inner, step_ip))
                    if matches!(self.heap.get(inner), HeapObj::Generator(_))
                        && self.gen_method_pristine(inner, "next") =>
                {
                    if let HeapObj::Generator(g) = self.heap.get_mut(cur) {
                        g.state = GenState::Running;
                    }
                    self.gen_chain.push(GenDelegating { gen: cur, yield_ip: ip as u32, step_ip, depth });
                    cur = inner;
                }
                // Some other iterator, which the body steps.
                _ => break Some((ip, (val_dst, mode_dst))),
            }
        };
        let direct = self.gen_chain.len() == start;
        let step = match found {
            Some((ip, dsts)) => {
                self.gen_native_run(cur, ip, dsts, sent, if direct { inline_to } else { None })
            }
            None => GenNative::NotRun,
        };
        if direct {
            return step;
        }
        if let GenNative::Yield(_) = step {
            self.gen_chain_restore(start);
            return step;
        }
        self.gen_chain_unwind(start, cur, sent, step)
    }

    /// Suspend the generators of `gen_chain` from `start` up again, each in
    /// its `yield*`.
    #[cfg(jit_native)]
    #[inline]
    fn gen_chain_restore(&mut self, start: usize) {
        while self.gen_chain.len() > start {
            let Some(d) = self.gen_chain.pop() else { break };
            if let HeapObj::Generator(g) = self.heap.get_mut(d.gen) {
                g.state = GenState::Suspended(d.yield_ip as usize);
            }
        }
    }

    /// The rest of [`Self::gen_native_delegate`] when the innermost generator
    /// `cur` did not simply yield: `step` is what its native step did. A
    /// generator that completes gives its value to the `yield*` it was
    /// delegated from, and its throw is thrown there, so that body goes on; a
    /// result object handed through is asked for `done` at each level.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    fn gen_chain_unwind(&mut self, start: usize, cur: u32, sent: Value, step: GenNative) -> GenNative {
        let mut r = match self.gen_native_result(cur, step) {
            Some(r) => r,
            // Not compiled, or completed by a caller of its own meanwhile.
            None => match self.heap.get(cur) {
                HeapObj::Generator(g) => match g.state {
                    GenState::Suspended(ip) => {
                        let (fid, closure) = (g.func, g.closure);
                        self.gen_resume_step(cur, fid, closure, ip, GenResumeMode::Next(sent))
                            .map(|s| s.unwrap_or(GenStep::Done(Value::UNDEFINED)))
                    }
                    GenState::Completed => Ok(GenStep::Done(Value::UNDEFINED)),
                    GenState::Running => Err(Thrown::from_static("TypeError: generator is already running")),
                },
                _ => {
                    self.gen_chain_restore(start);
                    return GenNative::NotRun;
                }
            },
        };
        loop {
            if let Ok(GenStep::Yield(v)) = r {
                self.gen_chain_restore(start);
                return GenNative::Yield(v);
            }
            if self.gen_chain.len() <= start {
                return match r {
                    Ok(GenStep::Yield(v)) => GenNative::Yield(v),
                    Ok(GenStep::Raw(v)) => GenNative::Raw(v),
                    Ok(GenStep::Done(v)) => GenNative::Done(v),
                    Err(t) => {
                        let e = self.take_thrown(&t.0);
                        self.pending_throw = Some(e);
                        GenNative::Threw
                    }
                };
            }
            let input = match r {
                Ok(GenStep::Raw(v)) => match self.raw_step_complete(v) {
                    Ok(None) => {
                        // Still not done: this level hands it on.
                        let top = self.gen_chain.len() - 1;
                        self.gen_chain_restore(top);
                        r = Ok(GenStep::Raw(v));
                        continue;
                    }
                    Ok(Some(v)) => Ok(v),
                    Err(t) => Err(self.take_thrown(&t.0)),
                },
                Ok(GenStep::Yield(v) | GenStep::Done(v)) => Ok(v),
                Err(t) => Err(self.take_thrown(&t.0)),
            };
            let Some(d) = self.gen_chain.pop() else {
                return GenNative::NotRun;
            };
            r = self.gen_delegate_done(d, input);
        }
    }

    /// The step of `d`'s `yield*` is complete, with this value or throw: its
    /// body goes on from there.
    #[cfg(jit_native)]
    fn gen_delegate_done(&mut self, d: GenDelegating, input: Result<Value, Value>) -> Result<GenStep, Thrown> {
        let step_ip = d.step_ip as usize;
        let HeapObj::Generator(g) = self.heap.get(d.gen) else {
            return Ok(GenStep::Done(Value::UNDEFINED));
        };
        let (fid, closure) = (g.func, g.closure);
        let mode = match input {
            Ok(v) => {
                if let Some(&Instr::IterDelegate { value_dst, done_dst, ret_dst, .. }) =
                    self.func(fid as usize).code.get(step_ip)
                {
                    if let HeapObj::Generator(g) = self.heap.get_mut(d.gen) {
                        g.regs[value_dst as usize] = v;
                        g.regs[done_dst as usize] = Value::TRUE;
                        g.regs[ret_dst as usize] = Value::FALSE;
                    }
                    self.heap.write_barrier(d.gen);
                }
                GenResumeMode::Next(Value::UNDEFINED)
            }
            Err(e) => GenResumeMode::Throw(e),
        };
        self.gen_resume_step(d.gen, fid, closure, step_ip, mode)
            .map(|s| s.unwrap_or(GenStep::Done(Value::UNDEFINED)))
    }

    /// Run the compiled body of the suspended generator `idx` from past
    /// `resume_ip` (see [`Self::gen_native_step`]). `dsts`: the registers that
    /// take `sent` and, past a `yield*`, the mode (0, `next`).
    #[cfg(jit_native)]
    #[inline(always)]
    fn gen_native_run(
        &mut self,
        idx: u32,
        resume_ip: usize,
        (dst, mode_dst): (u16, u16),
        sent: Value,
        inline_to: Option<(u16, u16, bool)>,
    ) -> GenNative {
        let HeapObj::Generator(g) = self.heap.get(idx) else {
            return GenNative::NotRun;
        };
        let (fid, closure, callee, count) = (g.func, g.closure, g.callee, g.regs.len());
        // No entry: not compiled, a Python body, or a metered VM.
        let entry = self.jit.gen_entry(fid);
        if entry == 0
            || !self.jit_enabled
            || self.jit_recurse_depth != 0
            || self.at_call_cap()
            || self.reentry_exhausted()
        {
            return GenNative::NotRun;
        }
        // One byte says that no realm, eval scope or collection is about.
        if (self.heap.hot.jit_slow_flags & crate::heap::JIT_SLOW_CALL_MASK != 0
            || self.global_route_epoch != 0
            || !self.gen_args_obj.is_empty())
            && !self.gen_native_admits(idx, fid)
        {
            return GenNative::NotRun;
        }
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + count) {
            return GenNative::NotRun;
        }
        let framed = entry & crate::codegen::GEN_ENTRY_FRAMED != 0 || self.frames.is_empty();
        if framed && self.frames.len() >= MAX_FRAMES {
            return GenNative::NotRun;
        }
        let upvals_raw = self.resolve_upvals_raw(closure);
        let callee_idx = if callee.is_heap() { callee.heap_index() } else { NO_CLOSURE };
        let Some(token) = self.enter_tierc_activation(closure, callee_idx, !framed, upvals_raw) else {
            return GenNative::NotRun;
        };
        if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
            g.state = GenState::Running;
            self.regs.extend_from_slice(&g.regs);
        }
        self.bump_regs_hw(new_base + count);
        if dst != u16::MAX {
            self.regs[new_base + dst as usize] = sent;
        }
        if mode_dst != u16::MAX {
            self.regs[new_base + mode_dst as usize] = Value::int(0);
        }
        if framed {
            self.gen_native_frame(idx, new_base, resume_ip + 1, inline_to);
        }
        self.jit.hot.call_depth += 1;
        let route = self.route_run_begin();
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        // SAFETY: the window is `count` registers, the body's own, in the
        // pinned register file; a body is retired, never unmapped, while it
        // runs, and every resume point is one of its entries.
        let (bits, bail) = unsafe {
            let regs_ptr = self.regs.as_mut_ptr().add(new_base) as *mut u64;
            crate::codegen::run_entry_at(
                entry & !crate::codegen::GEN_ENTRY_FRAMED,
                regs_ptr,
                vm_ptr,
                resume_ip as u32 + 1,
            )
        };
        self.route_run_end(route);
        self.jit.hot.call_depth -= 1;
        self.leave_tierc_activation(token);
        let v = Value::from_bits(bits);
        if bail & crate::codegen::GEN_YIELD_BIT == 0 || bail == crate::codegen::NO_BAIL {
            return self.gen_native_ended(idx, new_base, bail, framed, inline_to, v);
        }
        if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
            g.state = GenState::Suspended((bail & !crate::codegen::GEN_YIELD_BIT) as usize);
            crate::vm::park_window(&mut g.regs, &self.regs[new_base..]);
            if framed {
                if let Some(f) = self.frames.last_mut() {
                    g.handlers = crate::vm::move_vec(std::mem::take(&mut f.handlers));
                }
                self.frames.truncate(self.frames.len() - 1);
            }
        }
        self.regs.truncate(new_base);
        // The parked window may hold young values.
        self.heap.write_barrier(idx);
        // A `yield*` may hand over the inner iterator's own result object.
        if self.pending_yield_raw {
            self.pending_yield_raw = false;
            return GenNative::Raw(v);
        }
        GenNative::Yield(v)
    }

    /// [`Self::gen_native_step`]'s questions behind its quick test, asked in
    /// full: whether generator `idx`, a call of `fid`, may run natively now.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    fn gen_native_admits(&mut self, idx: u32, fid: u32) -> bool {
        // Everything live is in a window or parked.
        self.maybe_gc();
        self.closure_eval_scope.is_empty()
            && self.obj_realm.is_empty()
            && self.realm_global_objs.is_empty()
            && (self.gen_args_obj.is_empty() || !self.gen_args_obj.contains_key(&idx))
            && (self.global_route_epoch == 0 || self.jit_globals_still_routable(fid))
    }

    /// The frame of generator `idx`'s step in the window at `new_base`, about
    /// to run at `ip` (see [`Self::gen_native_step`]), with its parked
    /// handlers.
    #[cfg(jit_native)]
    #[inline(never)]
    fn gen_native_frame(
        &mut self,
        idx: u32,
        new_base: usize,
        ip: usize,
        inline_to: Option<(u16, u16, bool)>,
    ) {
        let HeapObj::Generator(g) = self.heap.get_mut(idx) else {
            return;
        };
        let (func, closure, callee) = (g.func, g.closure, g.callee);
        let handlers = crate::vm::move_vec(std::mem::take(&mut g.handlers));
        let (ret_dst, argc, super_done) = inline_to.unwrap_or((0, 0, false));
        self.frames.push(Frame {
            super_done,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc,
            is_eval: false,
            construct_this: inline_to.is_some(),
            gen: if inline_to.is_some() { idx } else { u32::MAX },
            func,
            base: new_base,
            ip,
            ret_dst,
            closure,
            handlers,
            new_target: Value::UNDEFINED,
            callee,
        });
    }

    /// The end of a native step that did not reach a `yield`: the body
    /// returned `v`, or left compiled code at `bail`.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    fn gen_native_ended(
        &mut self,
        idx: u32,
        new_base: usize,
        bail: u32,
        framed: bool,
        inline_to: Option<(u16, u16, bool)>,
        v: Value,
    ) -> GenNative {
        if bail != crate::codegen::NO_BAIL {
            if framed {
                if let Some(f) = self.frames.last_mut() {
                    f.ip = bail as usize;
                }
            } else {
                self.gen_native_frame(idx, new_base, bail as usize, inline_to);
            }
            return GenNative::Left;
        }
        if framed {
            if let Some(mut f) = self.frames.pop() {
                if f.handlers.capacity() != 0 {
                    crate::vm::handler_pool::give(&mut self.handler_pool, std::mem::take(&mut f.handlers));
                }
            }
        }
        self.regs.truncate(new_base);
        self.gen_complete(idx);
        GenNative::Done(v)
    }

    /// [`Self::gen_native_step`] run to its end: if the body leaves compiled
    /// code (a guard, or a throw its handlers may catch), the step finishes in
    /// an interpreter loop of its own. `None`: nothing was done.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn gen_native_step_done(&mut self, idx: u32, sent: Value) -> Option<Result<GenStep, Thrown>> {
        let step = self.gen_native_step(idx, sent, None);
        self.gen_native_result(idx, step)
    }

    /// What `step`, a native step of generator `idx` that no running loop is
    /// to go on with, comes to. `None`: nothing was done.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn gen_native_result(&mut self, idx: u32, step: GenNative) -> Option<Result<GenStep, Thrown>> {
        Some(match step {
            GenNative::NotRun => return None,
            GenNative::Yield(v) => Ok(GenStep::Yield(v)),
            GenNative::Raw(v) => Ok(GenStep::Raw(v)),
            GenNative::Done(v) => Ok(GenStep::Done(v)),
            GenNative::Left => self.gen_native_left(idx),
            GenNative::Threw => Err(self.gen_native_threw()),
        })
    }

    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    fn gen_native_threw(&mut self) -> Thrown {
        let e = self.pending_throw.unwrap_or(Value::UNDEFINED);
        Thrown(self.throw_message(e))
    }

    /// [`crate::vm::helpers_misc::jit_iter_delegate`] past its quick test:
    /// the interpreter's `IterDelegate`, given what the native step it tried
    /// did.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    pub(crate) fn jit_iter_delegate_step(
        &mut self,
        base: usize,
        [value_dst, done_dst, ret_dst]: [u16; 3],
        it: Value,
        mode: i32,
        sent: Value,
        native: GenNative,
    ) -> u64 {
        if matches!(native, GenNative::NotRun) && self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return crate::codegen::SELF_CALL_DEOPT;
        }
        crate::vm::helpers_misc::catch_effectful_jit_u64(|| {
            self.jit.hot.call_depth += 1;
            let step = self.iter_delegate_any(it, mode, sent, native);
            self.jit.hot.call_depth -= 1;
            match step {
                Ok((v, done, ret)) => {
                    self.pending_yield_raw = !done && !ret && self.pending_yield_raw;
                    self.set(base, value_dst, v);
                    self.set(base, done_dst, Value::bool(done));
                    self.set(base, ret_dst, Value::bool(ret));
                    0
                }
                Err(t) => self.jit_thrown_to_sentinel(t),
            }
        })
    }

    /// One `yield*` step of any iterator: `(value, done, return)` as
    /// `iter_delegate_step` answers it, with `pending_yield_raw` set when the
    /// value is the iterator's own result object.
    #[cfg(jit_native)]
    fn iter_delegate_any(
        &mut self,
        it: Value,
        mode: i32,
        sent: Value,
        native: GenNative,
    ) -> Result<(Value, bool, bool), Thrown> {
        let idx = if it.is_heap() { it.heap_index() } else { u32::MAX };
        let step = match self.gen_native_result(idx, native) {
            Some(step) => Some(step?),
            None if mode == 0 => self.generator_delegate_step(it, sent)?,
            None => None,
        };
        let (v, done, ret, raw) = match step {
            Some(GenStep::Yield(y)) => (y, false, false, false),
            Some(GenStep::Done(v)) => (v, true, false, false),
            Some(GenStep::Raw(r)) => match self.raw_step_complete(r)? {
                Some(v) => (v, true, false, false),
                None => (r, false, false, true),
            },
            None => {
                let (v, done, ret) = self.iter_delegate_step(it, mode, sent)?;
                (v, done, ret, !done && !ret)
            }
        };
        self.pending_yield_raw = raw;
        Ok((v, done, ret))
    }

    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    pub(crate) fn gen_native_left(&mut self, idx: u32) -> Result<GenStep, Thrown> {
        let stop = self.frames.len() - 1;
        let new_base = self.frames[stop].base;
        let outcome = match self.pending_throw.take() {
            Some(e) if !self.unwind_to_handler(e, stop) => {
                self.pending_throw = Some(e);
                Err(Thrown(self.throw_message(e)))
            }
            _ => self.run_loop(stop),
        };
        let saved = match self.heap.get_mut(idx) {
            HeapObj::Generator(g) => std::mem::take(&mut g.regs),
            _ => Vec::new(),
        };
        self.gen_nested_end(idx, new_base, saved, outcome)
    }

    /// Whether a compiled loop should step generator `idx` itself: its body is
    /// compiled, or still counts toward it. Otherwise the loop is better left
    /// to the interpreter, which steps the body in its own loop.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn gen_native_worthwhile(&self, idx: u32) -> bool {
        match self.heap.get(idx) {
            HeapObj::Generator(g) => {
                crate::codegen::js_gen_enabled() && self.jit.fn_state(g.func) != crate::codegen::FN_DEAD
            }
            _ => false,
        }
    }

    /// Resume a compiled Python generator body natively at `start_ip` over the
    /// already-pushed generator frame (`base`), compiling it once its resume
    /// count reaches the Tier-C threshold. Returns `None` if not compiled or
    /// ineligible, leaving the caller to execute `self.run_loop(stop)`.
    #[cfg(jit_native)]
    fn try_run_gen_jit(
        &mut self,
        func_id: u32,
        start_ip: u32,
        base: usize,
    ) -> Option<(Value, u32)> {
        let state = self.jit.fn_state(func_id);
        if state == crate::codegen::FN_DEAD {
            return None;
        }
        if state == crate::codegen::FN_COLD {
            if !self.jit.record_and_should_compile(func_id) {
                return None;
            }
            self.jit_compile_on_entry(func_id, base);
            if self.jit.fn_state(func_id) != crate::codegen::FN_COMPILED {
                return None;
            }
        }
        if self.global_route_epoch != 0 && !self.jit_globals_still_routable(func_id) {
            return None;
        }
        let jitfn = self.jit.get(func_id)? as *const crate::codegen::JitFn;
        // SAFETY: `jitfn` points into `self.jit.compiled` (evicted buffers are
        // retired for the VM's lifetime, never unmapped while executing).
        if !unsafe { (*jitfn).osr_head(start_ip) } {
            return None;
        }
        self.maybe_gc();
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(base) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        let (active_closure, active_callee) = self
            .frames
            .last()
            .filter(|f| f.func == func_id && f.base == base)
            .map(|f| {
                (
                    f.closure,
                    if f.callee.is_heap() {
                        f.callee.heap_index()
                    } else {
                        NO_CLOSURE
                    },
                )
            })
            .unwrap_or((NO_CLOSURE, NO_CLOSURE));
        let upvals_raw = self.resolve_upvals_raw(active_closure);
        let activation_token =
            self.enter_tierc_activation(active_closure, active_callee, false, upvals_raw)?;
        self.jit.hot.call_depth += 1;
        let route = self.route_run_begin();
        let (bits, bail) = unsafe { (*jitfn).run_at(regs_ptr, vm_ptr, start_ip) };
        self.route_run_end(route);
        self.jit.hot.call_depth -= 1;
        self.leave_tierc_activation(activation_token);
        Some((Value::from_bits(bits), bail))
    }

    /// Whether generator function `fid` may be resumed in its consumer's
    /// loop (`gen_enter_inline`): a sync generator.
    #[inline]
    fn gen_inline_fn_ok(&mut self, fid: u32) -> bool {
        match self.gen_inline_ok.get(fid as usize) {
            Some(1) => true,
            Some(2) => false,
            _ => self.gen_inline_decide(fid),
        }
    }

    #[cold]
    #[inline(never)]
    fn gen_inline_decide(&mut self, fid: u32) -> bool {
        let i = fid as usize;
        let p = self.func(i);
        let ok = p.is_generator
            && !p.is_async
            && !p.code.iter().any(|op| matches!(op, Instr::AsyncYieldDelegate { .. } | Instr::Await { .. }));
        if self.gen_inline_ok.len() <= i {
            self.gen_inline_ok.resize(i + 1, 0);
        }
        self.gen_inline_ok[i] = if ok { 1 } else { 2 };
        ok
    }

    /// A `next(sent)` step of the suspended generator `idx` for the top
    /// frame's `IterNext` (a `for-of` step) or `IterDelegate` (`delegate`, a
    /// `yield*` step) at `caller_ip`, into `value_dst`/`done_dst`, run as a
    /// frame of the running loop rather than a nested one
    /// (`generator_next_step`, `generator_delegate_step`): its window is
    /// spliced back and its handlers restored as `gen_resume_step` does, and
    /// the frame is marked (`Frame::gen`; the two registers in
    /// `ret_dst`/`argc`, `delegate` in `super_done`, which a generator's
    /// frame has no other use for), so its `yield` (`gen_yield_inline`), its
    /// return (`pop_frame_with`) or a throw it does not catch
    /// (`unwind_to_handler`) completes the step, and the consumer continues
    /// past its instruction. A nested resume entered a dispatch loop per
    /// step and per level of a generator pipeline or a `yield*` chain.
    /// `false`: nothing was done, and the nested path runs the step. A body
    /// that is compiled takes the step natively, and the consumer continues
    /// at once.
    #[inline(never)]
    pub(crate) fn gen_enter_inline(
        &mut self,
        idx: u32,
        caller_ip: usize,
        value_dst: u16,
        done_dst: u16,
        sent: Value,
        delegate: bool,
    ) -> Result<bool, Thrown> {
        #[cfg(jit_native)]
        {
            let top = self.frames.len() - 1;
            match self.gen_native_step(idx, sent, Some((value_dst, done_dst, delegate))) {
                GenNative::NotRun => {}
                GenNative::Yield(v) => {
                    self.frames[top].ip = caller_ip;
                    self.gen_inline_deliver(value_dst, done_dst, delegate, v, false);
                    return Ok(true);
                }
                GenNative::Done(v) => {
                    self.frames[top].ip = caller_ip;
                    self.gen_inline_deliver(value_dst, done_dst, delegate, v, true);
                    return Ok(true);
                }
                GenNative::Raw(v) => {
                    self.frames[top].ip = caller_ip;
                    return self.gen_inline_deliver_raw(value_dst, done_dst, delegate, v).map(|()| true);
                }
                GenNative::Left => {
                    self.frames[top].ip = caller_ip;
                    return match self.pending_throw {
                        Some(e) => Err(Thrown(self.throw_message(e))),
                        None => Ok(true),
                    };
                }
                GenNative::Threw => {
                    self.frames[top].ip = caller_ip;
                    return Err(self.gen_native_threw());
                }
            }
        }
        let entered = self.gen_enter_frame(idx, caller_ip, value_dst, done_dst, sent, delegate);
        // Count the step toward compiling the body.
        #[cfg(jit_native)]
        if entered && self.jit_fused_ok() {
            let (fid, base) = self.frames.last().map_or((0, 0), |f| (f.func, f.base));
            if self.jit.fn_state(fid) == crate::codegen::FN_COLD
                && self.jit_func_eligible(fid)
                && self.jit.record_and_should_compile(fid)
            {
                self.jit_compile_on_entry(fid, base);
            }
        }
        Ok(entered)
    }

    /// [`Self::gen_enter_inline`]'s frame, for a body the interpreter runs.
    #[inline]
    fn gen_enter_frame(
        &mut self,
        idx: u32,
        caller_ip: usize,
        value_dst: u16,
        done_dst: u16,
        sent: Value,
        delegate: bool,
    ) -> bool {
        if !gen_inline_enabled() {
            return false;
        }
        #[cfg(feature = "python")]
        if self.py_rt.is_some() {
            return false;
        }
        if gen_dispatch_inline_enabled() {
            if self.frames.len() >= MAX_FRAMES
                || (!self.gen_args_obj.is_empty() && self.gen_args_obj.contains_key(&idx))
                || (!self.closure_eval_scope.is_empty() && self.closure_eval_scope.contains_key(&idx))
            {
                return false;
            }
            let new_base = self.regs.len();
            // Fast single-lookup path: most resumed generators already have
            // `gen_inline_ok[fid] == 1` and fit inside existing `self.regs` capacity.
            let need_slow_check: (u32, usize) = if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
                let GenState::Suspended(resume_ip) = g.state else {
                    return false;
                };
                let fid = g.func;
                if resume_ip == usize::MAX {
                    return false;
                }
                let reg_count = g.regs.len();
                let fi = fid as usize;
                let ok_byte = self.gen_inline_ok.get(fi).copied().unwrap_or(0);
                if ok_byte == 2 {
                    return false;
                }
                let needed = new_base + reg_count;
                let cap_ok = needed <= self.regs.capacity() && {
                    #[cfg(jit_native)]
                    {
                        self.reg_capacity == 0 || needed <= self.reg_capacity
                    }
                    #[cfg(not(jit_native))]
                    {
                        true
                    }
                };
                if ok_byte == 1 && cap_ok {
                    let code: &[Instr] = &self.funcs[fi].code;
                    let (dst, mode_dst) = match code.get(resume_ip) {
                        Some(Instr::Yield { dst, .. }) => (*dst, u16::MAX),
                        Some(Instr::YieldDelegate { mode_dst, val_dst, .. }) => (*val_dst, *mode_dst),
                        Some(Instr::GenStart) => (u16::MAX, u16::MAX),
                        _ => return false,
                    };
                    let crate::heap::GeneratorData {
                        closure,
                        callee,
                        state,
                        regs,
                        handlers,
                        ..
                    } = &mut **g;
                    let (closure, callee) = (*closure, *callee);
                    *state = GenState::Running;
                    self.regs.extend_from_slice(regs);
                    let handlers = std::mem::take(handlers);
                    self.bump_regs_hw(needed);
                    if dst != u16::MAX {
                        self.regs[new_base + dst as usize] = sent;
                    }
                    if mode_dst != u16::MAX {
                        self.regs[new_base + mode_dst as usize] = Value::int(0);
                    }
                    let top = self.frames.len() - 1;
                    self.frames[top].ip = caller_ip;
                    self.frames.push(Frame {
                        super_done: delegate,
                        args_obj: u32::MAX,
                        eval_scope: u32::MAX,
                        arg_win: u32::MAX,
                        argc: done_dst,
                        is_eval: false,
                        construct_this: true,
                        gen: idx,
                        func: fid,
                        base: new_base,
                        ip: resume_ip + 1,
                        ret_dst: value_dst,
                        closure,
                        handlers,
                        new_target: Value::UNDEFINED,
                        callee,
                    });
                    return true;
                }
                (fid, reg_count)
            } else {
                return false;
            };
            let (fid, reg_count) = need_slow_check;
            if !self.gen_inline_fn_ok(fid) || self.regs_would_overflow(new_base + reg_count) {
                return false;
            }
        }
        let (fid, closure, resume_ip, reg_count, callee) = match self.heap.get(idx) {
            HeapObj::Generator(g) => match g.state {
                GenState::Suspended(ip) => (g.func, g.closure, ip, g.regs.len(), g.callee),
                _ => return false,
            },
            _ => return false,
        };
        if resume_ip == usize::MAX || self.frames.len() >= MAX_FRAMES || !self.gen_inline_fn_ok(fid) {
            return false;
        }
        // Past a `yield` (`sent` is its value), a `yield*` (which takes the
        // mode, next, and `sent` to forward), or the first step past
        // `GenStart`.
        let (dst, mode_dst) = match self.func(fid as usize).code.get(resume_ip) {
            Some(Instr::Yield { dst, .. }) => (*dst, u16::MAX),
            Some(Instr::YieldDelegate { mode_dst, val_dst, .. }) => (*val_dst, *mode_dst),
            Some(Instr::GenStart) => (u16::MAX, u16::MAX),
            _ => return false,
        };
        // A mapped `arguments` object or a direct eval's scope is re-linked
        // by the nested path.
        if (!self.gen_args_obj.is_empty() && self.gen_args_obj.contains_key(&idx))
            || (!self.closure_eval_scope.is_empty() && self.closure_eval_scope.contains_key(&idx))
        {
            return false;
        }
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + reg_count) {
            return false;
        }
        let handlers = match self.heap.get_mut(idx) {
            HeapObj::Generator(g) => {
                let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
                *state = GenState::Running;
                self.regs.extend_from_slice(regs);
                std::mem::take(handlers)
            }
            _ => return false,
        };
        self.bump_regs_hw(new_base + reg_count);
        if dst != u16::MAX {
            self.regs[new_base + dst as usize] = sent;
        }
        if mode_dst != u16::MAX {
            self.regs[new_base + mode_dst as usize] = Value::int(0);
        }
        let top = self.frames.len() - 1;
        self.frames[top].ip = caller_ip;
        self.frames.push(Frame {
            super_done: delegate,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: done_dst,
            is_eval: false,
            construct_this: true,
            gen: idx,
            func: fid,
            base: new_base,
            ip: resume_ip + 1,
            ret_dst: value_dst,
            closure,
            handlers,
            new_target: Value::UNDEFINED,
            callee,
        });
        true
    }

    /// The `yield` at `yield_ip` of a frame `gen_enter_inline` pushed: park
    /// it, and complete the consumer's step with `v`, not done.
    #[inline(never)]
    pub(crate) fn gen_yield_inline(&mut self, v: Value, yield_ip: usize) {
        let (value_dst, done_dst, delegate) = self.gen_park_inline(yield_ip);
        self.gen_inline_deliver(value_dst, done_dst, delegate, v, false);
    }

    /// Inlineable sibling of `gen_yield_inline` for `dispatch_body`'s native
    /// `Instr::Yield` fast path (Step 53A).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn gen_yield_inline_fast(&mut self, v: Value, yield_ip: usize) {
        let (value_dst, done_dst, delegate) = self.gen_park_inline(yield_ip);
        self.gen_inline_deliver(value_dst, done_dst, delegate, v, false);
    }

    /// The `yield*` suspension at `yield_ip` of a frame `gen_enter_inline`
    /// pushed: park it, and complete the consumer's step with `v`, not done.
    /// `raw`: `v` is the inner iterator's own result object, which a `yield*`
    /// consumer forwards as it is unless it reads as done now, and a `for-of`
    /// reads `done` and `value` from, as `IterNext` reads such a step.
    #[cold]
    #[inline(never)]
    pub(crate) fn gen_yield_delegate_inline(&mut self, v: Value, yield_ip: usize, raw: bool) -> Result<(), Thrown> {
        let (value_dst, done_dst, delegate) = self.gen_park_inline(yield_ip);
        if raw {
            return self.gen_inline_deliver_raw(value_dst, done_dst, delegate, v);
        }
        self.gen_inline_deliver(value_dst, done_dst, delegate, v, false);
        Ok(())
    }

    /// [`Self::gen_inline_deliver`] of a step that is not done and whose value
    /// is `v`, an inner iterator's own result object (`gen_yield_delegate_inline`).
    #[cold]
    #[inline(never)]
    fn gen_inline_deliver_raw(
        &mut self,
        value_dst: u16,
        done_dst: u16,
        delegate: bool,
        v: Value,
    ) -> Result<(), Thrown> {
        let top = self.frames.len() - 1;
        // The consumer's position is in its frame alone here, and a call a
        // compiled accessor makes records its own return position in the top
        // frame: keep it across the Gets.
        let ip = self.frames[top].ip;
        if !delegate {
            // A `next()` call answers with the inner result object itself.
            if done_dst == GEN_STEP_OBJECT {
                let base = self.frames[top].base;
                self.regs[base + value_dst as usize] = v;
                self.frames[top].ip += 1;
                return Ok(());
            }
            let base = self.frames[top].base;
            let step = self.iter_step_result(base, v, value_dst, done_dst);
            self.frames[top].ip = ip;
            step?;
            self.frames[top].ip += 1;
            return Ok(());
        }
        let step = self.raw_step_complete(v);
        self.frames[top].ip = ip;
        if let Some(val) = step? {
            self.gen_inline_deliver(value_dst, done_dst, delegate, val, true);
            return Ok(());
        }
        self.gen_inline_deliver(value_dst, done_dst, delegate, v, false);
        self.pending_yield_raw = true;
        Ok(())
    }

    /// Pop the top frame, which `gen_enter_inline` pushed, and park its
    /// generator suspended at `yield_ip` as `gen_resume_step` parks it: its
    /// window and handlers. Returns the frame's step registers and whether
    /// its consumer is a `yield*`.
    #[inline]
    fn gen_park_inline(&mut self, yield_ip: usize) -> (u16, u16, bool) {
        let f = self.frames.pop().unwrap();
        let idx = f.gen;
        if f.eval_scope != u32::MAX {
            self.heap.clear_leaf(idx);
            self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, idx, f.eval_scope);
        }
        if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
            let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
            *state = GenState::Suspended(yield_ip);
            let src = &self.regs[f.base..];
            if gen_fast_pipeline_enabled() && regs.len() == src.len() {
                crate::vm::copy_window(regs, src);
            } else {
                regs.clear();
                regs.extend_from_slice(src);
            }
            *handlers = f.handlers;
        }
        self.regs.truncate(f.base);
        // Nursery barrier: the parked window may hold young values (as at
        // `gen_resume_step`'s park).
        self.heap.write_barrier(idx);
        (f.ret_dst, f.argc, f.super_done)
    }

    /// The return of generator `idx`'s frame (window at `base`, step
    /// registers `value_dst`/`done_dst`, a `yield*` consumer if `delegate`),
    /// which `gen_enter_inline` pushed and `pop_frame_with` popped: the
    /// generator completes with `ret`, and so does the consumer's step.
    #[cold]
    #[inline(never)]
    pub(crate) fn gen_return_inline(
        &mut self,
        base: usize,
        idx: u32,
        value_dst: u16,
        done_dst: u16,
        delegate: bool,
        ret: Value,
    ) {
        self.regs.truncate(base);
        self.gen_complete(idx);
        self.gen_inline_deliver(value_dst, done_dst, delegate, ret, true);
    }

    /// Generator `idx` has completed (returned, or a throw left its body):
    /// nothing is parked any more.
    pub(crate) fn gen_complete(&mut self, idx: u32) {
        let spare = if let HeapObj::Generator(g) = self.heap.get_mut(idx) {
            let crate::heap::GeneratorData { state, regs, handlers, .. } = &mut **g;
            *state = GenState::Completed;
            handlers.clear();
            std::mem::take(regs)
        } else {
            Vec::new()
        };
        self.give_activation_regs(spare);
    }

    /// Complete the top frame's `IterNext`, its `next()` call (`done_dst`
    /// [`GEN_STEP_OBJECT`]: the result object into `value_dst`), or its
    /// `IterDelegate` if `delegate` (at its `ip`), with a step of the
    /// generator it resumed in this loop, and move the frame past it. A
    /// `yield*` step that is not done is yielded on as a value, as
    /// `generator_delegate_step` makes it.
    #[inline]
    fn gen_inline_deliver(&mut self, value_dst: u16, done_dst: u16, delegate: bool, v: Value, done: bool) {
        let top = self.frames.len() - 1;
        let base = self.frames[top].base;
        if done_dst == GEN_STEP_OBJECT {
            let r = self.iter_result(v, done);
            self.regs[base + value_dst as usize] = r;
            self.frames[top].ip += 1;
            return;
        }
        self.regs[base + value_dst as usize] = v;
        self.regs[base + done_dst as usize] = Value::bool(done);
        if delegate {
            let (fid, ip) = (self.frames[top].func, self.frames[top].ip);
            if let Instr::IterDelegate { ret_dst, .. } = self.func(fid as usize).code[ip] {
                self.regs[base + ret_dst as usize] = Value::FALSE;
            }
            self.pending_yield_raw = false;
        }
        self.frames[top].ip += 1;
    }

    /// Build an iterator-result object `{ value, done }` (insertion order matches
    /// the spec / node).
    /// Read `(value, done)` straight out of a result object that is EXACTLY the
    /// one `iter_result` builds — two own data properties, `value` then `done`,
    /// no accessors, no prototype involvement.
    ///
    /// `None` for anything else, and the caller falls back to two `get_prop`s.
    /// The check is against the map, not an assumption about the caller: `yield*`
    /// returns the inner iterator's result VERBATIM (spec GeneratorYield), so a
    /// generator's `next` can hand back an arbitrary user object whose `value`
    /// and `done` may be accessors, inherited, or in the other order.
    pub(crate) fn iter_result_unwrap(&self, res: Value) -> Option<(Value, Value)> {
        if !res.is_heap() {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(res.heap_index()) else {
            return None;
        };
        if gen_fast_pipeline_enabled()
            && self
                .iter_result_shape
                .is_some_and(|s| s != crate::shape::DICT && m.shape() == s)
            && !m.has_holes()
            && !m.may_deviate_attrs()
            && m.slot_len() == 2
        {
            return Some((m.val_at(0), m.val_at(1)));
        }
        if m.slot_len() != 2
            || m.has_holes()
            || m.key_at(0) != "value"
            || m.key_at(1) != "done"
            || m.attr_at(0).accessor
            || m.attr_at(1).accessor
        {
            return None;
        }
        Some((m.val_at(0), m.val_at(1)))
    }

    /// CreateIterResultObject: `{value, done}`, an ordinary object with two
    /// data properties in that order.
    ///
    /// Allocated as an object literal is (`Heap::alloc_finalized`: a pooled
    /// shell, the values in a slab cell) from one process-wide key plan and
    /// the shape the two appends reach (`iter_result_shape`): each result
    /// used to build a fresh map around a value vector and drop whatever its
    /// slot last held, for every `next()` of every iterator.
    pub(crate) fn iter_result(&mut self, value: Value, done: bool) -> Value {
        if !crate::bytecode::static_key_plans_enabled() {
            let mut map = ObjMap::new();
            map.set("value", value);
            map.set("done", Value::bool(done));
            return self.alloc_object_current_realm(map);
        }
        static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> =
            std::sync::OnceLock::new();
        let plan = crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &["value", "done"]);
        let shape = match self.iter_result_shape {
            Some(shape) => shape,
            None => {
                let data = crate::shape::attr_bits(true, true, true, false);
                let shape = crate::shape::add(crate::shape::add(crate::shape::EMPTY, "value", data), "done", data);
                self.iter_result_shape = Some(shape);
                shape
            }
        };
        let idx = self.heap.alloc_finalized_static(plan, &[value, Value::bool(done)], shape);
        self.adopt_current_realm_object(idx)
    }

    // ── promises / microtasks ──

    pub(crate) fn alloc_promise(&mut self) -> u32 {
        self.alloc_promise_state(PromiseState::Pending, Value::UNDEFINED)
    }

    /// Both constructors publish a fresh promise before it has subscribers.
    fn alloc_promise_state(&mut self, state: PromiseState, result: Value) -> u32 {
        let promise = self.heap.alloc_built(|| HeapObj::Promise {
            state,
            result,
            reactions: Reactions::None,
            handled: false,
        });
        self.realm_born(promise, self.promise_proto);
        promise
    }

    /// Try to allocate the result of intrinsic `Promise.resolve(primitive)`
    /// directly in its final state. The release-mode heap check lives here—not
    /// only at JIT/interpreter call sites—so a future caller cannot accidentally
    /// bypass thenable lookup/adoption or omit a write barrier for a heap Value.
    /// There is no observable pending interval for an accepted input: the
    /// promise is fresh, the value cannot be a thenable, and no reaction can
    /// exist until after this call returns.
    #[inline]
    pub(crate) fn try_alloc_fulfilled_primitive_promise(&mut self, value: Value) -> Option<u32> {
        if value.is_heap() || !promise_resolve_direct_enabled() {
            return None;
        }
        Some(self.alloc_promise_state(PromiseState::Fulfilled, value))
    }

    /// Settle a pending promise (no-op if already settled — the one-shot guard
    /// covers double-resolve / resolve-then-reject / race losers), scheduling its
    /// matching reactions as microtasks.
    pub(crate) fn settle(&mut self, p: u32, state: PromiseState, val: Value) {
        // Nursery barrier + B6 oracle: docs/archive/NURSERY_DESIGN.md §1 case 5 —
        // resolving an old promise with a young value.
        if val.is_heap() {
            self.store_barrier(crate::heap::gcoracle::PROMISE_SETTLE, p, val);
        }
        let (reactions, unhandled) = match self.heap.get_mut(p) {
            HeapObj::Promise {
                state: s,
                result,
                reactions,
                handled,
            } => {
                if *s != PromiseState::Pending {
                    return;
                }
                *s = state;
                *result = val;
                // A fulfilled promise with no subscribers is complete. A
                // rejection still needs the host's unhandled-rejection hooks.
                if state == PromiseState::Pending
                    || (state == PromiseState::Fulfilled && reactions.is_empty())
                {
                    return;
                }
                // A chain link has one ordinary reaction. Queue it directly
                // from the inline record, dropping both handlers together.
                // Keep the same FIFO turn and the drain's per-job GC poll.
                #[cfg(not(feature = "meter-only"))]
                if state == PromiseState::Fulfilled {
                    if let Reactions::One(r) = reactions {
                        if !r.is_async && !r.is_combinator_all {
                            let job = Microtask::Reaction {
                                callback: r.on_fulfilled,
                                arg: val,
                                dependent: r.dependent,
                                kind: ReactionKind::Fulfill,
                                finally: r.finally,
                            };
                            *reactions = Reactions::None;
                            self.microtasks.push_back(job);
                            return;
                        }
                    }
                }
                // Both handlers of every subscription leave together. The two
                // parallel Vecs used to drain only the MATCHING one, so a settled
                // promise kept its opposite-kind reactions -- and the GC kept
                // tracing their callbacks and dependents -- for the rest of its
                // life. One list cannot express that, so it also goes away.
                (
                    std::mem::take(reactions),
                    state == PromiseState::Rejected && !*handled,
                )
            }
            _ => return,
        };
        // HostPromiseRejectionTracker(promise, "reject"), narrowed to the
        // rejections a running job THREW and kept only for the Test262 host
        // report (see `reject_thrown_job` and `report_unhandled_errors`).
        if unhandled && self.report_unhandled && self.rejecting_thrown_job {
            self.unhandled_rejections.push(p);
        }
        // The host's tracker (#77) hears of every one; the next checkpoint
        // drops those that gained a handler by then.
        if unhandled && self.track_rejections {
            self.pending_rejections.push(p);
        }
        let kind = if state == PromiseState::Fulfilled {
            ReactionKind::Fulfill
        } else {
            ReactionKind::Reject
        };
        for r in reactions.as_slice() {
            if r.is_combinator_all {
                debug_assert!(r.on_fulfilled.is_int() && r.on_fulfilled.as_int() >= 0);
                debug_assert!(matches!(self.heap.get(r.dependent), HeapObj::Combinator(_)));
                match kind {
                    ReactionKind::Fulfill => {
                        self.queue_all_fulfillment(r.dependent, r.on_fulfilled.as_int() as u32, val);
                    }
                    ReactionKind::Reject => {
                        // Admission proves `on_rejected` is the intrinsic
                        // capability resolver. Keep the ordinary Reaction job
                        // shape and result-promise dependent for exact ordering.
                        let dependent = match self.heap.get(r.dependent) {
                            HeapObj::Combinator(c) => c.result,
                            _ => r.dependent,
                        };
                        self.microtasks.push_back(Microtask::Reaction {
                            callback: r.on_rejected,
                            arg: val,
                            dependent,
                            kind,
                            finally: false,
                        });
                    }
                }
            } else if r.is_async {
                // `dependent` is a suspended async activation; resume it with the
                // value (fulfill) or by throwing the reason in (reject).
                let input = match kind {
                    ReactionKind::Fulfill => Resume::Value(val),
                    ReactionKind::Reject => Resume::Throw(val),
                };
                self.microtasks.push_back(Microtask::AsyncResume {
                    activation: r.dependent,
                    input,
                });
            } else {
                self.microtasks.push_back(Microtask::Reaction {
                    callback: match kind {
                        ReactionKind::Fulfill => r.on_fulfilled,
                        ReactionKind::Reject => r.on_rejected,
                    },
                    arg: val,
                    dependent: r.dependent,
                    kind,
                    finally: r.finally,
                });
            }
        }
    }

    /// Hand out a fresh CreateResolvingFunctions [[AlreadyResolved]] record id
    /// (shared by the resolve+reject `BoundResolver`s of one pair).
    pub(crate) fn new_resolver_pair(&mut self) -> u32 {
        let id = self.resolver_pair_next;
        self.resolver_pair_next += 1;
        id
    }

    /// Consume a pair's [[AlreadyResolved]] record: true the FIRST time either
    /// function of the pair fires, false (spec no-op) for every later call.
    /// `pair == 0` (untracked internal resolvers) always fires.
    pub(crate) fn resolver_pair_fire(&mut self, pair: u32) -> bool {
        if pair == 0 {
            return true;
        }
        let (word, bit) = ((pair >> 6) as usize, 1u64 << (pair & 63));
        if word >= self.resolved_pairs.len() {
            self.resolved_pairs.resize(word + 1, 0);
        }
        let w = &mut self.resolved_pairs[word];
        let first = *w & bit == 0;
        *w |= bit;
        first
    }

    /// %Promise.prototype%'s `then`/`constructor` are still the pristine
    /// intrinsic data properties, and %Promise%[@@species] is still the
    /// intrinsic getter — the shared half of the plain-promise fast-lane
    /// gates (instance-independent).
    ///
    /// Answered from the resolved slots when they are warm (version compares
    /// + slot reads — see [`PromisePristineSlots`]); a cold or invalidated
    /// cache re-runs the full scan once and re-resolves. Single-realm by
    /// construction: both the cache and the full proof only ever describe the
    /// MAIN realm's `promise_proto`/`promise_ctor_intrinsic` anchors — a
    /// createRealm/ShadowRealm child's promise carries the child's prototype
    /// and already fails the callers' instance checks before reaching here.
    pub(crate) fn promise_proto_pristine(&mut self) -> bool {
        if self.promise_proto == 0 || self.promise_ctor_intrinsic == 0 {
            return false;
        }
        if !promise_slot_cache_enabled() {
            return self.promise_pristine_resolve_slots().is_some();
        }
        if let Some(known) = self.promise_pristine_from_slots() {
            return known;
        }
        // Cold cache, or a guarded version moved: run the full proof and
        // capture the slots for the next call. `None` (not pristine) leaves
        // every call on the full proof — exactly the pre-cache behavior, and
        // those calls take the generic promise paths anyway.
        let slots = self.promise_pristine_resolve_slots();
        self.promise_pristine_slots = slots;
        slots.is_some()
    }

    /// Whether `callee` is %Promise.prototype.then% as the last proof of
    /// `promise_proto_pristine` read it.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn is_promise_then(&self, callee: u64) -> bool {
        self.promise_pristine_slots.as_ref().is_some_and(|c| c.then_val.bits() == callee)
    }

    /// `p.then` of a promise nothing was changed about, nor its prototype.
    #[cfg(jit_native)]
    pub(crate) fn promise_then_read(&mut self, idx: u32) -> Option<Value> {
        if !self.promise_plain_unobservable(idx) {
            return None;
        }
        self.promise_pristine_slots.as_ref().map(|c| c.then_val)
    }

    /// Answer the pristine question from the resolved slots: `Some(answer)`
    /// when the guards hold, `None` when the cache is cold or a guarded
    /// object's version moved (the caller then re-runs the full proof).
    ///
    /// A matching version proves the slot INDICES still name their keys (all
    /// structural mutation bumps — key add/delete, defineProperty, replace,
    /// GC reuse). What versions do NOT guard is re-read on every call: an
    /// in-place `vals[i] = v` data write deliberately bumps nothing
    /// (access.rs: "no shape change, so no version bump"), so the accessor
    /// bit and the value identity at each slot are always read fresh —
    /// `Promise.prototype.then = f` is observed on the very next call.
    #[inline]
    fn promise_pristine_from_slots(&self) -> Option<bool> {
        let c = self.promise_pristine_slots.as_ref()?;
        if self.heap.version_of(self.promise_proto) != c.proto_version
            || self.heap.version_of(self.promise_ctor_intrinsic) != c.ctor_version
        {
            return None;
        }
        let m = match self.heap.get(self.promise_proto) {
            HeapObj::Object(m) => m,
            // Unreachable under a matching version (`Heap::replace` bumps) —
            // decline to the full proof rather than reason about it.
            _ => return None,
        };
        let (ts, cs) = (c.then_slot as usize, c.ctor_slot as usize);
        // Version equality pins slot indices. Ordinary writes may still
        // change values without a bump. Check their bits on every read.
        let lean = pristine_lean_enabled();
        let ok = if lean {
            m.val_get(ts)? == c.then_val
                && m.val_get(cs)? == c.ctor_val
                && !m.is_accessor_at(ts)
                && !m.is_accessor_at(cs)
        } else {
            if m.key_get(ts)? != "then" || m.key_get(cs)? != "constructor" {
                return None;
            }
            !m.attr_at(ts).accessor
                && m.val_at(ts).is_heap()
                && m.val_at(ts).heap_index() == self.promise_then_intrinsic
                && !m.attr_at(cs).accessor
                && m.val_at(cs).is_heap()
                && m.val_at(cs).heap_index() == self.promise_ctor_intrinsic
        };
        if !ok {
            // An in-place assignment can also restore the prior values.
            return Some(false);
        }
        let HeapObj::Object(mc) = self.heap.get(self.promise_ctor_intrinsic) else {
            return None;
        };
        let s = c.species_slot as usize;
        let getter_ok = if lean {
            mc.val_get(s)? == c.species_val && mc.is_accessor_at(s)
        } else {
            mc.key_get(s)? == "@@species" && mc.attr_at(s).accessor && mc.val_at(s) == c.species_val
        };
        if !getter_ok || self.heap.version_of(c.species_val.heap_index()) != c.getter_version
        {
            // A different getter could itself be intrinsic. Re-prove it.
            return None;
        }
        Some(true)
    }

    /// Capture the slot indices and versions only after proving all three
    /// intrinsic properties. The uncached mode uses this same proof.
    fn promise_pristine_resolve_slots(&self) -> Option<PromisePristineSlots> {
        let m = match self.heap.get(self.promise_proto) {
            HeapObj::Object(m) => m,
            _ => return None,
        };
        let intrinsic_slot = |key: &str, target: u32| {
            m.pos(key).filter(|&i| {
                !m.attr_at(i).accessor
                    && m.val_at(i).is_heap()
                    && m.val_at(i).heap_index() == target
            })
        };
        let then_slot = intrinsic_slot("then", self.promise_then_intrinsic)?;
        let ctor_slot = intrinsic_slot("constructor", self.promise_ctor_intrinsic)?;
        let mc = match self.heap.get(self.promise_ctor_intrinsic) {
            HeapObj::Object(mc) => mc,
            _ => return None,
        };
        // A missing own property may expose an inherited species getter.
        let species = mc.pos("@@species")?;
        let species_val = mc.val_at(species);
        if !mc.is_accessor_at(species)
            || !species_val.is_heap()
            || !matches!(self.heap.get(species_val.heap_index()),
                        HeapObj::Native(id) if *id == native::SPECIES_GET)
        {
            return None;
        }
        Some(PromisePristineSlots {
            proto_version: self.heap.version_of(self.promise_proto),
            ctor_version: self.heap.version_of(self.promise_ctor_intrinsic),
            then_slot: then_slot as u32,
            ctor_slot: ctor_slot as u32,
            species_slot: species as u32,
            getter_version: self.heap.version_of(species_val.heap_index()),
            then_val: m.val_at(then_slot),
            ctor_val: m.val_at(ctor_slot),
            species_val,
        })
    }

    /// True when promise `idx` is PLAIN for the TICK-NEUTRAL fast lanes
    /// (PerformPromiseThen's SpeciesConstructor skip, Await's PromiseResolve
    /// pass-through, the Promise.all element lane): a native HeapObj::Promise
    /// whose [[Prototype]] is exactly %Promise.prototype% (the heap default,
    /// or an explicit proto_of entry pointing there), with no own
    /// `then`/`constructor`, on a pristine prototype/constructor
    /// (`promise_proto_pristine`). Every Get those paths would perform is
    /// then unobservable and yields the intrinsic. NOTE: unlike the (defunct)
    /// resolve-adoption skip, the fast lanes gated on THIS predicate perform
    /// the same number of ticks as the generic paths.
    pub(crate) fn promise_plain_unobservable(&mut self, idx: u32) -> bool {
        self.promise_instance_plain(idx) && self.promise_proto_pristine()
    }

    /// The instance half of [`Vm::promise_plain_unobservable`]: a native
    /// promise whose [[Prototype]] is %Promise.prototype% and that has no own
    /// `then` or `constructor`. A caller that already holds
    /// `promise_proto_pristine()` for a stretch in which no user code runs
    /// needs only this for each promise of the stretch.
    pub(crate) fn promise_instance_plain(&self, idx: u32) -> bool {
        if !matches!(self.heap.get(idx), HeapObj::Promise { .. }) {
            return false;
        }
        match self.proto_of.get_copied(idx) {
            // Absent ⇒ the HeapObj::Promise default, %Promise.prototype%.
            None => {}
            Some(p) if p.is_heap() && p.heap_index() == self.promise_proto => {}
            _ => return false,
        }
        !self
            .arr_props
            .get(&idx)
            .is_some_and(|m| m.pos("then").is_some() || m.pos("constructor").is_some())
    }

    /// JS `[[Resolve]]`: a thenable/Promise value is ADOPTED (p forwards when it
    /// settles); a self-resolution rejects with a TypeError; else fulfill.
    pub(crate) fn resolve(&mut self, p: u32, value: Value) {
        if value.is_heap() {
            if value.heap_index() == p {
                let e =
                    self.alloc_error_from_message("TypeError: Chaining cycle detected for promise");
                self.reject(p, e);
                return;
            }
            // Native promises also use the thenable job. Even an intrinsic
            // then must run at its FIFO turn, including the species lookup.
            // Thenable adoption (the Promise resolve function, steps 8-12): an
            // object with a callable `then` is adopted — defer
            // `then.call(value, resolveFn, rejectFn)` to a microtask (spec ordering).
            // A throwing `then` GETTER rejects the promise.
            if self.is_object_value(value) && !self.array_then_absent(value) && !self.object_then_absent(value) {
                // A `then` getter runs code, which may collect, and `value`
                // and `p` may be held by nothing but this call (an async
                // function's return value, its frame already popped): root
                // both across the Get, as B214 roots a combinator's values.
                let rooted = self.host_result_roots.len();
                self.host_result_roots.extend([value, Value::heap(p)]);
                let got = self.get_prop(value, "then");
                self.host_result_roots.truncate(rooted);
                let then = match got {
                    Ok(t) => t,
                    Err(Thrown(msg)) => {
                        let e = match self.pending_throw.take() {
                            Some(v) => v,
                            None => self.alloc_error_from_message(&msg),
                        };
                        self.reject(p, e);
                        return;
                    }
                };
                if self.is_callable(then) {
                    self.microtasks.push_back(Microtask::ThenableJob {
                        thenable: value,
                        then,
                        promise: p,
                        resolve: Value::UNDEFINED,
                        reject: Value::UNDEFINED,
                    });
                    return;
                }
            }
        }
        self.settle(p, PromiseState::Fulfilled, value);
    }

    /// One step of a `for await` loop, or of an async generator's `yield*`:
    /// instruction `i` of the frame `frame_idx`, its window at `base`, for the
    /// interpreter and a compiled body (`jit_async_iter_op`). `true`: the
    /// `Await` after it, `next`, is done too.
    #[inline(never)]
    pub(crate) fn async_iter_op(&mut self, base: usize, frame_idx: usize, i: &Instr, next: Option<&Instr>) -> Result<bool, Thrown> {
        match *i {
            Instr::GetAsyncIterator { dst, src, sync_dst } => {
                let s = self.get(base, src);
                let (it, is_sync) = self.get_async_iterator(s)?;
                self.set(base, dst, it);
                self.set(base, sync_dst, Value::bool(is_sync));
            }
            Instr::ForAwaitNext { dst, iter, idx, next: method, sync } => {
                if let Some(done) = self.async_gen_step_awaited(base, frame_idx, [dst, iter, method], Value::UNDEFINED, next) {
                    return Ok(done);
                }
                let step = self.async_iter_next(base, dst, iter, idx, method, &[]);
                if self.get(base, sync) != Value::TRUE {
                    self.set(base, dst, step?);
                    return Ok(false);
                }
                // Two jobs come between here and the loop's next instruction:
                // the unwrap, and the `await` of its promise. With no other job
                // waiting they are the next two, as in `await_continue_in_place`.
                if let Some(&Instr::Await { dst: r, val }) = next {
                    if val == dst
                        && frame_idx == self.async_inline_frame
                        && self.async_inline_budget != 0
                        && self.microtasks.is_empty()
                        && self.protos_then_absent()
                    {
                        if let Some((step, (value, settled, done))) =
                            step.as_ref().ok().and_then(|&s| Some((s, self.settled_iter_result(s)?)))
                        {
                            self.async_inline_budget -= 1;
                            asyncstats::inline_await();
                            let same = settled.bits() == value.bits() && (done == Value::TRUE || done == Value::FALSE);
                            let result = if same {
                                step
                            } else {
                                let done = self.truthy(done);
                                self.iter_result(settled, done)
                            };
                            self.set(base, r, result);
                            return Ok(true);
                        }
                    }
                }
                let it = self.get(base, iter);
                let p = self.wrap_sync_step(step, it, true);
                self.set(base, dst, p);
            }
            Instr::AsyncIterNextStep { dst, iter, idx, sent, next_fn, sync } => {
                let sent = self.get(base, sent);
                if let Some(done) = self.async_gen_step_awaited(base, frame_idx, [dst, iter, next_fn], sent, next) {
                    return Ok(done);
                }
                let step = self.async_iter_next(base, dst, iter, idx, next_fn, &[sent]);
                let step = if self.get(base, sync) == Value::TRUE {
                    let it = self.get(base, iter);
                    self.wrap_sync_step(step, it, true)
                } else {
                    step?
                };
                self.set(base, dst, step);
            }
            Instr::AsyncIterThrowStep { dst, has_dst, iter, exc, sync } => {
                let (it, e) = (self.get(base, iter), self.get(base, exc));
                let sync = self.get(base, sync) == Value::TRUE;
                // GetMethod(iterator, "throw"): a poisoned getter propagates.
                let step = match self.iter_method(it, "throw") {
                    Ok(Some(m)) => self.call_value(m, it, &[e]),
                    Ok(None) if !sync => {
                        self.set(base, has_dst, Value::FALSE);
                        return Ok(false);
                    }
                    // %AsyncFromSyncIteratorPrototype%.throw, step 7: the sync
                    // iterator is closed first, and a failing close wins.
                    Ok(None) => self.iterator_close(it).and(Err(Thrown::from_static(
                        "TypeError: The iterator does not provide a 'throw' method.",
                    ))),
                    Err(t) => Err(t),
                };
                let step = if sync { self.wrap_sync_step(step, it, true) } else { step? };
                self.set(base, dst, step);
                self.set(base, has_dst, Value::TRUE);
            }
            Instr::AsyncIterReturnStep { dst, has_dst, iter, ret, sync } => {
                let (it, r) = (self.get(base, iter), self.get(base, ret));
                // `ret == dst`: AsyncIteratorClose's bare call.
                let args: &[Value] = if ret == dst { &[] } else { &[r] };
                let sync = self.get(base, sync) == Value::TRUE;
                let step = match self.iter_method(it, "return") {
                    Ok(Some(m)) => self.call_value(m, it, args),
                    Ok(None) if sync => {
                        // Awaited, as the promise made of it would be.
                        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
                        let p = self.iter_result(value, true);
                        self.set(base, dst, p);
                        self.set(base, has_dst, Value::TRUE);
                        return Ok(false);
                    }
                    Ok(None) => {
                        self.set(base, has_dst, Value::FALSE);
                        return Ok(false);
                    }
                    Err(t) => Err(t),
                };
                let step = if sync { self.wrap_sync_step(step, it, false) } else { step? };
                self.set(base, dst, step);
                self.set(base, has_dst, Value::TRUE);
            }
            Instr::RequireObject { val } => {
                self.require_iter_result(self.get(base, val))?;
            }
            _ => debug_assert!(false, "not an async iteration step"),
        }
        Ok(false)
    }

    /// `next(...args)` of the async iteration whose iterator, cursor and `next`
    /// method are in the window at `base`: what it returned, or the step of a
    /// built-in iterable (`get_async_iterator` left it as itself) as a result
    /// object. `scratch` is a register the caller writes next.
    pub(crate) fn async_iter_next(
        &mut self,
        base: usize,
        scratch: u16,
        iter: u16,
        idx: u16,
        next: u16,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        let (it, method) = (self.get(base, iter), self.get(base, next));
        if !it.is_heap() {
            return Err(Thrown::join3("TypeError: ", &self.display(it), " is not iterable"));
        }
        let native = match method.is_heap().then(|| self.heap.get(method.heap_index())) {
            Some(HeapObj::Native(id)) => *id,
            _ => 0,
        };
        let i = it.heap_index();
        match self.heap.get(i) {
            HeapObj::AsyncGenerator(_) if native == crate::vm::native::ASYNCGEN_NEXT => {
                Ok(self.async_generator_method(i, "next", args).unwrap_or(Value::UNDEFINED))
            }
            HeapObj::Generator(_) if native == crate::vm::native::GEN_NEXT => {
                Ok(self.generator_method(i, "next", args)?.unwrap_or(Value::UNDEFINED))
            }
            HeapObj::Array(_)
            | HeapObj::Str(_)
            | HeapObj::Cons { .. }
            | HeapObj::TypedArray { .. }
            | HeapObj::Map { .. }
            | HeapObj::Set(_) => {
                // The method's register, which nothing else reads here, takes
                // the step's `done`.
                self.iter_next_step(base, it, scratch, next, idx, u16::MAX, false)?;
                let done = self.get(base, next) == Value::TRUE;
                self.set(base, next, Value::UNDEFINED);
                let value = if done { Value::UNDEFINED } else { self.get(base, scratch) };
                Ok(self.iter_result(value, done))
            }
            _ if self.is_callable(method) => self.call_value(method, it, args),
            _ => Err(Thrown::from_static("TypeError: the iterator's 'next' is not a function")),
        }
    }

    /// `iter.next(sent)` and the `Await` after it (`next`) for an async
    /// generator with the intrinsic `next`, when no other job is waiting.
    ///
    /// The step's own awaits and the caller's then follow each other in the
    /// job queue with nothing in between, so the body runs here up to its
    /// `yield` and the caller goes on with the result, without a request, a
    /// promise or a suspension (see [`Self::await_continue_in_place`]).
    /// `Some(true)`: done, the `Await` included. `Some(false)`: something came
    /// between, and the register has the promise to await. `None`: not run.
    fn async_gen_step_awaited(
        &mut self,
        base: usize,
        frame_idx: usize,
        [dst, iter, method]: [u16; 3],
        sent: Value,
        next: Option<&Instr>,
    ) -> Option<bool> {
        let Some(&Instr::Await { dst: result, val }) = next else { return None };
        if val != dst
            || frame_idx != self.async_inline_frame
            || self.async_inline_budget == 0
            || !self.microtasks.is_empty()
        {
            return None;
        }
        let (it, method) = (self.get(base, iter), self.get(base, method));
        if !it.is_heap()
            || !method.is_heap()
            || !matches!(self.heap.get(method.heap_index()), HeapObj::Native(crate::vm::native::ASYNCGEN_NEXT))
        {
            return None;
        }
        let g = it.heap_index();
        match self.heap.get(g) {
            HeapObj::AsyncGenerator(s) if s.queue.is_empty() && !s.awaiting_return => {
                let GenState::Suspended(ip) = s.state else { return None };
                if !matches!(
                    self.func(s.func as usize).code.get(ip),
                    Some(Instr::GenStart | Instr::Yield { .. } | Instr::AsyncYieldDelegate { .. })
                ) {
                    return None;
                }
            }
            _ => return None,
        }
        let (budget, me) = (self.async_inline_budget, self.async_inline_activation);
        let stop = self.async_gen_run(g, Resume::Value(sent), true)?;
        (self.async_inline_frame, self.async_inline_activation) = (frame_idx, me);
        // Requests the body made of its own generator come after this one.
        let queued = matches!(self.heap.get(g), HeapObj::AsyncGenerator(s) if !s.queue.is_empty());
        if let AsyncGenStop::Yield(v) | AsyncGenStop::Done(v) = stop {
            if !queued && self.async_inline_budget != 0 && self.microtasks.is_empty() && self.protos_then_absent() {
                self.async_inline_budget -= 1;
                asyncstats::inline_await();
                let r = self.iter_result(v, matches!(stop, AsyncGenStop::Done(_)));
                self.set(base, result, r);
                return Some(true);
            }
        }
        let p = self.alloc_promise();
        self.set(base, dst, Value::heap(p));
        if let AsyncGenStop::Await(v) = stop {
            self.heap.write_barrier(g);
            if let HeapObj::AsyncGenerator(s) = self.heap.get_mut(g) {
                s.queue.push_front(crate::heap::AsyncGenRequest { kind: 0, arg: sent, promise: p });
            }
            if !std::mem::take(&mut self.await_subscribed) {
                self.await_operand(v, g);
            }
            self.service_deferred_async_gen();
            return Some(false);
        }
        self.async_gen_settle(p, stop);
        if queued {
            if budget == self.async_inline_budget {
                // The caller has yet to await: the next request goes first.
                self.async_gen_service_queue(g);
            } else {
                // The caller was waiting when the body got here, so its job is
                // ahead of the next request: suspend it first.
                self.async_inline_budget = 0;
                self.async_gen_deferred = g;
            }
        }
        Some(false)
    }

    /// Go on with the requests [`Self::async_gen_step_awaited`] left for when
    /// its caller has suspended.
    #[inline]
    fn service_deferred_async_gen(&mut self) {
        if self.async_gen_deferred != u32::MAX {
            let g = std::mem::replace(&mut self.async_gen_deferred, u32::MAX);
            self.async_gen_service_queue(g);
        }
    }

    /// Settle the promise of a request with how its step ended.
    fn async_gen_settle(&mut self, p: u32, stop: AsyncGenStop) {
        match stop {
            AsyncGenStop::Yield(v) | AsyncGenStop::Done(v) => {
                let r = self.iter_result(v, matches!(stop, AsyncGenStop::Done(_)));
                self.resolve_fresh_promise(p, r);
            }
            AsyncGenStop::Threw(e) => self.reject_thrown_job(p, e),
            AsyncGenStop::Await(_) => {}
        }
    }

    /// GetMethod(it, name) of an iterator's optional method.
    fn iter_method(&mut self, it: Value, name: &str) -> Result<Option<Value>, Thrown> {
        // As `iterator_close_inner`: a built-in iterable walked as itself has
        // no method that its iterator would inherit.
        if matches!(
            self.heap.get(it.heap_index()),
            HeapObj::Array(_)
                | HeapObj::Str(_)
                | HeapObj::Cons { .. }
                | HeapObj::TypedArray { .. }
                | HeapObj::Map { .. }
                | HeapObj::Set(_)
        ) && !self.has_own_property(it, name)
        {
            return Ok(None);
        }
        let m = self.get_member(it, name, it)?;
        if m.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable(m) {
            return Err(Thrown::join3("TypeError: the iterator's '", name, "' is not a function"));
        }
        Ok(Some(m))
    }

    /// What a method of the async wrapper of the sync iterator `it` returns:
    /// a promise of `step`'s result object with its value awaited, or rejected
    /// with what went wrong. `closes` as for [`Self::async_from_sync_result`].
    fn wrap_sync_step(&mut self, step: Result<Value, Thrown>, it: Value, closes: bool) -> Value {
        match step.and_then(|v| self.require_iter_result(v)) {
            Ok(v) => self.async_from_sync_result(v, it, closes),
            Err(t) => self.rejected_promise(t),
        }
    }

    /// IteratorNext's check of what a step gave.
    fn require_iter_result(&self, v: Value) -> Result<Value, Thrown> {
        if self.is_object_value(v) {
            return Ok(v);
        }
        Err(Thrown::from_static("TypeError: iterator result is not an object"))
    }

    /// A promise rejected with what `t` threw.
    fn rejected_promise(&mut self, t: Thrown) -> Value {
        let reason = match self.pending_throw.take() {
            Some(v) => v,
            None => self.error_from_thrown(&t.0),
        };
        let p = self.alloc_promise();
        self.reject(p, reason);
        Value::heap(p)
    }

    /// The `value` of a sync iterator's result object, what awaiting that value
    /// gives, and its `done`, when reading and awaiting them runs nothing and
    /// what comes of it is known now.
    fn settled_iter_result(&mut self, step: Value) -> Option<(Value, Value, Value)> {
        let (value, done) = self.iter_result_unwrap(step)?;
        Some((value, self.await_known(value)?, done))
    }

    /// What `await v` gives when that is known now, and finding it out runs
    /// nothing: `v` is no thenable, or a promise nothing was changed about that
    /// is fulfilled.
    fn await_known(&mut self, v: Value) -> Option<Value> {
        if !self.is_object_value(v) {
            return Some(v);
        }
        if let HeapObj::Promise { state: PromiseState::Fulfilled, result, .. } = self.heap.get(v.heap_index()) {
            let result = *result;
            return self.promise_plain_unobservable(v.heap_index()).then_some(result);
        }
        (self.array_then_absent(v) || self.object_then_absent(v)).then_some(v)
    }

    /// AsyncFromSyncIteratorContinuation(step): read done/
    /// value from the SYNC result (IteratorComplete BEFORE
    /// IteratorValue, spec steps 2/4), PromiseResolve the
    /// value (observable constructor read for a native
    /// promise, here in ordinary dispatch context, BEFORE
    /// any job), and chain the unwrap reaction into a fresh
    /// capability promise resolving { value: await value,
    /// done }. IfAbruptRejectPromise: a throw from any step
    /// here (done/value getters, the constructor read)
    /// REJECTS the capability — next() returns it normally
    /// and the following Await surfaces the rejection at
    /// the await point (with the frame's handlers
    /// restored). closeOnRejection (steps 7/13): with
    /// done == false, an abrupt PromiseResolve closes the
    /// sync iterator FIRST (errors swallowed, the original
    /// reason wins), and a rejecting awaited value routes
    /// through AFS_CLOSE_REJECT (close, then re-reject).
    ///
    /// `closes` is closeOnRejection: true for a step, false for `return()`.
    /// `s` is an object. Returns the promise.
    fn async_from_sync_result(&mut self, s: Value, it: Value, closes: bool) -> Value {
        let cap = self.alloc_promise();
        if let Some((_, settled, done)) = self.settled_iter_result(s) {
            // The unwrap's reaction makes this object and resolves `cap` with
            // it: the pass-through does the second half.
            let done = self.truthy(done);
            let arg = self.iter_result(settled, done);
            self.microtasks.push_back(Microtask::Reaction {
                callback: Value::UNDEFINED,
                arg,
                dependent: cap,
                kind: ReactionKind::Fulfill,
                finally: false,
            });
            return Value::heap(cap);
        }
        // `cap` is in no register until every observable
        // done/value/constructor getter below has completed, and
        // neither is the result itself. Keep them alive while
        // those getters may re-enter and collect;
        // all labelled exits converge on the truncation below.
        let resolution_base = self.promise_resolution_roots.len();
        self.promise_resolution_roots.extend([cap, s.heap_index()]);
        let abrupt = |vm: &mut Self, cap: u32, msg: &str| {
            let reason = vm
                .pending_throw
                .take()
                .unwrap_or_else(|| vm.error_from_thrown(msg));
            vm.reject(cap, reason);
        };
        'cont: {
            let done_v = match self.get_prop(s, "done") {
                Ok(v) => v,
                Err(Thrown(msg)) => {
                    abrupt(self, cap, &msg);
                    break 'cont;
                }
            };
            let done = self.truthy(done_v);
            let value = match self.get_prop(s, "value") {
                Ok(v) => v,
                Err(Thrown(msg)) => {
                    abrupt(self, cap, &msg);
                    break 'cont;
                }
            };
            // Read by a getter, the value is in no register: the
            // `constructor` getter below must not lose it.
            if value.is_heap() {
                self.promise_resolution_roots.push(value.heap_index());
            }
            let wrapper = if value.is_heap()
                && matches!(
                    self.heap.get(value.heap_index()),
                    HeapObj::Promise { .. }
                ) {
                match self.get_prop(value, "constructor") {
                    Ok(c) => {
                        let intrinsic = self
                            .global_by_name("Promise")
                            .unwrap_or(Value::UNDEFINED);
                        if c == intrinsic {
                            value.heap_index()
                        } else {
                            let p = self.alloc_promise();
                            self.resolve_fresh_promise(p, value);
                            p
                        }
                    }
                    Err(Thrown(msg)) => {
                        // Step 7: IteratorClose(syncIterator,
                        // valueWrapper) — quiet, the original
                        // error rejects the capability.
                        if closes && !done {
                            self.iterator_close_quiet(it);
                        }
                        abrupt(self, cap, &msg);
                        break 'cont;
                    }
                }
            } else {
                let p = self.alloc_promise();
                self.resolve_fresh_promise(p, value);
                p
            };
            let target = Value::heap(
                self.heap.alloc(HeapObj::Native(native::UNWRAP_ITER_RESULT)),
            );
            let unwrap = Value::heap(self.heap.alloc(HeapObj::Bound {
                target,
                this: Value::bool(done),
                args: Vec::new(),
            }));
            // Step 13: onRejected closes the sync iterator only
            // while iteration is incomplete.
            let on_reject = if done || !closes {
                Value::UNDEFINED
            } else {
                let t = Value::heap(
                    self.heap.alloc(HeapObj::Native(native::AFS_CLOSE_REJECT)),
                );
                Value::heap(self.heap.alloc(HeapObj::Bound {
                    target: t,
                    this: Value::UNDEFINED,
                    args: vec![it],
                }))
            };
            self.then_internal(wrapper, unwrap, on_reject, Some(cap));
        }
        debug_assert!(self.promise_resolution_roots.get(resolution_base) == Some(&cap));
        self.promise_resolution_roots.truncate(resolution_base);
        Value::heap(cap)
    }

    /// Whether `Get(v, "then")` is `undefined` without running anything: `v`
    /// is an array with no own named property and its default prototype, and
    /// neither %Array.prototype% nor %Object.prototype% (the rest of its
    /// chain) has a `then`. Resolving a promise with an array (a
    /// `Promise.all` result, an async function's `return [a, b]`) then
    /// fulfills it directly instead of walking that chain for a key it never
    /// finds. The chain is proven once and trusted while the two prototypes'
    /// heap versions hold: adding, deleting or redefining a key, or replacing
    /// a [[Prototype]], bumps them. One realm only, and not under
    /// `ZIPP_NO_COMBINATOR_LEAN=1`.
    fn array_then_absent(&mut self, v: Value) -> bool {
        let idx = v.heap_index();
        if !matches!(self.heap.get(idx), HeapObj::Array(_))
            || !combinator_lean_enabled()
            || !self.realm_global_objs.is_empty()
            || self.arr_props.contains_key(&idx)
            || self.proto_of.contains_key(&idx)
        {
            return false;
        }
        self.protos_then_absent()
    }

    /// [`Self::array_then_absent`] of an ordinary object with the default
    /// prototype and no `then` of its own (`return {a, b}`).
    fn object_then_absent(&mut self, v: Value) -> bool {
        if !combinator_lean_enabled() || !self.realm_global_objs.is_empty() {
            return false;
        }
        let Some((idx, m)) = self.ic_recv_map(v) else {
            return false;
        };
        if m.class.is_some() || self.proto_of.contains_key(&idx) || idx == self.obj_proto {
            return false;
        }
        // The shape says which keys an object has, but for those deleted.
        let shape = m.shape();
        if shape == crate::shape::DICT || m.has_holes() || shape != self.then_absent_shape {
            if m.pos("then").is_some() {
                return false;
            }
            if !m.has_holes() {
                self.then_absent_shape = shape;
            }
        }
        self.protos_then_absent()
    }

    /// Whether neither %Array.prototype% nor %Object.prototype%, its
    /// prototype, has a `then`.
    fn protos_then_absent(&mut self) -> bool {
        let (a, o) = (self.arr_proto, self.obj_proto);
        if a == 0 || o == 0 {
            return false;
        }
        let versions = (
            self.heap.version_of(a).wrapping_add(1),
            self.heap.version_of(o).wrapping_add(1),
        );
        // A version at u32::MAX reads as 0, which is never a recorded proof.
        if versions.0 != 0 && versions.1 != 0 && self.array_then_memo == versions {
            return true;
        }
        let no_then = |vm: &Self, i: u32| {
            !vm.arr_props.contains_key(&i)
                && matches!(vm.heap.get(i), HeapObj::Object(m) if m.pos("then").is_none())
        };
        if !no_then(self, a)
            || !no_then(self, o)
            || self.proxy_parts(a).is_some()
            || self.proxy_parts(o).is_some()
            || self.object_get_prototype_of(Value::heap(a)) != Value::heap(o)
            || self.object_get_prototype_of(Value::heap(o)) != Value::NULL
        {
            return false;
        }
        self.array_then_memo = versions;
        true
    }

    pub(crate) fn reject(&mut self, p: u32, reason: Value) {
        self.settle(p, PromiseState::Rejected, reason);
    }

    /// Reject `p` because the JOB that was running threw: a reaction or
    /// `finally` callback, a `then` called by PromiseResolveThenableJob, or an
    /// async function/generator body reaching an uncaught exception.
    ///
    /// Only these rejections can be a guest assertion escaping into a later
    /// job, so only these are recorded for the Test262 host report (see
    /// `report_unhandled_errors`). A promise rejected by an explicit
    /// `reject(value)` call is ordinary data flow that Test262 does not score:
    /// built-ins/Promise/all/invoke-then-error-close.js and about fifteen
    /// siblings reject with a `Test262Error` ON PURPOSE and never handle it.
    fn reject_thrown_job(&mut self, p: u32, reason: Value) {
        let previous = std::mem::replace(&mut self.rejecting_thrown_job, true);
        self.reject(p, reason);
        self.rejecting_thrown_job = previous;
    }

    /// Keep heap Values owned only by a Promise abstract operation's Rust locals
    /// alive across re-entrant JavaScript. This is deliberately narrower than
    /// `gc_lock_guard`: user code may run and the collector may reclaim everything
    /// except these Values and the ordinary VM roots.
    pub(crate) fn with_promise_operation_roots<R>(
        &mut self,
        roots: &[Value],
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let base = self.promise_resolution_roots.len();
        self.promise_resolution_roots.extend(
            roots
                .iter()
                .filter(|value| value.is_heap())
                .map(|value| value.heap_index()),
        );
        let result = f(self);
        debug_assert!(self.promise_resolution_roots.len() >= base);
        self.promise_resolution_roots.truncate(base);
        result
    }

    /// Keep a promise target live while an abstract operation still owns it only
    /// in a Rust local. The closure form also covers work which runs *before*
    /// `resolve` (Promise executors / Promise.try callbacks).
    pub(crate) fn with_promise_resolution_root<R>(
        &mut self,
        p: u32,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.with_promise_operation_roots(&[Value::heap(p)], f)
    }

    /// Resolve a freshly allocated (or temporarily unpublished) promise.
    /// `resolve` may invoke an arbitrary `then` getter before it queues the
    /// ThenableJob; keep the target live without suppressing collection.
    pub(crate) fn resolve_fresh_promise(&mut self, p: u32, value: Value) {
        if value.is_heap() && self.is_object_value(value) {
            self.with_promise_resolution_root(p, |vm| vm.resolve(p, value));
        } else {
            // Heap-backed strings/symbols/bigints are still primitives: no
            // `then` lookup or callback can occur, so avoid charging them for
            // a root-stack push just because their representation is a slot.
            self.resolve(p, value);
        }
    }

    /// Register reactions on `p` (creating/reusing the dependent promise `into`),
    /// or schedule a microtask immediately if `p` is already settled. Returns the
    /// dependent promise's heap index. The basis of `.then`/`.catch`/`.finally`
    /// and of internal promise adoption.
    pub(crate) fn then_internal(
        &mut self,
        p: u32,
        on_f: Value,
        on_r: Value,
        into: Option<u32>,
    ) -> u32 {
        let dep = into.unwrap_or_else(|| self.alloc_promise());
        let HeapObj::Promise { state, result, reactions, handled } = self.heap.get_mut(p) else {
            return dep;
        };
        if *state == PromiseState::Pending {
            asyncstats::subscribe(reactions.is_empty());
            reactions.push(ReactionPair {
                on_fulfilled: on_f,
                on_rejected: on_r,
                dependent: dep,
                finally: false,
                is_async: false,
                is_combinator_all: false,
            });
            // Even an omitted reject handler forwards to the dependent.
            *handled = true;
            // No collection or user code between the store and its barriers.
            // All three edges share a holder. Check its generation once on
            // the usual young promise, retaining the independent GC oracle.
            #[cfg(all(feature = "jit", not(any(feature = "meter-only", feature = "safe-sandbox"))))]
            if !self.heap.holder_needs_barrier(p) && !self.heap.oracle_on() {
                return dep;
            }
            self.store_barrier(crate::heap::gcoracle::PROMISE_REACT, p, on_f);
            self.store_barrier(crate::heap::gcoracle::PROMISE_REACT, p, on_r);
            self.store_barrier(crate::heap::gcoracle::PROMISE_REACT, p, Value::heap(dep));
        } else {
            let (callback, kind) = if *state == PromiseState::Fulfilled {
                (on_f, ReactionKind::Fulfill)
            } else {
                *handled = true;
                (on_r, ReactionKind::Reject)
            };
            self.microtasks.push_back(Microtask::Reaction {
                callback,
                arg: *result,
                dependent: dep,
                kind,
                finally: false,
            });
        }
        dep
    }

    /// A warm proof for skipping unobservable method/species lookups. Be
    /// conservative once another realm exists, and require an own species
    /// getter: an absent own property could expose an inherited accessor.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub(crate) fn promise_inline_plain(&mut self, idx: u32) -> bool {
        super::builtins::promise_pristine_enabled()
            && self.promise_pristine_slots.is_some()
            && self.realm_global_objs.is_empty()
            && self.active_realm.is_none()
            && self.promise_plain_unobservable(idx)
    }

    /// Register handlers after `promise_plain_unobservable` has proved the
    /// default species. Keep proof and registration adjacent: no guest code
    /// may execute between them. Callable checks do not invoke proxy traps.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub(crate) fn perform_plain_promise_then(
        &mut self,
        idx: u32,
        on_f: Value,
        on_r: Value,
    ) -> Value {
        let on_f = self.promise_handler(on_f);
        let on_r = self.promise_handler(on_r);
        Value::heap(self.then_internal(idx, on_f, on_r, None))
    }

    /// Non-callable handlers forward the completion. An omitted handler
    /// is the common case and needs no heap or callable lookup.
    #[inline]
    fn promise_handler(&self, v: Value) -> Value {
        if v.is_heap() && self.is_callable(v) {
            v
        } else {
            Value::UNDEFINED
        }
    }

    /// `Promise.prototype.{then,catch}` PerformPromiseThen with SpeciesConstructor.
    /// C = SpeciesConstructor(promise, %Promise%) — a throwing/poisoned/non-object
    /// `constructor` or a throwing `@@species` propagates here (before any reaction
    /// is queued). When C is the built-in %Promise% the native fast path is kept
    /// (a plain dependent promise, no capability). Otherwise NewPromiseCapability(C)
    /// builds the result; for a Promise subclass the capability promise is a native
    /// HeapObj::Promise, so the reactions settle it directly (matching
    /// `promise_combine`); the constructed promise is returned verbatim.
    pub(crate) fn perform_promise_then(
        &mut self,
        idx: u32,
        on_f: Value,
        on_r: Value,
    ) -> Result<Value, Thrown> {
        // PLAIN promise fast lane: when the receiver's [[Prototype]] is
        // exactly %Promise.prototype% with no own `constructor`, and the
        // prototype's `constructor` / %Promise%[@@species] are the pristine
        // intrinsics, SpeciesConstructor(promise, %Promise%) is %Promise%
        // with every Get unobservable — skip the two Gets + the species
        // getter call and build the plain native dependent directly
        // (tick-identical to the generic path below).
        if self.promise_plain_unobservable(idx) {
            return Ok(self.perform_plain_promise_then(idx, on_f, on_r));
        }
        let c = self.promise_species_constructor(Value::heap(idx))?;
        if c == self.promise_ctor_value() {
            return Ok(self.perform_plain_promise_then(idx, on_f, on_r));
        }
        let on_f = self.promise_handler(on_f);
        let on_r = self.promise_handler(on_r);
        let (cap_promise, cap_resolve, cap_reject) = self.new_promise_capability(c)?;
        if cap_promise.is_heap()
            && matches!(
                self.heap.get(cap_promise.heap_index()),
                HeapObj::Promise { .. }
            )
        {
            self.then_internal(idx, on_f, on_r, Some(cap_promise.heap_index()));
        } else {
            // An EXOTIC capability promise (the constructor returned a plain
            // object): reactions can't settle it as a native promise — route
            // them through the CAPTURED resolve/reject functions via
            // CAP_REACTION wrappers (called in the reaction job itself). The
            // throwaway native dependent only receives the wrappers' undefined.
            let _gc = self.gc_lock_guard(); // cap_* held across allocs
            let target = Value::heap(self.heap.alloc(HeapObj::Native(native::CAP_REACTION)));
            let mut wrap = |handler, is_reject| {
                Value::heap(self.heap.alloc(HeapObj::Bound {
                    target,
                    this: Value::UNDEFINED,
                    args: vec![handler, cap_resolve, cap_reject, is_reject],
                }))
            };
            let f_cb = wrap(on_f, Value::FALSE);
            let r_cb = wrap(on_r, Value::TRUE);
            let dep = self.alloc_promise();
            self.then_internal(idx, f_cb, r_cb, Some(dep));
        }
        Ok(cap_promise)
    }

    /// SpeciesConstructor(promise, %Promise%) for `finally`: the receiver's
    /// `constructor`'s `@@species` (defaulting to %Promise% when either is absent),
    /// throwing a TypeError for a non-object `constructor` or a non-constructor
    /// `@@species`.
    pub(crate) fn promise_species_constructor(&mut self, this: Value) -> Result<Value, Thrown> {
        let c = self.get_prop(this, "constructor")?;
        if c == Value::UNDEFINED {
            return Ok(self.promise_ctor_value());
        }
        if !self.is_object_value(c) {
            return Err(Thrown::from_static(
                "TypeError: Promise.prototype.finally: constructor is not an object",
            ));
        }
        let s = self.get_prop(c, "@@species")?;
        if s == Value::UNDEFINED || s == Value::NULL {
            return Ok(self.promise_ctor_value());
        }
        if !self.is_constructor(s) {
            return Err(Thrown::from_static(
                "TypeError: Promise.prototype.finally: @@species is not a constructor",
            ));
        }
        Ok(s)
    }

    /// `Promise.prototype.finally(onFinally)` — the generic spec algorithm. Rather
    /// than touching internal slots, it Invokes the receiver's OWN `then` with
    /// ThenFinally/CatchFinally wrappers, so an overridden / non-callable / poisoned
    /// `then`, a thenable receiver, and a custom species constructor are all
    /// observed. When `onFinally` is not callable it is passed through as both
    /// handlers (matching the spec). The wrappers are native FINALLY_THEN/CATCH
    /// functions bound to `[onFinally, C]` (see `call_native`).
    pub(crate) fn promise_finally(
        &mut self,
        this: Value,
        on_finally: Value,
    ) -> Result<Value, Thrown> {
        if !self.is_object_value(this) {
            return Err(Thrown::from_static(
                "TypeError: Promise.prototype.finally called on a non-object",
            ));
        }
        let plain = self.promise_inline_plain(this.heap_index());
        let ctor = if plain { self.promise_ctor_value() } else { self.promise_species_constructor(this)? };
        let (then_finally, catch_finally) = if !self.is_callable(on_finally) {
            (on_finally, on_finally)
        } else {
            let then_native = Value::heap(self.heap.alloc(HeapObj::Native(native::FINALLY_THEN)));
            let catch_native = Value::heap(self.heap.alloc(HeapObj::Native(native::FINALLY_CATCH)));
            let tf = Value::heap(self.heap.alloc(HeapObj::Bound {
                target: then_native,
                this: Value::UNDEFINED,
                args: vec![on_finally, ctor],
            }));
            let cf = Value::heap(self.heap.alloc(HeapObj::Bound {
                target: catch_native,
                this: Value::UNDEFINED,
                args: vec![on_finally, ctor],
            }));
            (tf, cf)
        };
        if plain {
            // Wrapper allocation cannot execute guest code, so the entry proof
            // still holds. The wrappers themselves re-check later effects.
            return Ok(self.perform_plain_promise_then(this.heap_index(), then_finally, catch_finally));
        }
        // The wrappers are held by nothing else while a `then` getter runs.
        self.with_host_roots(&[this, then_finally, catch_finally], |vm| {
            let then = vm.get_prop(this, "then")?;
            vm.call_value(then, this, &[then_finally, catch_finally])
        })
    }

    // ── async functions ──

    /// A register window of `n` undefined values for a new async function or
    /// generator activation, in a finished one's storage when the pool holds
    /// one: two allocator round trips per `await`-ing call were the
    /// window's and its state box's.
    #[inline]
    fn take_activation_regs(&mut self, n: usize) -> Vec<Value> {
        // Speed only: the browser (meter-only) builds allocate each window,
        // without the pool's code.
        if cfg!(feature = "meter-only") {
            return vec![Value::UNDEFINED; n];
        }
        match self.activation_regs_pool.pop() {
            Some((mut v, _)) => {
                v.resize(n, Value::UNDEFINED);
                v
            }
            None => vec![Value::UNDEFINED; n],
        }
    }

    /// Keep a finished activation's register storage, emptied, for
    /// [`Self::take_activation_regs`]; a large one is simply dropped.
    #[inline]
    pub(crate) fn give_activation_regs(&mut self, mut v: Vec<Value>) {
        const MAX_WINDOWS: usize = 256;
        if cfg!(feature = "meter-only")
            || !(1..=256).contains(&v.capacity())
            || self.activation_regs_pool.len() >= MAX_WINDOWS
        {
            return;
        }
        // Share the previous 64 x 256 register allowance across differently
        // sized windows. Reserve space for the full outer Vec even after
        // a burst of small activations has been followed by large windows.
        let slots = self.activation_regs_pool.last().map_or(0, |entry| entry.1) + v.capacity();
        if slots * size_of::<Value>() + MAX_WINDOWS * size_of::<(Vec<Value>, usize)>() > 128 * 1024 {
            return;
        }
        v.clear();
        self.activation_regs_pool.push((v, slots));
    }

    /// A call of async function `func_id`: its body runs at once, up to its
    /// first `await`, in a window on the register file as any call's does, and
    /// only that `await` makes it an activation (`HeapObj::AsyncState`). A body
    /// that ends without one makes nothing but its promise.
    pub(crate) fn alloc_async(
        &mut self,
        func_id: u32,
        closure: u32,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        // As `drive_async`, to the end of the settling below.
        let saved = (self.async_inline_frame, self.async_inline_budget);
        self.async_inline_frame = usize::MAX;
        self.async_inline_budget = 0;
        let result = self.start_async(func_id, closure, this, args);
        self.async_inline_frame = saved.0;
        self.async_inline_budget = saved.1;
        result
    }

    fn start_async(&mut self, func_id: u32, closure: u32, this: Value, args: &[Value]) -> Result<Value, Thrown> {
        let callee = std::mem::replace(&mut self.pending_gen_callee, Value::UNDEFINED);
        // A MODULE BODY activation: its result promise settles with undefined
        // (spec Evaluate() capability), never the body's completion value.
        let module_body = std::mem::take(&mut self.pending_module_body_marker);
        // An async arrow captures `this` lexically (call sites pass UNDEFINED/recv).
        let this = self.rebind_arrow_this(func_id, closure, this);
        let proto = self.func(func_id as usize);
        let reg_count = (proto.reg_count as usize).max(1);
        let param_count = proto.param_count as usize;
        let rest_reg = proto.rest_reg;
        let arguments_reg = proto.arguments_reg;
        let (is_strict, simple) = (proto.is_strict, proto.simple_params);
        // OrdinaryCallBindThis: a SLOPPY (non-arrow) generator/async invoked
        // with a nullish `this` binds the global object; a primitive boxes.
        let this = if proto.lexical_this || is_strict || self.global_this == 0 {
            this
        } else if this.is_nullish() {
            Value::heap(self.global_this)
        } else if !self.is_object_value(this) {
            self.to_object(this).unwrap_or(this)
        } else {
            this
        };
        let rest = match rest_reg {
            Some(rr) => {
                let extra = self.rest_elements(args, self.func(func_id as usize).rest_from())?;
                Some((rr, Value::heap(self.heap.alloc(HeapObj::Array(extra)))))
            }
            None => None,
        };
        // `arguments` (an async function that references it) — the spec-shaped
        // object, MAPPED for a sloppy callee with simple params: linked to the
        // frame pushed below, and by every resumption to its own.
        let mut args_obj = u32::MAX;
        let arguments = match arguments_reg {
            Some(areg) => {
                let mapinfo = (!is_strict && simple).then_some((usize::MAX, 0usize, param_count));
                let list = self.copy_arguments(args)?;
                let arr = self.build_arguments_object(list, callee, is_strict, mapinfo);
                if mapinfo.is_some() {
                    args_obj = arr.heap_index();
                }
                Some((areg, arr))
            }
            None => None,
        };
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + reg_count) {
            // The window has no room: the call's promise is rejected.
            let e = self.alloc_error_from_message("RangeError: Maximum call stack size exceeded");
            let result = self.alloc_promise();
            self.reject_thrown_job(result, e);
            return Ok(Value::heap(result));
        }
        self.regs.resize(new_base + reg_count, Value::UNDEFINED);
        self.regs[new_base] = this;
        let n = args.len().min(param_count);
        self.regs[new_base + 1..new_base + 1 + n].copy_from_slice(&args[..n]);
        for (r, v) in rest.into_iter().chain(arguments) {
            self.regs[new_base + r as usize] = v;
        }
        self.bump_regs_hw(new_base + reg_count);
        let stop = self.frames.len();
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: 0,
            closure,
            handlers: Vec::new(),
            new_target: Value::UNDEFINED,
            callee,
        });
        if args_obj != u32::MAX {
            self.link_mapped_args(args_obj, stop, new_base);
        }
        let outcome = self.async_run_body(stop, func_id, new_base);
        if let Some((awaited, await_ip, handlers)) = self.pending_await.take() {
            let buf = self.activation_regs_pool.pop().map_or_else(Vec::new, |(v, _)| v);
            let regs = self.repark_window(buf, new_base);
            let result = self.alloc_promise();
            if module_body {
                self.module_body_results.insert(result);
            }
            let idx = self
                .heap
                .alloc_built(|| HeapObj::AsyncState(Box::new(AsyncStateData {
                    func: func_id,
                    closure,
                    callee,
                    state: GenState::Suspended(await_ip),
                    regs: crate::vm::move_vec(regs),
                    result,
                    handlers: crate::vm::move_vec(handlers),
                })));
            // GC roots suspended activations from this registry instead of scanning
            // the whole heap every collection; see `Vm::async_activations`.
            self.async_activations.push(idx);
            if args_obj != u32::MAX {
                self.args_follow_state(idx, args_obj);
            }
            let settled = if awaited.is_heap() { self.settled_await(awaited.heap_index()) } else { None };
            self.async_wait(idx, awaited, settled);
            return Ok(Value::heap(result));
        }
        Ok(Value::heap(match outcome {
            Ok(_) if module_body => self.alloc_promise_state(PromiseState::Fulfilled, Value::UNDEFINED),
            Ok(ret) if !ret.is_heap() => self.alloc_promise_state(PromiseState::Fulfilled, ret),
            Ok(ret) => {
                let result = self.alloc_promise();
                self.resolve_fresh_promise(result, ret);
                result
            }
            Err(_) => {
                let e = match self.pending_throw.take() {
                    Some(v) => v,
                    None => self.alloc_error_from_message("Error"),
                };
                // The unwind already truncated the window; keep regs consistent.
                self.regs.truncate(new_base);
                let result = self.alloc_promise();
                self.reject_thrown_job(result, e);
                result
            }
        }))
    }

    /// Activation `idx`, parked at an `await` of `awaited`, waits for it;
    /// `settled` is `Vm::settled_await`'s answer for that promise.
    fn async_wait(&mut self, idx: u32, awaited: Value, settled: Option<Resume>) {
        // `await` of a primitive (`await null`): PromiseResolve makes a
        // fresh promise fulfilled with it, and PerformPromiseThen on that
        // settled promise queues this activation's resume at once. The
        // promise reaches nothing else (no handler, no rejection to
        // track), so queue the resume job itself, in the same place.
        let direct = settled.or_else(|| {
            (primitive_await_direct_enabled() && !self.is_object_value(awaited)).then_some(Resume::Value(awaited))
        });
        match direct {
            Some(input) => self.microtasks.push_back(Microtask::AsyncResume { activation: idx, input }),
            None => self.await_operand(awaited, idx),
        }
    }

    /// Calling an `async function*` builds a suspended AsyncGenerator (an async
    /// iterator). Like a sync generator, its parameter prologue (defaults +
    /// destructuring) runs EAGERLY here at call time — so a destructuring throw
    /// surfaces synchronously from the call — and it is parked at the `GenStart`
    /// body-entry marker; the body itself does NOT run until the first `.next()`.
    pub(crate) fn alloc_async_generator(
        &mut self,
        func_id: u32,
        closure: u32,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        let gen_callee = std::mem::replace(&mut self.pending_gen_callee, Value::UNDEFINED);
        let proto = self.func(func_id as usize);
        let reg_count = (proto.reg_count as usize).max(1);
        let param_count = proto.param_count as usize;
        let rest_reg = proto.rest_reg;
        let arguments_reg = proto.arguments_reg;
        // OrdinaryCallBindThis: a SLOPPY (non-arrow) generator/async invoked
        // with a nullish `this` binds the global object; a primitive boxes.
        let this = if !proto.lexical_this
            && !proto.is_strict
            && this.is_nullish()
            && self.global_this != 0
        {
            Value::heap(self.global_this)
        } else if !proto.lexical_this
            && !proto.is_strict
            && !self.is_object_value(this)
            && self.global_this != 0
        {
            self.to_object(this).unwrap_or(this)
        } else {
            this
        };
        let mut regs = self.take_activation_regs(reg_count);
        regs[0] = this;
        let n = args.len().min(param_count);
        regs[1..1 + n].copy_from_slice(&args[..n]);
        if let Some(rr) = rest_reg {
            let extra = self.rest_elements(args, self.func(func_id as usize).rest_from())?;
            regs[rr as usize] = Value::heap(self.heap.alloc(HeapObj::Array(extra)));
        }
        // Run the parameter prologue up to `GenStart` (see `alloc_generator`).
        let new_base = self.regs.len();
        // `arguments` (an async generator that references it): a generator's.
        let mut args_obj = u32::MAX;
        if let Some(areg) = arguments_reg {
            let (is_strict, simple) = {
                let p = self.func(func_id as usize);
                (p.is_strict, p.simple_params)
            };
            let mapinfo = (!is_strict && simple).then(|| (self.frames.len(), new_base, param_count));
            let list = self.copy_arguments(args)?;
            let arr = self.build_arguments_object(list, gen_callee, is_strict, mapinfo);
            regs[areg as usize] = arr;
            if mapinfo.is_some() {
                args_obj = arr.heap_index();
            }
        }
        if self.regs_would_overflow(new_base + reg_count) {
            return Err(Thrown::from_static(
                "RangeError: Maximum call stack size exceeded",
            ));
        }
        self.regs.extend_from_slice(&regs);
        self.bump_regs_hw(new_base + reg_count);
        let stop = self.frames.len();
        self.frames.push(Frame {
            super_done: false,
            args_obj,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: 0,
            closure,
            handlers: Vec::new(),
            new_target: Value::UNDEFINED,
            callee: gen_callee,
        });
        let outcome = self.run_loop(stop);
        self.pending_yield_eval_scope = u32::MAX;
        let (state, regs) = if let Some((_v, genstart_ip)) = self.pending_yield.take() {
            // Suspended at `GenStart`: park at the marker, body runs on first next().
            (
                GenState::Suspended(genstart_ip),
                self.regs.split_off(new_base),
            )
        } else {
            // The prologue threw (propagate at the call) or, defensively, the body
            // ran to completion (a proto with no `GenStart`).
            self.regs.truncate(new_base);
            match outcome {
                Ok(_) => (GenState::Completed, Vec::new()),
                Err(t) => return Err(t),
            }
        };
        let ag = self
            .heap
            .alloc(HeapObj::AsyncGenerator(Box::new(AsyncGenState {
                func: func_id,
                closure,
                state,
                regs,
                handlers: Vec::new(),
                queue: std::collections::VecDeque::new(),
                awaiting_return: false,
            })));
        self.async_activations.push(ag);
        if args_obj != u32::MAX {
            self.args_follow_state(ag, args_obj);
        }
        // OrdinaryCreateFromConstructor: honor the callee's `prototype`
        // object; the HeapObj::AsyncGenerator fallback stays %AsyncGenProto%.
        // A REALM-BORN async generator function with a NON-OBJECT `prototype`
        // falls back to GetFunctionRealm's %AsyncGeneratorPrototype% image.
        if let Some(p) = self.prototype_of(gen_callee) {
            self.proto_of.insert(ag, p);
        } else if !self.realm_global_objs.is_empty() {
            if let Some(rp) = self.realm_proto_fallback(gen_callee, self.asyncgen_proto) {
                self.proto_of.insert(ag, Value::heap(rp));
            }
        }
        if gen_callee != Value::UNDEFINED {
            // Resumes re-bind this as Frame.callee (LoadCallee identity).
            self.gen_callee.insert(ag, gen_callee);
        }
        Ok(Value::heap(ag))
    }

    /// `.next()`/`.return()`/`.throw()` on an async generator. Each returns a
    /// Promise that settles when its request is serviced (AsyncGeneratorEnqueue:
    /// EVERY request — including return/throw on a running or completed
    /// generator — is appended to the FIFO queue; `async_gen_service_queue`
    /// then makes progress unless a step is already in flight).
    pub(crate) fn async_generator_method(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Option<Value> {
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let kind = match name {
            "next" => 0u8,
            "throw" => 1,
            "return" => 2,
            _ => return None,
        };
        let p = self.alloc_promise();
        // Nursery barrier: the request (arg + fresh promise) enters an
        // async generator that may have survived a collection. Holder-grain:
        // `p` is always young here, so the card fires on any old holder.
        self.heap.write_barrier(idx);
        match self.heap.get_mut(idx) {
            HeapObj::AsyncGenerator(g) => g.queue.push_back(crate::heap::AsyncGenRequest {
                kind,
                arg: arg0,
                promise: p,
            }),
            _ => return None,
        }
        self.async_gen_service_queue(idx);
        Some(Value::heap(p))
    }

    /// Service the request queue (AsyncGeneratorResumeNext + DrainQueue): settle
    /// requests a COMPLETED generator answers directly (next → `{undefined,
    /// done:true}`, throw → reject), and start at most ONE resumption when the
    /// generator is idle at a suspension point — `next`/`throw` resume the body,
    /// `return` first awaits its argument (`async_gen_await_return`). A generator
    /// that is Running, parked at a body `await`, or already awaiting-return is
    /// left alone: the in-flight step re-enters here when it settles.
    pub(crate) fn async_gen_service_queue(&mut self, idx: u32) {
        loop {
            let (state, fid, awaiting, front) = match self.heap.get(idx) {
                HeapObj::AsyncGenerator(g) => (
                    g.state,
                    g.func,
                    g.awaiting_return,
                    g.queue.front().map(|r| (r.kind, r.arg, r.promise)),
                ),
                _ => return,
            };
            if awaiting {
                return;
            }
            let Some((kind, arg, p)) = front else { return };
            match state {
                GenState::Running => return,
                GenState::Completed => match kind {
                    0 => {
                        self.async_gen_pop_front(idx);
                        let r = self.iter_result(Value::UNDEFINED, true);
                        self.resolve_fresh_promise(p, r);
                    }
                    1 => {
                        self.async_gen_pop_front(idx);
                        self.reject(p, arg);
                    }
                    _ => {
                        // 'awaiting-return': even a completed generator awaits the
                        // return value before resolving `{value, done:true}`.
                        self.async_gen_await_return(idx, arg);
                        return;
                    }
                },
                GenState::Suspended(ip) => {
                    let op = self.func(fid as usize).code.get(ip);
                    let at_start = ip == 0 || matches!(op, Some(Instr::GenStart));
                    let at_yield = matches!(
                        op,
                        Some(Instr::Yield { .. } | Instr::AsyncYieldDelegate { .. })
                    );
                    if at_start {
                        match kind {
                            0 => return self.drive_async_gen(idx, Resume::Value(arg)),
                            1 => {
                                // throw before the body starts: no handler can exist
                                // yet — complete and reject (the body never runs).
                                self.async_gen_complete(idx);
                                self.async_gen_pop_front(idx);
                                self.reject(p, arg);
                            }
                            _ => {
                                self.async_gen_await_return(idx, arg);
                                return;
                            }
                        }
                    } else if at_yield {
                        match kind {
                            0 => return self.drive_async_gen(idx, Resume::Value(arg)),
                            // throw into the suspended body: the parked handlers make
                            // try/catch/finally spanning the yield run.
                            1 => return self.drive_async_gen(idx, Resume::Throw(arg)),
                            // AsyncGeneratorUnwrapYieldResumption: Await(arg) FIRST,
                            // then deliver a return completion (or the rejection as a
                            // throw) — drive_async_gen's awaiting-return entry.
                            _ => {
                                self.async_gen_await_return(idx, arg);
                                return;
                            }
                        }
                    } else {
                        // Parked at a body `await`: a request is in flight; its
                        // settlement resumes the body and re-services the queue.
                        return;
                    }
                }
            }
        }
    }

    /// Pop the front request (its promise is being settled by the caller).
    fn async_gen_pop_front(&mut self, idx: u32) {
        if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
            g.queue.pop_front();
        }
    }

    /// Mark the generator completed, discarding its parked window + handlers.
    fn async_gen_complete(&mut self, idx: u32) {
        if let Some(&args) = self.gen_args_obj.get(&idx) {
            if self.args_state_parked(idx) {
                self.args_frame_ends(args);
            }
        }
        if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
            g.state = GenState::Completed;
            g.regs.clear();
            g.handlers.clear();
        }
    }

    /// AsyncGeneratorAwaitReturn / the Await step of UnwrapYieldResumption: start
    /// the one-tick await of the front `.return(value)` argument. Marks the
    /// generator awaiting-return (requests arriving meanwhile only enqueue) and
    /// subscribes it to PromiseResolve(value) — replicating the `Await` op's
    /// OBSERVABLE constructor read for a native promise here, in the caller's
    /// (native / microtask) context, never inside the drive completion path. The
    /// settlement re-enters `drive_async_gen`, whose awaiting-return entry routes
    /// it; an abrupt PromiseResolve delivers an immediate throw completion.
    fn async_gen_await_return(&mut self, idx: u32, arg: Value) {
        if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
            g.awaiting_return = true;
        }
        let is_promise =
            arg.is_heap() && matches!(self.heap.get(arg.heap_index()), HeapObj::Promise { .. });
        if !is_promise {
            return self.await_operand(arg, idx);
        }
        // (Rooted across the user code, as in `await_operand`.)
        let p = self.with_promise_resolution_root(idx, |vm| {
            let c = vm.get_prop(arg, "constructor")?;
            let intrinsic = vm.global_by_name("Promise").unwrap_or(Value::UNDEFINED);
            if c == intrinsic {
                return Ok(arg.heap_index());
            }
            let p = vm.alloc_promise();
            vm.resolve_fresh_promise(p, arg);
            Ok::<u32, Thrown>(p)
        });
        match p {
            Ok(p) => self.settle_subscribe(p, idx),
            Err(Thrown(msg)) => {
                let e = self.take_thrown(&msg);
                self.drive_async_gen(idx, Resume::Throw(e));
            }
        }
    }

    /// Advance an async generator: run its body until the next `yield` (resolve
    /// the front queued promise with `{value, done:false}`), `await` (park +
    /// subscribe, the promise stays pending), or return/throw (settle), then
    /// service any remaining queued requests. `input` delivers the `.next()`
    /// argument, a settled awaited value/throw, or a return completion
    /// (`Resume::Return`, from `.return()` once its argument has been awaited).
    pub(crate) fn drive_async_gen(&mut self, idx: u32, input: Resume) {
        self.drive_async_gen_from(idx, input, false)
    }

    /// [`Self::drive_async_gen`] as a job of its own, whose settled awaits can
    /// go on in place (see [`Self::await_continue_in_place`]).
    fn drive_async_gen_job(&mut self, idx: u32, input: Resume) {
        self.drive_async_gen_from(idx, input, async_settled_trampoline_enabled());
    }

    fn drive_async_gen_from(&mut self, idx: u32, mut input: Resume, armed: bool) {
        // An awaiting-return settlement (AsyncGeneratorAwaitReturn / the Await of
        // UnwrapYieldResumption — `async_gen_await_return`): route per the parked
        // state. Suspended at a yield ⇒ resume the body with a RETURN completion
        // (or the rejection as a throw, into try/catch/finally); otherwise
        // (suspendedStart / completed) settle the front `.return()` request
        // directly with `{awaited, done: true}` / the rejection.
        let awaiting = matches!(
            self.heap.get(idx),
            HeapObj::AsyncGenerator(g) if g.awaiting_return
        );
        if awaiting {
            if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
                g.awaiting_return = false;
            }
            let at_yield = match self.heap.get(idx) {
                HeapObj::AsyncGenerator(g) => {
                    let fid = g.func;
                    matches!(g.state, GenState::Suspended(ip)
                        if matches!(self.func(fid as usize).code.get(ip),
                            Some(Instr::Yield { .. } | Instr::AsyncYieldDelegate { .. })))
                }
                _ => false,
            };
            if at_yield {
                input = match input {
                    Resume::Value(v) => Resume::Return(v),
                    other => other, // a rejection throws in at the yield point
                };
                // fall through to the normal resume below
            } else {
                self.async_gen_complete(idx);
                let front = match self.heap.get(idx) {
                    HeapObj::AsyncGenerator(g) => g.queue.front().map(|r| r.promise),
                    _ => None,
                };
                self.async_gen_pop_front(idx);
                if let Some(p) = front {
                    match input {
                        Resume::Value(v) | Resume::Return(v) => {
                            let r = self.iter_result(v, true);
                            self.resolve_fresh_promise(p, r);
                        }
                        Resume::Throw(e) => self.reject(p, e),
                    }
                }
                self.async_gen_service_queue(idx);
                return;
            }
        }
        match self.heap.get(idx) {
            HeapObj::AsyncGenerator(g) if matches!(g.state, GenState::Completed) => {
                return self.async_gen_service_queue(idx);
            }
            // Nothing queued ⇒ idle until a `.next()` arrives.
            HeapObj::AsyncGenerator(g) if g.queue.is_empty() => return,
            _ => {}
        }
        // `None`: re-entrant; will resume when the current step settles.
        let Some(stop) = self.async_gen_run(idx, input, armed) else { return };
        if let AsyncGenStop::Await(v) = stop {
            // Parked: subscribe; the front promise stays pending.
            if !std::mem::take(&mut self.await_subscribed) {
                self.await_operand(v, idx);
            }
            return self.service_deferred_async_gen();
        }
        let front = match self.heap.get_mut(idx) {
            HeapObj::AsyncGenerator(g) => g.queue.pop_front(),
            _ => None,
        };
        if let Some(req) = front {
            self.async_gen_settle(req.promise, stop);
        }
        // More requests already queued → service the next one now, honoring
        // its kind (a queued `.next(v)` delivers ITS argument to this yield;
        // a queued return/throw resumes with that completion).
        self.async_gen_service_queue(idx);
    }

    /// Run the body of async generator `idx`, suspended, until it yields,
    /// awaits or ends, and park it there. `armed`: its settled awaits can go on
    /// in place; the mark is then cleared, for the caller to set to its own
    /// frame again. `None`: it is running already.
    fn async_gen_run(&mut self, idx: u32, input: Resume, armed: bool) -> Option<AsyncGenStop> {
        let (fid, closure, resume_ip) = match self.heap.get(idx) {
            HeapObj::AsyncGenerator(g) => match g.state {
                GenState::Suspended(ip) => (g.func, g.closure, ip),
                _ => return None,
            },
            _ => return None,
        };
        let (saved, saved_handlers) = match self.heap.get_mut(idx) {
            HeapObj::AsyncGenerator(g) => {
                g.state = GenState::Running;
                (std::mem::take(&mut g.regs), std::mem::take(&mut g.handlers))
            }
            _ => return None,
        };
        let reg_count = saved.len();
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + reg_count) {
            if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
                g.state = GenState::Completed;
                g.regs.clear();
            }
            return Some(AsyncGenStop::Threw(
                self.alloc_error_from_message("RangeError: Maximum call stack size exceeded"),
            ));
        }
        self.regs.extend_from_slice(&saved);
        self.bump_regs_hw(new_base + reg_count);
        let stop = self.frames.len();
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: fid,
            base: new_base,
            ip: 0,
            ret_dst: 0,
            closure,
            handlers: saved_handlers,
            new_target: Value::UNDEFINED,
            // The creating call's function value (named fn-expression
            // self-name identity survives suspension).
            callee: self
                .gen_callee
                .get(&idx)
                .copied()
                .unwrap_or(Value::UNDEFINED),
        });
        self.relink_mapped_args(idx, stop, new_base);
        if armed {
            (self.async_inline_frame, self.async_inline_activation) = (stop, idx);
        }
        // Resume after the suspending op, delivering the sent/awaited value. The
        // op at `resume_ip` is a Yield (resumed by `.next(v)`) or Await (resumed
        // by a settled promise) — both write the value into the op's `dst`.
        // A `GenStart` marker means freshly constructed (the prologue already ran
        // eagerly at the call): run the body from just past it with no value
        // delivery. (The legacy `0` sentinel — a proto with no marker — runs from
        // the top.)
        let is_genstart = matches!(
            self.func(fid as usize).code.get(resume_ip),
            Some(Instr::GenStart)
        );
        let outcome = if is_genstart {
            self.frames[stop].ip = resume_ip + 1;
            self.run_loop(stop)
        } else if resume_ip == 0 {
            self.run_loop(stop)
        } else {
            match input {
                Resume::Value(v) => {
                    // A `.next(v)` resume: deliver v. At an AsyncYieldDelegate also set
                    // its mode register to 0 (next) so the yield* loop continues.
                    match self.func(fid as usize).code[resume_ip] {
                        Instr::AsyncYieldDelegate {
                            mode_dst, val_dst, ..
                        } => {
                            self.regs[new_base + mode_dst as usize] = Value::int(0);
                            self.regs[new_base + val_dst as usize] = v;
                        }
                        Instr::Yield { dst, .. } | Instr::Await { dst, .. } => {
                            self.regs[new_base + dst as usize] = v;
                        }
                        _ => {}
                    }
                    self.frames[stop].ip = resume_ip + 1;
                    self.run_loop(stop)
                }
                Resume::Return(v) => {
                    // A `.return(v)` resume (its value already awaited). At an async
                    // yield* delegate: set mode 2 (return) + the value, so the loop
                    // delegates to inner.return. At a plain Yield: inject a RETURN
                    // completion — run any `finally` spanning the yield (the body
                    // may re-suspend / override the completion there); with none,
                    // the generator completes with `v` (the Ok arm below resolves
                    // the front request `{v, done: true}`).
                    if let Instr::AsyncYieldDelegate {
                        mode_dst, val_dst, ..
                    } = self.func(fid as usize).code[resume_ip]
                    {
                        self.regs[new_base + mode_dst as usize] = Value::int(2);
                        self.regs[new_base + val_dst as usize] = v;
                        self.frames[stop].ip = resume_ip + 1;
                        self.run_loop(stop)
                    } else if let Some(target) = self.route_through_finally(1, v) {
                        self.frames[stop].ip = target as usize;
                        self.run_loop(stop)
                    } else {
                        let args = self.frames[stop].args_obj;
                        if args != u32::MAX {
                            self.args_frame_ends(args);
                        }
                        self.frames.pop();
                        self.regs.truncate(new_base);
                        Ok(v)
                    }
                }
                Resume::Throw(e) => {
                    self.pending_throw = Some(e);
                    if self.unwind_to_handler(e, stop) {
                        self.pending_throw = None;
                        self.run_loop(stop)
                    } else {
                        Err(Thrown(String::new()))
                    }
                }
            }
        };
        if armed {
            self.async_inline_frame = usize::MAX;
        }
        if let Some((y, yield_ip)) = self.pending_yield.take() {
            // Preserve the body's `try` handlers across the suspension so a later
            // `.throw()`/`.return()` (or a yield* throw-delegation) can unwind into
            // them on resume — the await path already does this; the yield path used
            // to drop them.
            let handlers = std::mem::take(&mut self.pending_yield_handlers);
            self.pending_yield_eval_scope = u32::MAX;
            let back = self.repark_window(saved, new_base);
            // Nursery barrier: re-parked window into a possibly-old holder.
            self.heap.write_barrier(idx);
            if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
                g.state = GenState::Suspended(yield_ip);
                g.regs = back;
                g.handlers = handlers;
            }
            return Some(AsyncGenStop::Yield(y));
        }
        if let Some((awaited, await_ip, handlers)) = self.pending_await.take() {
            let back = self.repark_window(saved, new_base);
            // Nursery barrier: re-parked window into a possibly-old holder.
            self.heap.write_barrier(idx);
            if let HeapObj::AsyncGenerator(g) = self.heap.get_mut(idx) {
                g.state = GenState::Suspended(await_ip);
                g.regs = back;
                g.handlers = handlers;
            }
            return Some(AsyncGenStop::Await(awaited));
        }
        // Returned / fell off the end, or threw.
        let stop = match outcome {
            Ok(ret) => AsyncGenStop::Done(ret),
            Err(t) => {
                self.regs.truncate(new_base);
                let reason = self.pending_throw.take();
                AsyncGenStop::Threw(reason.unwrap_or_else(|| self.alloc_error_from_message(&t.0)))
            }
        };
        self.async_gen_complete(idx);
        Some(stop)
    }

    /// PromiseResolve(C, x), the body of `Promise.resolve` and of a normally
    /// completing `Promise.try`: `x` itself when it is a promise whose
    /// `constructor` is `C`, else a new promise of `C` resolved with `x`
    /// (the native `Promise` takes the internal path; any other `C` runs
    /// NewPromiseCapability and observably calls its resolve).
    pub(crate) fn promise_resolve_with(&mut self, c: Value, x: Value) -> Result<Value, Thrown> {
        let is_promise =
            x.is_heap() && matches!(self.heap.get(x.heap_index()), HeapObj::Promise { .. });
        // The observable constructor read is shared by every constructor.
        if is_promise && self.get_prop(x, "constructor")? == c {
            return Ok(x);
        }
        if c != self.promise_ctor_value() {
            return self.settle_custom_capability(c, x, false);
        }
        Ok(Value::heap(self.adopt_into_new_promise(x)))
    }

    /// Promise.reject and an abrupt Promise.try both reject a capability
    /// of the supplied constructor. A thrown value can be held only here
    /// across a custom constructor and the call of its reject function.
    pub(super) fn promise_reject_with(&mut self, c: Value, reason: Value) -> Result<Value, Thrown> {
        if c == self.promise_ctor_value() {
            let p = self.alloc_promise();
            self.reject(p, reason);
            return Ok(Value::heap(p));
        }
        self.settle_custom_capability(c, reason, true)
    }

    fn settle_custom_capability(
        &mut self,
        c: Value,
        value: Value,
        rejected: bool,
    ) -> Result<Value, Thrown> {
        self.with_host_roots(&[value], |vm| {
            let (promise, resolve, reject) = vm.new_promise_capability(c)?;
            let settle = if rejected { reject } else { resolve };
            vm.with_promise_operation_roots(&[promise, settle], |vm| {
                vm.call_value(settle, Value::UNDEFINED, &[value])
            })?;
            Ok(promise)
        })
    }

    /// `Promise.resolve` as an internal helper: a Promise passes through (identity
    /// preserved); any other value is wrapped in a fulfilled promise. The basis of
    /// awaiting a non-promise (`await 5` still yields a microtask tick).
    pub(crate) fn to_promise(&mut self, v: Value) -> u32 {
        if v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Promise { .. }) {
            return v.heap_index();
        }
        self.adopt_into_new_promise(v)
    }

    fn adopt_into_new_promise(&mut self, v: Value) -> u32 {
        if let Some(p) = self.try_alloc_fulfilled_primitive_promise(v) {
            return p;
        }
        let p = self.alloc_promise();
        self.resolve_fresh_promise(p, v);
        p
    }

    /// Inspecting an arbitrary await operand must not invalidate an array's
    /// JIT snapshots. Only a rejected promise needs a write here.
    fn settled_await(&mut self, p: u32) -> Option<Resume> {
        match self.heap.get(p) {
            HeapObj::Promise { state: PromiseState::Fulfilled, result, .. } => {
                Some(Resume::Value(*result))
            }
            HeapObj::Promise { state: PromiseState::Rejected, result, .. } => {
                let reason = *result;
                if let HeapObj::Promise { handled, .. } = self.heap.get_mut(p) {
                    *handled = true;
                }
                Some(Resume::Throw(reason))
            }
            _ => None,
        }
    }

    /// Park the suspended `activation` on `v`, the operand of its `await`.
    fn await_operand(&mut self, v: Value, activation: u32) {
        let p = if self.is_object_value(v) {
            // Nothing refers to the activation until it is subscribed, and a
            // thenable's `then` getter runs before that.
            self.with_promise_resolution_root(activation, |vm| vm.to_promise(v))
        } else {
            self.to_promise(v)
        };
        self.settle_subscribe(p, activation);
    }

    /// Subscribe a suspended async `activation` to promise `p`: when `p` settles,
    /// the activation resumes with the value, or has the reason thrown back in at
    /// the await point. If `p` is already settled, schedule the resume as a
    /// microtask (so `await` always yields to the queue, per spec).
    pub(crate) fn settle_subscribe(&mut self, p: u32, activation: u32) {
        let input = if let Some(input) = self.settled_await(p) {
            input
        } else if matches!(self.heap.get(p), HeapObj::Promise { .. }) {
            self.store_barrier(crate::heap::gcoracle::PROMISE_REACT, p, Value::heap(activation));
            if let HeapObj::Promise { reactions, handled, .. } = self.heap.get_mut(p) {
                asyncstats::subscribe(reactions.is_empty());
                reactions.push(ReactionPair {
                    on_fulfilled: Value::UNDEFINED,
                    on_rejected: Value::UNDEFINED,
                    dependent: activation,
                    finally: false,
                    is_async: true,
                    is_combinator_all: false,
                });
                *handled = true;
            }
            return;
        } else {
            Resume::Value(Value::UNDEFINED)
        };
        self.microtasks.push_back(Microtask::AsyncResume { activation, input });
    }

    /// Queue the first intrinsic Promise.all fulfillment immediately. A later
    /// input can override `then`, call its resolver synchronously and enqueue
    /// user code before iteration ends. The first job must stay ahead of it.
    /// While that job remains at the tail, adjacent fulfillments can record
    /// their values now. Its outstanding count keeps the result pending.
    fn queue_all_fulfillment(&mut self, combinator: u32, index: u32, arg: Value) {
        if eager_combinator_enabled()
            && matches!(self.microtasks.back(),
                Some(Microtask::CombinatorStep { combinator: prior, .. }) if *prior == combinator)
        {
            debug_assert!(matches!(self.heap.get(combinator),
                HeapObj::Combinator(c) if c.remaining >= 2));
            self.combinator_step(combinator, index, ReactionKind::Fulfill, arg);
        } else {
            self.microtasks.push_back(Microtask::CombinatorStep {
                combinator,
                index,
                arg,
            });
        }
    }

    /// Register the resolve-element reaction for the already-proven intrinsic
    /// `Promise.all` dense-Array lane without allocating a
    /// `HeapObj::CombinatorResolver`. The admission proof lives in
    /// `promise_combine`: constructor/resolve/prototype and iterator are
    /// pristine, and `p` is a plain native promise. Pending and already-settled
    /// inputs both preserve FIFO order through `queue_all_fulfillment`.
    fn then_combinator_all_direct(
        &mut self,
        p: u32,
        combinator: u32,
        index: u32,
        cap_reject: Value,
        result: u32,
    ) {
        debug_assert!(index <= i32::MAX as u32);
        let (state, value) = match self.heap.get(p) {
            HeapObj::Promise { state, result, .. } => (*state, *result),
            _ => return,
        };
        match state {
            PromiseState::Pending => {
                // The one arm that stores the combinator and the reject
                // capability into `p`; a settled promise is only read.
                self.store_barrier(
                    crate::heap::gcoracle::PROMISE_REACT,
                    p,
                    Value::heap(combinator),
                );
                self.store_barrier(crate::heap::gcoracle::PROMISE_REACT, p, cap_reject);
                if let HeapObj::Promise {
                    reactions, handled, ..
                } = self.heap.get_mut(p)
                {
                    asyncstats::subscribe(reactions.is_empty());
                    reactions.push(ReactionPair {
                        on_fulfilled: Value::int(index as i32),
                        on_rejected: cap_reject,
                        dependent: combinator,
                        finally: false,
                        is_async: false,
                        is_combinator_all: true,
                    });
                    *handled = true;
                }
            }
            PromiseState::Fulfilled => {
                self.queue_all_fulfillment(combinator, index, value);
            }
            PromiseState::Rejected => {
                if let HeapObj::Promise { handled, .. } = self.heap.get_mut(p) {
                    *handled = true;
                }
                self.microtasks.push_back(Microtask::Reaction {
                    callback: cap_reject,
                    arg: value,
                    dependent: result,
                    kind: ReactionKind::Reject,
                    finally: false,
                });
            }
        }
    }

    // ── Promise combinators ──

    /// `Promise.all/allSettled/race/any(iterable)`. Coerces each input to a
    /// promise and subscribes a native combinator reaction; the shared
    /// `Combinator` state settles the returned promise per the combinator's rule.
    /// NewPromiseCapability(C): construct `C` with a capturing executor and return
    /// `(promise, resolve, reject)`. Works for the native Promise and any subclass
    /// that chains through `super()` (the executor is invoked synchronously with
    /// callable resolve/reject). Throws if C isn't a constructor, the executor
    /// isn't called, or resolve/reject aren't callable.
    pub(crate) fn new_promise_capability(
        &mut self,
        c: Value,
    ) -> Result<(Value, Value, Value), Thrown> {
        if let Some(cap) = self.intrinsic_promise_capability(c) {
            return Ok(cap);
        }
        if !self.is_constructor(c) {
            return Err(Thrown::from_static(
                "TypeError: NewPromiseCapability requires a constructor",
            ));
        }
        // Save/restore for a nested capability; clear so the executor's
        // already-called check starts fresh.
        let saved = self.cap_capture.take();
        let executor = Value::heap(self.heap.alloc(HeapObj::Native(native::CAP_EXECUTOR)));
        let constructed = self.construct(c, &[executor]);
        let captured = self.cap_capture.take();
        self.cap_capture = saved;
        let promise = constructed?;
        let (resolve, reject) = match captured {
            Some(rr) => rr,
            None => {
                return Err(Thrown::from_static(
                    "TypeError: Promise resolve/reject were not set by the executor",
                ))
            }
        };
        if !self.is_callable(resolve) || !self.is_callable(reject) {
            return Err(Thrown::from_static(
                "TypeError: Promise resolve or reject is not callable",
            ));
        }
        Ok((promise, resolve, reject))
    }

    /// NewPromiseCapability(%Promise%) without the construction: the promise
    /// and its two resolving functions, allocated directly, exactly as
    /// `new Promise(executor)` makes them for its executor. The checked
    /// interpreter can also handle an empty direct subclass. Disabled
    /// with another realm alive or under
    /// `ZIPP_NO_PROMISE_CAPABILITY_DIRECT=1`.
    ///
    /// Nothing the construction did is observable for the intrinsic: its
    /// OrdinaryCreateFromConstructor reads `%Promise%.prototype`, which is
    /// non-writable and non-configurable, and the executor it passes is the
    /// built-in GetCapabilitiesExecutor, which only records the two functions.
    /// The construction cost an executor object, a `construct` through the
    /// generic constructor dispatch and a call of the executor: a third of a
    /// `Promise.all` of one element.
    #[inline]
    fn intrinsic_promise_capability(&mut self, c: Value) -> Option<(Value, Value, Value)> {
        if !c.is_heap()
            || self.promise_ctor_intrinsic == 0
            || (!cfg!(feature = "safe-sandbox") && c.heap_index() != self.promise_ctor_intrinsic)
            || !self.realm_global_objs.is_empty()
            || self.active_realm.is_some()
            || self.native_callee_realm.is_some()
            || !promise_capability_direct_enabled()
        {
            return None;
        }
        // The caller already performed constructor and species lookups.
        // A direct, untouched default constructor only forwards the hidden
        // executor to Promise. Its class prototype is a fixed data property.
        #[cfg(feature = "safe-sandbox")]
        if c.heap_index() != self.promise_ctor_intrinsic {
            let idx = c.heap_index();
            let HeapObj::Class(class) = self.heap.get(idx) else { return None };
            if class.parent != Some(self.promise_ctor_intrinsic)
                || class.has_explicit_ctor || class.ctor.is_some()
                || class.has_private_names || class.field_thunk.is_some()
                || class.extends_null || class.dec.is_some()
                || self.proto_of.has(idx) || self.fn_proto_override.contains_key(&idx)
            {
                return None;
            }
            let &proto = self.prototypes.get(&idx)?;
            let cap = self.alloc_promise_capability();
            self.proto_of.insert(cap.0.heap_index(), Value::heap(proto));
            return Some(cap);
        }
        Some(self.alloc_promise_capability())
    }

    /// Build the intrinsic capability after the caller has proved its
    /// constructor. No guest code or GC safe point intervenes in these allocs.
    pub(super) fn alloc_promise_capability(&mut self) -> (Value, Value, Value) {
        let promise = self.alloc_promise();
        let (_, resolve, reject) = self.promise_resolvers(promise);
        (Value::heap(promise), resolve, reject)
    }

    /// Both functions share one AlreadyResolved record. The job's exception
    /// path also needs the id to test whether the thenable already settled it.
    fn promise_resolvers(&mut self, promise: u32) -> (u32, Value, Value) {
        let pair = self.new_resolver_pair();
        let mut alloc = |is_reject| {
            Value::heap(self.heap.alloc_built(|| HeapObj::BoundResolver { promise, is_reject, pair }))
        };
        (pair, alloc(false), alloc(true))
    }

    /// Promise construction and subclass super() use the same executor
    /// protocol. Both functions belong to the constructor's realm.
    pub(super) fn run_promise_executor(&mut self, promise: u32, executor: Value, realm: u32) {
        let (pair, resolve, reject) = self.promise_resolvers(promise);
        self.adopt_fresh_result_to_realm(resolve.heap_index(), self.fn_proto, realm);
        self.adopt_fresh_result_to_realm(reject.heap_index(), self.fn_proto, realm);
        if self.call_value(executor, Value::UNDEFINED, &[resolve, reject]).is_err() {
            let reason = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
            // A throw after either resolving function has run is ignored.
            if self.resolver_pair_fire(pair) {
                self.reject(promise, reason);
            }
        }
    }

    /// `Get(%Promise%, "resolve")` when it is an own data property, read from
    /// its slot: `None` for any other `ctor`, an accessor, an absent key, with
    /// another realm alive, or under `ZIPP_NO_COMBINATOR_LEAN=1` (the caller
    /// then makes the Get). A data property's Get runs nothing and returns
    /// the slot's value; the slot is found once and trusted while %Promise%'s
    /// heap version holds (a key added, deleted or redefined bumps it, an
    /// in-place write changes only the value read here).
    fn promise_ctor_resolve_get(&mut self, ctor: Value) -> Option<Value> {
        let c = self.promise_ctor_intrinsic;
        if c == 0
            || !ctor.is_heap()
            || ctor.heap_index() != c
            || !self.realm_global_objs.is_empty()
            || !combinator_lean_enabled()
        {
            return None;
        }
        let ver = self.heap.version_of(c).wrapping_add(1);
        let HeapObj::Object(m) = self.heap.get(c) else {
            return None;
        };
        let (memo_ver, memo_slot) = self.promise_resolve_memo;
        let slot = if ver != 0 && memo_ver == ver && (memo_slot as usize) < m.vals_len() {
            memo_slot as usize
        } else {
            let slot = m.pos("resolve")?;
            self.promise_resolve_memo = (ver, slot as u32);
            slot
        };
        if m.is_accessor_at(slot) {
            return None;
        }
        Some(m.val_at(slot))
    }

    /// The `Promise` constructor value, for the lowered `Promise.all/race/...`
    /// ops where the receiver `this` isn't threaded. Resolved via
    /// `Promise.prototype.constructor` (so `Get(C, "resolve")` reaches an
    /// overridden `Promise.resolve`).
    pub(crate) fn promise_ctor_value(&mut self) -> Value {
        // The RECORDED intrinsic, not `Get(%Promise.prototype%, "constructor")`.
        //
        // Every caller is asking "is this %Promise% itself" — as the C of
        // PromiseResolve/NewPromiseCapability, or to decide whether a combinator
        // may take its unobservable fast path. That is a question about the
        // intrinsic, and reading it back out of a mutable property answered a
        // different one.
        //
        // It is also a correctness fix, not only a speed one. `Promise.resolve(x)`
        // returns x unchanged only when `Get(x, "constructor")` is C. With
        // `Promise.prototype.constructor` patched to X, a plain promise reports X
        // and the old code compared it against X too — so it passed x through even
        // though C is still %Promise% and the spec requires a fresh adopting
        // promise.
        //
        // Speed: this ran a full property lookup on %Promise.prototype% on EVERY
        // `Promise.resolve`, `Promise.reject` and combinator entry.
        if self.promise_ctor_intrinsic == 0 {
            return Value::UNDEFINED;
        }
        Value::heap(self.promise_ctor_intrinsic)
    }

    pub(crate) fn promise_combine(
        &mut self,
        kind: crate::heap::CombKind,
        iterable: Value,
        ctor: Value,
    ) -> Result<Value, Thrown> {
        // The iterator, per-element value, capability functions and freshly
        // returned Promise are held in Rust locals across re-entrant iterator
        // getters/calls. B214's rule: ROOT them on `host_result_roots` (every
        // exit releases the whole segment here) instead of suspending
        // collection for the entire setup — `Promise.all(gen())` whose `next()`
        // makes millions of temporaries otherwise never collects until the
        // iteration ends.
        let base = self.host_result_roots.len();
        let r = self.promise_combine_rooted(kind, iterable, ctor);
        self.host_result_roots.truncate(base);
        r
    }

    fn promise_combine_rooted(
        &mut self,
        kind: crate::heap::CombKind,
        iterable: Value,
        ctor: Value,
    ) -> Result<Value, Thrown> {
        use crate::heap::CombKind;
        self.host_result_roots.extend([iterable, ctor]);
        // NewPromiseCapability(C) — the result is a C-typed promise (a subclass
        // instance when `this` is a Promise subclass). A throwing/invalid capability
        // (executor not called / called twice / non-callable resolve-reject) throws
        // synchronously per ReturnIfAbrupt. A custom constructor may return any
        // object, so settlement must call its captured capability functions.
        let (cap_promise, cap_resolve, cap_reject) = self.new_promise_capability(ctor)?;
        self.host_result_roots
            .extend([cap_promise, cap_resolve, cap_reject]);
        let result = cap_promise.heap_index();
        // GetPromiseResolve(C): `promiseResolve = Get(C, "resolve")`, which must be
        // callable. This is the spec-observable step the tests check (overriding
        // `Promise.resolve` is visible, and a non-callable resolve rejects). When C
        // isn't a usable object we fall back to internal coercion. An abrupt Get or
        // a non-callable resolve rejects the result (IfAbruptRejectPromise).
        let promise_resolve = if let Some(r) = self.promise_ctor_resolve_get(ctor) {
            Some(r)
        } else if self.is_object_value(ctor) {
            match self.get_prop(ctor, "resolve") {
                Ok(r) => Some(r),
                Err(Thrown(msg)) => {
                    self.reject_capability_with_thrown(cap_reject, &msg)?;
                    return Ok(Value::heap(result));
                }
            }
        } else {
            None
        };
        if let Some(pr) = promise_resolve {
            self.host_result_roots.push(pr);
            if !self.is_callable(pr) {
                let err =
                    self.alloc_error_from_message("TypeError: Promise.resolve is not a function");
                self.reject_capability_with(cap_reject, err)?;
                return Ok(Value::heap(result));
            }
        }
        // Keyed combinators (allKeyed/allSettledKeyed) operate over an OBJECT's own
        // enumerable keys (incl. Symbols): validate it's an object, snapshot the
        // keys, and iterate the corresponding VALUES (reusing the array-iteration
        // path below); the keys are stored on the Combinator (Symbols as their
        // "@@…" form) to build the keyed result on settle.
        let mut comb_keys: Vec<String> = Vec::new();
        let iterable = if matches!(kind, CombKind::AllKeyed | CombKind::AllSettledKeyed) {
            if !self.is_object_value(iterable) {
                let e = self.alloc_error_from_message(
                    "TypeError: Promise.allKeyed argument is not an object",
                );
                self.reject_capability_with(cap_reject, e)?;
                return Ok(Value::heap(result));
            }
            // OwnPropertyKeys (incl. Symbols), filtered to enumerable own props —
            // per PerformPromiseAllKeyed step "For each key of ? OwnPropertyKeys,
            // if desc.[[Enumerable]]". A Symbol key round-trips via its internal
            // "@@…" key string (key_of), so `map.set` in combinator_finish carries
            // it back as a real Symbol on the keyed result object.
            let karr = match self.object_own_keys(iterable) {
                Ok(a) => a,
                Err(Thrown(msg)) => {
                    self.reject_capability_with_thrown(cap_reject, &msg)?;
                    return Ok(Value::heap(result));
                }
            };
            // The key array keeps `kvals`' key values alive across the traps
            // and getters below; each value read joins it on the root stack.
            self.host_result_roots.push(karr);
            let kvals = self.array_snapshot(karr.heap_index());
            if let Err(Thrown(msg)) = self.preflight_native_iteration_work(kvals.len() as u64) {
                self.reject_capability_with_thrown(cap_reject, &msg)?;
                return Ok(Value::heap(result));
            }
            let mut vals = Vec::with_capacity(kvals.len());
            for kv in kvals {
                let ks = self.key_of(kv);
                // Step 6.a is `Let desc be ? promises.[[GetOwnProperty]](key)`,
                // an internal method — so on a Proxy it fires the
                // getOwnPropertyDescriptor trap and its throw REJECTS the
                // result promise. Reading the enumerable flag off the ordinary
                // slot skipped the trap entirely and the promise fulfilled.
                match self.own_is_enumerable_dyn(iterable, &ks) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(Thrown(msg)) => {
                        self.reject_capability_with_thrown(cap_reject, &msg)?;
                        return Ok(Value::heap(result));
                    }
                }
                let v = match self.get_member(iterable, &ks, iterable) {
                    Ok(v) => v,
                    Err(Thrown(msg)) => {
                        self.reject_capability_with_thrown(cap_reject, &msg)?;
                        return Ok(Value::heap(result));
                    }
                };
                comb_keys.push(ks);
                self.host_result_roots.push(v);
                vals.push(v);
            }
            let arr = Value::heap(self.heap.alloc(HeapObj::Array(vals)));
            self.host_result_roots.push(arr);
            arr
        } else {
            iterable
        };
        // GetIterator(iterable): invoke @@iterator to obtain a REAL iterator object
        // (not the array fast-path, which `get_iterator` returns un-stepped) so the
        // lazy step + IteratorClose below work. A non-callable @@iterator / abrupt →
        // reject (IfAbruptRejectPromise). The Get reads nothing a program can
        // see for an array with no own properties and its default prototype,
        // whose `@@iterator` is still the default data method
        // (`builtin_iter_fast`, a version memo): that method stands in for it.
        let iter_get_unobservable = iterable.is_heap()
            && matches!(self.heap.get(iterable.heap_index()), HeapObj::Array(_))
            && combinator_lean_enabled()
            && self.builtin_iter_fast(iterable, true);
        let iter_method = if iter_get_unobservable {
            Ok(self.default_array_iter)
        } else {
            self.get_prop(iterable, "@@iterator")
        };
        let iter_method = match iter_method {
            Ok(m) if self.is_callable(m) => m,
            Ok(_) => {
                let disp = self.display(iterable);
                let e =
                    self.alloc_error_from_message(&format!("TypeError: {disp} is not iterable"));
                self.reject_capability_with(cap_reject, e)?;
                return Ok(Value::heap(result));
            }
            Err(Thrown(msg)) => {
                self.reject_capability_with_thrown(cap_reject, &msg)?;
                return Ok(Value::heap(result));
            }
        };
        self.host_result_roots.push(iter_method);
        // FAST ITERATION lane: a REAL Array whose @@iterator Get yielded the
        // PRISTINE intrinsic (and %ArrayIteratorPrototype%.next is untouched)
        // is stepped INLINE while dense, with the live length re-read per step.
        // A hole demotes at its current index so inherited values/accessors and
        // ordinary `undefined` holes remain observable. While inline, NO user
        // code can run
        // between steps (any per-element path that could call out DEMOTES to
        // a real iterator object first), so these gates can't be invalidated
        // mid-iteration. `fast_pos = None` ⇒ `iter` drives via the protocol.
        let arr_fast = iterable.is_heap()
            && matches!(self.heap.get(iterable.heap_index()), HeapObj::Array(_))
            // `defineProperty` can leave the old dense slot in place while an
            // arr_props data/accessor descriptor becomes authoritative. Sloppy
            // mapped arguments likewise route indexed reads through the live
            // formal cell rather than the Array snapshot. Both must use the
            // ordinary iterator before ANY dense slot is read.
            && !self.array_elements_overlaid(iterable.heap_index())
            && !self.arguments_objs.contains_key(&iterable.heap_index())
            // Very large/sparse Arrays keep their JS length in this side table
            // while the dense Vec contains only a prefix (possibly nothing).
            // Stepping that Vec would stop early instead of observing holes,
            // inherited indexed accessors, and the full live Array length.
            && !self.array_js_len.contains_key(&iterable.heap_index())
            && iter_method.bits() == self.default_array_iter.bits()
            // `builtin_iter_fast` proved `next` pristine with the method.
            && (iter_get_unobservable
                || match self.heap.get(self.array_iter_proto) {
                    HeapObj::Object(p) => p.get("next") == Some(self.default_array_iter_next),
                    _ => false,
                });
        let mut fast_pos: Option<usize> = if arr_fast { Some(0) } else { None };
        let mut iter = Value::UNDEFINED;
        if !arr_fast {
            iter = match self.call_value(iter_method, iterable, &[]) {
                Ok(it) => it,
                Err(Thrown(msg)) => {
                    self.reject_capability_with_thrown(cap_reject, &msg)?;
                    return Ok(Value::heap(result));
                }
            };
        }
        // `iter` is reassigned when the inline lane demotes: it keeps one
        // root slot, rewritten with it.
        let iter_slot = self.host_result_roots.len();
        self.host_result_roots.push(iter);
        // Per-element intrinsic gates: Call(promiseResolve, C, val) and
        // Invoke(nextPromise, "then") collapse to their intrinsic native
        // behavior only when C IS the intrinsic %Promise%, `promiseResolve`
        // IS the intrinsic Promise.resolve, and the prototype/constructor
        // pair is pristine.
        let intrinsic_resolve = ctor.is_heap()
            && ctor.heap_index() == self.promise_ctor_intrinsic
            && promise_resolve.is_some_and(|pr| {
                pr.is_heap()
                    && matches!(self.heap.get(pr.heap_index()),
                                HeapObj::Native(n) if *n == native::PROMISE_RESOLVE)
            })
            && self.promise_proto_pristine();
        // remainingElementsCount starts at 1 (the iteration itself); each element
        // bumps it, each settling element decrements it, and completing the
        // iteration decrements it — when it hits 0 the combinator resolves/rejects.
        // results/settled grow as the iterator is stepped (LAZY, so an abrupt
        // Call(promiseResolve)/Invoke(.then) can IteratorClose the live iterator).
        //
        // Their CAPACITY is the array's length when the inline lane is
        // stepping a dense array: both otherwise start empty and reallocate
        // eight times each on the way to a hundred elements, a tenth of a
        // `Promise.all` of that width. The length is a hint and the entries
        // are still pushed one step at a time; it is bounded, so a huge array
        // does not reserve before the lane has looked at an element.
        // (The inline lane implies a heap Array; `Promise.all(0)` is neither.)
        let expected = match fast_pos {
            Some(_) => match self.heap.get(iterable.heap_index()) {
                HeapObj::Array(items) => items.len().min(COMBINATOR_PRESIZE_MAX),
                _ => 0,
            },
            None => 0,
        };
        let comb = self
            .heap
            .alloc(HeapObj::Combinator(Box::new(crate::heap::CombinatorData {
                kind,
                results: Vec::with_capacity(expected),
                remaining: 1,
                result,
                settled: Vec::with_capacity(expected),
                cap_resolve,
                cap_reject,
                keys: comb_keys,
            })));
        self.host_result_roots.push(Value::heap(comb));
        // Per-element values (the step value, nextPromise, the element
        // resolvers, `then`) are rooted above this mark for one element only:
        // by the next step each is held by a reaction, a queued job, or the
        // combinator itself.
        let element_roots = self.host_result_roots.len();
        let mut native_work = 0u64;
        let direct_all = arr_fast && intrinsic_resolve && kind == CombKind::All && promise_all_direct_enabled();
        loop {
            self.host_result_roots.truncate(element_roots);
            // Array iteration does NOT skip holes: it performs Get(array,
            // index), so an inherited numeric property or accessor may supply
            // the value (and an otherwise-empty hole yields `undefined`). The
            // dense inline lane cannot perform that observable lookup. Demote
            // at the hole's CURRENT position so the ordinary live iterator
            // handles it exactly once.
            let dense = if let Some(pos) = fast_pos {
                let HeapObj::Array(items) = self.heap.get(iterable.heap_index()) else { break };
                let Some(&value) = items.get(pos) else { break };
                if value.is_hole() {
                    iter = Value::heap(self.heap.alloc(HeapObj::Iterator {
                        items: Vec::new(),
                        index: pos,
                        proto: self.array_iter_proto,
                        live: Some((iterable.heap_index(), 1)),
                    }));
                    self.host_result_roots[iter_slot] = iter;
                    fast_pos = None;
                    None
                } else {
                    fast_pos = Some(pos + 1);
                    Some(value)
                }
            } else {
                None
            };
            // IteratorStep; a throwing next() leaves the iterator done → no close.
            let val = if let Some(v) = dense {
                v
            } else {
                match self.iterator_step(iter) {
                    Ok(Some(v)) => v,
                    Ok(None) => break,
                    Err(Thrown(msg)) => {
                        self.reject_capability_with_thrown(cap_reject, &msg)?;
                        return Ok(Value::heap(result));
                    }
                }
            };
            native_work = native_work.saturating_add(1);
            if let Err(Thrown(msg)) = self.preflight_native_iteration_work(native_work) {
                let err = self.alloc_error_from_message(&msg);
                self.host_result_roots.push(err);
                if fast_pos.is_none() {
                    self.iterator_close_quiet(iter);
                }
                self.reject_capability_with(cap_reject, err)?;
                return Ok(Value::heap(result));
            }
            // DEMOTE before any per-element path that could run user code: a
            // non-intrinsic resolve/constructor, or a heap OBJECT value that
            // is not a plain promise (its constructor Get / thenable `then`
            // Get may invoke an accessor). The replacement is a real live
            // array iterator parked at the current position, so any user
            // code that patches the iterator protocol from here on is
            // honoured by the generic loop.
            let plain = fast_pos.is_some() && intrinsic_resolve && val.is_heap()
                && self.promise_instance_plain(val.heap_index());
            if let Some(pos) = fast_pos {
                // `intrinsic_resolve` holds the prototype-and-constructor
                // proof, taken once above. Nothing between two elements of
                // this lane can run user code (whatever could demotes first),
                // so that half cannot have changed; what differs from element
                // to element is the instance half.
                if !intrinsic_resolve || (!plain && self.is_object_value(val)) {
                    iter = Value::heap(self.heap.alloc(HeapObj::Iterator {
                        items: Vec::new(),
                        index: pos,
                        proto: self.array_iter_proto,
                        live: Some((iterable.heap_index(), 1)),
                    }));
                    self.host_result_roots[iter_slot] = iter;
                    fast_pos = None;
                }
            }
            let index = match self.heap.get_mut(comb) {
                HeapObj::Combinator(__c) => {
                    let crate::heap::CombinatorData {
                        results,
                        settled,
                        remaining,
                        ..
                    } = &mut **__c;
                    let i = results.len() as u32;
                    results.push(Value::UNDEFINED);
                    settled.push(false);
                    *remaining += 1;
                    i
                }
                _ => break,
            };
            // The dense array already roots val. Direct subscription runs no
            // user code and cannot collect. A demotion above takes the rooted
            // path for this and all following elements.
            if direct_all && fast_pos.is_some() && index <= i32::MAX as u32 {
                // The instance check above already proved the heap kind.
                let p = if plain { val.heap_index() } else { self.adopt_into_new_promise(val) };
                self.then_combinator_all_direct(p, comb, index, cap_reject, result);
                continue;
            }
            self.host_result_roots.push(val);
            // nextPromise = Call(promiseResolve, C, «val») — OBSERVABLE. An abrupt
            // here closes the (still-open) iterator, then rejects with the ORIGINAL
            // error (IteratorClose preserves the throw).
            let next = if fast_pos.is_some() {
                // Intrinsic PromiseResolve(%Promise%, val) with an INERT val
                // (gates above): a PLAIN promise passes through (its
                // constructor Get is unobservable and yields %Promise%); a
                // non-object coerces to a fresh fulfilled native promise (a
                // primitive can never be a thenable — no callout).
                Value::heap(self.to_promise(val))
            } else {
                match promise_resolve {
                    Some(pr) => match self.call_value(pr, ctor, &[val]) {
                        Ok(v) => v,
                        Err(Thrown(msg)) => {
                            let err = self.take_thrown(&msg);
                            self.host_result_roots.push(err);
                            self.iterator_close_quiet(iter);
                            // IfAbruptRejectPromise: settle through the capability's
                            // observable [[Reject]] (a custom constructor's reject is
                            // visibly invoked), not the internal reject.
                            self.reject_capability_with(cap_reject, err)?;
                            return Ok(Value::heap(result));
                        }
                    },
                    // No usable constructor: coerce to a native promise for the Invoke.
                    None => Value::heap(self.to_promise(val)),
                }
            };
            self.host_result_roots.push(next);
            // onFulfilled / onRejected per PerformPromise{All,AllSettled,Race,Any}: a
            // per-index "resolveElement"/"rejectElement" (CombinatorResolver) is used
            // only where the algorithm collects a per-input outcome; otherwise the
            // SHARED result-capability [[Resolve]]/[[Reject]] is passed directly. So
            // every Promise.all element sees the SAME reject function, Promise.race
            // uses the capability pair directly, and Promise.any shares the resolve.
            let element_resolver = |vm: &mut Self, is_reject: bool| {
                Value::heap(vm.heap.alloc(HeapObj::CombinatorResolver {
                    combinator: comb,
                    index,
                    is_reject,
                }))
            };
            let res_f = match kind {
                CombKind::Race | CombKind::Any => cap_resolve,
                CombKind::All
                | CombKind::AllSettled
                | CombKind::AllKeyed
                | CombKind::AllSettledKeyed => element_resolver(self, false),
            };
            let res_r = match kind {
                CombKind::All | CombKind::Race | CombKind::AllKeyed => cap_reject,
                CombKind::Any | CombKind::AllSettled | CombKind::AllSettledKeyed => {
                    element_resolver(self, true)
                }
            };
            self.host_result_roots.extend([res_f, res_r]);
            // Invoke(nextPromise, "then", «res_f, res_r») — OBSERVABLE; abrupt →
            // close + reject with the original error.
            let outcome = if fast_pos.is_some() {
                // `next` is a PLAIN promise on a pristine prototype (gates
                // above): Get(next,"then") is unobservable and yields the
                // intrinsic, whose PerformPromiseThen takes the plain-
                // dependent lane — infallible. Tick-identical: the reactions
                // are registered synchronously either way. The dependent
                // promise is unobservable AND unused — both handlers are
                // native resolver objects (CombinatorResolver/BoundResolver),
                // whose reaction dispatch never touches `dependent` — so the
                // combinator's own result promise stands in as an inert
                // placeholder rather than allocating a throwaway promise.
                self.then_internal(next.heap_index(), res_f, res_r, Some(result));
                Ok(Value::UNDEFINED)
            } else {
                match self.get_prop(next, "then") {
                    Ok(then_fn) => {
                        self.host_result_roots.push(then_fn);
                        self.call_value(then_fn, next, &[res_f, res_r])
                    }
                    Err(e) => Err(e),
                }
            };
            if let Err(Thrown(msg)) = outcome {
                let err = self.take_thrown(&msg);
                self.host_result_roots.push(err);
                self.iterator_close_quiet(iter);
                self.reject_capability_with(cap_reject, err)?;
                return Ok(Value::heap(result));
            }
        }
        // Iteration complete: drop the initial count. Race never uses the counter
        // (it settles on the first element), so its empty form stays pending.
        if !matches!(kind, CombKind::Race) {
            let now_zero = if let HeapObj::Combinator(__c) = self.heap.get_mut(comb) {
                let remaining = &mut __c.remaining;
                *remaining -= 1;
                *remaining == 0
            } else {
                false
            };
            if now_zero {
                self.combinator_finish(comb);
            }
        }
        Ok(Value::heap(result))
    }

    /// IfAbruptRejectPromise: consume the original thrown value, call the
    /// observable capability's reject function, and propagate a throw from it.
    fn reject_capability_with_thrown(&mut self, reject: Value, msg: &str) -> Result<(), Thrown> {
        let e = self.take_thrown(msg);
        self.reject_capability_with(reject, e)
    }

    /// Call a capability's `reject` with `err`, which is only a Rust local:
    /// rooted across the call, since a custom capability's reject is guest code.
    fn reject_capability_with(&mut self, reject: Value, err: Value) -> Result<(), Thrown> {
        self.with_host_roots(&[err], |vm| vm.call_value(reject, Value::UNDEFINED, &[err]))?;
        Ok(())
    }

    /// The live thrown value (`pending_throw`), or a fresh error from the message.
    fn take_thrown(&mut self, msg: &str) -> Value {
        match self.pending_throw.take() {
            Some(v) => v,
            None => self.alloc_error_from_message(msg),
        }
    }

    /// When a combinator's remainingElementsCount reaches 0, settle its result:
    /// All/AllSettled resolve with the collected array, Any rejects with an
    /// AggregateError of the collected reasons. A no-op while count > 0 or for Race.
    fn combinator_finish(&mut self, comb: u32) {
        use crate::heap::CombKind;
        let (ckind, remaining, cap_resolve, cap_reject) = match self.heap.get(comb) {
            HeapObj::Combinator(__c) => {
                let crate::heap::CombinatorData {
                    kind,
                    remaining,
                    cap_resolve,
                    cap_reject,
                    ..
                } = &**__c;
                (*kind, *remaining, *cap_resolve, *cap_reject)
            }
            _ => return,
        };
        if remaining != 0 || ckind == CombKind::Race {
            return;
        }
        // The combinator is done: `remaining` reached 0 once, with every
        // element recorded, and a later element call finds its index settled
        // and returns before it reads these. Moved out, not copied.
        let (collected, comb_keys) = match self.heap.get_mut(comb) {
            HeapObj::Combinator(__c) => (
                std::mem::take(&mut __c.results),
                std::mem::take(&mut __c.keys),
            ),
            _ => return,
        };
        // Settle THROUGH the result capability (per spec): Any rejects with an
        // AggregateError of the collected reasons; All/AllSettled resolve with the
        // collected array. (On the native path the cap functions are BoundResolvers
        // bound to `result`, so this is the same as self.resolve/reject(result, …).)
        match ckind {
            CombKind::Any => {
                let e = self.alloc_aggregate_error(collected);
                let _ = self.call_value(cap_reject, Value::UNDEFINED, &[e]);
            }
            CombKind::AllKeyed | CombKind::AllSettledKeyed => {
                // Build a NULL-prototype object mapping each key to its value/record.
                let mut map = ObjMap::new();
                for (k, v) in comb_keys.iter().zip(collected.iter()) {
                    map.set(k, *v);
                }
                let obj = self.heap.alloc(HeapObj::Object(Box::new(map)));
                self.proto_of.insert(obj, Value::NULL);
                if let Err(Thrown(msg)) =
                    self.call_value(cap_resolve, Value::UNDEFINED, &[Value::heap(obj)])
                {
                    self.combinator_reject_on_resolve_throw(cap_reject, msg);
                }
            }
            _ => {
                let arr = Value::heap(self.heap.alloc(HeapObj::Array(collected)));
                // The intrinsic capability's resolve is a resolving function:
                // calling it is its [[AlreadyResolved]] check and Resolve,
                // which is all `call_value` would reach after its dispatch.
                if combinator_lean_enabled() && cap_resolve.is_heap() {
                    if let HeapObj::BoundResolver {
                        promise,
                        is_reject: false,
                        pair,
                    } = *self.heap.get(cap_resolve.heap_index())
                    {
                        if self.resolver_pair_fire(pair) {
                            self.resolve(promise, arr);
                        }
                        return;
                    }
                }
                if let Err(Thrown(msg)) = self.call_value(cap_resolve, Value::UNDEFINED, &[arr]) {
                    self.combinator_reject_on_resolve_throw(cap_reject, msg);
                }
            }
        }
    }

    /// A combinator's result capability `resolve` threw (a custom subclass may
    /// install a throwing resolve): per IfAbruptRejectPromise, reject the result
    /// promise with the thrown VALUE (preserved via `pending_throw`, not a
    /// reconstructed error).
    fn combinator_reject_on_resolve_throw(&mut self, cap_reject: Value, msg: String) {
        let e = match self.pending_throw.take() {
            Some(v) => v,
            None => self.alloc_error_from_message(&msg),
        };
        let _ = self.call_value(cap_reject, Value::UNDEFINED, &[e]);
    }

    /// Perform one combinator step: the input at `index` settled (`kind`) with
    /// `value`. Updates the shared state and settles the combinator's promise
    /// when its rule is met (the one-shot `settle` guard absorbs later inputs).
    pub(crate) fn combinator_step(
        &mut self,
        comb: u32,
        index: u32,
        kind: ReactionKind,
        value: Value,
    ) {
        use crate::heap::CombKind;
        let idx = index as usize;
        // Single lookup: check [[AlreadyCalled]], read metadata, and for the
        // non-allocating outcome-recording arms (`Promise.all` / `allKeyed`
        // fulfill and `Promise.any` reject) write `results[idx]` and decrement
        // `remaining` immediately without extra `heap.get_mut` round-trips.
        let (ckind, cap_resolve, cap_reject, fast_done) = match self.heap.get_mut(comb) {
            HeapObj::Combinator(__c) => {
                let s = &mut __c.settled[idx];
                if *s {
                    return;
                }
                *s = true;
                let ckind = __c.kind;
                if matches!(
                    (ckind, kind),
                    (CombKind::All | CombKind::AllKeyed, ReactionKind::Fulfill)
                        | (CombKind::Any, ReactionKind::Reject)
                ) {
                    __c.results[idx] = value;
                    __c.remaining -= 1;
                    (ckind, __c.cap_resolve, __c.cap_reject, Some(__c.remaining == 0))
                } else {
                    (ckind, __c.cap_resolve, __c.cap_reject, None)
                }
            }
            _ => return,
        };
        if let Some(done) = fast_done {
            if value.is_heap() {
                self.heap.write_barrier_val(comb, value);
            }
            if done {
                self.combinator_finish(comb);
            }
            return;
        }
        // Each immediate settle goes THROUGH the result capability's
        // [[Resolve]]/[[Reject]] (observable for a custom `this`-constructor; on the
        // native path the cap functions resolve/reject `result` directly).
        match (ckind, kind) {
            (CombKind::Race, ReactionKind::Fulfill) => {
                let _ = self.call_value(cap_resolve, Value::UNDEFINED, &[value]);
            }
            (CombKind::Race, ReactionKind::Reject) => {
                let _ = self.call_value(cap_reject, Value::UNDEFINED, &[value]);
            }
            (CombKind::All | CombKind::AllKeyed, ReactionKind::Reject) => {
                let _ = self.call_value(cap_reject, Value::UNDEFINED, &[value]);
            }
            (CombKind::Any, ReactionKind::Fulfill) => {
                let _ = self.call_value(cap_resolve, Value::UNDEFINED, &[value]);
            }
            (CombKind::AllSettled | CombKind::AllSettledKeyed, _) => {
                let stored = self.make_settled_record(kind, value);
                // Nursery barrier: a combinator pending across a collection is
                // old; the settled record it stores may be young.
                self.heap.write_barrier_val(comb, stored);
                let done = if let HeapObj::Combinator(__c) = self.heap.get_mut(comb) {
                    __c.results[idx] = stored;
                    __c.remaining -= 1;
                    __c.remaining == 0
                } else {
                    false
                };
                if done {
                    self.combinator_finish(comb);
                }
            }
            (CombKind::All | CombKind::AllKeyed, ReactionKind::Fulfill)
            | (CombKind::Any, ReactionKind::Reject) => unreachable!(),
        }
    }

    /// Build a `Promise.allSettled` record: `{status:'fulfilled', value}` or
    /// `{status:'rejected', reason}`.
    pub(crate) fn make_settled_record(&mut self, kind: ReactionKind, value: Value) -> Value {
        let mut map = ObjMap::new();
        match kind {
            ReactionKind::Fulfill => {
                let s = self.alloc_str("fulfilled".to_string());
                map.set("status", s);
                map.set("value", value);
            }
            ReactionKind::Reject => {
                let s = self.alloc_str("rejected".to_string());
                map.set("status", s);
                map.set("reason", value);
            }
        }
        Value::heap(self.heap.alloc(HeapObj::Object(Box::new(map))))
    }

    /// Build an `AggregateError`-like object `{name, message, errors}` for a
    /// failed `Promise.any`.
    pub(crate) fn alloc_aggregate_error(&mut self, errors: Vec<Value>) -> Value {
        // name/message/errors are all non-enumerable own data properties.
        let attr = PropAttr {
            writable: true,
            enumerable: false,
            configurable: true,
            accessor: false,
            setter: Value::UNDEFINED,
        };
        let mut map = ObjMap::new();
        // (`name` is inherited from %AggregateError.prototype%, linked below.)
        let msg = self.alloc_str("All promises were rejected".to_string());
        map.define("message", msg, attr);
        let errs = Value::heap(self.heap.alloc(HeapObj::Array(errors)));
        map.define("errors", errs, attr);
        let idx = self.heap.alloc(HeapObj::Object(Box::new(map)));
        self.mark_error_data(idx); // [[ErrorData]] internal slot
                                     // Link [[Prototype]] to %AggregateError.prototype% (error_protos[7]) so the
                                     // internally-created error is a real AggregateError instance:
                                     // getPrototypeOf === AggregateError.prototype and `.constructor` resolves to
                                     // AggregateError (instanceof already held via the error-ctor name check).
        if self.error_protos[7] != 0 {
            self.proto_of.insert(idx, Value::heap(self.error_protos[7]));
        }
        Value::heap(idx)
    }

    /// Resume (or start) a suspended async activation `idx` with `input` — the
    /// awaited value (fulfill) or the reason to throw in at the await point
    /// (reject). Runs until the next `await` (re-parks the window + subscribes to
    /// the awaited promise), a normal return (resolves the result Promise), or an
    /// uncaught throw (rejects it). Mirrors `generator_method`'s resume path, but
    /// restores the activation's `try` handlers so a rejection can be caught.
    ///
    /// The AsyncResume that calls this is a microtask job. If it reaches another
    /// settled promise while no older job is queued, the next resume job is known
    /// to be next in FIFO order and stays inside `drive_async_body`'s bounded
    /// trampoline.
    ///
    /// Every drive, and every first run (`alloc_async`), installs its own
    /// settled-await state (`async_inline_frame`, `async_inline_budget`) and puts
    /// back the one it found: a body run from inside another's (an async call, a
    /// nested drain) must neither inherit nor consume the outer one's.
    ///
    /// `budget`: how many settled awaits can go on in place; what is left of it
    /// is returned.
    fn run_async_resume(&mut self, activation: u32, input: Resume, budget: u32) -> u32 {
        let saved = (self.async_inline_frame, self.async_inline_activation, self.async_inline_budget);
        self.async_inline_frame = usize::MAX;
        self.async_inline_budget = budget;
        if matches!(self.heap.get(activation), HeapObj::AsyncGenerator(_)) {
            self.drive_async_gen_job(activation, input);
        } else {
            self.drive_async_body(activation, input);
        }
        let left = self.async_inline_budget;
        (self.async_inline_frame, self.async_inline_activation, self.async_inline_budget) = saved;
        left
    }

    /// [`Self::await_continue_in_place`] with jobs waiting: `await v` of the
    /// promise of a call that is itself at an `await`, when that call's resume
    /// is the next job.
    ///
    /// This activation queues for `v` first, as `await` does, and then the
    /// callee's jobs run here for as long as they are the next ones. Its own
    /// resume, which settling `v` queued in its place, is mostly the next one
    /// then: nothing had to be parked. Else it suspends, with that done
    /// already (`await_subscribed`).
    #[inline(never)]
    fn await_callee_in_place(&mut self, v: Value) -> Option<Value> {
        /// Each level holds the native stack of a body and its runner, and is
        /// one of the nested runs a sandbox allows few of.
        const MAX_NEST: u32 = if cfg!(feature = "safe-sandbox") { 2 } else { 8 };
        if !v.is_heap() || self.async_nest >= MAX_NEST || self.reentry_exhausted() || !await_callee_enabled() {
            return None;
        }
        #[cfg(jit_native)]
        if self.at_call_cap() {
            return None;
        }
        let p = v.heap_index();
        if !matches!(self.heap.get(p), HeapObj::Promise { state: PromiseState::Pending, .. }) {
            return None;
        }
        let me = self.async_inline_activation;
        let mut subscribed = false;
        while let Some(Microtask::AsyncResume { activation, input }) = self.microtasks.front().map(Microtask::copied) {
            if activation == me {
                let Resume::Value(r) = input else { break };
                self.take_next_job();
                self.async_inline_budget = self.async_inline_budget.saturating_sub(1);
                asyncstats::inline_await();
                return Some(r);
            }
            let callee = match self.heap.get(activation) {
                HeapObj::AsyncState(a) => a.result == p && matches!(a.state, GenState::Suspended(_)),
                HeapObj::AsyncGenerator(g) => {
                    g.queue.front().is_some_and(|r| r.promise == p) && matches!(g.state, GenState::Suspended(_))
                }
                _ => false,
            };
            if !callee || self.async_inline_budget <= 1 {
                break;
            }
            if !subscribed {
                subscribed = true;
                self.settle_subscribe(p, me);
            }
            self.take_next_job();
            self.active_microtasks.push(Microtask::AsyncResume { activation, input });
            self.async_nest += 1;
            self.async_inline_budget = self.run_async_resume(activation, input, self.async_inline_budget - 1).max(1);
            self.async_nest -= 1;
            self.active_microtasks.pop();
        }
        self.await_subscribed = subscribed;
        None
    }

    /// Take the next job off the queue, as the drain does.
    #[inline]
    fn take_next_job(&mut self) {
        drop(self.microtasks.pop_front());
        self.microtasks_old = self.microtasks_old.saturating_sub(1);
    }

    /// The value an `Await` at frame `frame_idx` continues with in place, or
    /// `None` to suspend. `v` is what PromiseResolve gave the `Await` arm. Only
    /// the activation `drive_async` marked (`async_inline_frame`), with
    /// budget left and the microtask queue empty, continues.
    ///
    /// Await(v) is PerformPromiseThen on PromiseResolve(%Promise%, v) and a
    /// return to the job that resumed the activation. For a promise already
    /// fulfilled, or a primitive (which PromiseResolve wraps in a promise
    /// fulfilled with it, with no `then` lookup), that enqueues the
    /// activation's resume job at once and nothing else; with the queue empty
    /// the job is the next one the drain runs, and the drain does nothing
    /// observable between two jobs. So running the job's work here, at the
    /// await, is the same execution: the trampoline in `drive_async_body`
    /// already ran it one step later, after popping and re-pushing the frame.
    /// A rejected promise, a pending one and any object (a thenable's `then`
    /// is a Get) suspend as before.
    #[inline]
    pub(crate) fn await_continue_in_place(&mut self, frame_idx: usize, v: Value) -> Option<Value> {
        if frame_idx != self.async_inline_frame || self.async_inline_budget == 0 {
            return None;
        }
        if !self.microtasks.is_empty() {
            return self.await_callee_in_place(v);
        }
        let r = self.await_settled_inline(v)?;
        self.async_inline_budget -= 1;
        asyncstats::inline_await();
        Some(r)
    }

    /// Consecutive awaits of numeric primitives can only resume in the
    /// current job window. The caller has ruled out callbacks and GC polls
    /// inside this prefix. Leave traced awaits to normal dispatch.
    #[cfg(all(feature = "meter-only", feature = "safe-sandbox", not(feature = "jit"), not(test)))]
    pub(super) fn take_numeric_awaits(&mut self, requested: u32) -> Option<u32> {
        if self.frames.len() - 1 != self.async_inline_frame
            || self.async_inline_budget == 0
            || !self.microtasks.is_empty()
            || asyncstats::enabled()
        {
            return None;
        }
        let n = requested.min(self.async_inline_budget);
        self.async_inline_budget -= n;
        Some(n)
    }

    /// The settled value of `v` for [`Self::await_continue_in_place`].
    #[inline]
    fn await_settled_inline(&self, v: Value) -> Option<Value> {
        if !v.is_heap() {
            return Some(v);
        }
        match self.heap.get(v.heap_index()) {
            HeapObj::Promise {
                state: PromiseState::Fulfilled,
                result,
                ..
            } => Some(*result),
            HeapObj::Promise { .. } => None,
            // A heap primitive (a string, symbol or BigInt) as a number is.
            _ if !self.is_object_value(v) => Some(v),
            _ => None,
        }
    }

    fn drive_async_body(&mut self, idx: u32, input: Resume) {
        let HeapObj::AsyncState(a) = self.heap.get_mut(idx) else { return };
        let GenState::Suspended(mut resume_ip) = a.state else { return };
        let (fid, closure) = (crate::vm::read_alone(&a.func), crate::vm::read_alone(&a.closure));
        let (result, callee) = (a.result, a.callee);
        a.state = GenState::Running;
        // While this activation runs, its window belongs to this invocation.
        // A suspension parks it back on the heap. Completion returns it to the pool.
        let saved = crate::vm::move_vec(std::mem::take(&mut a.regs));
        let saved_handlers = crate::vm::move_vec(std::mem::take(&mut a.handlers));
        let reg_count = saved.len();
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + reg_count) {
            // Can't make progress — abandon the activation and reject its result.
            if let HeapObj::AsyncState(a) = self.heap.get_mut(idx) {
                a.state = GenState::Completed;
            }
            self.give_activation_regs(saved);
            let e = self.alloc_error_from_message("RangeError: Maximum call stack size exceeded");
            self.reject_thrown_job(result, e);
            return;
        }
        self.regs.extend_from_slice(&saved);
        self.bump_regs_hw(new_base + reg_count);
        let stop = self.frames.len();
        let mut resume_input = input;
        let mut resume_handlers = saved_handlers;
        // Periodically re-queue even when the queue stays empty. This restores a
        // GC checkpoint for allocation-heavy loops without giving up the common
        // settled-promise fast path. The `Await` arm continues a settled await
        // in place while the activation's frame is `stop` (see
        // `await_continue_in_place`); the loop below catches the ones it
        // leaves. The mark is set only while that frame runs: once it is
        // popped, `to_promise` and `resolve` can run a `then` getter whose
        // own frames (an async generator's body) start at `stop` again.
        let armed = async_settled_trampoline_enabled();
        // The activation owns and traces its immutable callee. Reuse the
        // captured identity for every resumed frame, without a side-table lookup.
        let outcome = loop {
            self.frames.push(Frame {
                super_done: false,
                args_obj: u32::MAX,
                eval_scope: u32::MAX,
                arg_win: u32::MAX,
                argc: 0,
                is_eval: false,
                construct_this: false,
                gen: u32::MAX,
                func: fid,
                base: new_base,
                ip: 0,
                ret_dst: 0,
                closure,
                handlers: resume_handlers,
                new_target: Value::UNDEFINED,
                // The creating call's function value (named fn-expression
                // self-name identity survives suspension).
                callee,
            });
            // A mapped `arguments` object aliases every resumed frame window.
            self.relink_mapped_args(idx, stop, new_base);
            if armed {
                (self.async_inline_frame, self.async_inline_activation) = (stop, idx);
            }
            // Position the resume point and deliver the awaited value/rejection.
            let outcome = match resume_input {
                Resume::Value(v) | Resume::Return(v) => {
                    if let Instr::Await { dst, .. } = self.func(fid as usize).code[resume_ip] {
                        self.regs[new_base + dst as usize] = v;
                    }
                    self.frames[stop].ip = resume_ip + 1;
                    self.async_run_body(stop, fid, new_base)
                }
                Resume::Throw(e) => {
                    // Throw the rejection in at the await point. A caught
                    // rejection resumes at its parked handler; otherwise it
                    // becomes the async function's rejected result.
                    self.pending_throw = Some(e);
                    if self.unwind_to_handler(e, stop) {
                        self.pending_throw = None;
                        self.run_loop(stop)
                    } else {
                        Err(Thrown(String::new()))
                    }
                }
            };
            self.async_inline_frame = usize::MAX;
            let Some((awaited, await_ip, handlers)) = self.pending_await.take() else {
                break outcome;
            };

            // Queued for what it awaits already (`await_callee_in_place`).
            let subscribed = std::mem::take(&mut self.await_subscribed);
            // A settled native promise already has the value or reason
            // needed for the next job. Read it once, including when another
            // job is waiting and the continuation must go to the queue.
            let settled = if awaited.is_heap() && !subscribed {
                self.settled_await(awaited.heap_index())
            } else {
                None
            };
            if let Some(next_input) = settled.filter(|_| self.async_inline_budget != 0 && self.microtasks.is_empty()) {
                self.async_inline_budget -= 1;
                asyncstats::inline_await();
                resume_ip = await_ip;
                resume_input = next_input;
                resume_handlers = handlers;
                continue;
            }

            let back = self.repark_window(saved, new_base);
            // Nursery barrier: re-parked window into a possibly-old holder.
            self.heap.write_barrier(idx);
            if let HeapObj::AsyncState(a) = self.heap.get_mut(idx) {
                a.state = GenState::Suspended(await_ip);
                a.regs = crate::vm::move_vec(back);
                a.handlers = crate::vm::move_vec(handlers);
            }
            if !subscribed {
                self.async_wait(idx, awaited, settled);
            }
            self.service_deferred_async_gen();
            return;
        };
        if let HeapObj::AsyncState(a) = self.heap.get_mut(idx) {
            a.state = GenState::Completed;
        }
        self.give_activation_regs(saved);
        match outcome {
            Ok(ret) => {
                if self.module_body_results.remove(&result) {
                    // Module body: the capability resolves with undefined —
                    // a thenable completion value must not be adopted
                    // (adoption makes a completed module look suspended and
                    // deadlocks its importers).
                    self.resolve(result, Value::UNDEFINED);
                } else {
                    if ret.is_heap() {
                        self.resolve_fresh_promise(result, ret);
                    } else {
                        self.resolve(result, ret);
                    }
                }
            }
            Err(_) => {
                let e = match self.pending_throw.take() {
                    Some(v) => v,
                    None => self.alloc_error_from_message("Error"),
                };
                // The unwind already truncated the window; keep regs consistent.
                self.regs.truncate(new_base);
                self.reject_thrown_job(result, e);
            }
        }
    }

    /// Run the async activation whose frame `stop`, a call of `fid`, is on top
    /// with its window at `base`, from that frame's `ip`: by its compiled body
    /// once there is one, else in the interpreter. As `run_loop(stop)` leaves
    /// it, an `await` it stops at is in `pending_await`.
    #[inline]
    fn async_run_body(&mut self, stop: usize, fid: u32, base: usize) -> Result<Value, Thrown> {
        #[cfg(jit_native)]
        if self.jit_enabled
            && self.jit_recurse_depth == 0
            && self.jit.fn_state(fid) != crate::codegen::FN_DEAD
            && !self.jit.metered()
            && self.frames[stop].args_obj == u32::MAX
            && crate::codegen::async_jit_enabled()
            && !self.at_call_cap()
            && self.jit_func_eligible(fid)
        {
            let ip = self.frames[stop].ip;
            if let Some((v, bail)) = self.try_run_gen_jit(fid, ip as u32, base) {
                if bail == crate::codegen::NO_BAIL {
                    if let Some(mut f) = self.frames.pop() {
                        if f.handlers.capacity() != 0 {
                            crate::vm::handler_pool::give(&mut self.handler_pool, std::mem::take(&mut f.handlers));
                        }
                    }
                    self.regs.truncate(base);
                    return Ok(v);
                }
                if bail & crate::codegen::GEN_YIELD_BIT != 0 {
                    let handlers = self.frames.pop().map(|f| f.handlers).unwrap_or_default();
                    if let Some(p) = &mut self.pending_await {
                        p.2 = handlers;
                    }
                    return Ok(v);
                }
                self.frames[stop].ip = bail as usize;
                if let Some(e) = self.pending_throw.take() {
                    if !self.unwind_to_handler(e, stop) {
                        self.pending_throw = Some(e);
                        return Err(Thrown(String::new()));
                    }
                }
            }
        }
        #[cfg(not(jit_native))]
        let _ = (fid, base);
        self.run_loop(stop)
    }

    /// Run one microtask. A reaction's callback may be a JS function (re-enters
    /// the VM; a throw REJECTS the dependent, never unwinds the drain), a native
    /// BoundResolver, or undefined (pass-through). `AsyncResume` resumes an async
    /// activation (Stage 2).
    fn run_current_microtask(&mut self) {
        // Copy just this variant's fields before guest code can re-enter.
        let Some(task) = self.active_microtasks.last() else {
            return;
        };
        match *task {
            Microtask::Reaction {
                callback,
                arg,
                dependent,
                kind,
                finally,
            } => {
                if finally || callback.is_undefined() {
                    // A finally callback runs without arguments before forwarding.
                    if finally && !callback.is_undefined()
                        && self.call_value(callback, Value::UNDEFINED, &[]).is_err()
                    {
                        let r = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
                        self.reject_thrown_job(dependent, r);
                        return;
                    }
                    match kind {
                        ReactionKind::Fulfill => self.resolve(dependent, arg),
                        ReactionKind::Reject => self.reject(dependent, arg),
                    }
                    return;
                }
                if callback.is_heap() {
                    match *self.heap.get(callback.heap_index()) {
                        HeapObj::BoundResolver { promise, is_reject, pair } => {
                            // [[AlreadyResolved]]: only the pair's first call acts.
                            if self.resolver_pair_fire(pair) {
                                if is_reject {
                                    self.reject(promise, arg);
                                } else {
                                    self.resolve(promise, arg);
                                }
                            }
                            return;
                        }
                        HeapObj::CombinatorResolver { combinator, index, .. } => {
                            // Here the kind comes from the reaction list.
                            self.combinator_step(combinator, index, kind, arg);
                            return;
                        }
                        _ => {}
                    }
                }
                match self.call_value(callback, Value::UNDEFINED, &[arg]) {
                    Ok(ret) => self.resolve(dependent, ret),
                    Err(_) => {
                        let r = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
                        self.reject_thrown_job(dependent, r);
                    }
                }
            }
            // Resumes a suspended async activation with the settled value (or by
            // throwing the rejection reason in at the await point). An async
            // generator routes to its own driver.
            Microtask::AsyncResume { activation, input } => {
                let budget = if async_settled_trampoline_enabled() { 1024 } else { 0 };
                self.run_async_resume(activation, input, budget);
            }
            Microtask::CombinatorStep { combinator, index, arg } => {
                self.combinator_step(combinator, index, ReactionKind::Fulfill, arg)
            }
            Microtask::FinalizationCleanup { registry } => {
                self.run_finalization_cleanup(registry)
            }
            // PromiseResolveThenableJob: run then.call(thenable, resolveFn, rejectFn).
            // The resolving functions settle `promise` (one-shot via settle's Pending
            // guard, so a thenable that calls both / twice is handled). A throwing
            // `then` rejects the promise (a no-op if it already settled).
            Microtask::ThenableJob {
                thenable,
                then,
                promise,
                ..
            } => {
                // Get("then") ran during Resolve. At the job's FIFO turn,
                // verify both the captured function and the current species.
                // An intrinsic then cannot expose either resolver or its
                // unused result promise. A forwarding reaction does the same
                // work at the same later tick, including a second thenable Get.
                if then == Value::heap(self.promise_then_intrinsic)
                    && thenable.is_heap()
                    && self.promise_inline_plain(thenable.heap_index())
                {
                    self.then_internal(
                        thenable.heap_index(),
                        Value::UNDEFINED,
                        Value::UNDEFINED,
                        Some(promise),
                    );
                    return;
                }
                let (pair, res, rej) = self.promise_resolvers(promise);
                // The active job is a traced owner across the guest call,
                // even if that call recursively drains the queue.
                if let Some(Microtask::ThenableJob { resolve, reject, .. }) =
                    self.active_microtasks.last_mut()
                {
                    *resolve = res;
                    *reject = rej;
                }
                if let Err(Thrown(msg)) = self.call_value(then, thenable, &[res, rej]) {
                    let e = match self.pending_throw.take() {
                        Some(v) => v,
                        None => self.alloc_error_from_message(&msg),
                    };
                    // Spec: the job's catch calls resolvingFunctions.[[Reject]] —
                    // a no-op when the pair already fired inside `then`.
                    if self.resolver_pair_fire(pair) {
                        self.reject_thrown_job(promise, e);
                    }
                }
            }
        }
    }

    /// CleanupFinalizationRegistry: consume cleared cells one at a time so a
    /// callback can unregister other cleared cells or register new targets.
    /// An abrupt callback is a job-level error; this embedding has no
    /// HostReportErrors hook, so consume it and schedule the remaining cells as
    /// a later cleanup job rather than poisoning the Promise queue.
    fn run_finalization_cleanup(&mut self, registry: u32) {
        loop {
            let next = match self.heap.get_mut(registry) {
                HeapObj::FinalizationRegistry(fr) => {
                    let cleanup = fr.cleanup;
                    fr.cleared.pop().map(|cell| (cleanup, cell.held))
                }
                _ => None,
            };
            let Some((cleanup, held)) = next else {
                break;
            };
            let result = self.with_host_roots(&[cleanup, held], |vm| {
                vm.call_value(cleanup, Value::UNDEFINED, &[held])
            });
            if result.is_err() {
                self.pending_throw.take();
                break;
            }
        }

        let mut reschedule = false;
        if let HeapObj::FinalizationRegistry(fr) = self.heap.get_mut(registry) {
                let crate::heap::FinRegData { cleared, cleanup_queued, .. } = &mut **fr;
            *cleanup_queued = false;
            if !cleared.is_empty() {
                *cleanup_queued = true;
                reschedule = true;
            }
        }
        if reschedule {
            self.microtasks
                .push_back(Microtask::FinalizationCleanup { registry });
        }
    }

    /// Drain the microtask queue to empty (FIFO; tasks enqueued during the drain
    /// run in the same drain). The whole event loop.
    pub fn drain_microtasks(&mut self) {
        // `process.nextTick`'s callbacks run first at a checkpoint, and again
        // after the microtasks while those queued more (Node's order).
        #[cfg(feature = "node")]
        loop {
            if self.node_tick_pending {
                self.node_run_ticks();
            }
            self.drain_microtasks_queue();
            if !self.node_tick_pending {
                break;
            }
        }
        #[cfg(not(feature = "node"))]
        self.drain_microtasks_queue();
    }

    /// [`Self::drain_microtasks`]'s promise jobs.
    fn drain_microtasks_queue(&mut self) {
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Microtask);
        // The embedding/main-script call that reached this checkpoint was one
        // job. WeakRef targets kept during it may now be cleared before the
        // first queued job starts.
        self.finish_weak_job();
        if self.microtasks.is_empty() {
            return;
        }
        // A run of reaction jobs calling the same compiled callback (a
        // `.then(f)` chain) shares one register window: see `run_job_windowed`.
        let mut window: Option<JobWindow> = None;
        // The callback of the last reaction job the window path looked at.
        let mut last_callback = 0u64;
        #[cfg(not(jit_native))]
        let mut numeric = None;
        let root_jobs = crate::vm::microtask_root_enabled();
        while !self.microtasks.is_empty() {
            let Some(t) = self.microtasks.front().map(Microtask::copied) else {
                break;
            };
            drop(self.microtasks.pop_front());
            // The job leaves from the front: one fewer job from before the
            // last collection, if it was one (`microtasks_old`).
            self.microtasks_old = self.microtasks_old.saturating_sub(1);
            // The pure unary evaluator checks the frame and meter limits
            // and charges the callback at its normal FIFO turn. It produces
            // only a number or Boolean. Neither it nor settling that primitive
            // can re-enter JS or collect, so this job needs no temporary root.
            #[cfg(not(jit_native))]
            if let Microtask::Reaction { callback, arg, dependent, finally: false, .. } = t {
                if let Some(value) = self.try_unary_numeric_callback(callback, arg, &mut numeric) {
                    debug_assert!(!value.is_heap());
                    self.settle(dependent, PromiseState::Fulfilled, value);
                    self.finish_weak_job();
                    continue;
                }
            }
            // Ordinary jobs can run guest code. Do not carry a plan across them.
            #[cfg(not(jit_native))]
            { numeric = None; }
            // A nested drain must keep the suspended job's dependent
            // promise and resolver functions reachable throughout.
            self.active_microtasks.push(t);
            if !root_jobs {
                self.close_job_window(&mut window);
                let _gc = self.gc_lock_guard();
                self.run_current_microtask();
            } else if !self.run_job_windowed(&mut window, &mut last_callback) {
                self.close_job_window(&mut window);
                self.run_current_microtask();
            }
            self.active_microtasks.pop();
            // Between microtasks no un-rooted local survives, so reclaim now.
            self.finish_weak_job();
        }
        self.close_job_window(&mut window);
    }

    /// Run a reaction job whose callback is a plain function the int tier
    /// compiled, over a register window kept open across consecutive jobs
    /// calling the same callback, as `Array.prototype.forEach` runs its
    /// callback (`open_cb_window`, `run_cb_elem`). `false`, having done
    /// nothing, for any other job: the caller closes the window and runs it
    /// as before. Off under `ZIPP_NO_JOB_WINDOW=1`.
    ///
    /// The call is the job's `Call(handler, undefined, «argument»)` exactly:
    /// `native_cb_entry` binds `this` as OrdinaryCallBindThis does, a bail
    /// past the entry resumes the body on a frame of its own, and a throw
    /// rejects the dependent as `run_current_microtask` does. Only an int-tier body
    /// already compiled is taken: it calls no helper that needs a frame
    /// under it (the drain has none), and a cold callback is not compiled
    /// early. Between two jobs the window's registers are ordinary GC roots
    /// holding the last call's values; each call resets them first.
    fn run_job_windowed(
        &mut self,
        window: &mut Option<JobWindow>,
        last: &mut u64,
    ) -> bool {
        #[cfg(jit_native)]
        {
            let Some(&Microtask::Reaction {
                callback,
                arg,
                dependent,
                finally: false,
                ..
            }) = self.active_microtasks.last()
            else {
                return false;
            };
            if !callback.is_heap() || !job_window_enabled() {
                return false;
            }
            let reuse = matches!(window, Some(w) if w.callee.bits() == callback.bits());
            if !reuse {
                // Open one for the second job in a row calling this callback:
                // a callback a single job calls (a chain of different
                // handlers, a fresh closure per link) runs as before, with no
                // window to open and close around it, which costs more than
                // the ordinary call.
                let repeat = *last == callback.bits();
                *last = callback.bits();
                if !repeat {
                    return false;
                }
                let fid = match self.heap.get(callback.heap_index()) {
                    HeapObj::Func(f) => *f,
                    HeapObj::Closure { func, upvalues, .. } if upvalues.is_empty() => *func,
                    _ => return false,
                };
                if self.jit.int_body(fid).is_none() {
                    return false;
                }
                self.close_job_window(window);
                let (native, at) = self.open_cb_window(callback, Value::UNDEFINED);
                let Some(native) = native else {
                    return false;
                };
                *window = Some(JobWindow {
                    callee: callback,
                    native: Some(native),
                    at,
                });
            }
            let Some(w) = window.as_ref() else {
                return false;
            };
            asyncstats::job_window_call();
            match self.run_cb_elem(&w.native, w.at, callback, &[arg], Value::UNDEFINED) {
                Ok(ret) => self.resolve(dependent, ret),
                Err(_) => {
                    let r = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
                    self.reject_thrown_job(dependent, r);
                }
            }
            true
        }
        #[cfg(not(jit_native))]
        {
            let _ = (window, last);
            false
        }
    }

    /// Release the job window `run_job_windowed` opened, if any.
    #[inline]
    fn close_job_window(&mut self, window: &mut Option<JobWindow>) {
        if let Some(w) = window.take() {
            self.regs.truncate(w.at);
        }
    }

    /// Deliver cross-thread `Atomics.notify` wakes: drain this Vm's mailbox
    /// and resolve each matching waitAsync promise "ok" (the notifier already
    /// removed the global-registry entry; this removes the local bookkeeping).
    /// An id with no surviving entry is dropped.
    fn drain_mailbox(&mut self) {
        let ids = std::mem::take(&mut *self.mailbox.wakes.lock().unwrap());
        if ids.is_empty() {
            return;
        }
        let mut to_wake: Vec<u32> = Vec::new();
        self.async_waiters.retain(|&(_, _, p, _, id)| {
            if id != 0 && ids.contains(&id) {
                to_wake.push(p);
                false
            } else {
                true
            }
        });
        for p in to_wake {
            let _gc = self.gc_lock_guard();
            let v = self.alloc_str("ok".to_string());
            self.resolve(p, v);
        }
    }

    /// The Test262 host report (`ZIPP_REPORT_UNHANDLED=1`, set by
    /// tools/run_test262.py). Once the program and its event loop have
    /// finished, append an `errput` line for every exception that escaped a
    /// promise job (see `reject_thrown_job`) and whose promise never gained a
    /// handler, then one per exception a timer callback threw. Neither shows
    /// up anywhere else — the process still exits 0 — so without these lines a
    /// positive test whose assertion fails inside a promise job or a timer
    /// scores PASS. A no-op when reporting is off.
    pub(crate) fn report_unhandled_errors(&mut self) {
        if !self.report_unhandled {
            return;
        }
        for p in std::mem::take(&mut self.unhandled_rejections) {
            let reason = match self.heap.get(p) {
                HeapObj::Promise {
                    state: PromiseState::Rejected,
                    result,
                    handled: false,
                    ..
                } => *result,
                _ => continue,
            };
            let msg = self.rejection_message(reason);
            self.errput
                .push(format!("zipp: unhandled exception in promise job: {msg}"));
        }
        let timers = std::mem::take(&mut self.uncaught_timer_errors);
        self.errput.extend(timers);
    }

    /// A microtask checkpoint: drain the queue, then tell the host of the
    /// rejections no handler took (HTML's "notify about rejected promises",
    /// Node's unhandled-rejection pass after each macrotask), draining again
    /// after any hook call. `true` when one of them ends the program
    /// (`may_end`, under `fatal_rejections`): its reason is then in
    /// `uncaught_timer_throw`, and the caller stops the event loop.
    pub(crate) fn microtask_checkpoint(&mut self, may_end: bool) -> bool {
        self.drain_microtasks();
        while self.track_rejections {
            match self.notify_rejections(may_end) {
                Notified::Fatal => return true,
                Notified::RanScript => self.drain_microtasks(),
                Notified::Quiet => break,
            }
        }
        false
    }

    /// One round of [`Vm::microtask_checkpoint`]'s reports: first
    /// `rejectionhandled` for each reported promise that has since gained a
    /// handler, then the sink, the hook's `unhandledrejection` and, under
    /// `fatal_rejections`, the end of the program for each promise rejected
    /// since the last round that is still unhandled.
    fn notify_rejections(&mut self, may_end: bool) -> Notified {
        let mut ran_script = false;
        // The batches below left their (rooted or weak) lists, and the sink
        // and the hook may collect: root them as the timer batch is rooted.
        let roots_base = self.host_result_roots.len();
        if self.rejection_hook.is_some() && !self.notified_rejections.is_empty() {
            let notified = std::mem::take(&mut self.notified_rejections);
            let (handled, still): (Vec<u32>, Vec<u32>) =
                notified.into_iter().partition(|&p| {
                    matches!(self.heap.get(p), HeapObj::Promise { handled: true, .. })
                });
            self.notified_rejections = still;
            self.host_result_roots
                .extend(handled.iter().map(|&p| Value::heap(p)));
            for p in handled {
                ran_script = true;
                self.call_rejection_hook("rejectionhandled", p);
            }
        }
        let pending = std::mem::take(&mut self.pending_rejections);
        let unhandled: Vec<(u32, Value)> = pending
            .into_iter()
            .filter_map(|p| match self.heap.get(p) {
                HeapObj::Promise {
                    state: PromiseState::Rejected,
                    handled: false,
                    result,
                    ..
                } => Some((p, *result)),
                _ => None,
            })
            .collect();
        self.host_result_roots
            .extend(unhandled.iter().map(|&(p, _)| Value::heap(p)));
        let mut fatal = false;
        for (p, reason) in unhandled {
            if self.rejection_sink.is_some() {
                let msg = self.rejection_message(reason);
                if let Some(sink) = self.rejection_sink.as_mut() {
                    sink(&msg);
                }
            }
            if self.rejection_hook.is_some() {
                ran_script = true;
                self.notified_rejections.push(p);
                self.call_rejection_hook("unhandledrejection", p);
            }
            if may_end && self.fatal_rejections {
                // Node reports the first and exits: the rest go unreported.
                if self.uncaught_timer_throw.is_none() {
                    self.uncaught_timer_throw = Some(reason);
                    self.uncaught_in_promise = true;
                }
                fatal = true;
                break;
            }
        }
        self.host_result_roots.truncate(roots_base);
        if fatal {
            self.pending_rejections.clear();
            Notified::Fatal
        } else if ran_script {
            Notified::RanScript
        } else {
            Notified::Quiet
        }
    }

    /// `hook(kind, promise, reason)` for `rejection_hook`. A throw from it is
    /// reported to the console's error stream, as a browser reports one
    /// from an event listener, and goes no further.
    fn call_rejection_hook(&mut self, kind: &str, p: u32) {
        let Some(hook) = self.rejection_hook else {
            return;
        };
        let reason = match self.heap.get(p) {
            HeapObj::Promise { result, .. } => *result,
            _ => return,
        };
        let kind = self.alloc_str(kind.to_string());
        if let Err(Thrown(msg)) = self.call_value(hook, Value::UNDEFINED, &[kind, Value::heap(p), reason]) {
            self.pending_throw = None;
            self.push_console_line(format!("Uncaught {msg}"), true);
        }
    }

    /// Mark `p`, if it is a promise, as having a handler: a host consumes its
    /// rejection itself (a module body's is the program's error).
    pub(crate) fn mark_promise_handled(&mut self, p: Value) {
        if p.is_heap() {
            if let HeapObj::Promise { handled, .. } = self.heap.get_mut(p.heap_index()) {
                *handled = true;
            }
        }
    }

    /// A rejection reason as the reports show it: an object's as an uncaught
    /// throw's message ("Name: message"), a primitive's as its display.
    pub(crate) fn rejection_message(&mut self, reason: Value) -> String {
        if reason.is_heap() && matches!(self.heap.get(reason.heap_index()), HeapObj::Object(_)) {
            self.throw_message(reason)
        } else {
            self.display(reason)
        }
    }

    /// The full event loop: deliver cross-thread waitAsync wakes, drain
    /// microtasks, then — while `$262.agent` timers or FINITE-deadline
    /// waitAsync waiters remain — sleep until the earliest due time ON THE
    /// MAILBOX CONDVAR (a remote `Atomics.notify` wakes the loop immediately
    /// instead of after the full timeout), fire what is due, and go again.
    /// Infinite-deadline waiters do not keep a Main loop alive; a WORKER
    /// agent parks for them — the main agent's notify is what ends them.
    pub(crate) fn run_event_loop(&mut self) {
        loop {
            // Cross-thread wakes FIRST: an "ok" resolution beats both the
            // microtask drain and the deadline bookkeeping below.
            self.drain_mailbox();
            if self.microtask_checkpoint(true) {
                self.timer_queue.clear();
                break;
            }
            // Only unref'd timeouts left (and no waiter): the loop is done,
            // as Node's is; they never run.
            if !self.timer_unref.is_empty()
                && self.async_waiters.is_empty()
                && self
                    .timer_queue
                    .iter()
                    .all(|(_, cb)| self.timer_unref.contains(&cb.bits()))
            {
                self.timer_queue.clear();
                self.timer_unref.clear();
                break;
            }
            let now = crate::vm::clock::Instant::now();
            let next_timer = self.timer_queue.iter().map(|(d, _)| *d).min();
            let next_wait = self
                .async_waiters
                .iter()
                .filter_map(|(_, _, _, d, _)| *d)
                .min();
            let due = match (next_timer, next_wait) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let Some(due) = due else {
                #[cfg(not(feature = "wasm-single-agent"))]
                if self.agent_role == agents::AgentRole::Worker && !self.async_waiters.is_empty() {
                    // Worker with only infinite-deadline waiters: park until a
                    // notify lands in the mailbox (re-check under the lock —
                    // a wake may have arrived since the drain above).
                    let wakes = self.mailbox.wakes.lock().unwrap();
                    if wakes.is_empty() {
                        drop(self.mailbox.cv.wait(wakes).unwrap());
                    }
                    continue;
                }
                break;
            };
            if due > now {
                // Interruptible sleep: notify pushes into the mailbox and
                // signals this condvar (spurious wakeups just re-loop).
                let wakes = self.mailbox.wakes.lock().unwrap();
                if wakes.is_empty() {
                    drop(self.mailbox.cv.wait_timeout(wakes, due - now).unwrap().0);
                }
            }
            let now = crate::vm::clock::Instant::now();
            // Fire due timers (FIFO among equal deadlines). `setTimeout`
            // preflights the queue's worst-case scan+sort work before admitting
            // each entry. Compact with `retain` so alternating due/future timers
            // cannot turn repeated `Vec::remove` shifts into quadratic work.
            // Attach the insertion index as a unique secondary key, allowing an
            // allocation-free unstable sort without losing FIFO ties.
            let mut fired: Vec<(crate::vm::clock::Instant, usize, Value)> = Vec::new();
            if fired.try_reserve_exact(self.timer_queue.len()).is_err() {
                // A host allocation failure must not panic/abort the sandbox.
                // Drop the macrotasks: no guest callback is safer than running
                // them out of order or looping forever on the same queue.
                self.timer_queue.clear();
                break;
            }
            let mut insertion_index = 0usize;
            let unref = &mut self.timer_unref;
            self.timer_queue.retain(|&(deadline, callback)| {
                let index = insertion_index;
                insertion_index = insertion_index.saturating_add(1);
                if deadline <= now {
                    fired.push((deadline, index, callback));
                    if !unref.is_empty() {
                        unref.remove(&callback.bits());
                    }
                    false
                } else {
                    true
                }
            });
            // In-place `cold_sort_unstable_by` (zero allocations) so that a
            // host allocation failure cannot abort the sandbox, without pulling
            // in a dedicated `core::slice::sort` monomorphization.
            crate::cold_sort::sort_unstable_by(&mut fired, |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            // B214's rule for timers: the fired callbacks just left
            // `timer_queue` (a traced root), so ROOT the batch rather than
            // suspending collection for each callback's whole run — a
            // `setTimeout(main)` program otherwise never collects until main
            // returns. Every timer is its own task: a microtask checkpoint (and
            // its between-jobs collection) follows each callback, and an
            // uncaught throw ends the loop as the program's error, as in Node.
            if self.host_result_roots.try_reserve(fired.len()).is_err() {
                self.timer_queue.clear();
                break;
            }
            let roots_base = self.host_result_roots.len();
            self.host_result_roots
                .extend(fired.iter().map(|&(_, _, cb)| cb).filter(|cb| cb.is_heap()));
            let mut threw = false;
            for &(_, _, cb) in &fired {
                if let Err(Thrown(msg)) = self.call_value(cb, Value::UNDEFINED, &[]) {
                    // Take the live throw: left in `pending_throw`, a later
                    // entry's deopt check would read it as a throw in flight.
                    let v = match self.pending_throw.take() {
                        Some(v) => v,
                        None => self.error_from_thrown(&msg),
                    };
                    if self.uncaught_timer_throw.is_none() {
                        self.uncaught_timer_throw = Some(v);
                    }
                    threw = true;
                    break;
                }
                if self.microtask_checkpoint(true) {
                    threw = true;
                    break;
                }
            }
            self.host_result_roots.truncate(roots_base);
            if threw {
                self.timer_queue.clear();
                break;
            }
            // Resolve due waitAsync waiters "timed-out" — DEREGISTERING under
            // the registry lock first. An entry already gone means a notify
            // won the race: skip the resolution and keep the local tuple; the
            // "ok" wake is already in the mailbox (notify delivers under the
            // registry lock) and the next iteration's drain resolves it.
            let waiters = std::mem::take(&mut self.async_waiters);
            let mut due_waiters: Vec<u32> = Vec::new();
            let mut kept = Vec::with_capacity(waiters.len());
            for w in waiters {
                let (buf, addr, p, d, id) = w;
                if !d.is_some_and(|d| d <= now) {
                    kept.push(w);
                    continue;
                }
                let timed_out = id == 0 || {
                    let mem_key = match self.heap.get(buf) {
                        HeapObj::ArrayBuffer { data, .. } => {
                            data.shared().map(|m| std::sync::Arc::as_ptr(m) as usize)
                        }
                        _ => None,
                    };
                    match mem_key {
                        Some(k) => agents::take_async_waiter((k, addr), id),
                        None => true,
                    }
                };
                if timed_out {
                    due_waiters.push(p);
                } else {
                    kept.push(w);
                }
            }
            self.async_waiters = kept;
            for p in due_waiters {
                let _gc = self.gc_lock_guard();
                let v = self.alloc_str("timed-out".to_string());
                self.resolve(p, v);
            }
        }
    }

    // ── property / index access ──
}

#[cfg(all(test, not(feature = "meter-only")))]
#[test]
fn old_promise_keeps_both_young_handlers_and_the_dependent() {
    let src = "var keep = 1;";
    let ast = crate::front::parse_auto(src).unwrap();
    let program = crate::compile::compile_program(&ast, src).unwrap();
    let mut vm = Vm::new(&program);
    vm.run().unwrap();
    vm.heap.set_nursery(true);
    let parent = vm.alloc_promise();
    vm.host_result_roots.push(Value::heap(parent));
    vm.collect_minor_now();
    assert!(!vm.heap.is_young(parent));

    let yes = vm.heap.alloc(HeapObj::Func(0));
    let no = vm.heap.alloc(HeapObj::Func(0));
    let dep = vm.then_internal(parent, Value::heap(yes), Value::heap(no), None);
    vm.collect_minor_now();
    for idx in [yes, no, dep] {
        assert!(!vm.heap.free_indices().contains(&idx));
    }
    vm.resolve(parent, Value::int(42));
    assert!(matches!(vm.microtasks.pop_front(), Some(Microtask::Reaction {
        callback, dependent, arg, kind: ReactionKind::Fulfill, finally: false
    }) if callback == Value::heap(yes) && dependent == dep && arg == Value::int(42)));
    assert!(matches!(vm.heap.get(parent), HeapObj::Promise { reactions: Reactions::None, .. }));
}

#[cfg(all(test, not(feature = "meter-only")))]
#[test]
fn async_completion_returns_detached_windows_to_pool() {
    let src = r#"
        async function task(v, fail) {
            const n = await Promise.resolve(v);
            if (fail) throw n;
            return n;
        }
        // Both tasks must suspend before either buffer can be reused.
        const a = task(41, false);
        const b = task(42, true);
        Promise.all([a, b.catch(e => e)]).then(values => console.log(values.join(",")));
    "#;
    let ast = crate::front::parse_auto(src).unwrap();
    let program = crate::compile::compile_program(&ast, src).unwrap();
    let mut vm = Vm::new(&program);
    vm.run().unwrap();
    vm.drain_microtasks();
    assert_eq!(vm.output, ["41,42"]);
    assert!(vm.activation_regs_pool.len() >= 2);
    assert!(vm.activation_regs_pool.iter().all(|(v, _)| v.is_empty() && v.capacity() > 0));
}

#[cfg(all(test, not(feature = "meter-only")))]
#[test]
fn activation_pool_bounds_mixed_windows_and_clears_reused_slots() {
    let ast = crate::front::parse_auto("").unwrap();
    let program = crate::compile::compile_program(&ast, "").unwrap();
    let mut vm = Vm::new(&program);
    for _ in 0..300 {
        vm.give_activation_regs(vec![Value::int(7); 16]);
    }
    assert!(vm.activation_regs_pool.len() > 128);
    while !vm.activation_regs_pool.is_empty() {
        let regs = vm.take_activation_regs(12);
        assert!(regs.iter().all(|v| v.is_undefined()));
    }
    // The outer vector keeps its capacity when the next batch is larger.
    for _ in 0..128 {
        vm.give_activation_regs(vec![Value::int(8); 256]);
    }
    let mut slots = 0;
    for (window, cumulative) in &vm.activation_regs_pool {
        slots += window.capacity();
        assert_eq!(slots, *cumulative);
    }
    let metadata = vm.activation_regs_pool.capacity() * size_of::<(Vec<Value>, usize)>();
    assert!(slots > 0 && slots * size_of::<Value>() + metadata <= 128 * 1024);
}
