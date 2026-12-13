//! Tier O's x86-64 emission.
//!
//! Registers: rbx is the register window, rdi the VM; the bail-word pointer
//! lives in a frame slot (`bail_off`) so rsi joins `alloc::GPRS` as a sixth
//! callee-saved GPR.
//! The allocator's values live in `alloc::GPRS` / `alloc::XMMS` or in
//! stack slots. A spilled operand is loaded into rdx (first) or r11
//! (second), xmm1 or xmm2; a spilled result is made in r10 or xmm3 and
//! stored. rax, rcx and xmm0 are each sequence's temporaries.
//!
//! A deopt stub per frame state boxes every value the state names into
//! the window at its register, stores the state's position to the bail
//! word, counts the deopt (`vm::jit_opt_deopt`, which may evict the body)
//! and leaves through the epilogue: the interpreter goes on there.

use dynasmrt::{dynasm, DynamicLabel, DynasmApi, DynasmLabelApi};

use super::alloc::{Alloc, Loc};
use super::build::{
    CallLane, Cmp, Func, JumpFinallyMode, MethodIntr, Op, PropSlow, RegExpExecMode, Rep, Term, V,
};
use crate::bytecode::{BitwiseOp, MathFn};
use crate::codegen::{emit_class_guard, JitFn};
use crate::value::Value;

/// The outgoing area at the bottom of the frame: a helper's 32-byte shadow
/// space and its fifth argument, kept 16-aligned.
const OUT_AREA: i32 = 48;

env_off_switch! {
    /// Force 32-bit displacements even for low frame slots.
    fn short_frame_offsets() = "ZIPP_NO_OPT_SHORT_FRAME"
}

// dynasm uses disp32 for a runtime offset. The first sixteen window or
// spill slots fit a signed byte, saving three bytes per load or store.
macro_rules! frame_mov {
    ($ops:expr, $base:ident, $off:expr, $dst:expr, load) => {{
        let offset = $off;
        if short_frame_offsets() && i8::try_from(offset).is_ok() {
            dynasm!($ops ; mov Rq($dst), [BYTE $base + offset as i8]);
        } else {
            dynasm!($ops ; mov Rq($dst), [$base + offset]);
        }
    }};
    ($ops:expr, $base:ident, $off:expr, $src:expr, store) => {{
        let offset = $off;
        if short_frame_offsets() && i8::try_from(offset).is_ok() {
            dynasm!($ops ; mov [BYTE $base + offset as i8], Rq($src));
        } else {
            dynasm!($ops ; mov [$base + offset], Rq($src));
        }
    }};
}

env_off_switch! {
    /// Keep the fixed outbound and volatile save areas on D3 predicate chains.
    fn d3_compact_predicates() = "ZIPP_NO_D3_COMPACT_PREDICATES"
}

env_off_switch! {
    /// Resolve both callbacks at their individual call sites.
    fn d3_early_predicate() = "ZIPP_NO_D3_EARLY_PREDICATE"
}

env_off_switch! {
    /// Keep the complete truthiness dispatch between predicate calls.
    fn d3_predicate_bool() = "ZIPP_NO_D3_PREDICATE_BOOL"
}

env_off_switch! {
    /// Use a separate D3 frame for each nested short-circuit expression.
    fn d3_predicate_chain() = "ZIPP_NO_D3_PREDICATE_CHAIN"
}

env_off_switch! {
    /// Send recursive predicate misses through the general window dispatcher.
    fn window_self_call() = "ZIPP_NO_WINDOW_SELF_CALL"
}

env_off_switch! {
    /// Use a separate native call for each repeated windowed predicate.
    fn window_walk_enabled() = "ZIPP_NO_WINDOW_WALK"
}

env_off_switch! {
    /// Repeat the receiver probe after a threaded own-property branch.
    fn reuse_keyed_shape() = "ZIPP_NO_OPT_KEYED_SHAPE_REUSE"
}

env_off_switch! {
    /// Materialize the full target address at every shared helper call.
    fn opt_call_literals() = "ZIPP_NO_OPT_CALL_LITERALS"
}

#[cfg(windows)]
env_off_switch! {
    /// Keep calls through the literal pool even when a stub is in rel32 range.
    fn opt_near_calls() = "ZIPP_NO_OPT_NEAR_CALLS"
}

const TAG_INT: u64 = 0x7FF9 << 48;
const TAG_BOOL: u64 = 0x7FFA << 48;
const TAG_NULL: u64 = 0x7FFB << 48;
const QNAN: u64 = 0x7FF8 << 48;
const SIGN: u64 = 1 << 63;
/// `|x| << 1` above this is a NaN (the infinities are exactly it).
const ABS2_INF: u64 = 0xFFE0 << 48;

const RAX: u8 = 0;
const RDX: u8 = 2;
const R10: u8 = 10;
const R11: u8 = 11;
const X1: u8 = 1;
const X2: u8 = 2;
const X3: u8 = 3;

// Use disp8 for the fields of each HotMirror, including indexed loads.
// A layout change outside the signed displacement range must fail at build time.
const fn hot_disp(offset: usize) -> i8 {
    assert!(offset <= i8::MAX as usize);
    offset as i8
}

const HOT_FID_DISP: i8 = hot_disp(crate::vm::host_api::JIT_HOT_FID_OFF);
const HOT_VALS_DISP: i8 = hot_disp(crate::vm::host_api::JIT_HOT_VALS_OFF);

type Asm = crate::codegen::X64Asm;

/// Both entries of a body share each call target. For stubs in the JIT
/// slab, emit five-byte calls to a local trampoline and then bypass it
/// if the final address fits. Distant runtime helpers use a pointer pool.
struct CallTarget {
    addr: usize,
    pool: bool,
    label: Option<DynamicLabel>,
    near: bool,
    calls: Vec<usize>,
}

impl CallTarget {
    fn new(addr: usize, pool: bool) -> Self {
        Self { addr, pool, label: None, near: false, calls: Vec::new() }
    }

    /// The scratch register must be volatile and not an input to the target.
    fn call(&mut self, ops: &mut Asm, scratch: u8) {
        if self.near || self.pool {
            let label = *self.label.get_or_insert_with(|| ops.new_dynamic_label());
            if self.near {
                debug_assert_eq!(scratch, R10);
                self.calls.push(ops.offset().0);
                dynasm!(ops ; call => label);
            } else {
                dynasm!(ops ; call QWORD [=> label]);
            }
        } else if scratch == R10 {
            dynasm!(ops ; mov r10, QWORD self.addr as i64 ; call r10);
        } else {
            debug_assert_eq!(scratch, RAX);
            dynasm!(ops ; mov rax, QWORD self.addr as i64 ; call rax);
        }
    }

    fn finish(&self, ops: &mut Asm) {
        if let Some(label) = self.label {
            if self.near {
                dynasm!(ops ; => label ; mov r10, QWORD self.addr as i64 ; jmp r10);
            } else {
                ops.align(8, 0x90);
                dynasm!(ops ; => label ; .u64 self.addr as u64);
            }
        }
    }

    /// On failure the original displacement still targets a valid local
    /// trampoline. Keep the entire tail if a single call needs it.
    fn link(&self, bytes: &mut [u8], base: usize) -> bool {
        for &site in &self.calls {
            let next = site + 5;
            let delta = self.addr as i128 - (base as i128 + next as i128);
            let Ok(disp) = i32::try_from(delta) else { return false };
            debug_assert_eq!(bytes[site], 0xe8);
            bytes[site + 1..next].copy_from_slice(&disp.to_le_bytes());
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum D3UpvalMode {
    None,
    /// `rbx` holds pre-scaled `closure_idx << 6` (immutable byte offset into `Heap::objs`).
    Offset,
    /// Pure leaf D3 (cannot grow `Heap::objs`): `rbx` holds `&Heap::objs[closure_idx]` directly.
    DirectPtr,
}

struct Em<'a> {
    ops: Asm,
    f: &'a Func,
    a: &'a Alloc,
    prop_key_ids: &'a [u32],
    /// Frame offset holding the `bail_ip` out-pointer (`rdx` on entry; 0 in D3).
    bail_off: i32,
    /// Immutable left and right captures, right payload offset and save slot.
    window_predicate: Option<(V, V, i8, i32)>,
    /// Public window entry and private recursive entry with the closure in r10d.
    window_self: Option<(DynamicLabel, DynamicLabel)>,
    /// After a left callback, its return and exception continuations.
    window_resume: Option<(DynamicLabel, DynamicLabel)>,
    slot_base: i32,
    stubs: Vec<DynamicLabel>,
    stub_used: Vec<bool>,
    epilogue: DynamicLabel,
    /// Shared bail/deopt/throw exit label (`== epilogue` when
    /// `f.virt_obj_stacks.is_empty()`), materializing live scalarized flat
    /// stack-of-literals arrays before falling into `epilogue`.
    bail_epilogue: DynamicLabel,
    /// Stack frame offset of `[u64; virt_obj_stacks.len()]` live array bits.
    #[cfg(not(feature = "safe-sandbox"))]
    virt_stack_base: i32,
    /// Stack frame offset of 128-byte scratch staging buffer for flat stack helpers.
    #[cfg(not(feature = "safe-sandbox"))]
    flat_scratch_off: i32,
    /// Per-bytecode-ip lazy exit stub (innermost lazy bracket enclosing `ip`),
    /// empty when `f.lazy_plan.tries.is_empty()`.
    lazy_at: Vec<Option<DynamicLabel>>,
    stress: bool,
    /// The frame offset of the first typed-array record (`Func::ta_records`,
    /// 40 bytes each).
    ta_base: i32,
    /// The 64-byte scratch of Tier C's cross-call lanes (`emit_cross3_invoke`).
    c3: i32,
    /// VM-wide shared JIT helper stub addresses (compiled once per `Jit`).
    shared: &'a super::super::proto_mem::SharedStubAddrs,
    cross3_dyn: CallTarget,
    mega_prop_probe: CallTarget,
    deopt: CallTarget,
    /// Deferred non-deopt bail stubs: `(label, fs_id, ip)`.
    plain_bails: Vec<(DynamicLabel, u32, u32)>,
    /// Deferred raw bail stubs (frame state already in window), deduplicated by `ip`.
    raw_bails: Vec<(DynamicLabel, u32)>,
    /// Deferred switch jump tables `(table_label, slot_labels)`.
    pending_jtabs: Vec<(DynamicLabel, Vec<DynamicLabel>)>,
    /// Out-of-line cold paths emitted after all hot basic blocks.
    deferred_cold: Vec<ColdTask>,
    /// Whether `prop_ic`/`set_prop_ic` must spill/restore `r13`/`r14` around probes.
    save_ic_r13: bool,
    save_ic_r14: bool,
    /// Per-block cache of `(bytecode_reg, ssa_value)` already boxed into
    /// `[rbx + 8*r]` by an earlier unconditional `write_state` in this block.
    window_known: Vec<(u16, V)>,
    /// Fixed 48-byte frame area for cold paths to save/restore volatile
    /// allocator registers (`r8`, `r9`, `xmm4`, `xmm5`) without shifting `rsp`.
    vol_save: i32,
    uses_r8: bool,
    uses_r9: bool,
    uses_x4: bool,
    uses_x5: bool,
    /// When emitting the D3 register-call entry (`d3_fast_entry`), the single
    /// shared deopt label that returns `SELF_CALL_DEOPT` with zero side effects.
    d3_deopt: Option<DynamicLabel>,
    /// Transient D3 deopt label (skips `JIT_D3_TAINTED` write) for recoverable
    /// conditions like an empty `ready_closures` slab during inline `MakeClosure`.
    d3_deopt_transient: Option<DynamicLabel>,
    /// Shared D3 child-call deopt dispatch: checks `d3_last_deopt_tainted` so
    /// transient child deopts route to `d3_deopt_transient` without tainting.
    d3_child_deopt: Option<DynamicLabel>,
    /// Shared D3 tail-call teardown + `jmp r11` (only for `D3Kind::Pure`).
    d3_tail_epilogue: Option<DynamicLabel>,
    d3_tail_used: bool,
    /// Shared zero-frame D3 self-tail-call loop entry (only for `D3Kind::Pure`).
    d3_self_tail_loop: Option<DynamicLabel>,
    d3_self_tail_used: bool,
    /// Direct block-0 label and shared tainted-return label for inline
    /// same-param D3 self-tail loops (Step 46B), plus direct prologue entry
    /// label for non-tail recursive dynamic D3 self-calls (Step 47C).
    d3_self_entry: Option<DynamicLabel>,
    d3_self_b0: Option<DynamicLabel>,
    d3_self_tainted: Option<DynamicLabel>,
    d3_self_tainted_used: bool,
    d3_param_v: [Option<V>; 4],
    d3_reads_this: bool,
    d3_has_ta: bool,
    d3_needs_upvals: bool,
    d3_val_uv_direct: bool,
    d3_use_taint: bool,
    /// Self-disarming partial-D3 cold-branch deopt label + streak slot (only
    /// set for `D3Kind::PartialPure` bodies).
    d3_partial_deopt: Option<DynamicLabel>,
    d3_partial_slot: Option<u8>,
    /// True when the D3 prologue already checked and incremented
    /// `JIT_CALL_DEPTH_OFFSET` (so nested `call r11` sites skip per-call
    /// depth inc/dec; Step 45A).
    d3_prologue_depth: bool,
    /// Register-only D3 calls. The cold truthiness stub saves r8/r9 locally.
    d3_register_calls: bool,
    /// Per-block reachability to `Term::Return` in D3 mode; blocks with `false`
    /// are dead-end throw/bail paths that emit a single `jmp => d3_deopt`.
    d3_can_ret: Option<&'a [bool]>,
    /// True when emitting a `D3Kind::CommitTailMut` entry (bit 0 set in `d3_table`).
    d3_is_mut: bool,
    /// Per-SSA-value flag: true when instruction `v` has zero deopting ops
    /// reachable after it in the kept D3 CFG (so a `CommitTailMut` caller may
    /// strip bit 0 and invoke another `CommitTailMut` callee directly).
    d3_commit_tail: Option<&'a [bool]>,
    /// Per-block flag: true when any `d3_is_mut_op` is reachable from entry `0`
    /// strictly before entering block `bi` (Step 39D).
    d3_mut_before: Option<&'a [bool]>,
    /// True for the specific instruction currently being emitted when
    /// `d3_commit_tail[v]` is set.
    d3_cur_commit_tail: bool,
    /// True when the D3 body contains a `Term::Switch` (e.g. state-machine
    /// dispatchers) so cold non-entry switch-arm method misses use transient
    /// deopt instead of permanently tainting the dispatcher closure.
    d3_has_switch: bool,
    /// True while emitting a non-entry block (`bi != 0`) of a `d3_has_switch` body.
    d3_in_switch_arm: bool,
    /// Pre-scaled `Upvals::Vals` addressing mode pinned in `rbx` during D3 emission.
    d3_upval_mode: D3UpvalMode,
    /// Undoable non-heap `(inst_v, slot)` stores in D3 mode (empty in windowed mode).
    /// Each entry `k` owns a 16-byte stack slot at `[rsp + d3_undo_base + 16*k]`:
    /// `[+0..+4] = obj_idx (i32, -1 when unexecuted)`, `[+8..+16] = old_val (u64)`.
    d3_undo_stores: &'a [(V, u32)],
    d3_undo_base: i32,
    /// When fast-way-only `GetPropPoly`/`GetPropShape` branch edge threading is
    /// active for the immediately following fused `StrictEqBits`, slow-path cold
    /// tasks jump here instead of `done` so side-effecting getters still execute
    /// the un-bypassed successor block.
    poly_slow_done: Option<DynamicLabel>,
    /// Forward edges passing eax = validated shape and r10 = own values.
    keyed_edges: Vec<(V, DynamicLabel)>,
    /// Step 51A: `(preheader_block, Vec<(ta_slot, obj_v)>)` for pure single-preheader
    /// natural loops whose `TypedArray` records are validated/pinned once before entry.
    ta_hoist_preheaders: Vec<(usize, Vec<(u8, V)>)>,
    /// Step 51A: per-SSA-value flag marking `Op::GetIndex` inside a pinned TA loop.
    ta_pinned_insts: Vec<bool>,
}

enum ColdTask {
    TaggedToI32Prim {
        lbl: DynamicLabel,
        done: DynamicLabel,
        stub: DynamicLabel,
        ra: u8,
        d: u8,
    },
    StoreBarrierNoVol {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: Option<V>,
    },
    CharCodeStrPin {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: V,
        d: u8,
        fail: DynamicLabel,
        guarded: bool,
    },
    CharCodeAtSlow {
        lbl: DynamicLabel,
        chk_packed: DynamicLabel,
        done: DynamicLabel,
        ptr: V,
        obj: V,
        idx: V,
        d: u8,
        stub: DynamicLabel,
        is_tagged: bool,
    },
    StrictEqHSlow {
        lbl: DynamicLabel,
        chk_other: DynamicLabel,
        chk_atoms: DynamicLabel,
        ne_lbl: DynamicLabel,
        eq: bool,
        dst: Option<(u8, DynamicLabel)>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    },
    StrictEqIdSlow {
        lbl: DynamicLabel,
        a: V,
        b: V,
        eq: bool,
        dst: Option<(u8, DynamicLabel)>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    },
    HasPropSlow {
        lbl: DynamicLabel,
        key: V,
        obj: V,
        bail: DynamicLabel,
        dst: Option<(u8, DynamicLabel)>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    },
    StrCaseHeapScan {
        lbl: DynamicLabel,
        slow: DynamicLabel,
        unchanged: DynamicLabel,
        ch_lo: i32,
    },
    StrCaseSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: V,
        upper: bool,
        d: u8,
        s: u32,
        ip: u32,
        packed: u64,
        inlined: bool,
    },
    StrictEqAtom {
        lbl: DynamicLabel,
        a: V,
        eq: bool,
        dst: Option<(u8, DynamicLabel)>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    },
    TaggedTruthy {
        lbl: DynamicLabel,
        non_bool: Option<DynamicLabel>,
        a: V,
        truthy: DynamicLabel,
        falsy: DynamicLabel,
    },
    TypeOfIs {
        lbl: DynamicLabel,
        code_neg: i32,
        dst: Option<(u8, DynamicLabel)>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    },
    GetPropSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: V,
        d: u8,
        s: u32,
        ip: u32,
        packed: u64,
        ways_len: u8,
    },
    InlineMegaGetPropSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: V,
        d: u8,
        stub: DynamicLabel,
        try_mega: bool,
        d3_getter: bool,
        getter_lbl: Option<DynamicLabel>,
        key_id: u32,
        callee_fid: u32,
        callee_ip: u32,
        name: u32,
        ways_len: u8,
    },
    StrictEqBitsBranch {
        lbl: DynamicLabel,
        a: V,
        bits: u64,
        eq: bool,
        d: u8,
        st: Option<i32>,
        lt: DynamicLabel,
        lf: DynamicLabel,
    },
    SetPropSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: V,
        val: V,
        s: u32,
        ip: u32,
        packed: u64,
        ways_len: u8,
    },
    SetPropAddSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        s: u32,
        ip: u32,
        packed: u64,
    },
    CallOutPropMiss {
        lbl: DynamicLabel,
        join: DynamicLabel,
        obj: u16,
        obj_v: V,
        name: u32,
        s: u32,
        ip: u32,
        packed: u64,
        helper: u64,
        argc: u16,
        ic_miss: Option<(u32, bool)>,
    },
    CallOutSetPropMiss {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj_v: V,
        val: u16,
        name: u32,
        s: u32,
        ip: u32,
        packed: u64,
        helper: u64,
        argc: u16,
        ic_site: u32,
        ic_direct: bool,
    },
    CallOutFallback {
        lbl: DynamicLabel,
        join: DynamicLabel,
        write_s: Option<u32>,
        helper: u64,
        ip: u32,
        packed: u64,
        argc: u16,
    },
    AllocOutSlow {
        lbl: DynamicLabel,
        join: DynamicLabel,
        s: u32,
        helper: u64,
        a: u64,
        b: u64,
        ip: u32,
    },
    #[cfg(not(feature = "safe-sandbox"))]
    NewFlatArraySlow {
        lbl: DynamicLabel,
        join: DynamicLabel,
        vals: Vec<V>,
    },
    #[cfg(not(feature = "safe-sandbox"))]
    ArrPushFlatSlow {
        lbl: DynamicLabel,
        lit_bail: DynamicLabel,
        join: DynamicLabel,
        s: u32,
        arr: V,
        vals: Vec<V>,
        plan_ptr: u64,
        shape: u32,
        callee_reg: u16,
        arg_reg: u16,
        want_bits: u64,
        ip: u32,
    },
    NewObjectSlow {
        lbl: DynamicLabel,
        join: DynamicLabel,
        s: u32,
        hint: u16,
        ip: u32,
    },
    CallOutD3Miss {
        lbl: DynamicLabel,
        miss_resolved: Option<DynamicLabel>,
        miss_d3_deopt: Option<DynamicLabel>,
        join: DynamicLabel,
        lane: CallLane,
        s: u32,
        ip: u32,
        packed: u64,
        helper: u64,
        argc: u16,
    },
    LengthSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        obj: V,
        d: u8,
        s: u32,
        ip: u32,
        packed: u64,
        pure_deopt: bool,
        is_i32: bool,
    },
    GetIndexSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        oob_or_str: Option<DynamicLabel>,
        ta_fill: Option<(DynamicLabel, i32)>,
        /// Outlined `ta_record_check_split` + `<stub:ta_read>` lane (`(lane, fill, rec, ro)`).
        ta_check: Option<(DynamicLabel, DynamicLabel, i32, u8)>,
        obj: V,
        key: V,
        d: u8,
        s: u32,
        ip: u32,
        packed: u64,
        inlined: bool,
        keyed_ways_len: u8,
    },
    GetIndexF64Slow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        oob: DynamicLabel,
        ta_fill: Option<(DynamicLabel, i32)>,
        ta_other: Option<DynamicLabel>,
        stub: DynamicLabel,
        obj: V,
        key: V,
        d: u8,
    },
    GetIndexI32Slow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        oob: DynamicLabel,
        ta_fill: Option<(DynamicLabel, i32)>,
        ta_other: Option<DynamicLabel>,
        /// Outlined `ta_record_check_split` + fast-kind load lane (`(lane, fill, other, rec, ro)`).
        ta_check: Option<(DynamicLabel, DynamicLabel, DynamicLabel, i32, u8)>,
        stub: DynamicLabel,
        obj: V,
        key: V,
        d: u8,
    },
    SetIndexSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        arr_append: Option<DynamicLabel>,
        ta_fill: Option<(DynamicLabel, i32)>,
        obj: V,
        key: V,
        val: V,
        s: u32,
        ip: u32,
        packed: u64,
    },
    AddTSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        a: V,
        b: V,
        dst: Option<u8>,
        s: u32,
        ip: u32,
    },
    UpvalSetSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        idx: u16,
        x: V,
        s: u32,
    },
    ModFSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        a: V,
        b: V,
        d: u8,
    },
    CmpTSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        op: i32,
        d: u8,
        stub: DynamicLabel,
    },
    InstanceOfSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        d: u8,
        s: u32,
        ip: u32,
        packed: u64,
    },
    MakeHelperSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        helper: u64,
        s: u32,
        ip: u32,
    },
    LiteralSlow {
        lbl: DynamicLabel,
        join: DynamicLabel,
        s: u32,
        plan_ptr: u64,
        packed: u64,
        ip: u32,
    },
    /// `Op::AddRun` with no proof at hand, or a stale one: back to
    /// `checked` with `r11` the proof, or to `lf`.
    AddRunProve {
        prove: DynamicLabel,
        checked: DynamicLabel,
        lf: DynamicLabel,
        obj: V,
        site: u64,
    },
    NewLaneSlow {
        lbl: DynamicLabel,
        join: DynamicLabel,
        ip: u32,
        packed: u64,
        argc: u16,
    },
    IterStepSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        s: u32,
        packed: u64,
        idx: u16,
        ip: u32,
    },
    EndFinallySlow {
        lbl: DynamicLabel,
        cont: DynamicLabel,
        s: u32,
        kind: u16,
        val: u16,
        ip: u32,
    },
    IterCloseFinSlow {
        lbl: DynamicLabel,
        cont: DynamicLabel,
        s: u32,
        iter: u16,
        kind: u16,
        ip: u32,
    },
    ReturnIterBail {
        lbl: DynamicLabel,
        s: u32,
        ip: u32,
    },
    JumpFinallyBackBail {
        lbl: DynamicLabel,
        s: u32,
        target: u32,
    },
    ThisCheckSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        d: u8,
        bail: DynamicLabel,
    },
    SuperCtorFetchSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        d: u8,
        home_class_id: u32,
    },
    ColdOpSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        d: u8,
        s: u32,
        ip: u32,
        cold_op: u16,
    },
    PrivSlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        dst: Option<u8>,
        s: u32,
        ip: u32,
        packed: u64,
    },
    IterToArraySlow {
        lbl: DynamicLabel,
        done: DynamicLabel,
        d: u8,
        s: u32,
        ip: u32,
        packed: u64,
    },
}

impl Em<'_> {
    // Explicit BYTE displacement keeps the compact encoding even though the
    // slot index is a JIT-time variable. Check the range before narrowing it.
    fn emit_load_slot_disp(&mut self, dst: u8, base: u8, off: i32) {
        match i8::try_from(off).ok().filter(|_| super::opt_disp8_loads_enabled()) {
            Some(0) => dynasm!(self.ops ; mov Rq(dst), [Rq(base)]),
            Some(disp) => dynasm!(self.ops ; mov Rq(dst), [BYTE Rq(base) + disp]),
            None => dynasm!(self.ops ; mov Rq(dst), [Rq(base) + off]),
        }
    }

    fn emit_store_slot_disp(&mut self, base: u8, off: i32, src: u8) {
        match i8::try_from(off).ok().filter(|_| super::opt_disp8_loads_enabled()) {
            Some(0) => dynasm!(self.ops ; mov [Rq(base)], Rq(src)),
            Some(disp) => dynasm!(self.ops ; mov [BYTE Rq(base) + disp], Rq(src)),
            None => dynasm!(self.ops ; mov [Rq(base) + off], Rq(src)),
        }
    }

    /// Dispatch the shape in eax to one load or store per distinct slot.
    /// The last comparison falls through to its arm, so the common case of
    /// several subclasses sharing one slot needs no extra jump on a miss.
    fn emit_slot_arms(
        &mut self,
        ways: &[(u32, u32)],
        miss: DynamicLabel,
        extra_edge: bool,
    ) -> Vec<(u32, DynamicLabel)> {
        let Some((&(last_shape, last_slot), rest)) = ways.split_last() else {
            dynasm!(self.ops ; jmp => miss);
            return Vec::new();
        };
        let mut arms = Vec::with_capacity(ways.len());
        arms.push((last_slot, self.ops.new_dynamic_label()));
        // With six shapes a forward hit spans at most four more cmp/je
        // pairs, the 11-byte miss test and five (slot op + jmp) arms.
        // A prototype check or a second dispatch edge can exceed rel8.
        let short = !extra_edge && ways.len() <= 6
            && ways.iter().all(|&(_, s)| s != crate::codegen::SHAPE_PAIR_ABSENT_SLOT);
        for &(shape, slot) in rest {
            let arm = match arms.iter().find(|&&(s, _)| s == slot) {
                Some(&(_, arm)) => arm,
                None => {
                    let arm = self.ops.new_dynamic_label();
                    arms.push((slot, arm));
                    arm
                }
            };
            if short {
                dynasm!(self.ops ; cmp eax, shape as i32 ; je BYTE => arm);
            } else {
                dynasm!(self.ops ; cmp eax, shape as i32 ; je => arm);
            }
        }
        dynasm!(self.ops ; cmp eax, last_shape as i32 ; jne => miss);
        arms
    }

    /// Only the fast edge of a threaded comparison reaches this shortcut.
    /// GetPropPoly leaves the shape in eax and the values base in r10, unless
    /// it served an absent property or spilled its result through r10.
    /// compare_primitive_const uses rcx. The bypass has no edge moves.
    fn keyed_edge(&mut self, gp: V, from: usize, to: usize) -> Option<DynamicLabel> {
        if self.stress || to <= from || !reuse_keyed_shape()
            || self.d3_can_ret.is_some_and(|live| !live[to])
            || !matches!(self.a.loc[gp as usize], Loc::Gpr(_))
        {
            return None;
        }
        let insts = &self.f.insts;
        let Op::GetPropPoly { obj, ways, .. } = &insts[gp as usize].op else { return None };
        // ConstTagged instructions are rematerialized at their uses.
        let &v = self.f.blocks[to].insts.iter()
            .find(|&&u| !matches!(insts[u as usize].op, Op::ConstTagged(_)))?;
        let get = &insts[v as usize];
        let Op::GetIndex { obj: recv, key, keyed: Some(kg), .. } = &get.op else { return None };
        if obj != recv || get.rep != Rep::Tagged || self.rep(*key) != Rep::Tagged
            || !kg.key_immutable || kg.ways.is_empty()
            || !matches!(insts[*key as usize].op, Op::ConstTagged(bits) if bits == kg.key_bits)
            || !ways.iter().all(|&(shape, slot)| {
                slot != crate::codegen::SHAPE_PAIR_ABSENT_SLOT
                    && kg.ways.iter().any(|&(s, _)| s == shape)
            })
        {
            return None;
        }
        if let Some(&(_, label)) = self.keyed_edges.iter().find(|&&(u, _)| u == v) {
            return Some(label);
        }
        let label = self.ops.new_dynamic_label();
        self.keyed_edges.push((v, label));
        Some(label)
    }

    fn invalidate_window_reg(&mut self, reg: u16) {
        self.window_known.retain(|&(r, _)| r != reg);
    }

    fn invalidate_window_state(&mut self, s: u32) {
        let f = self.f;
        for &(r, v) in &f.states[s as usize].regs {
            if !self.window_known.contains(&(r, v)) {
                self.invalidate_window_reg(r);
            }
        }
    }

    fn add_plain_bail(&mut self, s: u32, ip: u32) -> DynamicLabel {
        if let Some(d3) = self.d3_deopt {
            return d3;
        }
        let lbl = self.ops.new_dynamic_label();
        self.plain_bails.push((lbl, s, ip));
        lbl
    }

    fn add_raw_bail(&mut self, ip: u32) -> DynamicLabel {
        if let Some(&(lbl, _)) = self.raw_bails.iter().find(|&&(_, i)| i == ip) {
            return lbl;
        }
        let lbl = self.ops.new_dynamic_label();
        self.raw_bails.push((lbl, ip));
        lbl
    }

    fn use_stub(&mut self, fs: Option<u32>) -> DynamicLabel {
        if let Some(d3) = self.d3_deopt {
            return d3;
        }
        let s = fs.expect("a guard has a frame state");
        self.stub_used[s as usize] = true;
        self.stubs[s as usize]
    }

    fn reg_hi(&self) -> i32 {
        ((self.f.reg_count.max(1) as u32) << 16) as i32
    }

    fn prop_key_id(&self, name: u32) -> u32 {
        self.prop_key_ids.get(name as usize).copied().unwrap_or(0)
    }

    /// Read a megamorphic property without a Rust fallback. The probe takes
    /// rdx = receiver, ecx = key and clobbers only rax, rcx, r10 and r11.
    /// Its final instruction sets SF on a miss and ZF on a data hit. An
    /// accessor clears both flags and leaves its callable in r11.
    fn probe_mega_prop(&mut self, key: u32, miss: DynamicLabel, getter: Option<DynamicLabel>) {
        dynasm!(self.ops ; mov ecx, key as i32);
        self.mega_prop_probe.call(&mut self.ops, R10);
        if let Some(accessor) = getter {
            dynasm!(self.ops ; js => miss ; jnz => accessor);
        } else {
            dynasm!(self.ops ; jnz => miss);
        }
    }

    fn mega_prop_addr(&self, direct: bool) -> i64 {
        if direct {
            self.shared.mega_prop_full as i64
        } else {
            self.shared.mega_prop_dict as i64
        }
    }

    fn mega_set_addr(&self, direct: bool) -> i64 {
        if direct {
            self.shared.mega_set_full as i64
        } else {
            self.shared.mega_set_dict as i64
        }
    }

    fn can_cross3_dyn() -> bool {
        crate::codegen::cross3_enabled()
            && crate::codegen::cross3_dyn_enabled()
            && crate::codegen::cross3_inline_enabled()
            && crate::codegen::cross3_grow_enabled()
            && crate::codegen::cross3_sloppy_enabled()
    }

    fn call_cross3_dyn(&mut self, miss: DynamicLabel, bail: DynamicLabel) {
        self.cross3_dyn.call(&mut self.ops, R10);
        crate::codegen::emit_call_exits(&mut self.ops, miss, bail);
    }
}

/// The cross-call lanes' scratch bytes.
const C3_SCRATCH: i32 = 64;

/// Volatile allocator register save area (`r8`, `r9`, `xmm4`, `xmm5`): 48 bytes.
const VOL_SAVE_AREA: i32 = 48;

/// A typed-array record's bytes (`jit_get_index_ta_fill`).
const TA_RECORD: i32 = 40;

impl Em<'_> {
    fn slot(&self, s: u32) -> i32 {
        self.slot_base + 8 * s as i32
    }

    fn rep(&self, v: V) -> Rep {
        self.f.insts[v as usize].rep
    }

    /// `v`'s GPR, loading a spilled one, reading a read-only parameter, or
    /// materializing an immediate into `scratch`.
    fn gpr(&mut self, v: V, scratch: u8) -> u8 {
        match self.a.loc[v as usize] {
            Loc::Gpr(r) => r,
            Loc::Slot(s) => {
                let off = self.slot(s);
                frame_mov!(self.ops, rsp, off, scratch, load);
                scratch
            }
            Loc::Param(r) => {
                let off = 8 * r as i32;
                frame_mov!(self.ops, rbx, off, scratch, load);
                scratch
            }
            Loc::Imm => {
                match self.f.insts[v as usize].op {
                    Op::ConstI32(c) => dynasm!(self.ops ; mov Rd(scratch), c),
                    Op::ConstBool(b) => dynasm!(self.ops ; mov Rd(scratch), i32::from(b)),
                    Op::ConstTagged(bits) => dynasm!(self.ops ; mov Rq(scratch), QWORD bits as i64),
                    _ => unreachable!("non-constant op allocated to Loc::Imm"),
                }
                scratch
            }
            Loc::Xmm(_) => unreachable!("value {v} is not in the GPR class"),
        }
    }

    /// Load Win64 helper arguments without spilling the receiver and
    /// operands to the shadow space. R8 and R9 can be inputs, so preserve
    /// the last argument in a scratch register before overwriting either.
    fn regexp_args(&mut self, recv: V, arg: V, last: V, lit: Option<u64>) {
        let rt = self.gpr(recv, RDX);
        if rt != RDX {
            dynasm!(self.ops ; mov rdx, Rq(rt));
        }
        let mut rl = self.gpr(last, R11);
        if rl == 8 {
            dynasm!(self.ops ; mov r11, r8);
            rl = R11;
        }
        if let Some(packed) = lit {
            dynasm!(self.ops ; mov r8, QWORD packed as i64);
        } else {
            let ra = self.gpr(arg, 8);
            if ra != 8 {
                dynasm!(self.ops ; mov r8, Rq(ra));
            }
        }
        if rl != 9 {
            dynasm!(self.ops ; mov r9, Rq(rl));
        }
    }

    /// `v`'s XMM register, loading a spilled one into `scratch`.
    fn xmm(&mut self, v: V, scratch: u8) -> u8 {
        match self.a.loc[v as usize] {
            Loc::Xmm(r) => r,
            Loc::Slot(s) => {
                let off = self.slot(s);
                dynasm!(self.ops ; movsd Rx(scratch), QWORD [rsp + off]);
                scratch
            }
            Loc::Gpr(_) | Loc::Param(_) | Loc::Imm => unreachable!("value {v} is not in the XMM class"),
        }
    }

    /// Where to make `v` (a GPR value), and the slot to store it to after.
    fn dst_gpr(&self, v: V) -> (u8, Option<i32>) {
        match self.a.loc[v as usize] {
            Loc::Gpr(r) => (r, None),
            Loc::Slot(s) => (R10, Some(self.slot(s))),
            Loc::Xmm(_) | Loc::Param(_) | Loc::Imm => unreachable!(),
        }
    }

    fn dst_xmm(&self, v: V) -> (u8, Option<i32>) {
        match self.a.loc[v as usize] {
            Loc::Xmm(r) => (r, None),
            Loc::Slot(s) => (X3, Some(self.slot(s))),
            Loc::Gpr(_) | Loc::Param(_) | Loc::Imm => unreachable!(),
        }
    }

    /// Save all volatile allocator registers actually used by this function
    /// into `[rsp + self.vol_save]`. Preserves `rax`, `rcx`, `rdx`, `r10`,
    /// `r11`, and CPU flags without shifting `rsp`.
    fn save_vol(&mut self) {
        let vs = self.vol_save;
        if self.uses_r8 {
            dynasm!(self.ops ; mov [rsp + vs], r8);
        }
        if self.uses_r9 {
            dynasm!(self.ops ; mov [rsp + vs + 8], r9);
        }
        if self.uses_x4 {
            dynasm!(self.ops ; movdqu [rsp + vs + 16], xmm4);
        }
        if self.uses_x5 {
            dynasm!(self.ops ; movdqu [rsp + vs + 32], xmm5);
        }
    }

    /// Restore all volatile allocator registers saved by `save_vol()`.
    /// Preserves `rax`, `rcx`, `rdx`, `r10`, `r11`, and CPU flags.
    fn restore_vol(&mut self) {
        let vs = self.vol_save;
        if self.uses_r8 {
            dynasm!(self.ops ; mov r8, [rsp + vs]);
        }
        if self.uses_r9 {
            dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
        }
        if self.uses_x4 {
            dynasm!(self.ops ; movdqu xmm4, [rsp + vs + 16]);
        }
        if self.uses_x5 {
            dynasm!(self.ops ; movdqu xmm5, [rsp + vs + 32]);
        }
    }

    /// Nursery store barrier that preserves volatile allocator registers
    /// (`r8`, `r9`, `xmm4`, `xmm5`), allowing `StoreSlot`, `SetPropShape`,
    /// `SetIndex`, and unchecked `CellSet` to stay out of `Op::calls()`.
    /// Input: `edx` = holder heap index, `rax` = heap value bits.
    /// Clobbers: `rax`, `rcx`, `rdx`, `r10`, `r11`.
    fn emit_store_barrier_no_vol(&mut self, done: DynamicLabel) {
        crate::codegen::emit_misc::emit_store_barrier_filter(&mut self.ops, self.f.gen_lane, RAX, done);
        self.save_vol();
        dynasm!(self.ops
            ; mov r8, rax
            ; mov rcx, rdi
            ; mov rax, QWORD crate::vm::jit_shape_set_barrier as *const () as i64
            ; call rax
        );
        self.restore_vol();
        dynasm!(self.ops ; jmp => done);
    }

    /// True when SSA value `v` is statically guaranteed NOT to be a NaN-boxed
    /// heap pointer (`0x7FFD`), so storing it into a heap object/array/cell
    /// never needs the nursery write-barrier tag check (`shr rcx, 48; cmp 0x7FFD`).
    fn d3_undo_slot(&self, v: V) -> Option<usize> {
        self.d3_undo_stores.iter().position(|&(uv, _)| uv == v)
    }

    fn is_known_non_heap_atom(&self, v: V) -> bool {
        if matches!(self.rep(v), Rep::I32 | Rep::F64 | Rep::Bool) {
            return true;
        }
        match &self.f.insts[v as usize].op {
            Op::ConstI32(_) | Op::ConstF64(_) | Op::ConstBool(_) => true,
            Op::ConstTagged(bits) => !Value::from_bits(*bits).is_heap(),
            Op::Box(inner) => matches!(self.rep(*inner), Rep::I32 | Rep::F64 | Rep::Bool),
            _ => false,
        }
    }

    fn is_known_non_heap(&self, v: V) -> bool {
        if !super::opt_prim_no_barrier_enabled() {
            return false;
        }
        if self.is_known_non_heap_atom(v) {
            return true;
        }
        if let Op::Phi(inputs) = &self.f.insts[v as usize].op {
            if !inputs.is_empty()
                && inputs
                    .iter()
                    .all(|&u| u == v || self.is_known_non_heap_atom(u))
            {
                return true;
            }
        }
        false
    }

    /// Branch-ordering hint for `Op::Length`: true when `obj` (or another load
    /// from the exact same `(vals, slot)` / `(base, shape, slot)`) is used by a
    /// string op (`CharCodeStr`, `GuardCharCodeStr`, `CharCodeAt`, `StrCase`, or
    /// string `MethodIntr`) in this function. Purely a fast-path ordering hint;
    /// dense arrays still run inline on the fallback arm.
    fn is_str_hinted(&self, obj: V) -> bool {
        let is_str_use = |target: V| -> bool {
            self.f.insts.iter().any(|inst| match &inst.op {
                Op::CharCodeStr(x)
                | Op::GuardCharCodeStr(x)
                | Op::CharCodeAt { obj: x, .. }
                | Op::StrCase { obj: x, .. } => *x == target,
                Op::CallOut {
                    lane:
                        CallLane::Method {
                            obj_v,
                            intr:
                                Some(
                                    MethodIntr::CharCodeAt
                                    | MethodIntr::IndexOf
                                    | MethodIntr::Substring(_)
                                    | MethodIntr::Upper
                                    | MethodIntr::StrUnit(_),
                                ),
                            ..
                        },
                    ..
                } => *obj_v == target,
                _ => false,
            })
        };
        if is_str_use(obj) {
            return true;
        }
        match &self.f.insts[obj as usize].op {
            Op::LoadSlot { vals, slot } => {
                let (vals, slot) = (*vals, *slot);
                self.f.insts.iter().enumerate().any(|(idx, inst)| {
                    idx as V != obj
                        && matches!(inst.op, Op::LoadSlot { vals: v2, slot: s2 } if v2 == vals && s2 == slot)
                        && is_str_use(idx as V)
                })
            }
            Op::GetPropShape {
                obj: base,
                shape,
                slot,
                ..
            } => {
                let (base, shape, slot) = (*base, *shape, *slot);
                self.f.insts.iter().enumerate().any(|(idx, inst)| {
                    idx as V != obj
                        && matches!(
                            inst.op,
                            Op::GetPropShape {
                                obj: b2,
                                shape: sh2,
                                slot: s2,
                                ..
                            } if b2 == base && sh2 == shape && s2 == slot
                        )
                        && is_str_use(idx as V)
                })
            }
            _ => false,
        }
    }

    fn done_gpr(&mut self, d: u8, st: Option<i32>) {
        if let Some(off) = st {
            frame_mov!(self.ops, rsp, off, d, store);
        }
    }

    fn done_xmm(&mut self, d: u8, st: Option<i32>) {
        if let Some(off) = st {
            dynasm!(self.ops ; movsd QWORD [rsp + off], Rx(d));
        }
    }

    /// The op at `ip` through `helper`, of the call protocol, with frame
    /// state `s` written into the window first; its result in rax. A helper
    /// that declined (the interpreter makes the op) or threw (it unwinds)
    /// leaves the body at `ip`, the window already holding the state.
    fn call_out(&mut self, s: u32, helper: u64, ip: u32, packed: u64, argc: u16) {
        self.write_state_cond(s);
        self.call_written(helper, ip, packed, argc);
    }

    /// Tier C's emitted cross-call lanes for the call at `ip` (`CallLane`,
    /// `Func::cross`), the frame state already in the window they read:
    /// Static calls write `dst` and jump to the returned label to load it.
    /// Dynamic calls already return in RAX and jump directly to `join`.
    /// A miss falls through to the helper. A throw leaves the body at `ip`.
    fn cross_lanes(
        &mut self,
        lane: CallLane,
        ip: u32,
        packed: u64,
        argc: u16,
        skip_d3: bool,
        join: DynamicLabel,
    ) -> Option<(DynamicLabel, u16)> {
        use super::super::{emit_cross3_call, emit_cross3_method_call, Cross3Callee};
        let f = self.f;
        let heap = f.heap.as_ref()?;
        let site = f.cross.get(&ip).copied();
        let dyn_ok = Self::can_cross3_dyn() && argc <= 255;
        let arms = site.is_some_and(|s| !s.cross3.is_empty() && (!dyn_ok || s.cross3.len() <= 1));
        let own = site
            .and_then(|s| s.cross3m)
            .filter(|_| super::super::tierc_cross3m_enabled());
        let class_guard = f.class_read.get(&ip).copied();
        let proto_guard = site.and_then(|s| s.proto_read);
        let class_method = site.is_some_and(|s| s.class_method);
        let has_class_lane = class_method
            && (arms || (dyn_ok && (class_guard.is_some() || proto_guard.is_some())));
        let mega_key_id = match lane {
            CallLane::Method { mega_ok: true, .. }
                if dyn_ok && !crate::vm::icstats_enabled() =>
            {
                self.prop_key_id((packed >> 32) as u32)
            }
            _ => 0,
        };
        let has_method_lane = has_class_lane || mega_key_id != 0;
        let dst = match lane {
            CallLane::None => return None,
            CallLane::Plain { dst, .. } if arms || dyn_ok => dst,
            CallLane::Method { dst, .. } if own.is_some() || has_method_lane => dst,
            CallLane::Computed { dst, .. }
                if dyn_ok && super::opt_call_computed_stub_enabled() =>
            {
                dst
            }
            _ => return None,
        };
        let cross_done = self.ops.new_dynamic_label();
        let bail = self.add_raw_bail(ip);
        let (regs, c3) = (f.reg_count, self.c3);
        match lane {
            CallLane::Plain {
                callee,
                callee_v,
                this,
                arg_base,
                dst,
                ..
            } => {
                // The left operand of a folded predicate can be another
                // closure of this same body. Its captures are the only use
                // of the activation, and write_state_full already roots it.
                let recursive = self.window_self.filter(|_| {
                    skip_d3 && dyn_ok && callee < regs
                        && self.window_predicate.is_some_and(|p| p.0 == callee_v)
                });
                if let Some((entry, direct)) = recursive {
                    self.window_resume = Some((join, bail));
                    // A parked or replaced body must use the live dispatcher.
                    let miss = self.ops.new_dynamic_label();
                    let table = crate::vm::host_api::JIT_CROSS_TABLE_RAW_OFFSET as i32;
                    let len = crate::vm::host_api::JIT_CROSS_TABLE_LEN_OFFSET as i32;
                    let offset = 32 * f.func_id as i32;
                    dynasm!(self.ops
                        ; cmp DWORD [rdi + len], f.func_id as i32
                        ; jbe => miss
                        ; mov r11, [rdi + table]
                        ; lea r10, [=> entry]
                        ; cmp [r11 + offset], r10
                        ; jne => miss
                        ; test DWORD [r11 + offset + 12], crate::codegen::CROSS_DYN_OK as i32
                        ; jz => miss
                    );
                    // As in Tier O's dynamic entry, both parameters (this,
                    // x) are supplied, and SSA writes live locals on exit.
                    // The exact predicate has no global accesses.
                    super::super::emit_cross3_self_call(
                        &mut self.ops, f.func_id, direct, callee, arg_base, argc, dst,
                        regs, 0, f.lexical_this, true, true, c3, heap, bail, cross_done, false,
                    );
                    dynasm!(self.ops ; => miss);
                }
                // Other predicate targets share the dynamic fallback.
                let arms = arms && !(skip_d3 && dyn_ok && self.window_predicate.is_some());
                if arms {
                    if let Some(site) = site {
                        for arm in site.cross3.iter() {
                            emit_cross3_call(
                                &mut self.ops,
                                arm,
                                if skip_d3 {
                                    Cross3Callee::RegAfterD3(callee)
                                } else {
                                    Cross3Callee::Reg(callee)
                                },
                                this,
                                arg_base,
                                dst,
                                regs,
                                c3,
                                heap,
                                bail,
                                cross_done,
                                false,
                                None,
                            );
                        }
                    }
                }
                if dyn_ok {
                    let dyn_miss = self.ops.new_dynamic_label();
                    let af = if callee < regs { 0x200 } else { 0 };
                    let sd3 = if skip_d3 { 0x400 } else { 0 };
                    let reg_hi = self.reg_hi();
                    dynasm!(self.ops
                        ; mov rax, [rbx + 8 * callee as i32]
                        ; lea r8, [rbx + 8 * arg_base as i32]
                    );
                    if let Some(t) = this {
                        dynasm!(self.ops
                            ; mov rdx, [rbx + 8 * t as i32]
                            ; mov ecx, (reg_hi | 0x100 | af | sd3 | argc as i32)
                        );
                    } else {
                        dynasm!(self.ops ; mov ecx, (reg_hi | af | sd3 | argc as i32));
                    }
                    dynasm!(self.ops
                        ;; self.call_cross3_dyn(dyn_miss, bail)
                        ; jmp => join
                        ; => dyn_miss
                    );
                    // The deferred D3 miss already has its own join label.
                    // Only a static arm needs to reload dst from the window.
                    if skip_d3 && !arms && recursive.is_none() {
                        return None;
                    }
                }
            }
            CallLane::Method {
                obj,
                arg_base,
                dst,
                class_proven,
                ..
            } => {
                let proven_class = class_proven && has_class_lane && class_guard.is_some();
                if !proven_class {
                    if let Some(mp) = own {
                        emit_cross3_method_call(
                            &mut self.ops,
                            mp,
                            obj,
                            arg_base,
                            dst,
                            regs,
                            c3,
                            heap,
                            bail,
                            cross_done,
                            false,
                            None,
                        );
                    }
                }
                if has_method_lane {
                    let lookup_miss = self.ops.new_dynamic_label();
                    let have_callee = self.ops.new_dynamic_label();
                    let dyn_only = !(has_class_lane && arms);
                    let have_mega = mega_key_id != 0;
                    let known_arm_entry = if !dyn_only && has_class_lane {
                        class_guard.and_then(|lane| {
                            if !Value::from_bits(lane.value).is_heap() {
                                return None;
                            }
                            site.and_then(|s| s.cross3.iter().position(|a| a.fid == lane.fid))
                                .map(|idx| (idx, self.ops.new_dynamic_label()))
                        })
                    } else {
                        None
                    };
                    if proven_class {
                        let lane = class_guard.expect("proven_class checked");
                        if let Some((_, known_lbl)) = known_arm_entry {
                            dynasm!(self.ops
                                ; mov rax, QWORD lane.value as i64
                                ; mov [rsp + c3 + 48], rax
                                ; mov r10d, (lane.value as u32) as i32
                                ; jmp => known_lbl
                            );
                        } else {
                            dynasm!(self.ops
                                ; mov rax, QWORD lane.value as i64
                            );
                        }
                    } else {
                        if let Some(lane) = has_class_lane.then_some(class_guard).flatten() {
                            let guard_miss = if dyn_only && !have_mega {
                                lookup_miss
                            } else {
                                self.ops.new_dynamic_label()
                            };
                            crate::codegen::proto_mem::emit_class_read_guard(&mut self.ops, obj, &lane, guard_miss);
                            if let Some((_, known_lbl)) = known_arm_entry {
                                dynasm!(self.ops
                                    ; mov rax, QWORD lane.value as i64
                                    ; mov [rsp + c3 + 48], rax
                                    ; mov r10d, (lane.value as u32) as i32
                                    ; jmp => known_lbl
                                );
                            } else {
                                dynasm!(self.ops
                                    ; mov rax, QWORD lane.value as i64
                                    ; jmp => have_callee
                                );
                            }
                            if !dyn_only || have_mega {
                                dynasm!(self.ops ; => guard_miss);
                            }
                        } else if let Some(plane) = has_class_lane.then_some(proto_guard).flatten() {
                            let guard_miss = if dyn_only && !have_mega {
                                lookup_miss
                            } else {
                                self.ops.new_dynamic_label()
                            };
                            crate::codegen::proto_mem::emit_proto_read_guard(&mut self.ops, obj, &plane, guard_miss);
                            dynasm!(self.ops ; jmp => have_callee);
                            if !dyn_only || have_mega {
                                dynasm!(self.ops ; => guard_miss);
                            }
                        }
                        if have_mega {
                            let mega_miss = if dyn_only { lookup_miss } else { self.ops.new_dynamic_label() };
                            dynasm!(self.ops ; mov rdx, [rbx + 8 * obj as i32]);
                            self.probe_mega_prop(mega_key_id, mega_miss, None);
                            if !dyn_only {
                                dynasm!(self.ops
                                    ; jmp => have_callee
                                    ; => mega_miss
                                );
                            }
                        }
                        if !dyn_only {
                            let fip = ((f.func_id as u64) << 32 | ip as u64) as i64;
                            dynasm!(self.ops
                                ; mov rcx, rdi
                                ; mov rdx, [rbx + 8 * obj as i32]
                                ; mov r8, QWORD fip
                                ; mov rax, QWORD crate::vm::jit_method_callee as *const () as i64
                                ; call rax
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; je => lookup_miss
                            );
                        }
                    }
                    dynasm!(self.ops ; => have_callee);
                    if !dyn_only {
                        if let Some(site) = site {
                            dynasm!(self.ops ; mov [rsp + c3 + 48], rax);
                            for (arm_idx, arm) in site.cross3.iter().enumerate() {
                                let callee_src = match known_arm_entry {
                                    Some((k, lbl)) if k == arm_idx => {
                                        Cross3Callee::StashWithKnown(lbl)
                                    }
                                    _ => Cross3Callee::Stash,
                                };
                                emit_cross3_call(
                                    &mut self.ops,
                                    arm,
                                    callee_src,
                                    Some(obj),
                                    arg_base,
                                    dst,
                                    regs,
                                    c3,
                                    heap,
                                    bail,
                                    cross_done,
                                    false,
                                    None,
                                );
                            }
                            if dyn_ok {
                                dynasm!(self.ops ; mov rax, [rsp + c3 + 48]);
                            }
                        }
                    }
                    if dyn_ok {
                        let reg_hi = self.reg_hi();
                        let sd3 = if skip_d3 { 0x400 } else { 0 };
                        dynasm!(self.ops
                            ; mov rdx, [rbx + 8 * obj as i32]
                            ; lea r8, [rbx + 8 * arg_base as i32]
                            ; mov ecx, (reg_hi | 0x100 | sd3 | argc as i32)
                            ;; self.call_cross3_dyn(lookup_miss, bail)
                            ; jmp => join
                        );
                    }
                    dynasm!(self.ops ; => lookup_miss);
                }
            }
            CallLane::Computed {
                obj,
                key,
                arg_base,
                ..
            } => {
                let lookup_miss = self.ops.new_dynamic_label();
                let keyed_stub = self.shared.keyed_get_pure as i64;
                let reg_hi = self.reg_hi();
                let sd3 = if skip_d3 { 0x400 } else { 0 };
                dynasm!(self.ops
                    ; mov rdx, [rbx + 8 * obj as i32]
                    ; mov r8, [rbx + 8 * key as i32]
                    ; mov r10, QWORD keyed_stub
                    ; call r10
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => lookup_miss
                    ; mov rdx, [rbx + 8 * obj as i32]
                    ; lea r8, [rbx + 8 * arg_base as i32]
                    ; mov ecx, (reg_hi | 0x100 | sd3 | argc as i32)
                    ;; self.call_cross3_dyn(lookup_miss, bail)
                    ; jmp => join
                    ; => lookup_miss
                );
            }
            CallLane::None | CallLane::Prop { .. } | CallLane::SetProp { .. } => unreachable!(),
        }
        Some((cross_done, dst))
    }

    /// Emit a slow property read's inline cache probe (`emit_ic_probe`).
    /// On IC hit, restores `r13`/`r14` (if saved) and jumps to `done` with the
    /// result in `[rbx + 8*dst]`. On miss, jumps to `miss_lbl` with `rax` =
    /// receiver bits and `r13`/`r14` still loaded (`versions`/`ic_table`).
    /// Returns `Some((site, direct))` when an IC probe was emitted.
    #[allow(clippy::too_many_arguments)]
    fn prop_ic_probe(
        &mut self,
        obj: u16,
        dst: u16,
        is_call: bool,
        is_apply: bool,
        ip: u32,
        done: DynamicLabel,
        miss_lbl: DynamicLabel,
    ) -> Option<(u32, bool)> {
        use super::super::{emit_ic_probe, IcProbe, JIT_IC_STRIDE, JIT_IC_WAYS};
        let &(site, direct) = self.f.ic_sites.get(&ip)?;
        let _heap = self.f.heap?;
        if is_call || is_apply {
            let stub = if is_apply {
                self.shared.fn_get_apply as i64
            } else {
                self.shared.fn_get_call as i64
            };
            let miss = self.ops.new_dynamic_label();
            dynasm!(self.ops
                ; mov rax, [rbx + 8 * obj as i32]
                ; mov r10, QWORD stub
                ; call r10
                ; .bytes crate::codegen::CMP_DEOPT
                ; je => miss
                ; mov [rbx + 8 * dst as i32], rax
                ; jmp => done
                ; => miss
            );
        }
        let off = (site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
        let c3 = self.c3;
        let hit = self.ops.new_dynamic_label();
        if self.save_ic_r13 {
            dynasm!(self.ops ; mov [rsp + c3], r13);
        }
        if self.save_ic_r14 {
            dynasm!(self.ops ; mov [rsp + c3 + 8], r14);
        }
        dynasm!(self.ops
            ; mov r13, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov r14, [rdi + crate::vm::host_api::JIT_IC_TABLE_RAW_OFFSET as i32]
        );
        emit_ic_probe(&mut self.ops, IcProbe::Get { dst }, obj, off, hit, None, direct);
        dynasm!(self.ops
            ; jmp => miss_lbl
            ; => hit
        );
        if self.save_ic_r13 {
            dynasm!(self.ops ; mov r13, [rsp + c3]);
        }
        if self.save_ic_r14 {
            dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
        }
        Some((site, direct))
    }

    /// Emit a slow property store's inline cache probe (`emit_ic_probe(IcProbe::Set)`).
    /// On IC hit, restores `r13`/`r14` (if saved) and falls through to `done`.
    /// On miss, jumps to `miss_lbl` with `rax` = receiver bits and `r13`/`r14`
    /// still loaded (`versions`/`ic_table`).
    fn set_prop_ic_probe(
        &mut self,
        obj: u16,
        val: u16,
        ip: u32,
        miss_lbl: DynamicLabel,
    ) -> Option<(u32, bool)> {
        use super::super::{emit_ic_probe, IcProbe, JIT_IC_STRIDE, JIT_IC_WAYS};
        let (site, direct) = *self.f.ic_sites.get(&ip)?;
        let _heap = self.f.heap?;
        let off = (site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
        let c3 = self.c3;
        let hit = self.ops.new_dynamic_label();
        if self.save_ic_r13 {
            dynasm!(self.ops ; mov [rsp + c3], r13);
        }
        if self.save_ic_r14 {
            dynasm!(self.ops ; mov [rsp + c3 + 8], r14);
        }
        dynasm!(self.ops
            ; mov r13, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov r14, [rdi + crate::vm::host_api::JIT_IC_TABLE_RAW_OFFSET as i32]
        );
        emit_ic_probe(
            &mut self.ops,
            IcProbe::Set {
                val,
                gen_lane: self.f.gen_lane,
            },
            obj,
            off,
            hit,
            None,
            direct,
        );
        dynasm!(self.ops
            ; jmp => miss_lbl
            ; => hit
        );
        if self.save_ic_r13 {
            dynasm!(self.ops ; mov r13, [rsp + c3]);
        }
        if self.save_ic_r14 {
            dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
        }
        Some((site, direct))
    }

    /// `obj.<method>(args)` through Tier C's dedicated helper for it (`m`),
    /// over the window the frame state fills: an answer is stored to the
    /// window's `dst` register and jumps to the returned label; a decline
    /// (another receiver, a user method of the name) falls through, nothing
    /// done. `None` when the helpers are not at hand.
    fn method_intr(&mut self, m: MethodIntr, obj: u16, arg_base: u16, dst: u16, ip: u32) -> Option<DynamicLabel> {
        let heap = self.f.heap?;
        let done = self.ops.new_dynamic_label();
        let decline = self.ops.new_dynamic_label();
        let (o, a0, d) = (8 * obj as i32, 8 * arg_base as i32, 8 * dst as i32);
        let deopt = crate::codegen::SELF_CALL_DEOPT as i64;
        // The helper's answer, or the decline.
        let answer = |em: &mut Self| {
            dynasm!(em.ops
                ; mov r10, QWORD deopt
                ; cmp rax, r10
                ; je => decline
                ; mov [rbx + d], rax
                ; jmp => done
            );
        };
        match m {
            MethodIntr::CharCodeAt | MethodIntr::IndexOf | MethodIntr::Push | MethodIntr::StrUnit(_) => {
                if matches!(m, MethodIntr::CharCodeAt) {
                    super::super::emit_misc::emit_inline_ascii_char_code_at(&mut self.ops, dst, obj, arg_base, done);
                }
                let helper = match m {
                    MethodIntr::IndexOf => heap.str_index_of,
                    MethodIntr::Push => heap.array_push,
                    MethodIntr::StrUnit(h) => h as usize,
                    _ => heap.char_code_at,
                };
                if matches!(m, MethodIntr::Push) {
                    super::super::proto_mem::emit_guard_hot_mirror_clear(&mut self.ops, o, decline);
                } else {
                    super::super::proto_mem::emit_guard_hot_mirror_clear_or_str(&mut self.ops, o, decline);
                }
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov r8, [rbx + a0]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                );
                answer(self);
            }
            MethodIntr::Substring(mode) => {
                super::super::proto_mem::emit_guard_hot_mirror_clear_or_str(&mut self.ops, o, decline);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; lea r8, [rbx + a0]
                    ; mov r9d, mode
                    ; mov rax, QWORD heap.str_substring as i64
                    ; call rax
                );
                answer(self);
            }
            MethodIntr::Get | MethodIntr::Has => {
                // 0 = Map/WeakMap.get, 3 = unified Map/WeakMap/Set/WeakSet.has.
                let is_get = matches!(m, MethodIntr::Get);
                let op: i32 = if is_get { 0 } else { 3 };
                super::super::proto_mem::emit_guard_hot_mirror_clear(&mut self.ops, o, decline);
                let general = self.ops.new_dynamic_label();
                let answered = self.ops.new_dynamic_label();
                dynasm!(self.ops ; mov r8, [rbx + a0]);
                if super::super::inline::emit_coll_lookup_proved(
                    &mut self.ops,
                    &heap,
                    is_get,
                    general,
                    Some(self.shared.coll_lookup),
                ) {
                    dynasm!(self.ops ; jmp => answered);
                }
                dynasm!(self.ops
                    ; => general
                    ; mov rcx, rdi
                    ; mov r9d, op
                    ; mov rax, QWORD heap.coll_lookup as i64
                    ; call rax
                    ; => answered
                );
                answer(self);
            }
            MethodIntr::Mutate(op, argc) => {
                // `delete` asks as a Set (op 4) when not a Map's.
                super::super::proto_mem::emit_guard_hot_mirror_clear(&mut self.ops, o, decline);
                let ops: &[i32] = if op == 3 { &[3, 4] } else { &[op] };
                for &op in ops {
                    let next = self.ops.new_dynamic_label();
                    match argc {
                        2 => dynasm!(self.ops ; mov r8, [rbx + a0] ; mov r9, [rbx + a0 + 8]),
                        1 => dynasm!(self.ops ; mov r8, [rbx + a0] ; xor r9d, r9d),
                        _ => dynasm!(self.ops ; xor r8d, r8d ; xor r9d, r9d),
                    }
                    dynasm!(self.ops
                        ; mov QWORD [rsp + 32], op
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + o]
                        ; mov rax, QWORD heap.coll_mutate as i64
                        ; call rax
                        ; mov r10, QWORD deopt
                        ; cmp rax, r10
                        ; je => next
                        ; mov [rbx + d], rax
                        ; jmp => done
                        ; => next
                    );
                }
                dynasm!(self.ops ; jmp => decline);
            }
            MethodIntr::Upper | MethodIntr::Pop => {
                let helper = match m {
                    MethodIntr::Upper => {
                        super::super::proto_mem::emit_guard_hot_mirror_clear_or_str(&mut self.ops, o, decline);
                        heap.str_upper_case as i64
                    }
                    _ => {
                        super::super::proto_mem::emit_guard_hot_mirror_clear(&mut self.ops, o, decline);
                        crate::vm::jit_array_pop as *const () as i64
                    }
                };
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD helper
                    ; call rax
                );
                answer(self);
            }
            MethodIntr::StrArrBuiltin(packed) => {
                super::super::proto_mem::emit_guard_hot_mirror_clear_or_str(&mut self.ops, o, decline);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; lea r8, [rbx + a0]
                    ; mov r9d, packed as i32
                    ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                    ; call rax
                );
                answer(self);
            }
            MethodIntr::ArrCallback(memo, argc) => {
                let threw = self.add_raw_bail(ip);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + o]
                    ; lea r8, [rbx + a0]
                    ; mov r9d, (memo as i32) | ((argc as i32) << 8)
                    ; mov rax, QWORD crate::vm::jit_array_callback as *const () as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut self.ops, decline, threw)
                    ; mov [rbx + d], rax
                    ; jmp => done
                );
            }
            MethodIntr::ArrMutate(op, argc) => {
                super::super::proto_mem::emit_guard_hot_mirror_clear(&mut self.ops, o, decline);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; lea r8, [rbx + a0]
                    ; mov r9d, (op as i32) | ((argc as i32) << 8)
                    ; mov rax, QWORD crate::vm::jit_array_mutate as *const () as i64
                    ; call rax
                );
                answer(self);
            }
            MethodIntr::DataView(slot, argc) => {
                super::super::proto_mem::emit_guard_hot_mirror_clear(&mut self.ops, o, decline);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; lea r8, [rbx + a0]
                    ; mov r9d, (slot as i32) | ((argc as i32) << 8)
                    ; mov rax, QWORD crate::vm::jit_dv_method_call as *const () as i64
                    ; call rax
                );
                answer(self);
            }
            MethodIntr::FnCall(argc) => {
                if Self::can_cross3_dyn() {
                    let stub = self.shared.fn_call_dyn as i64;
                    let threw = self.add_raw_bail(ip);
                    let reg_hi = self.reg_hi();
                    if argc == 0 {
                        dynasm!(self.ops
                            ; mov rax, [rbx + o]
                            ; mov ecx, reg_hi
                            ; mov r10, QWORD stub
                            ; call r10
                        );
                    } else {
                        dynasm!(self.ops
                            ; mov rax, [rbx + o]
                            ; mov rdx, [rbx + a0]
                            ; lea r8, [rbx + a0 + 8]
                            ; mov ecx, (reg_hi | 0x100 | (argc - 1) as i32)
                            ; mov r10, QWORD stub
                            ; call r10
                        );
                    }
                    dynasm!(self.ops
                        ;; crate::codegen::emit_call_exits(&mut self.ops, decline, threw)
                        ; mov [rbx + d], rax
                        ; jmp => done
                    );
                } else {
                    dynasm!(self.ops ; jmp => decline);
                }
            }
            MethodIntr::FnApply(argc) => {
                if Self::can_cross3_dyn() {
                    let guard_stub = self.shared.fn_apply_dyn as i64;
                    let threw = self.add_raw_bail(ip);
                    let reg_hi = self.reg_hi();
                    if argc == 0 {
                        dynasm!(self.ops
                            ; mov rax, [rbx + o]
                            ; mov ecx, reg_hi
                            ; mov r10, QWORD guard_stub
                            ; call r10
                        );
                    } else if argc == 1 {
                        dynasm!(self.ops
                            ; mov rax, [rbx + o]
                            ; mov rdx, [rbx + a0]
                            ; mov ecx, (reg_hi | 0x100)
                            ; mov r10, QWORD guard_stub
                            ; call r10
                        );
                    } else {
                        let arr_stub = self.shared.fn_apply_arr as i64;
                        dynasm!(self.ops
                            ; mov rax, [rbx + o]
                            ; mov rdx, [rbx + a0]
                            ; mov r8, [rbx + a0 + 8]
                            ; mov ecx, reg_hi
                            ; mov r10, QWORD arr_stub
                            ; call r10
                        );
                    }
                    dynasm!(self.ops
                        ;; crate::codegen::emit_call_exits(&mut self.ops, decline, threw)
                        ; mov [rbx + d], rax
                        ; jmp => done
                    );
                } else {
                    dynasm!(self.ops ; jmp => decline);
                }
            }
            MethodIntr::FnApplyRest(rreg) => {
                if Self::can_cross3_dyn() {
                    let guard_stub = self.shared.fn_apply_dyn as i64;
                    let arr_stub = self.shared.fn_apply_arr as i64;
                    let threw = self.add_raw_bail(ip);
                    let reg_hi = self.reg_hi();
                    let rr = 8 * rreg as i32;
                    let not_tok = self.ops.new_dynamic_label();
                    let rest_mat = self.ops.new_dynamic_label();
                    let check_res = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov r8, [rbx + rr]
                        ; mov [rbx + a0 + 8], r8
                        ; mov r9, r8
                        ; shr r9, 48
                        ; cmp r9d, 0x7FF9
                        ; jne => not_tok
                        ; mov ecx, r8d
                        ; and ecx, 0xFF
                        ; or ecx, (reg_hi | 0x100)
                        ; mov r9d, r8d
                        ; shr r9d, 8
                        ; mov r8, [rdi + crate::vm::host_api::JIT_REGS_PTR_OFFSET as i32]
                        ; lea r8, [r8 + r9 * 8]
                        ; mov rax, [rbx + o]
                        ; mov rdx, [rbx + a0]
                        ; mov r10, QWORD guard_stub
                        ; call r10
                        ; mov r10, QWORD deopt
                        ; cmp rax, r10
                        ; je => rest_mat
                        ; jmp => check_res
                        ; => rest_mat
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8d, rreg as i32
                        ; mov r9d, (arg_base + 1) as i32
                        ; mov rax, QWORD crate::vm::jit_materialize_rest_reg as *const () as i64
                        ; call rax
                        ; jmp => decline
                        ; => not_tok
                        ; mov rax, [rbx + o]
                        ; mov rdx, [rbx + a0]
                        ; mov ecx, reg_hi
                        ; mov r10, QWORD arr_stub
                        ; call r10
                        ; => check_res
                        ;; crate::codegen::emit_call_exits(&mut self.ops, decline, threw)
                        ; mov [rbx + d], rax
                        ; jmp => done
                    );
                } else {
                    dynasm!(self.ops ; jmp => decline);
                }
            }
            MethodIntr::RegExpTest => {
                use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
                let ok_re = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rdx, [rbx + o]
                    ; mov rax, rdx
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => decline
                    ; mov eax, edx
                    ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                    ; lea r10, [r10 + rax * 8]
                    ; cmp DWORD [r10 + rax * 8], 0
                    ; jne => decline
                    ; cmp QWORD [BYTE r10 + rax * 8 + HOT_VALS_DISP], 0
                    ; jne => decline
                    ; mov r11d, DWORD [BYTE r10 + rax * 8 + HOT_FID_DISP]
                    ; cmp r11d, crate::heap::FID_MIRROR_REGEXP as i32
                    ; je => ok_re
                    ; cmp r11d, crate::heap::FID_MIRROR_NONE as i32
                    ; jne => decline
                    ; => ok_re
                    ; mov rcx, rdi
                    ; mov r8, [rbx + a0]
                    ; mov rax, QWORD crate::vm::jit_d3_regexp_test_method as *const () as i64
                    ; call rax
                );
                answer(self);
            }
        }
        dynasm!(self.ops ; => decline);
        Some(done)
    }

    /// `call_out` with the frame state already in the window.
    fn call_written(&mut self, helper: u64, ip: u32, packed: u64, argc: u16) {
        let fip = ((self.f.func_id as u64) << 32 | ip as u64) as i64;
        dynasm!(self.ops
            ; mov rcx, rdi
            ; mov rdx, rbx
            ; mov r8, QWORD fip
            ; mov r9, QWORD packed as i64
            ; mov DWORD [rsp + 32], argc as i32
            ; mov rax, QWORD helper as i64
            ; call rax
        );
        self.leave_on_sentinel(ip);
    }

    /// After a helper of the call protocol (the frame state already in the
    /// window): a declined op or a throw leaves the body at `ip` via a shared
    /// out-of-line raw bail stub.
    fn leave_on_sentinel(&mut self, ip: u32) {
        let exit = self.add_raw_bail(ip);
        crate::codegen::emit_call_exits(&mut self.ops, exit, exit);
    }

    /// Store `val` into the `bail_ip` out-word held at `[rsp + self.bail_off]`
    /// (clobbers `rcx`).
    #[inline]
    fn store_bail_imm(&mut self, val: i32) {
        let off = self.bail_off;
        dynasm!(self.ops
            ; mov rcx, [rsp + off]
            ; mov DWORD [rcx], val
        );
    }

    /// Out at the ip in eax that a `finally` routing named, counted
    /// (`vm::jit_opt_route_exit`): the frame state is in the window.
    fn route_exit(&mut self) {
        let epilogue = self.bail_epilogue;
        let off = self.bail_off;
        dynasm!(self.ops
            ; mov [rsp + 40], rax
            ; mov rcx, rdi
            ; mov edx, self.f.func_id as i32
            ; mov r8d, self.f.body_gen as i32
            ; mov rax, QWORD crate::vm::jit_opt_route_exit as *const () as i64
            ; call rax
            ; mov rax, [rsp + 40]
            ; mov rcx, [rsp + off]
            ; mov DWORD [rcx], eax
            ; xor eax, eax
            ; jmp => epilogue
        );
    }

    /// Exit label for a bail/deopt/throw at bytecode `ip`: routes through the
    /// innermost lazy bracket's `jit_lazy_push` stub when `ip` lies inside one.
    #[inline]
    fn exit_for_ip(&self, ip: u32) -> DynamicLabel {
        self.lazy_at
            .get(ip as usize)
            .copied()
            .flatten()
            .unwrap_or(self.bail_epilogue)
    }

    /// A deopt at frame state `s` already written into the window: counted
    /// (`vm::jit_opt_deopt`), then out at its position.
    fn leave_counted(&mut self, s: u32) {
        let st = &self.f.states[s as usize];
        let (ip, why) = (st.ip, st.why);
        let exit = self.exit_for_ip(ip);
        self.store_bail_imm(ip as i32);
        dynasm!(self.ops
            ; mov rcx, rdi
            ; mov edx, self.f.func_id as i32
            ; mov r8d, why as i32
            ; mov r9d, self.f.body_gen as i32
            ;; self.deopt.call(&mut self.ops, RAX)
            ; xor eax, eax
            ; jmp => exit
        );
    }

    /// The element index `key` names, zero-extended into rax (a negative one
    /// is huge, past every bound); anything but a whole Number to `slow`.
    /// Uses rax and xmm0 (and r11 for a spilled key).
    fn index_to_rax(&mut self, key: V, slow: DynamicLabel) {
        match self.rep(key) {
            Rep::I32 => {
                let rk = self.gpr(key, R11);
                dynasm!(self.ops ; mov eax, Rd(rk));
            }
            Rep::F64 => {
                let xk = self.xmm(key, X1);
                dynasm!(self.ops
                    ; cvttsd2si rax, Rx(xk)
                    ; cvtsi2sd xmm0, rax
                    ; ucomisd xmm0, Rx(xk)
                    ; jne => slow
                    ; jp => slow
                    ; mov eax, eax
                );
            }
            _ => {
                let rk = self.gpr(key, R11);
                dynasm!(self.ops
                    ; mov rax, Rq(rk)
                    ; shr rax, 48
                    ; cmp eax, 0x7FF9
                    ; jne => slow
                    ; mov eax, Rd(rk)
                );
            }
        }
    }

    /// Like `mirror_entry`, branching to `oob` when `ro` is a heap
    /// index within `arr_mirror` yet `rax >= arr_mirror[idx].len` (covering both
    /// out-of-bounds dense arrays where `[r10] != 0` and non-arrays such as flat
    /// ASCII strings where `[r10] == 0`), leaving `rcx = idx << 4`,
    /// `r10 = &arr_mirror[idx]`, and `rax = i`.
    fn mirror_entry_split(&mut self, ro: u8, slow: DynamicLabel, oob: DynamicLabel) {
        let arr_raw = crate::vm::host_api::JIT_ARR_MIRROR_RAW_OFFSET as i32;
        let arr_len = crate::vm::host_api::JIT_ARR_MIRROR_LEN_OFFSET as i32;
        dynasm!(self.ops
            ; mov rcx, Rq(ro)
            ; shr rcx, 48
            ; cmp ecx, 0x7FFD
            ; jne => slow
            ; mov ecx, Rd(ro)
            ; cmp ecx, [rdi + arr_len]
            ; jae => slow
            ; mov r10, [rdi + arr_raw]
            ; shl rcx, 4
            ; add r10, rcx
            ; cmp rax, [r10 + 8]
            ; jae => oob
            ; mov r10, [r10]
        );
    }

    /// The typed-array record at `[rsp + rec]` still answers for the
    /// receiver in `ro` (`emit_ta_cache_get`'s guards: the same object, its
    /// slot not reused, no buffer moved since), its element count in r11;
    /// a different receiver jumps to `miss_obj` (preserving `rax`/`rcx`/`r10`
    /// from `mirror_entry_split` so OOB arrays, flat-ASCII strings, and dense
    /// array appends stay zero-FFI before falling through to `fill`), a stale
    /// epoch/version jumps to `fill`, and a declined record jumps to `slow`.
    /// Uses rcx, r10 and r11 (after `miss_obj` check).
    /// Step 51A: validate/fill every `(ta_slot, obj)` used in a pure natural loop
    /// once at the single preheader (`preheader -> header`). Sets `BYTE [rec + 25] = 1`
    /// for all records in `items` **only** when every single `obj` resolves to a valid
    /// non-empty non-detached TypedArray (`kind <= 8`); otherwise clears `+25 = 0` on
    /// all of them so no sibling Proxy/getter inside the loop can invalidate another.
    fn emit_ta_hoist_preheader(&mut self, items: &[(u8, V)]) {
        use crate::vm::host_api::{
            JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
            JIT_VERSIONS_RAW_OFFSET,
        };
        let fail_pin = self.ops.new_dynamic_label();
        let pin_done = self.ops.new_dynamic_label();
        let epoch = &crate::heap::TA_DATA_EPOCH as *const _ as i64;
        let versions = JIT_VERSIONS_RAW_OFFSET as i32;
        let arr_raw = JIT_ARR_MIRROR_RAW_OFFSET as i32;
        let arr_len = JIT_ARR_MIRROR_LEN_OFFSET as i32;
        let hot_raw = JIT_HOT_MIRROR_RAW_OFFSET as i32;
        let vs = self.vol_save;
        for &(k, obj) in items {
            let rec = self.ta_base + TA_RECORD * i32::from(k);
            let need_fill = self.ops.new_dynamic_label();
            let chk_filled = self.ops.new_dynamic_label();
            let item_ok = self.ops.new_dynamic_label();
            let ro = self.gpr(obj, RDX);
            dynasm!(self.ops
                ; mov rax, Rq(ro)
                ; shr rax, 48
                ; cmp eax, 0x7FFD
                ; jne => fail_pin
                ; cmp Rq(ro), [rsp + rec]
                ; jne => need_fill
                ; cmp QWORD [rsp + rec + 16], 0
                ; je => fail_pin
                ; mov r10, QWORD epoch
                ; mov r10, [r10]
                ; cmp r10, [rsp + rec + 32]
                ; jne => need_fill
                ; mov r10, [rdi + versions]
                ; mov ecx, Rd(ro)
                ; mov r10d, [r10 + rcx * 4]
                ; cmp r10d, [rsp + rec + 28]
                ; jne => need_fill
                ; cmp BYTE [rsp + rec + 24], 8
                ; ja => fail_pin
                ; jmp => item_ok
                ; => need_fill
                ; mov ecx, Rd(ro)
                ; cmp ecx, [rdi + arr_len]
                ; jae => fail_pin
                ; mov r10, [rdi + arr_raw]
                ; shl rcx, 4
                ; cmp QWORD [r10 + rcx], 0
                ; jne => fail_pin
                ; mov r10, [rdi + hot_raw]
                ; cmp QWORD [BYTE r10 + rcx + HOT_VALS_DISP], 0
                ; jne => fail_pin
            );
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            if crate::codegen::ta_read_cache_jit_enabled() {
                if self.uses_r8 {
                    dynasm!(self.ops ; mov [rsp + vs], r8);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                }
                let ro_f = self.gpr(obj, RDX);
                if ro_f != RDX {
                    dynasm!(self.ops ; mov rdx, Rq(ro_f));
                }
                dynasm!(self.ops
                    ; mov r8, QWORD Value::int(0).bits() as i64
                    ; lea r9, [rsp + rec]
                    ; mov r10, QWORD self.shared.ta_fill_cache as i64
                    ; call r10
                );
                if self.uses_r8 {
                    dynasm!(self.ops ; mov r8, [rsp + vs]);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                }
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => chk_filled
                );
            }
            self.save_vol();
            let ro_f2 = self.gpr(obj, RDX);
            if ro_f2 != RDX {
                dynasm!(self.ops ; mov rdx, Rq(ro_f2));
            }
            dynasm!(self.ops
                ; lea r8, [rsp + rec]
                ; mov rcx, rdi
                ; mov rax, QWORD crate::vm::jit_ta_cache_fill_only as *const () as i64
                ; call rax
            );
            self.restore_vol();
            let ro_chk = self.gpr(obj, RDX);
            dynasm!(self.ops
                ; cmp Rq(ro_chk), [rsp + rec]
                ; jne => fail_pin
                ; => chk_filled
                ; cmp QWORD [rsp + rec + 16], 0
                ; je => fail_pin
                ; cmp BYTE [rsp + rec + 24], 8
                ; ja => fail_pin
                ; => item_ok
            );
        }
        for &(k, _) in items {
            let rec = self.ta_base + TA_RECORD * i32::from(k);
            dynasm!(self.ops ; mov BYTE [rsp + rec + 25], 1);
        }
        dynasm!(self.ops
            ; jmp => pin_done
            ; => fail_pin
        );
        for &(k, _) in items {
            let rec = self.ta_base + TA_RECORD * i32::from(k);
            dynasm!(self.ops ; mov BYTE [rsp + rec + 25], 0);
        }
        dynasm!(self.ops ; => pin_done);
    }

    fn ta_record_check_split(
        &mut self,
        ro: u8,
        rec: i32,
        miss_obj: DynamicLabel,
        fill: DynamicLabel,
        slow: DynamicLabel,
    ) {
        let epoch = &crate::heap::TA_DATA_EPOCH as *const _ as i64;
        let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
        dynasm!(self.ops
            ; cmp Rq(ro), [rsp + rec]
            ; jne => miss_obj
            ; mov r11, [rsp + rec + 16]
            ; test r11, r11
            ; jz => slow
            ; mov r10, QWORD epoch
            ; mov r10, [r10]
            ; cmp r10, [rsp + rec + 32]
            ; jne => fill
            ; mov r10, [rdi + versions]
            ; mov ecx, Rd(ro)
            ; mov r10d, [r10 + rcx * 4]
            ; cmp r10d, [rsp + rec + 28]
            ; jne => fill
        );
    }

    /// `key` boxed into r8, for a helper. Uses rax, rcx and xmm0.
    fn key_to_r8(&mut self, key: V) {
        match self.rep(key) {
            Rep::I32 => {
                let rk = self.gpr(key, R11);
                dynasm!(self.ops
                    ; mov r8d, Rd(rk)
                    ; mov rax, QWORD TAG_INT as i64
                    ; or r8, rax
                );
            }
            Rep::Bool => {
                let rk = self.gpr(key, R11);
                dynasm!(self.ops
                    ; mov r8d, Rd(rk)
                    ; mov rax, QWORD TAG_BOOL as i64
                    ; or r8, rax
                );
            }
            Rep::F64 => {
                let xk = self.xmm(key, X1);
                self.box_f64(xk, 8);
            }
            _ => {
                let rk = self.gpr(key, R11);
                dynasm!(self.ops ; mov r8, Rq(rk));
            }
        }
    }

    /// The stress countdown before a guarding op (`opt::stress_every`).
    fn stress_check(&mut self, fs: u32) {
        if self.stress {
            let stub = self.use_stub(Some(fs));
            let at = &super::STRESS_COUNTDOWN as *const _ as i64;
            dynasm!(self.ops
                ; mov rax, QWORD at
                ; sub DWORD [rax], 1
                ; jz => stub
            );
        }
    }

    fn imm_boxed_bits(&self, v: V) -> Option<u64> {
        match self.f.insts[v as usize].op {
            Op::ConstTagged(bits) => Some(bits),
            Op::ConstI32(c) => Some(TAG_INT | u64::from(c as u32)),
            Op::ConstBool(b) => Some(TAG_BOOL | u64::from(b)),
            _ => None,
        }
    }

    fn store_state_reg(&mut self, r: u16, v: V) {
        let off = 8 * r as i32;
        if let Some(bits) = self.imm_boxed_bits(v) {
            dynasm!(self.ops
                ; mov rax, QWORD bits as i64
            );
            frame_mov!(self.ops, rbx, off, RAX, store);
            return;
        }
        match self.rep(v) {
            Rep::Tagged => {
                // A virtual match result (`true`: the match is in
                // `vm.exec_spans`) is written as the Array it stands for.
                let virt = match self.f.insts[v as usize].op {
                    Op::RegExpMethod {
                        exec_mode: RegExpExecMode::Spans { .. },
                        ..
                    }
                    | Op::RegExpSpanIter { .. } => true,
                    Op::WindowLoad(_) => self.f.span_vals.contains(&v),
                    _ => false,
                };
                match self.f.insts[v as usize].op {
                    _ if virt => {
                        let rv = self.gpr(v, RAX);
                        let not_virt = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; mov rax, Rq(rv)
                            ; mov rcx, QWORD Value::TRUE.bits() as i64
                            ; cmp rax, rcx
                            ; jne => not_virt
                        );
                        self.save_vol();
                        dynasm!(self.ops
                            ; mov rcx, rdi
                            ; mov rax, QWORD crate::vm::jit_materialize_exec_spans as *const () as i64
                            ; call rax
                        );
                        self.restore_vol();
                        dynasm!(self.ops
                            ; => not_virt
                        );
                        frame_mov!(self.ops, rbx, off, RAX, store);
                    }
                    Op::RegExpSpanGroups { .. } => {
                        self.save_vol();
                        dynasm!(self.ops
                            ; mov rcx, rdi
                            ; mov rax, QWORD crate::vm::jit_materialize_exec_spans_groups as *const () as i64
                            ; call rax
                        );
                        self.restore_vol();
                        frame_mov!(self.ops, rbx, off, RAX, store);
                    }
                    _ => {
                        let rv = self.gpr(v, RAX);
                        frame_mov!(self.ops, rbx, off, rv, store);
                    }
                }
            }
            rep @ (Rep::I32 | Rep::Bool) => {
                let rv = self.gpr(v, RDX);
                let tag = if rep == Rep::I32 { TAG_INT } else { TAG_BOOL };
                dynasm!(self.ops
                    ; mov eax, Rd(rv)
                    ; mov rcx, QWORD tag as i64
                    ; or rax, rcx
                );
                frame_mov!(self.ops, rbx, off, RAX, store);
            }
            Rep::F64 => {
                let xv = self.xmm(v, X1);
                self.box_f64(xv, RDX);
                frame_mov!(self.ops, rbx, off, RDX, store);
            }
            Rep::Void | Rep::Raw => unreachable!("a frame state names values"),
        }
    }

    /// Ensure `(r, v)` is boxed into `[rbx + 8*r]`, reusing `window_known` when
    /// already written earlier in this block.
    fn ensure_window_reg(&mut self, r: u16, v: V) {
        if self.window_known.contains(&(r, v)) {
            return;
        }
        self.store_state_reg(r, v);
        if let Some(slot) = self.window_known.iter_mut().find(|&&mut (kr, _)| kr == r) {
            slot.1 = v;
        } else {
            self.window_known.push((r, v));
        }
    }

    /// Ensure only the specified bytecode registers from frame state `s` are
    /// boxed into `[rbx + 8*r]`, deferring full `write_state_full(s)` to cold
    /// slow paths.
    fn ensure_window_state_regs(&mut self, s: u32, want: &[u16]) {
        let f = self.f;
        for &(r, v) in &f.states[s as usize].regs {
            if want.contains(&r) {
                self.ensure_window_reg(r, v);
            }
        }
    }

    /// Materialize scalar-replaced local `MakeCell`s and `MakeClosure`s on bail
    /// or slow fallback. Writes all cell live values and non-cell closure
    /// captures into `[rbx + 8*r]` FIRST (while all SSA values are intact), then
    /// allocates each `HeapObj::Cell` and `HeapObj::Closure` into the window
    /// under `save_vol`/`restore_vol`.
    fn materialize_virtuals(&mut self, s: u32, invalidate_window: bool) {
        let f = self.f;
        let st = &f.states[s as usize];
        if st.virt_cells.is_empty() && st.virt_closures.is_empty() {
            return;
        }
        debug_assert!(self.d3_deopt.is_none(), "d3 bodies never call write_state");
        for &(cell_reg, val_v) in &st.virt_cells {
            self.store_state_reg(cell_reg, val_v);
            if invalidate_window {
                self.invalidate_window_reg(cell_reg);
            }
        }
        for (_, _, caps) in &st.virt_closures {
            for &(cap_reg, cap_v) in caps {
                if st.virt_cells.iter().any(|&(cr, _)| cr == cap_reg) {
                    continue;
                }
                if f.readonly_param.get(cap_reg as usize) == Some(&true)
                    && matches!(f.insts[cap_v as usize].op, Op::Param(pr) if pr == cap_reg)
                {
                    continue;
                }
                self.store_state_reg(cap_reg, cap_v);
                if invalidate_window {
                    self.invalidate_window_reg(cap_reg);
                }
            }
        }
        self.save_vol();
        for &(cell_reg, _) in &st.virt_cells {
            dynasm!(self.ops
                ; mov rcx, rdi
                ; mov rdx, rbx
                ; mov r8d, cell_reg as i32
                ; mov rax, QWORD crate::vm::jit_opt_materialize_cell as *const () as i64
                ; call rax
            );
        }
        for &(clos_reg, mc_ip, _) in &st.virt_closures {
            let fip = ((f.func_id as u64) << 32) | u64::from(mc_ip);
            dynasm!(self.ops
                ; mov rcx, rdi
                ; mov rdx, rbx
                ; mov r8, QWORD fip as i64
                ; mov r9d, clos_reg as i32
                ; mov rax, QWORD crate::vm::jit_opt_materialize_closure as *const () as i64
                ; call rax
            );
            if invalidate_window {
                self.invalidate_window_reg(clos_reg);
            }
        }
        self.restore_vol();
    }

    /// Unconditional frame state `s` into the window: skips any `(r, v)` already
    /// boxed into `[rbx + 8*r]` earlier in the current basic block, and records
    /// newly written entries into `window_known`.
    fn write_state(&mut self, s: u32) {
        let f = self.f;
        for &(r, v) in &f.states[s as usize].regs {
            self.ensure_window_reg(r, v);
        }
        self.materialize_virtuals(s, true);
    }

    /// Conditional slow-path frame state `s` into the window: skips entries
    /// already guaranteed by an earlier unconditional write in this block, and
    /// invalidates any register whose cached value is conditionally overwritten.
    fn write_state_cond(&mut self, s: u32) {
        let f = self.f;
        for &(r, v) in &f.states[s as usize].regs {
            if self.window_known.contains(&(r, v)) {
                continue;
            }
            self.store_state_reg(r, v);
            self.invalidate_window_reg(r);
        }
        self.materialize_virtuals(s, true);
    }

    /// Full frame state `s` into the window for out-of-line deopt/bail stubs
    /// (never consults or updates per-block `window_known`).
    fn write_state_full(&mut self, s: u32) {
        let f = self.f;
        for &(r, v) in &f.states[s as usize].regs {
            self.store_state_reg(r, v);
        }
        self.materialize_virtuals(s, false);
    }

    /// `d = box(x)` by `Value::num`'s rule: an i32 when exact (not -0),
    /// the canonical NaN, else the double's bits. Uses rax, rcx, xmm0.
    fn box_f64(&mut self, x: u8, d: u8) {
        let not_int = self.ops.new_dynamic_label();
        let is_int = self.ops.new_dynamic_label();
        let nan = self.ops.new_dynamic_label();
        let done = self.ops.new_dynamic_label();
        dynasm!(self.ops
            ; cvttsd2si eax, Rx(x)
            ; cvtsi2sd xmm0, eax
            ; ucomisd xmm0, Rx(x)
            ; jne => not_int
            ; jp => not_int
            ; test eax, eax
            ; jnz => is_int
            ; movq rcx, Rx(x)
            ; test rcx, rcx
            ; js => not_int
            ; => is_int
            ; mov ecx, eax
            ; mov Rq(d), QWORD TAG_INT as i64
            ; or Rq(d), rcx
            ; jmp => done
            ; => not_int
            ; ucomisd Rx(x), Rx(x)
            ; jp => nan
            ; movq Rq(d), Rx(x)
            ; jmp => done
            ; => nan
            ; mov Rq(d), QWORD QNAN as i64
            ; => done
        );
    }

    fn inst(&mut self, v: V, guarded_obj: Option<V>) {
        let f = self.f;
        let i = &f.insts[v as usize];
        let fs = i.fs;
        if let Some(s) = fs {
            self.stress_check(s);
        }
        match i.op.clone() {
            Op::Phi(_) | Op::ConstI32(_) | Op::ConstBool(_) | Op::ConstTagged(_) => {}
            Op::ConstF64(x) => {
                let (d, st) = self.dst_xmm(v);
                if x.to_bits() == 0 {
                    dynasm!(self.ops ; xorps Rx(d), Rx(d));
                } else {
                    dynasm!(self.ops
                        ; mov rax, QWORD x.to_bits() as i64
                        ; movq Rx(d), rax
                    );
                }
                self.done_xmm(d, st);
            }
            Op::Param(r) => {
                if self.d3_deopt.is_some() || matches!(self.a.loc[v as usize], Loc::Param(_)) {
                    return;
                }
                let (d, st) = self.dst_gpr(v);
                let off = 8 * r as i32;
                frame_mov!(self.ops, rbx, off, d, load);
                self.done_gpr(d, st);
            }
            Op::I32ToF64(a) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_xmm(v);
                dynasm!(self.ops ; cvtsi2sd Rx(d), Rd(ra));
                self.done_xmm(d, st);
            }
            Op::TaggedToF64(a) => {
                let stub = self.use_stub(fs);
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_xmm(v);
                let is_int = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; shr rax, 48
                    ; cmp eax, 0x7FF9
                    ; je => is_int
                    ; sub eax, 0x7FF9
                    ; cmp eax, 4
                    ; jbe => stub
                    ; movq Rx(d), Rq(ra)
                    ; jmp => done
                    ; => is_int
                    ; cvtsi2sd Rx(d), Rd(ra)
                    ; => done
                );
                self.done_xmm(d, st);
            }
            Op::TaggedToI32(a) => {
                let stub = self.use_stub(fs);
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                let dbl = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let non_dbl = if super::opt_tagged_to_i32_prim_enabled() {
                    let lbl = self.ops.new_dynamic_label();
                    self.deferred_cold.push(ColdTask::TaggedToI32Prim {
                        lbl,
                        done,
                        stub,
                        ra,
                        d,
                    });
                    lbl
                } else {
                    stub
                };
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; shr rax, 48
                    ; cmp eax, 0x7FF9
                    ; jne => dbl
                    ; mov Rd(d), Rd(ra)
                    ; jmp => done
                    ; => dbl
                    ; sub eax, 0x7FF9
                    ; cmp eax, 4
                    ; jbe => non_dbl
                    ; movq xmm0, Rq(ra)
                    ; cvttsd2si rax, xmm0
                    ; mov rcx, QWORD SIGN as i64
                    ; cmp rax, rcx
                    ; je => stub
                    ; mov Rd(d), eax
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::TaggedToI32Exact(a) => {
                let stub = self.use_stub(fs);
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; shr rax, 48
                    ; cmp eax, 0x7FF9
                    ; jne => stub
                    ; mov Rd(d), Rd(ra)
                );
                self.done_gpr(d, st);
            }
            Op::AddI(a, b, wrap) | Op::SubI(a, b, wrap) => {
                let ra = self.gpr(a, RDX);
                let rb = self.gpr(b, R11);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov eax, Rd(ra));
                if matches!(i.op, Op::AddI(..)) {
                    dynasm!(self.ops ; add eax, Rd(rb));
                } else {
                    dynasm!(self.ops ; sub eax, Rd(rb));
                }
                if !wrap {
                    let stub = self.use_stub(fs);
                    dynasm!(self.ops ; jo => stub);
                }
                dynasm!(self.ops ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::AddIK(a, k, wrap) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov eax, Rd(ra)
                    ; add eax, k
                );
                if !wrap {
                    let stub = self.use_stub(fs);
                    dynasm!(self.ops ; jo => stub);
                }
                dynasm!(self.ops ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::UshrI(a, k) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov eax, Rd(ra)
                    ; shr eax, k as i8
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::F64ToI32(a) => {
                let stub = self.use_stub(fs);
                let xa = self.xmm(a, X1);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; cvttsd2si rax, Rx(xa)
                    ; mov rcx, QWORD SIGN as i64
                    ; cmp rax, rcx
                    ; je => stub
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::Box(a) => {
                let (d, st) = self.dst_gpr(v);
                match self.rep(a) {
                    Rep::Tagged => {
                        let ra = self.gpr(a, RDX);
                        if ra != d {
                            dynasm!(self.ops ; mov Rq(d), Rq(ra));
                        }
                    }
                    r @ (Rep::I32 | Rep::Bool) => {
                        let ra = self.gpr(a, RDX);
                        let tag = if r == Rep::I32 { TAG_INT } else { TAG_BOOL };
                        dynasm!(self.ops
                            ; mov eax, Rd(ra)
                            ; mov Rq(d), QWORD tag as i64
                            ; or Rq(d), rax
                        );
                    }
                    Rep::F64 => {
                        let xa = self.xmm(a, X1);
                        self.box_f64(xa, d);
                    }
                    Rep::Void | Rep::Raw => unreachable!("a guard or a pointer has no value to box"),
                }
                self.done_gpr(d, st);
            }
            Op::TaggedTruthy(a) => {
                let (d, st) = self.dst_gpr(v);
                let truthy = self.ops.new_dynamic_label();
                let falsy = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                self.emit_tagged_truthy_branch(a, truthy, falsy, Some(truthy));
                dynasm!(self.ops
                    ; => truthy
                    ; mov Rd(d), 1
                    ; jmp => done
                    ; => falsy
                    ; xor Rd(d), Rd(d)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::F64Truthy(a) => {
                let xa = self.xmm(a, X1);
                let (d, st) = self.dst_gpr(v);
                let (falsy, done) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
                dynasm!(self.ops
                    ; movq rax, Rx(xa)
                    ; shl rax, 1
                    ; jz => falsy
                    ; mov rcx, QWORD ABS2_INF as i64
                    ; cmp rax, rcx
                    ; ja => falsy
                    ; mov Rd(d), 1
                    ; jmp => done
                    ; => falsy
                    ; mov Rd(d), 0
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::I32Truthy(a) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; xor eax, eax
                    ; test Rd(ra), Rd(ra)
                    ; setne al
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::AddF(x, y) | Op::SubF(x, y) | Op::MulF(x, y) | Op::DivF(x, y) => {
                let xa = self.xmm(x, X1);
                let xb = self.xmm(y, X2);
                let (d, st) = self.dst_xmm(v);
                // The op into `t`, which holds `xa` first.
                let t = if d == xb && d != xa { 0 } else { d };
                if t != xa {
                    dynasm!(self.ops ; movapd Rx(t), Rx(xa));
                }
                match i.op {
                    Op::AddF(..) => dynasm!(self.ops ; addsd Rx(t), Rx(xb)),
                    Op::SubF(..) => dynasm!(self.ops ; subsd Rx(t), Rx(xb)),
                    Op::MulF(..) => dynasm!(self.ops ; mulsd Rx(t), Rx(xb)),
                    _ => dynasm!(self.ops ; divsd Rx(t), Rx(xb)),
                }
                if t != d {
                    dynasm!(self.ops ; movapd Rx(d), Rx(t));
                }
                self.done_xmm(d, st);
            }
            Op::NegF(x) => {
                let xa = self.xmm(x, X1);
                let (d, st) = self.dst_xmm(v);
                dynasm!(self.ops
                    ; mov rax, QWORD SIGN as i64
                    ; movq xmm0, rax
                );
                if d != xa {
                    dynasm!(self.ops ; movapd Rx(d), Rx(xa));
                }
                dynasm!(self.ops ; xorpd Rx(d), xmm0);
                self.done_xmm(d, st);
            }
            Op::Bit(op, x, y) => {
                let ra = self.gpr(x, RDX);
                let rb = self.gpr(y, R11);
                let (d, st) = self.dst_gpr(v);
                match op {
                    BitwiseOp::And => dynasm!(self.ops ; mov eax, Rd(ra) ; and eax, Rd(rb)),
                    BitwiseOp::Or => dynasm!(self.ops ; mov eax, Rd(ra) ; or eax, Rd(rb)),
                    BitwiseOp::Xor => dynasm!(self.ops ; mov eax, Rd(ra) ; xor eax, Rd(rb)),
                    BitwiseOp::Shl => dynasm!(self.ops ; mov ecx, Rd(rb) ; mov eax, Rd(ra) ; shl eax, cl),
                    BitwiseOp::Shr => dynasm!(self.ops ; mov ecx, Rd(rb) ; mov eax, Rd(ra) ; sar eax, cl),
                    BitwiseOp::Ushr => dynasm!(self.ops ; mov ecx, Rd(rb) ; mov eax, Rd(ra) ; shr eax, cl),
                }
                dynasm!(self.ops ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::UshrF(x, y) => {
                let ra = self.gpr(x, RDX);
                let rb = self.gpr(y, R11);
                let (d, st) = self.dst_xmm(v);
                dynasm!(self.ops
                    ; mov ecx, Rd(rb)
                    ; mov eax, Rd(ra)
                    ; shr eax, cl
                    ; cvtsi2sd Rx(d), rax
                );
                self.done_xmm(d, st);
            }
            Op::CmpF(c, x, y) => {
                let xa = self.xmm(x, X1);
                let xb = self.xmm(y, X2);
                let (d, st) = self.dst_gpr(v);
                match c {
                    Cmp::Lt => dynasm!(self.ops ; ucomisd Rx(xb), Rx(xa) ; seta al),
                    Cmp::Le => dynasm!(self.ops ; ucomisd Rx(xb), Rx(xa) ; setae al),
                    Cmp::Gt => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; seta al),
                    Cmp::Ge => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; setae al),
                    Cmp::Eq => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; sete al ; setnp cl ; and al, cl),
                    Cmp::Ne => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; setne al ; setp cl ; or al, cl),
                }
                dynasm!(self.ops ; movzx eax, al ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::CmpI(c, x, y) => {
                let c = self.emit_cmp_i_flags(c, x, y);
                let (d, st) = self.dst_gpr(v);
                match c {
                    Cmp::Lt => dynasm!(self.ops ; setl al),
                    Cmp::Le => dynasm!(self.ops ; setle al),
                    Cmp::Gt => dynasm!(self.ops ; setg al),
                    Cmp::Ge => dynasm!(self.ops ; setge al),
                    Cmp::Eq => dynasm!(self.ops ; sete al),
                    Cmp::Ne => dynasm!(self.ops ; setne al),
                }
                dynasm!(self.ops ; movzx eax, al ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::InRangeI(x, lo, hi) => {
                let rx = self.gpr(x, RAX);
                let (d, st) = self.dst_gpr(v);
                let span = (hi as u32).wrapping_sub(lo as u32) as i32;
                if lo == 0 {
                    dynasm!(self.ops ; cmp Rd(rx), span);
                } else {
                    dynasm!(self.ops ; mov eax, Rd(rx) ; sub eax, lo ; cmp eax, span);
                }
                dynasm!(self.ops ; setbe al ; movzx eax, al ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::InBitmaskI(x, base, mask) => {
                let (d, st) = self.dst_gpr(v);
                let lf = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                self.emit_in_bitmask_cf(x, base, mask, lf);
                dynasm!(self.ops
                    ; setc al
                    ; movzx eax, al
                    ; jmp => done
                    ; => lf
                    ; xor eax, eax
                    ; => done
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::CmpB(eq, x, y) => {
                let ra = self.gpr(x, RDX);
                let rb = self.gpr(y, R11);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov eax, Rd(ra) ; cmp eax, Rd(rb));
                if eq {
                    dynasm!(self.ops ; sete al);
                } else {
                    dynasm!(self.ops ; setne al);
                }
                dynasm!(self.ops ; movzx eax, al ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::NotB(x) => {
                let ra = self.gpr(x, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov eax, Rd(ra) ; xor eax, 1 ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::StrictEqT(eq, x, y) => {
                let stub = self.use_stub(fs);
                let ra = self.gpr(x, RDX);
                let rb = self.gpr(y, R11);
                let (d, st) = self.dst_gpr(v);
                let l: Vec<DynamicLabel> = (0..8).map(|_| self.ops.new_dynamic_label()).collect();
                let (differ, mixed, a_int, a_done, b_int, b_done, is_true, is_false) =
                    (l[0], l[1], l[2], l[3], l[4], l[5], l[6], l[7]);
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; mov rcx, Rq(rb)
                    ; cmp rax, rcx
                    ; jne => differ
                    // The same bits: equal, but for NaN.
                    ; mov rdx, QWORD QNAN as i64
                    ; cmp rax, rdx
                    ; je => is_false
                    ; jmp => is_true
                    ; => differ
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; mov r11, rcx
                    ; shr r11, 48
                    ; cmp edx, 0x7FFD
                    ; jne => mixed
                    ; cmp r11d, 0x7FFD
                    ; je => stub
                    // Equal only as two Numbers.
                    ; => mixed
                    ; cmp edx, 0x7FF9
                    ; je => a_int
                    ; sub edx, 0x7FF9
                    ; cmp edx, 4
                    ; jbe => is_false
                    ; movq xmm0, rax
                    ; jmp => a_done
                    ; => a_int
                    ; cvtsi2sd xmm0, eax
                    ; => a_done
                    ; cmp r11d, 0x7FF9
                    ; je => b_int
                    ; sub r11d, 0x7FF9
                    ; cmp r11d, 4
                    ; jbe => is_false
                    ; movq xmm1, rcx
                    ; jmp => b_done
                    ; => b_int
                    ; cvtsi2sd xmm1, ecx
                    ; => b_done
                    ; ucomisd xmm0, xmm1
                    ; jne => is_false
                    ; jp => is_false
                    ; => is_true
                    ; mov Rd(d), i32::from(eq)
                    ; jmp => done
                    ; => is_false
                    ; mov Rd(d), i32::from(!eq)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::LoadGlobal(idx) => {
                let stub = self.use_stub(fs);
                let (d, st) = self.dst_gpr(v);
                let base = crate::vm::host_api::JIT_GLOBALS_RAW_OFFSET as i32;
                let off = 8 * idx as i32;
                dynasm!(self.ops
                    // The slot, as Tier C reads it: a body is entered only
                    // while its globals' routes hold (`jit_globals_still_
                    // routable`), and one that changed since then is the
                    // interpreter's (`Vm::jit_route_dirty`). One in its TDZ
                    // is the interpreter's too.
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_ROUTE_DIRTY_OFFSET as i32], 0
                    ; jne => stub
                    ; mov rax, [rdi + base]
                    ; mov Rq(d), [rax + off]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp Rq(d), rax
                    ; je => stub
                );
                self.done_gpr(d, st);
            }
            Op::LoadGlobalSlow { idx, ip } => {
                let s = i.fs.expect("LoadGlobalSlow has a frame state");
                let bail = self.add_plain_bail(s, ip);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, idx as i32
                    ; mov rax, QWORD crate::vm::jit_load_global_slow as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::LoadGlobalOrUndefSlow { idx, ip } => {
                let s = i.fs.expect("LoadGlobalOrUndefSlow has a frame state");
                let bail = self.add_plain_bail(s, ip);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, idx as i32
                    ; mov rax, QWORD crate::vm::jit_load_global_or_undef as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::GuardConstObj { obj, oidx, ver } => {
                let stub = self.use_stub(fs);
                let obj_bits = Value::heap(oidx).bits();
                let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
                // A folded module binding proves identity. Its properties may
                // still change, so always check the current object version.
                if !matches!(f.insts[obj as usize].op, Op::ConstTagged(bits) if bits == obj_bits) {
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops
                        ; mov rax, QWORD obj_bits as i64
                        ; cmp Rq(ro), rax
                        ; jne => stub
                    );
                }
                dynasm!(self.ops
                    ; mov r11, [rdi + versions]
                    ; cmp DWORD [r11 + (oidx as i32) * 4], ver as i32
                    ; jne => stub
                );
            }
            Op::GuardFid { v: x, fid } => {
                let stub = self.use_stub(fs);
                let rx = self.gpr(x, RDX);
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov rax, Rq(rx)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => stub
                    ; mov ecx, Rd(rx)
                    ; mov r11, [rdi + hot_off]
                    ; add rcx, rcx
                    ; cmp DWORD [BYTE r11 + rcx*8 + HOT_FID_DISP], fid as i32
                    ; jne => stub
                );
            }
            Op::IsFid { v: x, fid } => {
                let rx = self.gpr(x, RDX);
                let (d, st) = self.dst_gpr(v);
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                let not_fid = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(rx)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => not_fid
                    ; mov ecx, Rd(rx)
                    ; mov r11, [rdi + hot_off]
                    ; add rcx, rcx
                    ; cmp DWORD [BYTE r11 + rcx*8 + HOT_FID_DISP], fid as i32
                    ; sete al
                    ; movzx eax, al
                    ; mov Rd(d), eax
                    ; jmp => done
                    ; => not_fid
                    ; xor Rd(d), Rd(d)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::CalleeUpvalGet {
                callee,
                idx,
                n_upvals,
                is_vals,
            } => {
                if is_vals {
                    let rcal = self.gpr(callee, RDX);
                    let (d, st) = self.dst_gpr(v);
                    super::super::emit_misc::emit_load_upval_val(&mut self.ops, rcal, idx, d);
                    self.done_gpr(d, st);
                } else {
                    let stub = self.use_stub(fs);
                    let rcal = self.gpr(callee, RDX);
                    let (d, st) = self.dst_gpr(v);
                    let upvals_off = crate::vm::host_api::JIT_UPVALS_MIRROR_RAW_OFFSET as i32;
                    let cell_off = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                    dynasm!(self.ops
                        ; mov ecx, Rd(rcal)
                        ; mov rax, [rdi + upvals_off]
                        ; mov rax, [rax + rcx * 8]
                        ; test rax, rax
                        ; jz => stub
                    );
                    super::super::emit_misc::emit_load_upval_cell(
                        &mut self.ops,
                        0,
                        n_upvals as usize,
                        idx,
                        0,
                    );
                    dynasm!(self.ops
                        ; mov rcx, [rdi + cell_off]
                        ; mov rcx, [rcx + rax * 8]
                        ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                        ; cmp rcx, rax
                        ; je => stub
                        ; mov Rq(d), rcx
                    );
                    self.done_gpr(d, st);
                }
            }
            Op::CalleeUpvalSet {
                callee,
                idx,
                n_upvals,
                val,
            } => {
                // Commit-tail primitive cell store for an inlined closure:
                // all guards run BEFORE the single store so a failed guard
                // deopts cleanly to `call_fs` with zero side effects.
                let stub = self.use_stub(fs);
                let rcal = self.gpr(callee, RDX);
                let rx = self.gpr(val, R11);
                let upvals_off = crate::vm::host_api::JIT_UPVALS_MIRROR_RAW_OFFSET as i32;
                let mirror = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                let const_ne = crate::vm::host_api::JIT_CONST_CELLS_NE_OFFSET as i32;
                let fn_name_ne = crate::vm::host_api::JIT_FN_NAME_CELLS_NE_OFFSET as i32;
                dynasm!(self.ops
                    ; cmp BYTE [rdi + const_ne], 0
                    ; jne => stub
                    ; cmp BYTE [rdi + fn_name_ne], 0
                    ; jne => stub
                    ; mov rax, Rq(rx)
                    ; mov rcx, rax
                    ; shr rcx, 48
                    ; cmp ecx, 0x7FFD
                    ; je => stub
                    ; mov ecx, Rd(rcal)
                    ; mov rax, [rdi + upvals_off]
                    ; mov rax, [rax + rcx * 8]
                    ; test rax, rax
                    ; jz => stub
                );
                super::super::emit_misc::emit_load_upval_cell(
                    &mut self.ops,
                    0,
                    n_upvals as usize,
                    idx,
                    1,
                );
                dynasm!(self.ops
                    ; mov r10, [rdi + mirror]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp [r10 + rcx * 8], rax
                    ; je => stub
                    ; mov rax, Rq(rx)
                    ; mov [r10 + rcx * 8], rax
                );
            }
            Op::CalleeThis { callee } => {
                let stub = self.use_stub(fs);
                let rcal = self.gpr(callee, RDX);
                let (d, st) = self.dst_gpr(v);
                let this_off = crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov ecx, Rd(rcal)
                    ; mov rax, [rdi + this_off]
                    ; mov rcx, [rax + rcx * 8]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp rcx, rax
                    ; je => stub
                    ; mov Rq(d), rcx
                );
                self.done_gpr(d, st);
            }
            Op::GuardClass {
                obj,
                recv_shape,
                class,
                ver,
                epoch,
            } => {
                let stub = self.use_stub(fs);
                let ro = self.gpr(obj, RDX);
                emit_class_guard(&mut self.ops, ro, recv_shape, class, ver, epoch, stub);
            }
            Op::AddRun { obj, vals, site } => {
                let lt = self.ops.new_dynamic_label();
                let lf = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                self.emit_add_run(obj, &vals, site, lt, lf);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; => lt
                    ; mov Rd(d), 1
                    ; jmp => done
                    ; => lf
                    ; xor Rd(d), Rd(d)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::IsClassPoly {
                obj,
                ref ways,
                epoch,
            } => {
                let lt = self.ops.new_dynamic_label();
                let lf = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                self.emit_is_class_poly(obj, ways, epoch, lt, lf);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; => lt
                    ; mov Rd(d), 1
                    ; jmp => done
                    ; => lf
                    ; xor Rd(d), Rd(d)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::CallOut {
                helper,
                ip,
                packed,
                argc,
                lane,
            } => {
                if let Some(d3_deopt) = self.d3_deopt {
                    match lane {
                        CallLane::Prop {
                            obj_v,
                            name,
                            is_call,
                            is_apply,
                            is_last_index,
                            str_char_code_at,
                            str_slot_ptr,
                            arr_slot_ptr,
                            kind_idx,
                            class_proven,
                            ..
                        } => {
                            if class_proven {
                                if let Some(cl) = self.f.class_read.get(&ip).copied() {
                                    if i.rep != Rep::Void {
                                        let (d, st) = self.dst_gpr(v);
                                        dynasm!(self.ops ; mov Rq(d), QWORD cl.value as i64);
                                        self.done_gpr(d, st);
                                    }
                                    return;
                                }
                            }
                            if self.rep(obj_v) != Rep::Tagged {
                                dynasm!(self.ops ; jmp => d3_deopt);
                                return;
                            }
                            let (d, st) = if i.rep != Rep::Void {
                                self.dst_gpr(v)
                            } else {
                                (RAX, None)
                            };
                            let prop_done = self.ops.new_dynamic_label();
                            let ro = self.gpr(obj_v, RDX);
                            dynasm!(self.ops ; mov rdx, Rq(ro));
                            if is_last_index {
                                use crate::vm::host_api::{
                                    JIT_HOT_MIRROR_RAW_OFFSET,
                                };
                                let not_re = self.ops.new_dynamic_label();
                                dynasm!(self.ops
                                    ; mov rax, rdx
                                    ; shr rax, 48
                                    ; cmp eax, 0x7FFD
                                    ; jne => not_re
                                    ; mov eax, edx
                                    ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                    ; lea r10, [r10 + rax * 8]
                                    ; cmp DWORD [BYTE r10 + rax * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_REGEXP as i32
                                    ; jne => not_re
                                    ; mov rcx, rdi
                                    ; mov rax, QWORD crate::vm::jit_regexp_get_last_index as *const () as i64
                                    ; call rax
                                    ; .bytes crate::codegen::CMP_DEOPT
                                    ; je => d3_deopt
                                    ; jmp => prop_done
                                    ; => not_re
                                );
                            }
                            if let Some(cl) = self.f.class_read.get(&ip).copied() {
                                let next = self.ops.new_dynamic_label();
                                emit_class_guard(
                                    &mut self.ops, RDX, cl.recv_shape, cl.class, cl.ver, cl.epoch, next,
                                );
                                dynasm!(self.ops
                                    ; mov rax, QWORD cl.value as i64
                                    ; jmp => prop_done
                                    ; => next
                                );
                            }
                            if let Some(heap) = self.f.heap {
                                use crate::vm::host_api::{
                                    JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET,
                                    JIT_ARR_PROTO_IDX_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                                    JIT_MAP_PROTO_IDX_OFFSET, JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
                                    JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_REGEXP_PROTO_IDX_OFFSET,
                                    JIT_SET_PROTO_IDX_OFFSET, JIT_STR_PROTO_CCA_FN_BITS_OFFSET,
                                    JIT_STR_PROTO_CCA_SLOT_PTR_OFFSET, JIT_STR_PROTO_FLAGS_OFFSET,
                                    JIT_STR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                                    JIT_WEAKMAP_PROTO_IDX_OFFSET, JIT_WEAKSET_PROTO_IDX_OFFSET,
                                };
                                if str_char_code_at {
                                    let next = self.ops.new_dynamic_label();
                                    dynasm!(self.ops
                                        ; mov rax, rdx
                                        ; shr rax, 48
                                        ; cmp eax, 0x7FFD
                                        ; jne => next
                                        ; test BYTE [rdi + JIT_STR_PROTO_FLAGS_OFFSET as i32], crate::heap::STR_PROTO_CCA_CLEAN as i8
                                        ; jz => next
                                        ; mov ecx, edx
                                        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                        ; lea r10, [r10 + rcx * 8]
                                        ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                                        ; jne => next
                                        ; mov r11, [rdi + JIT_STR_PROTO_CCA_SLOT_PTR_OFFSET as i32]
                                        ; mov rax, [r11]
                                        ; cmp rax, [rdi + JIT_STR_PROTO_CCA_FN_BITS_OFFSET as i32]
                                        ; jne => next
                                        ; jmp => prop_done
                                        ; => next
                                    );
                                } else if str_slot_ptr != 0 && heap.str_proto_ver != u32::MAX {
                                    let next = self.ops.new_dynamic_label();
                                    let is_str = self.ops.new_dynamic_label();
                                    dynasm!(self.ops
                                        ; mov rax, rdx
                                        ; shr rax, 48
                                        ; cmp eax, 0x7FFD
                                        ; jne => next
                                    );
                                    if heap.str_proto_setup_clean {
                                        dynasm!(self.ops
                                            ; test BYTE [rdi + JIT_STR_PROTO_FLAGS_OFFSET as i32], crate::heap::STR_PROTO_SETUP_CLEAN as i8
                                            ; jz => next
                                        );
                                    } else {
                                        dynasm!(self.ops
                                            ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                                            ; jne => next
                                        );
                                    }
                                    dynasm!(self.ops
                                        ; mov ecx, edx
                                        ; cmp ecx, crate::heap::INTERN_EMPTY as i32
                                        ; je => is_str
                                        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                        ; lea r10, [r10 + rcx * 8]
                                        ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                                        ; jne => next
                                        ; => is_str
                                    );
                                    if !heap.str_proto_setup_clean {
                                        dynasm!(self.ops
                                            ; mov eax, DWORD [rdi + JIT_STR_PROTO_IDX_OFFSET as i32]
                                            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                            ; cmp DWORD [r10 + rax * 4], heap.str_proto_ver as i32
                                            ; jne => next
                                        );
                                    }
                                    dynasm!(self.ops
                                        ; mov r10, QWORD str_slot_ptr as i64
                                        ; mov rax, [r10]
                                        ; jmp => prop_done
                                        ; => next
                                    );
                                }
                                if arr_slot_ptr != 0 && heap.arr_proto_ver != u32::MAX {
                                    let next = self.ops.new_dynamic_label();
                                    let proto_ok = self.ops.new_dynamic_label();
                                    dynasm!(self.ops
                                        ; mov rax, rdx
                                        ; shr rax, 48
                                        ; cmp eax, 0x7FFD
                                        ; jne => next
                                        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                                        ; jne => next
                                        ; mov ecx, edx
                                        ; cmp ecx, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                                        ; jae => next
                                        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                                        ; mov rax, rcx
                                        ; shl rax, 4
                                        ; cmp QWORD [r10 + rax], 0
                                        ; je => next
                                        ; cmp rcx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                                        ; jae => proto_ok
                                        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                                        ; cmp QWORD [r10 + rcx * 8], 0
                                        ; jne => next
                                        ; => proto_ok
                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                        ; cmp DWORD [r10 + rax * 4], heap.arr_proto_ver as i32
                                        ; jne => next
                                        ; mov r10, QWORD arr_slot_ptr as i64
                                        ; mov rax, [r10]
                                        ; jmp => prop_done
                                        ; => next
                                    );
                                }
                                if let Some(ki) = kind_idx {
                                    use crate::heap::{
                                        FID_MIRROR_FUNC_MAX, FID_MIRROR_MAP, FID_MIRROR_REGEXP,
                                        FID_MIRROR_SET, FID_MIRROR_WEAKMAP, FID_MIRROR_WEAKSET,
                                    };
                                    const KIND_META: [(u32, usize); super::super::KIND_PROTO_KIND_COUNT] = [
                                        (FID_MIRROR_MAP, JIT_MAP_PROTO_IDX_OFFSET),
                                        (FID_MIRROR_SET, JIT_SET_PROTO_IDX_OFFSET),
                                        (FID_MIRROR_WEAKMAP, JIT_WEAKMAP_PROTO_IDX_OFFSET),
                                        (FID_MIRROR_WEAKSET, JIT_WEAKSET_PROTO_IDX_OFFSET),
                                        (FID_MIRROR_REGEXP, JIT_REGEXP_PROTO_IDX_OFFSET),
                                    ];
                                    let mut arms = [(0u32, 0usize, 0u32, 0u64); super::super::KIND_PROTO_KIND_COUNT];
                                    let mut n_arms = 0usize;
                                    for k in 0..super::super::KIND_PROTO_KIND_COUNT {
                                        let ver = heap.kind_proto_vers[k];
                                        let ptr = heap.kind_proto_slot_ptrs[k][ki as usize];
                                        if ver != u32::MAX && ptr != 0 {
                                            arms[n_arms] = (KIND_META[k].0, KIND_META[k].1, ver, ptr);
                                            n_arms += 1;
                                        }
                                    }
                                    if n_arms > 0 {
                                        let next = self.ops.new_dynamic_label();
                                        let proto_ok = self.ops.new_dynamic_label();
                                        dynasm!(self.ops
                                            ; mov rax, rdx
                                            ; shr rax, 48
                                            ; cmp eax, 0x7FFD
                                            ; jne => next
                                            ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                                            ; jne => next
                                            ; mov ecx, edx
                                            ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                            ; lea r10, [r10 + rcx * 8]
                                            ; mov eax, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
                                            ; mov r11d, eax
                                            ; sub r11d, FID_MIRROR_FUNC_MAX as i32
                                            ; cmp r11d, (FID_MIRROR_MAP - FID_MIRROR_FUNC_MAX) as i32
                                            ; ja => next
                                            ; cmp rcx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                                            ; jae => proto_ok
                                            ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                                            ; cmp QWORD [r10 + rcx * 8], 0
                                            ; jne => next
                                            ; => proto_ok
                                        );
                                        for k in 0..n_arms {
                                            let (fid, proto_off, ver, slot_ptr) = arms[k];
                                            let arm_next = if k + 1 < n_arms {
                                                self.ops.new_dynamic_label()
                                            } else {
                                                next
                                            };
                                            dynasm!(self.ops
                                                ; cmp eax, fid as i32
                                                ; jne => arm_next
                                                ; mov eax, DWORD [rdi + proto_off as i32]
                                                ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                                ; cmp DWORD [r10 + rax * 4], ver as i32
                                                ; jne => next
                                                ; mov r10, QWORD slot_ptr as i64
                                                ; mov rax, [r10]
                                                ; jmp => prop_done
                                            );
                                            if k + 1 < n_arms {
                                                dynasm!(self.ops ; => arm_next);
                                            }
                                        }
                                        dynasm!(self.ops ; => next);
                                    }
                                }
                                if is_call || is_apply {
                                    let stub = if is_apply {
                                        self.shared.fn_get_apply as i64
                                    } else {
                                        self.shared.fn_get_call as i64
                                    };
                                    let vs = self.vol_save;
                                    if self.uses_r9 {
                                        dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                                    }
                                    dynasm!(self.ops
                                        ; mov [rsp + 0], rdx
                                        ; mov rax, rdx
                                        ; mov r10, QWORD stub
                                        ; call r10
                                        ; mov rdx, [rsp + 0]
                                    );
                                    if self.uses_r9 {
                                        dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                                    }
                                    dynasm!(self.ops
                                        ; .bytes crate::codegen::CMP_DEOPT
                                        ; jne => prop_done
                                    );
                                }
                            }
                            let key_id = self.prop_key_id(name);
                            if key_id != 0 {
                                let cold = self.ops.new_dynamic_label();
                                let call_getter = self.ops.new_dynamic_label();
                                dynasm!(self.ops ; mov [rsp + 40], rdx);
                                self.probe_mega_prop(key_id, cold, Some(call_getter));
                                dynasm!(self.ops
                                    ; => prop_done
                                    ; mov Rq(d), rax
                                );
                                let done = self.ops.new_dynamic_label();
                                dynasm!(self.ops
                                    ; jmp => done
                                    ; => call_getter
                                );
                                self.emit_d3_invoke_getter_r11(d3_deopt);
                                dynasm!(self.ops
                                    ; mov Rq(d), rax
                                    ; => done
                                );
                                self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                                    lbl: cold,
                                    done,
                                    obj: obj_v,
                                    d,
                                    stub: d3_deopt,
                                    try_mega: false,
                                    d3_getter: false,
                                    getter_lbl: None,
                                    key_id: 0,
                                    callee_fid: f.func_id,
                                    callee_ip: ip,
                                    name,
                                    ways_len: 0,
                                });
                            } else {
                                self.save_vol();
                                let p = ((u64::from(f.func_id) << 32) | u64::from(name)) as i64;
                                dynasm!(self.ops
                                    ; mov rcx, rdi
                                    ; mov r8, QWORD p
                                    ; mov rax, QWORD crate::vm::jit_inline_mega_get_prop as *const () as i64
                                    ; call rax
                                );
                                self.restore_vol();
                                dynasm!(self.ops
                                    ; .bytes crate::codegen::CMP_DEOPT
                                    ; je => d3_deopt
                                    ; => prop_done
                                    ; mov Rq(d), rax
                                );
                            }
                            if i.rep != Rep::Void {
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                        CallLane::Plain {
                            callee_v,
                            this_v,
                            args_v,
                            d3_cached,
                            ..
                        } => {
                            let call_done = self.ops.new_dynamic_label();
                            if let Some(&cl) = self.f.captured.get(&ip) {
                                use super::super::inline::CapturedLane;
                                use crate::vm::captured_op as cop;
                                match cl {
                                    CapturedLane::Direct {
                                        bits,
                                        helper,
                                        ..
                                    } if argc == 1
                                        && super::opt_d3_captured_push_enabled()
                                        && self.f.heap.as_ref().is_some_and(|h| {
                                            h.push_intrinsic_bits != 0
                                                && helper == h.array_push
                                                && bits == h.push_intrinsic_bits
                                        }) =>
                                    {
                                        let d3_transient = self.d3_deopt_transient.unwrap_or(d3_deopt);
                                        if let (Some(tv), Some(a0)) = (this_v, args_v[0]) {
                                            if self.rep(callee_v) == Rep::Tagged && self.rep(tv) == Rep::Tagged {
                                                let rc = self.gpr(callee_v, R10);
                                                dynasm!(self.ops
                                                    ; mov r11, QWORD bits as i64
                                                    ; cmp Rq(rc), r11
                                                    ; jne => d3_deopt
                                                );
                                                self.save_vol();
                                                if self.rep(a0) == Rep::F64 {
                                                    self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                    dynasm!(self.ops ; mov [rsp + 0], rdx);
                                                    let xa = self.xmm(a0, X1);
                                                    self.box_f64(xa, 8);
                                                    dynasm!(self.ops ; mov rdx, [rsp + 0]);
                                                } else {
                                                    self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                    self.emit_d3_load_arg_non_f64(Some(a0), 8);
                                                }
                                                dynasm!(self.ops
                                                    ; mov rax, QWORD self.shared.arr_push as i64
                                                    ; call rax
                                                );
                                                self.restore_vol();
                                                dynasm!(self.ops
                                                    ; .bytes crate::codegen::CMP_DEOPT
                                                    ; je => d3_transient
                                                );
                                                if i.rep != Rep::Void {
                                                    let (d, st) = self.dst_gpr(v);
                                                    dynasm!(self.ops ; mov Rq(d), rax);
                                                    self.done_gpr(d, st);
                                                }
                                                return;
                                            }
                                        }
                                        dynasm!(self.ops ; jmp => d3_deopt);
                                        return;
                                    }
                                    CapturedLane::Direct {
                                        bits,
                                        helper: ch,
                                        is_char_code_at: true,
                                        ..
                                    } => {
                                        if let (Some(tv), Some(a0)) = (this_v, args_v[0]) {
                                            if self.rep(callee_v) == Rep::Tagged && self.rep(tv) == Rep::Tagged {
                                                let try_user = self.ops.new_dynamic_label();
                                                let rc = self.gpr(callee_v, RAX);
                                                dynasm!(self.ops
                                                    ; mov r10, QWORD bits as i64
                                                    ; cmp Rq(rc), r10
                                                    ; jne => try_user
                                                );
                                                self.save_vol();
                                                self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                dynasm!(self.ops ; mov [rsp + 0], rdx);
                                                if self.rep(a0) == Rep::F64 {
                                                    let xa = self.xmm(a0, X1);
                                                    self.box_f64(xa, 8);
                                                } else {
                                                    self.emit_d3_load_arg_non_f64(Some(a0), 8);
                                                }
                                                dynasm!(self.ops
                                                    ; mov rdx, [rsp + 0]
                                                    ; mov rcx, rdi
                                                    ; mov rax, QWORD ch as i64
                                                    ; call rax
                                                );
                                                self.restore_vol();
                                                dynasm!(self.ops
                                                    ; .bytes crate::codegen::CMP_DEOPT
                                                    ; jne => call_done
                                                    ; => try_user
                                                );
                                            }
                                        }
                                    }
                                    CapturedLane::Proved { op }
                                        if matches!(op & 0xFF, cop::SUBSTRING | cop::SLICE)
                                            && (argc == 1 || argc == 2) =>
                                    {
                                        if let (Some(tv), Some(a0)) = (this_v, args_v[0]) {
                                            if self.rep(callee_v) == Rep::Tagged && self.rep(tv) == Rep::Tagged {
                                                let try_user = self.ops.new_dynamic_label();
                                                let rt = self.gpr(tv, RDX);
                                                dynasm!(self.ops
                                                    ; mov rax, Rq(rt)
                                                    ; shr rax, 48
                                                    ; cmp eax, 0x7FFD
                                                    ; jne => try_user
                                                );
                                                self.save_vol();
                                                self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                dynasm!(self.ops ; mov [rsp + 0], rdx);
                                                if self.rep(a0) == Rep::F64 {
                                                    let xa = self.xmm(a0, X1);
                                                    self.box_f64(xa, RDX);
                                                } else {
                                                    self.emit_d3_load_arg_non_f64(Some(a0), RDX);
                                                }
                                                dynasm!(self.ops ; mov [rsp + 8], rdx);
                                                if argc == 2 {
                                                    if let Some(a1) = args_v[1] {
                                                        if self.rep(a1) == Rep::F64 {
                                                            let xa = self.xmm(a1, X1);
                                                            self.box_f64(xa, RDX);
                                                        } else {
                                                            self.emit_d3_load_arg_non_f64(Some(a1), RDX);
                                                        }
                                                    } else {
                                                        dynasm!(self.ops ; mov rdx, QWORD Value::UNDEFINED.bits() as i64);
                                                    }
                                                } else {
                                                    dynasm!(self.ops ; mov rdx, QWORD Value::UNDEFINED.bits() as i64);
                                                }
                                                dynasm!(self.ops ; mov [rsp + 16], rdx);
                                                self.emit_d3_load_arg_non_f64(Some(callee_v), RDX);
                                                let mode: i32 = if (op & 0xFF) == cop::SLICE { 1 } else { 0 };
                                                dynasm!(self.ops
                                                    ; mov [rsp + 32], rdx
                                                    ; mov DWORD [rsp + 40], mode
                                                    ; mov rax, QWORD crate::vm::jit_d3_captured_str_slice as *const () as i64
                                                );
                                                // A callee that is the boot method takes the
                                                // helper that asks no proof of it by name.
                                                let (boot_bits, direct) = self.f.heap.as_ref().map_or((0, 0), |h| {
                                                    (h.str_slice_boot_bits[mode as usize], h.d3_str_slice_direct)
                                                });
                                                if boot_bits != 0
                                                    && direct != 0
                                                    && super::super::inline::str_slice_direct_enabled()
                                                {
                                                    dynasm!(self.ops
                                                        ; mov r10, QWORD boot_bits as i64
                                                        ; mov r11, QWORD direct as i64
                                                        ; cmp rdx, r10
                                                        ; cmove rax, r11
                                                    );
                                                }
                                                dynasm!(self.ops
                                                    ; mov rdx, [rsp + 0]
                                                    ; mov r8, [rsp + 8]
                                                    ; mov r9, [rsp + 16]
                                                    ; mov rcx, rdi
                                                    ; call rax
                                                );
                                                self.restore_vol();
                                                dynasm!(self.ops
                                                    ; .bytes crate::codegen::CMP_DEOPT
                                                    ; jne => call_done
                                                    ; => try_user
                                                );
                                            }
                                        }
                                    }
                                    CapturedLane::Proved { op } if (op & 0xFF) != cop::CALL => {
                                        if let (Some(tv), Some(a0)) = (this_v, args_v[0]) {
                                            if self.rep(callee_v) == Rep::Tagged && self.rep(tv) == Rep::Tagged {
                                                let try_user = self.ops.new_dynamic_label();
                                                let rt = self.gpr(tv, RDX);
                                                dynasm!(self.ops
                                                    ; mov rax, Rq(rt)
                                                    ; shr rax, 48
                                                    ; cmp eax, 0x7FFD
                                                    ; jne => try_user
                                                );
                                                // Zero-FFI inline `<stub:arr_search>` fast path for dense
                                                // `Array.prototype.includes` / `indexOf` before `jit_d3_captured_pure`.
                                                let arr_search_mode: Option<bool> = if op == cop::INDEX_OF {
                                                    Some(false)
                                                } else if (op & 0xFF) == cop::LANE {
                                                    match ((op >> 24) & 0xFF) as u8 {
                                                        3 => Some(false),
                                                        4 => Some(true),
                                                        _ => None,
                                                    }
                                                } else {
                                                    None
                                                };
                                                let arr_bits = arr_search_mode.and_then(|is_inc| {
                                                    self.f.heap.as_ref().map(|h| {
                                                        (
                                                            is_inc,
                                                            if is_inc {
                                                                h.arr_includes_intrinsic_bits
                                                            } else {
                                                                h.arr_index_of_intrinsic_bits
                                                            },
                                                        )
                                                    })
                                                }).filter(|&(_, b)| b != 0 && self.rep(a0) != Rep::F64);
                                                if let Some((is_inc, want_bits)) = arr_bits {
                                                    let try_rust = self.ops.new_dynamic_label();
                                                    let rc = self.gpr(callee_v, R10);
                                                    dynasm!(self.ops
                                                        ; mov r11, QWORD want_bits as i64
                                                        ; cmp Rq(rc), r11
                                                        ; jne => try_rust
                                                    );
                                                    self.save_vol();
                                                    self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                    self.emit_d3_load_arg_non_f64(Some(a0), 8);
                                                    dynasm!(self.ops
                                                        ; mov ecx, is_inc as i32
                                                        ; mov rax, QWORD self.shared.arr_search as i64
                                                        ; call rax
                                                    );
                                                    self.restore_vol();
                                                    dynasm!(self.ops
                                                        ; .bytes crate::codegen::CMP_DEOPT
                                                        ; jne => call_done
                                                        ; => try_rust
                                                    );
                                                }
                                                // Zero-FFI `<stub:coll_lookup>` fast path for captured
                                                // `Map.get` / `Map.has` / `Set.has` before `jit_d3_captured_pure`.
                                                let coll_pairs: [Option<(u64, i32)>; 2] = if argc == 1
                                                    && super::opt_captured_coll_stub_enabled()
                                                    && self.shared.coll_lookup != 0
                                                    && self.rep(a0) != Rep::F64
                                                {
                                                    if let Some(h) = self.f.heap.as_ref() {
                                                        match op {
                                                            cop::GET => [
                                                                (h.coll_boot_bits[0] != 0)
                                                                    .then_some((h.coll_boot_bits[0], 0)),
                                                                (crate::vm::weakmap_get_memo_enabled()
                                                                    && h.coll_boot_bits[7] != 0)
                                                                    .then_some((h.coll_boot_bits[7], 3)),
                                                            ],
                                                            cop::HAS => [
                                                                (h.coll_boot_bits[2] != 0)
                                                                    .then_some((h.coll_boot_bits[2], 2)),
                                                                (h.coll_boot_bits[1] != 0)
                                                                    .then_some((h.coll_boot_bits[1], 1)),
                                                            ],
                                                            _ => [None, None],
                                                        }
                                                    } else {
                                                        [None, None]
                                                    }
                                                } else {
                                                    [None, None]
                                                };
                                                if coll_pairs[0].is_some() || coll_pairs[1].is_some() {
                                                    let try_rust_coll = self.ops.new_dynamic_label();
                                                    let do_coll_stub = self.ops.new_dynamic_label();
                                                    let rc = self.gpr(callee_v, R10);
                                                    for &(bits, coll_op) in coll_pairs.iter().flatten() {
                                                        let next = self.ops.new_dynamic_label();
                                                        dynasm!(self.ops
                                                            ; mov r11, QWORD bits as i64
                                                            ; cmp Rq(rc), r11
                                                            ; jne => next
                                                            ; mov ecx, coll_op
                                                            ; jmp => do_coll_stub
                                                            ; => next
                                                        );
                                                    }
                                                    dynasm!(self.ops
                                                        ; jmp => try_rust_coll
                                                        ; => do_coll_stub
                                                    );
                                                    self.save_vol();
                                                    self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                    self.emit_d3_load_arg_non_f64(Some(a0), 8);
                                                    dynasm!(self.ops
                                                        ; mov r9d, ecx
                                                        ; mov rax, QWORD self.shared.coll_lookup as i64
                                                        ; call rax
                                                    );
                                                    self.restore_vol();
                                                    dynasm!(self.ops
                                                        ; .bytes crate::codegen::CMP_DEOPT
                                                        ; jne => call_done
                                                        ; => try_rust_coll
                                                    );
                                                }
                                                self.save_vol();
                                                self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                                dynasm!(self.ops ; mov [rsp + 0], rdx);
                                                if self.rep(a0) == Rep::F64 {
                                                    let xa = self.xmm(a0, X1);
                                                    self.box_f64(xa, RDX);
                                                } else {
                                                    self.emit_d3_load_arg_non_f64(Some(a0), RDX);
                                                }
                                                dynasm!(self.ops ; mov [rsp + 8], rdx);
                                                self.emit_d3_load_arg_non_f64(Some(callee_v), RDX);
                                                dynasm!(self.ops
                                                    ; mov r9, rdx
                                                    ; mov rdx, [rsp + 0]
                                                    ; mov r8, [rsp + 8]
                                                    ; mov DWORD [rsp + 32], op as i32
                                                    ; mov rcx, rdi
                                                    ; mov rax, QWORD crate::vm::jit_d3_captured_pure as *const () as i64
                                                    ; call rax
                                                );
                                                self.restore_vol();
                                                dynasm!(self.ops
                                                    ; .bytes crate::codegen::CMP_DEOPT
                                                    ; jne => call_done
                                                    ; => try_user
                                                );
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(tv) = this_v {
                                if self.rep(callee_v) == Rep::Tagged && self.rep(tv) == Rep::Tagged {
                                    let do_direct = self.ops.new_dynamic_label();
                                    let rc = self.gpr(callee_v, RAX);
                                    dynasm!(self.ops
                                        ; mov rax, Rq(rc)
                                        ; cmp rax, [rdi + crate::vm::host_api::JIT_FN_CALL_NATIVE_BITS_OFFSET as i32]
                                        ; jne => do_direct
                                    );
                                    let rt = self.gpr(tv, RAX);
                                    if rt != RAX {
                                        dynasm!(self.ops ; mov rax, Rq(rt));
                                    }
                                    self.emit_d3_invoke_callee_rax(
                                        args_v[0],
                                        [args_v[1], args_v[2], None],
                                        argc.saturating_sub(1),
                                        false,
                                        d3_deopt,
                                    );
                                    dynasm!(self.ops
                                        ; jmp => call_done
                                        ; => do_direct
                                    );
                                }
                            }
                            self.emit_d3_direct_call_ext(
                                callee_v,
                                this_v,
                                args_v,
                                argc,
                                false,
                                d3_deopt,
                                None,
                                d3_cached,
                            );
                            dynasm!(self.ops ; => call_done);
                            if i.rep != Rep::Void {
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), rax);
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                        CallLane::Method {
                            obj_v,
                            args_v,
                            intr,
                            mega_ok,
                            class_proven,
                            ..
                        } => {
                            if let Some(MethodIntr::FnCall(n)) = intr {
                                if self.rep(obj_v) != Rep::Tagged {
                                    dynasm!(self.ops ; jmp => d3_deopt);
                                    return;
                                }
                                use crate::vm::host_api::{
                                    JIT_FN_CALL_NATIVE_BITS_OFFSET, JIT_FN_PROPS_HAS_CALL_OFFSET,
                                    JIT_FN_PROTO_CALL_SLOT_OFFSET, JIT_FN_PROTO_IDX_OFFSET,
                                    JIT_FN_PROTO_SHAPE_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                                    JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
                                };
                                let ro = self.gpr(obj_v, RAX);
                                if ro != RAX {
                                    dynasm!(self.ops ; mov rax, Rq(ro));
                                }
                                let proto_ok = self.ops.new_dynamic_label();
                                // Prove Function.prototype.call is pristine using only rdx/rcx/r10/r11
                                // so args_v live in r8/r9 stay intact for emit_d3_invoke_callee_rax.
                                dynasm!(self.ops
                                    ; cmp BYTE [rdi + JIT_FN_PROPS_HAS_CALL_OFFSET as i32], 0
                                    ; jne => d3_deopt
                                    ; mov r10, rax
                                    ; shr r10, 48
                                    ; cmp r10d, 0x7FFD
                                    ; jne => d3_deopt
                                    ; mov r10d, eax
                                    ; cmp r10, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                                    ; jae => proto_ok
                                    ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                                    ; cmp QWORD [r11 + r10 * 8], 0
                                    ; jne => d3_deopt
                                    ; => proto_ok
                                    ; mov r10d, DWORD [rdi + JIT_FN_PROTO_IDX_OFFSET as i32]
                                    ; mov rdx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                    ; lea rdx, [rdx + r10 * 8]
                                    ; mov r11d, DWORD [rdx + r10 * 8]
                                    ; test r11d, r11d
                                    ; jz => d3_deopt
                                    ; cmp r11d, DWORD [rdi + JIT_FN_PROTO_SHAPE_OFFSET as i32]
                                    ; jne => d3_deopt
                                    ; mov rdx, [BYTE rdx + r10 * 8 + HOT_VALS_DISP]
                                    ; mov r10d, DWORD [rdi + JIT_FN_PROTO_CALL_SLOT_OFFSET as i32]
                                    ; mov r11, [rdx + r10 * 8]
                                    ; cmp r11, [rdi + JIT_FN_CALL_NATIVE_BITS_OFFSET as i32]
                                    ; jne => d3_deopt
                                );
                                self.emit_d3_invoke_callee_rax(
                                    args_v[0],
                                    [args_v[1], args_v[2], args_v[3]],
                                    n.saturating_sub(1),
                                    false,
                                    d3_deopt,
                                );
                                if i.rep != Rep::Void {
                                    let (d, st) = self.dst_gpr(v);
                                    dynasm!(self.ops ; mov Rq(d), rax);
                                    self.done_gpr(d, st);
                                }
                                return;
                            }
                            if let Some(m @ (MethodIntr::Push | MethodIntr::Pop)) = intr {
                                let heap = f.heap.expect("Tier O bodies have their helpers");
                                let is_push = matches!(m, MethodIntr::Push);
                                let a0_opt = if is_push && argc == 1 { args_v[0] } else { None };
                                let (want_bits, slot_ptr) = if heap.arr_proto_ver != u32::MAX {
                                    let want = if is_push {
                                        heap.push_intrinsic_bits
                                    } else {
                                        heap.pop_intrinsic_bits
                                    };
                                    let slot = super::super::emit_misc::arr_proto_fast_index(
                                        if is_push { "push" } else { "pop" },
                                    )
                                    .map(|k| heap.arr_proto_slot_ptrs[k])
                                    .unwrap_or(0);
                                    (want, slot)
                                } else {
                                    (0, 0)
                                };
                                if self.rep(obj_v) != Rep::Tagged
                                    || want_bits == 0
                                    || slot_ptr == 0
                                    || (is_push && a0_opt.is_none())
                                {
                                    dynasm!(self.ops ; jmp => d3_deopt);
                                } else {
                                    use crate::vm::host_api::{
                                        JIT_ARR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                                    };
                                    let d3_transient = self.d3_deopt_transient.unwrap_or(d3_deopt);
                                    dynasm!(self.ops
                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                        ; cmp DWORD [r10 + rax * 4], heap.arr_proto_ver as i32
                                        ; jne => d3_deopt
                                        ; mov r10, QWORD slot_ptr as i64
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp [r10], r11
                                        ; jne => d3_deopt
                                    );
                                    self.save_vol();
                                    if let Some(a0) = a0_opt.filter(|&u| self.rep(u) == Rep::F64) {
                                        self.emit_d3_load_arg_non_f64(Some(obj_v), RDX);
                                        dynasm!(self.ops ; mov [rsp + 0], rdx);
                                        let xa = self.xmm(a0, X1);
                                        self.box_f64(xa, 8);
                                        dynasm!(self.ops ; mov rdx, [rsp + 0]);
                                    } else {
                                        self.emit_d3_load_arg_non_f64(Some(obj_v), RDX);
                                        if is_push {
                                            self.emit_d3_load_arg_non_f64(a0_opt, 8);
                                        }
                                    }
                                    let stub = if is_push {
                                        self.shared.arr_push
                                    } else {
                                        self.shared.arr_pop
                                    };
                                    dynasm!(self.ops
                                        ; mov rax, QWORD stub as i64
                                        ; call rax
                                    );
                                    self.restore_vol();
                                    dynasm!(self.ops
                                        ; .bytes crate::codegen::CMP_DEOPT
                                        ; je => d3_transient
                                    );
                                    if i.rep != Rep::Void {
                                        let (d, st) = self.dst_gpr(v);
                                        dynasm!(self.ops ; mov Rq(d), rax);
                                        self.done_gpr(d, st);
                                    }
                                }
                                return;
                            }
                            let method_done = self.ops.new_dynamic_label();
                            if let Some(MethodIntr::Substring(mode)) = intr {
                                let ok_sub = matches!(argc, 1 | 2)
                                    && args_v[0].is_some()
                                    && (argc == 1 || args_v[1].is_some())
                                    && self.rep(obj_v) == Rep::Tagged
                                    && super::opt_d3_substring_enabled();
                                if ok_sub {
                                    let hot_off =
                                        crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                                    let not_str = self.ops.new_dynamic_label();
                                    let fid_ok = self.ops.new_dynamic_label();
                                    let sub_after = self.ops.new_dynamic_label();
                                    let helper = if (mode & 1) != 0 {
                                        crate::vm::jit_d3_str_slice as *const () as i64
                                    } else {
                                        crate::vm::jit_d3_str_substring as *const () as i64
                                    };
                                    self.save_vol();
                                    self.emit_d3_marshal_args(
                                        Some(obj_v),
                                        [args_v[0], args_v[1], None],
                                        argc,
                                    );
                                    dynasm!(self.ops
                                        ; mov r10, rdx
                                        ; shr r10, 48
                                        ; cmp r10d, 0x7FFD
                                        ; jne => not_str
                                        ; mov ecx, edx
                                        ; mov r11, [rdi + hot_off]
                                        ; lea r11, [r11 + rcx * 8]
                                        ; cmp DWORD [r11 + rcx * 8], 0
                                        ; jne => not_str
                                        ; cmp QWORD [BYTE r11 + rcx * 8 + HOT_VALS_DISP], 0
                                        ; jne => not_str
                                        ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
                                        ; cmp r10d, crate::heap::FID_MIRROR_STR as i32
                                        ; je => fid_ok
                                        ; cmp r10d, crate::heap::FID_MIRROR_NONE as i32
                                        ; jne => not_str
                                        ; => fid_ok
                                        ; mov rcx, rdi
                                        ; mov rax, QWORD helper
                                        ; call rax
                                        ; jmp => sub_after
                                        ; => not_str
                                        ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
                                        ; => sub_after
                                    );
                                    self.restore_vol();
                                    dynasm!(self.ops
                                        ; .bytes crate::codegen::CMP_DEOPT
                                        ; jne => method_done
                                    );
                                }
                            }
                            if let Some(
                                m @ (MethodIntr::Get
                                | MethodIntr::Has
                                | MethodIntr::IndexOf
                                | MethodIntr::StrUnit(_)
                                | MethodIntr::StrArrBuiltin(_)
                                | MethodIntr::RegExpTest),
                            ) = intr
                            {
                                let a0_opt = if argc >= 1 { args_v[0] } else { None };
                                let ok_argc = a0_opt.is_some()
                                    || (argc == 0 && matches!(m, MethodIntr::StrArrBuiltin(_)));
                                if ok_argc {
                                    if self.rep(obj_v) == Rep::Tagged {
                                        let heap = f.heap.expect("Tier O bodies have their helpers");
                                        let try_user = self.ops.new_dynamic_label();
                                        let ro = self.gpr(obj_v, RDX);
                                        let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                                        dynasm!(self.ops
                                            ; mov rax, Rq(ro)
                                            ; mov r10, rax
                                            ; shr r10, 48
                                            ; cmp r10d, 0x7FFD
                                            ; jne => try_user
                                            ; mov ecx, eax
                                            ; mov r11, [rdi + hot_off]
                                            ; lea r11, [r11 + rcx * 8]
                                            ; cmp DWORD [r11 + rcx * 8], 0
                                            ; jne => try_user
                                            ; cmp QWORD [BYTE r11 + rcx * 8 + HOT_VALS_DISP], 0
                                            ; jne => try_user
                                            ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
                                        );
                                        let fid_ok = self.ops.new_dynamic_label();
                                        match m {
                                            MethodIntr::IndexOf | MethodIntr::StrUnit(_) | MethodIntr::StrArrBuiltin(_) => {
                                                dynasm!(self.ops
                                                    ; cmp r10d, crate::heap::FID_MIRROR_STR as i32
                                                    ; je => fid_ok
                                                    ; cmp r10d, crate::heap::FID_MIRROR_NONE as i32
                                                    ; jne => try_user
                                                    ; => fid_ok
                                                );
                                            }
                                            MethodIntr::RegExpTest => {
                                                dynasm!(self.ops
                                                    ; cmp r10d, crate::heap::FID_MIRROR_REGEXP as i32
                                                    ; je => fid_ok
                                                    ; cmp r10d, crate::heap::FID_MIRROR_NONE as i32
                                                    ; jne => try_user
                                                    ; => fid_ok
                                                );
                                            }
                                            _ => {
                                                dynasm!(self.ops
                                                    ; cmp r10d, crate::heap::FID_MIRROR_NONE as i32
                                                    ; je => fid_ok
                                                    ; sub r10d, crate::heap::FID_MIRROR_WEAKSET as i32
                                                    ; cmp r10d, (crate::heap::FID_MIRROR_MAP - crate::heap::FID_MIRROR_WEAKSET) as i32
                                                    ; ja => try_user
                                                    ; => fid_ok
                                                );
                                            }
                                        }
                                        // Save all volatile allocator registers so live values survive decline into user-method lookup.
                                        self.save_vol();
                                        if let Some(a0) = a0_opt.filter(|&u| self.rep(u) == Rep::F64) {
                                            dynasm!(self.ops ; mov [rsp + 0], rax);
                                            let xa = self.xmm(a0, X1);
                                            self.box_f64(xa, 8);
                                            dynasm!(self.ops ; mov rdx, [rsp + 0]);
                                        } else {
                                            dynasm!(self.ops ; mov rdx, rax);
                                            self.emit_d3_load_arg_non_f64(a0_opt, 8);
                                        }
                                        let a0_not_f64 = a0_opt.is_none_or(|u| self.rep(u) != Rep::F64);
                                        match m {
                                            MethodIntr::IndexOf => {
                                                let slot_ptr = if heap.arr_proto_ver != u32::MAX
                                                    && a0_not_f64
                                                    && heap.arr_index_of_intrinsic_bits != 0
                                                {
                                                    super::super::emit_misc::arr_proto_fast_index("indexOf")
                                                        .map(|k| heap.arr_proto_slot_ptrs[k])
                                                        .unwrap_or(0)
                                                } else {
                                                    0
                                                };
                                                if slot_ptr != 0 {
                                                    use crate::vm::host_api::{
                                                        JIT_ARR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                                                    };
                                                    let do_str = self.ops.new_dynamic_label();
                                                    let restore_str = self.ops.new_dynamic_label();
                                                    let idx_done = self.ops.new_dynamic_label();
                                                    dynasm!(self.ops
                                                        ; cmp r10d, crate::heap::FID_MIRROR_STR as i32
                                                        ; je => do_str
                                                        ; mov [rsp + 0], rdx
                                                        ; mov [rsp + 8], r8
                                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                                        ; cmp DWORD [r10 + rax * 4], heap.arr_proto_ver as i32
                                                        ; jne => restore_str
                                                        ; mov r10, QWORD slot_ptr as i64
                                                        ; mov r11, QWORD heap.arr_index_of_intrinsic_bits as i64
                                                        ; cmp [r10], r11
                                                        ; jne => restore_str
                                                        ; xor ecx, ecx
                                                        ; mov rax, QWORD self.shared.arr_search as i64
                                                        ; call rax
                                                        ; .bytes crate::codegen::CMP_DEOPT
                                                        ; jne => idx_done
                                                        ; => restore_str
                                                        ; mov rdx, [rsp + 0]
                                                        ; mov r8, [rsp + 8]
                                                        ; => do_str
                                                        ; mov rcx, rdi
                                                        ; mov rax, QWORD heap.str_index_of as i64
                                                        ; call rax
                                                        ; => idx_done
                                                    );
                                                } else {
                                                    dynasm!(self.ops
                                                        ; mov rcx, rdi
                                                        ; mov rax, QWORD heap.str_index_of as i64
                                                        ; call rax
                                                    );
                                                }
                                            }
                                            MethodIntr::StrUnit(h) => {
                                                dynasm!(self.ops
                                                    ; mov rcx, rdi
                                                    ; mov rax, QWORD h as i64
                                                    ; call rax
                                                );
                                            }
                                            MethodIntr::StrArrBuiltin(packed_m) => {
                                                let arr_memo = ((packed_m >> 16) & 0xff) as u8;
                                                if matches!(arr_memo, 3 | 4)
                                                    && heap.arr_proto_ver != u32::MAX
                                                    && a0_not_f64
                                                {
                                                    let is_inc = arr_memo == 4;
                                                    let want_bits = if is_inc {
                                                        heap.arr_includes_intrinsic_bits
                                                    } else {
                                                        heap.arr_index_of_intrinsic_bits
                                                    };
                                                    let slot_ptr = super::super::emit_misc::arr_proto_fast_index(
                                                        if is_inc { "includes" } else { "indexOf" },
                                                    )
                                                    .map(|k| heap.arr_proto_slot_ptrs[k])
                                                    .unwrap_or(0);
                                                    if want_bits != 0 && slot_ptr != 0 {
                                                        use crate::vm::host_api::{
                                                            JIT_ARR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                                                        };
                                                        let fallback_rust = self.ops.new_dynamic_label();
                                                        let call_builtin = self.ops.new_dynamic_label();
                                                        let arr_done = self.ops.new_dynamic_label();
                                                        // r10d still holds the receiver FID after boxing
                                                        // a non-F64 argument. A flat string can skip the
                                                        // Array.prototype guards and array search stub.
                                                        dynasm!(self.ops
                                                            ; cmp r10d, crate::heap::FID_MIRROR_STR as i32
                                                            ; je => call_builtin
                                                            ; mov [rsp + 0], rdx
                                                            ; mov [rsp + 8], r8
                                                            ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                                            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                                            ; cmp DWORD [r10 + rax * 4], heap.arr_proto_ver as i32
                                                            ; jne => fallback_rust
                                                            ; mov r10, QWORD slot_ptr as i64
                                                            ; mov r11, QWORD want_bits as i64
                                                            ; cmp [r10], r11
                                                            ; jne => fallback_rust
                                                            ; mov ecx, is_inc as i32
                                                            ; mov rax, QWORD self.shared.arr_search as i64
                                                            ; call rax
                                                            ; .bytes crate::codegen::CMP_DEOPT
                                                            ; jne => arr_done
                                                            ; => fallback_rust
                                                            ; mov rdx, [rsp + 0]
                                                            ; mov r8, [rsp + 8]
                                                            ; => call_builtin
                                                            ; mov rcx, rdi
                                                            ; mov r9d, packed_m as i32
                                                            ; mov rax, QWORD crate::vm::jit_d3_str_arr_search as *const () as i64
                                                            ; call rax
                                                            ; => arr_done
                                                        );
                                                    } else {
                                                        dynasm!(self.ops
                                                            ; mov rcx, rdi
                                                            ; mov r9d, packed_m as i32
                                                            ; mov rax, QWORD crate::vm::jit_d3_str_arr_search as *const () as i64
                                                            ; call rax
                                                        );
                                                    }
                                                } else {
                                                    dynasm!(self.ops
                                                        ; mov rcx, rdi
                                                        ; mov r9d, packed_m as i32
                                                        ; mov rax, QWORD crate::vm::jit_d3_str_arr_search as *const () as i64
                                                        ; call rax
                                                    );
                                                }
                                            }
                                            MethodIntr::RegExpTest => {
                                                dynasm!(self.ops
                                                    ; mov rcx, rdi
                                                    ; mov rax, QWORD crate::vm::jit_d3_regexp_test_method as *const () as i64
                                                    ; call rax
                                                );
                                            }
                                            _ => {
                                                let is_get = matches!(m, MethodIntr::Get);
                                                let op: i32 = if is_get { 0 } else { 3 };
                                                // A pristine Map or Set is proved here and looked
                                                // up with no proof in Rust; anything else asks
                                                // the helper that proves.
                                                let general = self.ops.new_dynamic_label();
                                                let answered = self.ops.new_dynamic_label();
                                                if super::super::inline::emit_coll_lookup_proved(
                                                    &mut self.ops,
                                                    &heap,
                                                    is_get,
                                                    general,
                                                    Some(self.shared.coll_lookup),
                                                ) {
                                                    dynasm!(self.ops ; jmp => answered);
                                                }
                                                dynasm!(self.ops
                                                    ; => general
                                                    ; mov rcx, rdi
                                                    ; mov r9d, op
                                                    ; mov rax, QWORD heap.coll_lookup as i64
                                                    ; call rax
                                                    ; => answered
                                                );
                                            }
                                        }
                                        self.restore_vol();
                                        dynasm!(self.ops
                                            ; .bytes crate::codegen::CMP_DEOPT
                                            ; jne => method_done
                                            ; => try_user
                                        );
                                    }
                                }
                            }
                            let method_miss = if self.d3_in_switch_arm && super::opt_d3_mut_tail_enabled() {
                                self.d3_deopt_transient.unwrap_or(d3_deopt)
                            } else {
                                d3_deopt
                            };
                            let resolve = self.emit_d3_method_resolve(
                                ip,
                                packed,
                                obj_v,
                                mega_ok,
                                class_proven,
                                method_miss,
                                None,
                            );
                            self.emit_d3_invoke_resolved(
                                resolve,
                                Some(obj_v),
                                [args_v[0], args_v[1], args_v[2]],
                                argc,
                                false,
                                method_miss,
                            );
                            dynasm!(self.ops ; => method_done);
                            if i.rep != Rep::Void {
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), rax);
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                        CallLane::None | CallLane::SetProp { .. } | CallLane::Computed { .. } => unreachable!("non-D3 CallLane in d3_mode"),
                    }
                }
                let s = i.fs.expect("a call-out has a frame state");
                #[cfg(not(feature = "safe-sandbox"))]
                if self.f.split_sites.contains(&ip) && (argc == 1 || argc == 2) {
                    let lit_packed = self.f.rx_lit_arg0.get(&v).copied();
                    let split_info: Option<(V, Option<V>, u16, V, Option<V>)> = match lane {
                        CallLane::Plain {
                            callee_v,
                            this_v: Some(tv),
                            arg_base,
                            args_v: [Some(a0), a1_opt, None],
                            ..
                        } if self.rep(callee_v) == Rep::Tagged
                            && self.rep(tv) == Rep::Tagged
                            && (lit_packed.is_some() || self.rep(a0) == Rep::Tagged)
                            && a1_opt
                                .is_none_or(|a1| matches!(self.rep(a1), Rep::Tagged | Rep::I32)) =>
                        {
                            Some((tv, Some(callee_v), arg_base, a0, a1_opt))
                        }
                        CallLane::Method {
                            obj_v,
                            arg_base,
                            args_v: [Some(a0), a1_opt, None, None],
                            intr: None,
                            ..
                        } if lit_packed.is_none()
                            && self.f.states[s as usize].ip == ip
                            && self.f.states[s as usize].why == ip
                            && self.rep(obj_v) == Rep::Tagged
                            && self.rep(a0) == Rep::Tagged
                            && a1_opt
                                .is_none_or(|a1| matches!(self.rep(a1), Rep::Tagged | Rep::I32)) =>
                        {
                            Some((obj_v, None, arg_base, a0, a1_opt))
                        }
                        _ => None,
                    };
                    debug_assert!(
                        lit_packed.is_none() || split_info.is_some(),
                        "rx_lit_arg0 on split site must satisfy split_info guards"
                    );
                    if let Some((tv, callee_opt, arg_base, a0, a1_opt)) = split_info {
                        let done = self.ops.new_dynamic_label();
                        let slow_flush = self.ops.new_dynamic_label();
                        let exit = self.add_raw_bail(ip);
                        let rt = self.gpr(tv, RDX);
                        dynasm!(self.ops ; mov [rsp + 0], Rq(rt));
                        if lit_packed.is_none() {
                            let ra0 = self.gpr(a0, RDX);
                            dynasm!(self.ops ; mov [rsp + 8], Rq(ra0));
                        }
                        match a1_opt {
                            None => {
                                dynasm!(self.ops
                                    ; mov r10, QWORD Value::UNDEFINED.bits() as i64
                                    ; mov [rsp + 16], r10
                                );
                            }
                            Some(a1) if self.rep(a1) == Rep::Tagged => {
                                let ra1 = self.gpr(a1, RDX);
                                dynasm!(self.ops ; mov [rsp + 16], Rq(ra1));
                            }
                            Some(a1) => {
                                let ra1 = self.gpr(a1, RAX);
                                dynasm!(self.ops
                                    ; mov eax, Rd(ra1)
                                    ; mov r10, QWORD Value::int(0).bits() as i64
                                    ; or rax, r10
                                    ; mov [rsp + 16], rax
                                );
                            }
                        }
                        match callee_opt {
                            Some(cv) => {
                                let rc = self.gpr(cv, RDX);
                                dynasm!(self.ops ; mov [rsp + 32], Rq(rc));
                            }
                            None => {
                                dynasm!(self.ops ; mov QWORD [rsp + 32], 0);
                            }
                        }
                        let split_helper: i64 = if let Some(lp) = lit_packed {
                            dynasm!(self.ops ; mov r8, QWORD lp as i64);
                            crate::vm::jit_str_split_lit_reg as *const () as i64
                        } else {
                            dynasm!(self.ops ; mov r8, [rsp + 8]);
                            crate::vm::jit_str_split_direct_reg as *const () as i64
                        };
                        dynasm!(self.ops
                            ; mov r9, [rsp + 16]
                            ; mov rdx, [rsp + 0]
                            ; mov rcx, rdi
                            ; mov rax, QWORD split_helper
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => slow_flush
                            ; .bytes crate::codegen::CMP_THREW
                            ; jne => done
                            ; => slow_flush
                            ; mov [rsp + 40], rax
                        );
                        self.write_state_cond(s);
                        dynasm!(self.ops
                            ; mov rax, [rsp + 40]
                            ; .bytes crate::codegen::CMP_THREW
                            ; je => exit
                        );
                        if let Some(lp) = lit_packed {
                            dynasm!(self.ops
                                ; mov rcx, rdi
                                ; mov rdx, QWORD lp as i64
                                ; mov rax, QWORD crate::vm::jit_materialize_regexp_lit as *const () as i64
                                ; call rax
                                ; .bytes crate::codegen::CMP_THREW
                                ; je => exit
                                ; mov [rbx + 8 * arg_base as i32], rax
                            );
                            self.invalidate_window_reg(arg_base);
                        }
                        self.call_written(helper, ip, packed, argc);
                        dynasm!(self.ops ; => done);
                        if i.rep != Rep::Void {
                            let (d, st) = self.dst_gpr(v);
                            dynasm!(self.ops ; mov Rq(d), rax);
                            self.done_gpr(d, st);
                        }
                        return;
                    }
                }
                if super::opt_d3_enabled() && argc <= 3 {
                    match lane {
                        CallLane::Plain {
                            callee_v,
                            this_v,
                            args_v,
                            dst,
                            d3_probe: true,
                            d3_cached,
                            ..
                        } if !self.f.captured.contains_key(&ip) => {
                            let miss = self.ops.new_dynamic_label();
                            let miss_d3_deopt = self.ops.new_dynamic_label();
                            let join = self.ops.new_dynamic_label();
                            self.emit_d3_direct_call_ext(
                                callee_v,
                                this_v,
                                args_v,
                                argc,
                                true,
                                miss,
                                Some(miss_d3_deopt),
                                d3_cached,
                            );
                            dynasm!(self.ops ; => join);
                            self.deferred_cold.push(ColdTask::CallOutD3Miss {
                                lbl: miss,
                                miss_resolved: None,
                                miss_d3_deopt: Some(miss_d3_deopt),
                                join,
                                lane,
                                s,
                                ip,
                                packed,
                                helper,
                                argc,
                            });
                            self.invalidate_window_state(s);
                            self.invalidate_window_reg(dst);
                            if i.rep != Rep::Void {
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), rax);
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                        CallLane::Method {
                            obj_v,
                            args_v,
                            dst,
                            intr: None,
                            mega_ok,
                            d3_probe: true,
                            class_proven,
                            ..
                        } => {
                            let miss_unresolved = self.ops.new_dynamic_label();
                            let miss_resolved = self.ops.new_dynamic_label();
                            let miss_d3_deopt = self.ops.new_dynamic_label();
                            let join = self.ops.new_dynamic_label();
                            let c3 = self.c3;
                            let resolve = self.emit_d3_method_resolve(
                                ip,
                                packed,
                                obj_v,
                                mega_ok,
                                class_proven,
                                miss_unresolved,
                                Some(c3 + 48),
                            );
                            self.emit_d3_invoke_resolved_ext(
                                resolve,
                                Some(obj_v),
                                [args_v[0], args_v[1], args_v[2]],
                                argc,
                                true,
                                miss_resolved,
                                Some(miss_d3_deopt),
                            );
                            dynasm!(self.ops ; => join);
                            self.deferred_cold.push(ColdTask::CallOutD3Miss {
                                lbl: miss_unresolved,
                                miss_resolved: Some(miss_resolved),
                                miss_d3_deopt: Some(miss_d3_deopt),
                                join,
                                lane,
                                s,
                                ip,
                                packed,
                                helper,
                                argc,
                            });
                            self.invalidate_window_state(s);
                            self.invalidate_window_reg(dst);
                            if i.rep != Rep::Void {
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), rax);
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                if let CallLane::SetProp {
                    obj,
                    obj_v,
                    val,
                    val_v,
                    name,
                    is_last_index,
                } = lane
                {
                    let done_li = (is_last_index && self.rep(obj_v) == Rep::Tagged)
                        .then(|| self.ops.new_dynamic_label());
                    if let Some(done_li) = done_li {
                        use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
                        let not_re = self.ops.new_dynamic_label();
                        let re_slow = self.ops.new_dynamic_label();
                        let ro = self.gpr(obj_v, RDX);
                        dynasm!(self.ops
                            ; mov rdx, Rq(ro)
                            ; mov rax, rdx
                            ; shr rax, 48
                            ; cmp eax, 0x7FFD
                            ; jne => not_re
                            ; mov eax, edx
                            ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; lea r10, [r10 + rax * 8]
                            ; cmp DWORD [BYTE r10 + rax * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_REGEXP as i32
                            ; jne => not_re
                            ; mov [rsp + 0], rdx
                        );
                        self.key_to_r8(val_v);
                        dynasm!(self.ops
                            ; mov [rsp + 8], r8
                            ; mov rdx, [rsp + 0]
                            ; mov rcx, rdi
                            ; mov rax, QWORD crate::vm::jit_regexp_set_last_index as *const () as i64
                            ; call rax
                            ; test rax, rax
                            ; jz => done_li
                            ; => re_slow
                            ; mov rax, [rsp + 0]
                            ; mov [rbx + 8 * obj as i32], rax
                            ; mov rax, [rsp + 8]
                            ; mov [rbx + 8 * val as i32], rax
                        );
                        self.write_state_cond(s);
                        self.call_written(helper, ip, packed, argc);
                        dynasm!(self.ops
                            ; jmp => done_li
                            ; => not_re
                        );
                    }
                    if self.f.ic_sites.contains_key(&ip) && self.f.heap.is_some() {
                        self.ensure_window_reg(obj, obj_v);
                        self.ensure_window_reg(val, val_v);
                        let miss = self.ops.new_dynamic_label();
                        let done = self.ops.new_dynamic_label();
                        let (ic_site, ic_direct) = self
                            .set_prop_ic_probe(obj, val, ip, miss)
                            .expect("checked ic_sites and heap");
                        dynasm!(self.ops ; => done);
                        if let Some(done_li) = done_li {
                            dynasm!(self.ops ; => done_li);
                        }
                        self.deferred_cold.push(ColdTask::CallOutSetPropMiss {
                            lbl: miss,
                            done,
                            obj_v,
                            val,
                            name,
                            s,
                            ip,
                            packed,
                            helper,
                            argc,
                            ic_site,
                            ic_direct,
                        });
                        self.invalidate_window_state(s);
                        if done_li.is_some() {
                            self.invalidate_window_reg(obj);
                            self.invalidate_window_reg(val);
                        }
                        return;
                    }
                    if done_li.is_some() {
                        self.write_state_cond(s);
                    } else {
                        self.write_state(s);
                    }
                    self.call_written(helper, ip, packed, argc);
                    if let Some(done_li) = done_li {
                        dynasm!(self.ops ; => done_li);
                    }
                    return;
                }
                if let CallLane::Prop {
                    obj,
                    obj_v,
                    dst,
                    name,
                    is_call,
                    is_apply,
                    is_last_index,
                    is_groups: _,
                    str_char_code_at,
                    str_slot_ptr,
                    arr_slot_ptr,
                    kind_idx,
                    class_proven,
                } = lane
                {
                    if class_proven {
                        if let Some(clane) = self.f.class_read.get(&ip).copied() {
                            if i.rep != Rep::Void {
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), QWORD clane.value as i64);
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                    }
                    if let Some(heap) = self.f.heap {
                        let done = self.ops.new_dynamic_label();
                        let join = self.ops.new_dynamic_label();
                        let miss = self.ops.new_dynamic_label();
                        if is_last_index && self.rep(obj_v) == Rep::Tagged {
                            use crate::vm::host_api::{
                                JIT_HOT_MIRROR_RAW_OFFSET,
                            };
                            let not_re = self.ops.new_dynamic_label();
                            let ro = self.gpr(obj_v, RDX);
                            dynasm!(self.ops
                                ; mov rdx, Rq(ro)
                                ; mov rax, rdx
                                ; shr rax, 48
                                ; cmp eax, 0x7FFD
                                ; jne => not_re
                                ; mov eax, edx
                                ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                ; lea r10, [r10 + rax * 8]
                                ; cmp DWORD [BYTE r10 + rax * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_REGEXP as i32
                                ; jne => not_re
                                ; mov rcx, rdi
                                ; mov rax, QWORD crate::vm::jit_regexp_get_last_index as *const () as i64
                                ; call rax
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; jne => join
                            );
                            self.write_state_cond(s);
                            self.call_written(helper, ip, packed, argc);
                            dynasm!(self.ops
                                ; jmp => join
                                ; => not_re
                            );
                        }
                        self.ensure_window_reg(obj, obj_v);
                        if let Some(clane) = self.f.class_read.get(&ip).copied() {
                            super::super::proto_mem::emit_class_read_get(&mut self.ops, obj, dst, &clane, done);
                        }
                        if str_char_code_at {
                            super::super::emit_misc::emit_inline_str_prop_char_code_at(&mut self.ops, obj, dst, done);
                        } else if str_slot_ptr != 0 && heap.str_proto_ver != u32::MAX {
                            super::super::emit_misc::emit_inline_str_proto_prop(
                                &mut self.ops,
                                obj,
                                dst,
                                heap.str_proto_ver,
                                str_slot_ptr,
                                done,
                            );
                        }
                        if arr_slot_ptr != 0 && heap.arr_proto_ver != u32::MAX {
                            super::super::emit_misc::emit_inline_arr_proto_prop(
                                &mut self.ops,
                                obj,
                                dst,
                                heap.arr_proto_ver,
                                arr_slot_ptr,
                                done,
                            );
                        }
                        if let Some(ki) = kind_idx {
                            super::super::emit_misc::emit_inline_kind_proto_prop(
                                &mut self.ops,
                                obj,
                                dst,
                                ki as usize,
                                &heap.kind_proto_vers,
                                &heap.kind_proto_slot_ptrs,
                                done,
                            );
                        }
                        let ic_miss = self.prop_ic_probe(obj, dst, is_call, is_apply, ip, done, miss);
                        if ic_miss.is_none() {
                            dynasm!(self.ops ; jmp => miss);
                        }
                        dynasm!(self.ops
                            ; => done
                            ; mov rax, [rbx + 8 * dst as i32]
                            ; => join
                        );
                        self.deferred_cold.push(ColdTask::CallOutPropMiss {
                            lbl: miss,
                            join,
                            obj,
                            obj_v,
                            name,
                            s,
                            ip,
                            packed,
                            helper,
                            argc,
                            ic_miss,
                        });
                        self.invalidate_window_state(s);
                        self.invalidate_window_reg(dst);
                        if is_last_index && self.rep(obj_v) == Rep::Tagged {
                            self.invalidate_window_reg(obj);
                        }
                        if i.rep != Rep::Void {
                            let (d, st) = self.dst_gpr(v);
                            dynasm!(self.ops ; mov Rq(d), rax);
                            self.done_gpr(d, st);
                        }
                        return;
                    }
                    self.write_state(s);
                    self.call_written(helper, ip, packed, argc);
                    if i.rep != Rep::Void {
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                    }
                    return;
                }
                // Zero-FFI, pre-`write_state` inline `<stub:arr_search>` fast path for
                // dense `Array.prototype.includes(x)` / `Array.prototype.indexOf(x)`
                // (both fused `CallMethod` and split `GetProp` + `CallWithThis`).
                let mut arr_search_hit: Option<DynamicLabel> = None;
                if argc == 1 {
                    if let Some(heap) = self.f.heap.as_ref() {
                        use super::super::inline::CapturedLane;
                        use crate::vm::captured_op as cop;
                        enum ArrSearchFast {
                            Captured {
                                callee_v: V,
                                recv_v: V,
                                arg0_v: V,
                                is_inc: bool,
                                want_bits: u64,
                            },
                            Method {
                                recv_v: V,
                                arg0_v: V,
                                is_inc: bool,
                                want_bits: u64,
                                slot_ptr: u64,
                                arr_proto_ver: u32,
                            },
                        }
                        let fast = match lane {
                            CallLane::Plain {
                                callee_v,
                                this_v: Some(tv),
                                args_v: [Some(a0), ..],
                                ..
                            } if self.rep(callee_v) == Rep::Tagged
                                && self.rep(tv) == Rep::Tagged
                                && self.rep(a0) != Rep::F64 =>
                            {
                                match self.f.captured.get(&ip) {
                                    Some(&CapturedLane::Proved { op }) => {
                                        let mode = if op == cop::INDEX_OF {
                                            Some(false)
                                        } else if (op & 0xFF) == cop::LANE {
                                            match ((op >> 24) & 0xFF) as u8 {
                                                3 => Some(false),
                                                4 => Some(true),
                                                _ => None,
                                            }
                                        } else {
                                            None
                                        };
                                        mode.and_then(|is_inc| {
                                            let want_bits = if is_inc {
                                                heap.arr_includes_intrinsic_bits
                                            } else {
                                                heap.arr_index_of_intrinsic_bits
                                            };
                                            (want_bits != 0).then_some(ArrSearchFast::Captured {
                                                callee_v,
                                                recv_v: tv,
                                                arg0_v: a0,
                                                is_inc,
                                                want_bits,
                                            })
                                        })
                                    }
                                    _ => None,
                                }
                            }
                            CallLane::Method {
                                obj_v,
                                args_v: [Some(a0), ..],
                                intr: Some(m),
                                ..
                            } if self.rep(obj_v) == Rep::Tagged
                                && self.rep(a0) != Rep::F64
                                && heap.arr_proto_ver != u32::MAX =>
                            {
                                let mode = match m {
                                    MethodIntr::IndexOf => Some(false),
                                    MethodIntr::StrArrBuiltin(p) => match ((p >> 16) & 0xff) as u8 {
                                        3 => Some(false),
                                        4 => Some(true),
                                        _ => None,
                                    },
                                    _ => None,
                                };
                                mode.and_then(|is_inc| {
                                    let want_bits = if is_inc {
                                        heap.arr_includes_intrinsic_bits
                                    } else {
                                        heap.arr_index_of_intrinsic_bits
                                    };
                                    let slot_ptr = super::super::emit_misc::arr_proto_fast_index(
                                        if is_inc { "includes" } else { "indexOf" },
                                    )
                                    .map(|k| heap.arr_proto_slot_ptrs[k])
                                    .unwrap_or(0);
                                    (want_bits != 0 && slot_ptr != 0).then_some(ArrSearchFast::Method {
                                        recv_v: obj_v,
                                        arg0_v: a0,
                                        is_inc,
                                        want_bits,
                                        slot_ptr,
                                        arr_proto_ver: heap.arr_proto_ver,
                                    })
                                })
                            }
                            _ => None,
                        };
                        if let Some(fast) = fast {
                            let hit = self.ops.new_dynamic_label();
                            let miss = self.ops.new_dynamic_label();
                            let (recv_v, arg0_v, is_inc) = match fast {
                                ArrSearchFast::Captured {
                                    callee_v,
                                    recv_v,
                                    arg0_v,
                                    is_inc,
                                    want_bits,
                                } => {
                                    let rc = self.gpr(callee_v, R10);
                                    dynasm!(self.ops
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp Rq(rc), r11
                                        ; jne => miss
                                    );
                                    (recv_v, arg0_v, is_inc)
                                }
                                ArrSearchFast::Method {
                                    recv_v,
                                    arg0_v,
                                    is_inc,
                                    want_bits,
                                    slot_ptr,
                                    arr_proto_ver,
                                } => {
                                    use crate::vm::host_api::{
                                        JIT_ARR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                                    };
                                    // Direct method lookup only. Captured callees may
                                    // deliberately borrow the Array intrinsic on a string.
                                    if is_inc {
                                        if let Some(c) = self
                                            .imm_boxed_bits(arg0_v)
                                            .map(Value::from_bits)
                                            .filter(|v| v.is_heap() && v.heap_index() < crate::heap::INTERN_EMPTY)
                                        {
                                            // ASCII singletons are pinned at their byte index.
                                            self.save_vol();
                                            self.emit_d3_load_arg_non_f64(Some(recv_v), RDX);
                                            dynasm!(self.ops
                                                ; mov rcx, rdi
                                                ; mov r8d, c.heap_index() as i32
                                                ; mov rax, QWORD crate::vm::jit_str_includes_byte as *const () as i64
                                                ; call rax
                                            );
                                            self.restore_vol();
                                            dynasm!(self.ops
                                                ; .bytes crate::codegen::CMP_DEOPT
                                                ; jne => hit
                                            );
                                        }
                                    }
                                    dynasm!(self.ops
                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                        ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                                        ; jne => miss
                                        ; mov r10, QWORD slot_ptr as i64
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp [r10], r11
                                        ; jne => miss
                                    );
                                    (recv_v, arg0_v, is_inc)
                                }
                            };
                            self.save_vol();
                            self.emit_d3_load_arg_non_f64(Some(recv_v), RDX);
                            self.emit_d3_load_arg_non_f64(Some(arg0_v), 8);
                            dynasm!(self.ops
                                ; mov ecx, is_inc as i32
                                ; mov rax, QWORD self.shared.arr_search as i64
                                ; call rax
                            );
                            self.restore_vol();
                            dynasm!(self.ops
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; jne => hit
                                ; => miss
                            );
                            arr_search_hit = Some(hit);
                        }
                    }
                }
                // Zero-FFI, pre-`write_state` inline `<stub:arr_push>` / `<stub:arr_pop>`
                // fast paths for plain dense `Array.prototype.push(x)` / `pop()`.
                if arr_search_hit.is_none() && (argc == 1 || argc == 0) {
                    if let Some(heap) = self.f.heap.as_ref() {
                        use super::super::inline::CapturedLane;
                        enum ArrPushPopFast {
                            PushCaptured {
                                callee_v: V,
                                recv_v: V,
                                arg0_v: V,
                                want_bits: u64,
                            },
                            PushMethod {
                                recv_v: V,
                                arg0_v: V,
                                want_bits: u64,
                                slot_ptr: u64,
                                arr_proto_ver: u32,
                            },
                            PopMethod {
                                recv_v: V,
                                want_bits: u64,
                                slot_ptr: u64,
                                arr_proto_ver: u32,
                            },
                            AtMethod {
                                recv_v: V,
                                arg0_v: V,
                                want_bits: u64,
                                slot_ptr: u64,
                                arr_proto_ver: u32,
                            },
                        }
                        let fast = match lane {
                            CallLane::Plain {
                                callee_v,
                                this_v: Some(tv),
                                args_v: [Some(a0), ..],
                                ..
                            } if argc == 1
                                && self.rep(callee_v) == Rep::Tagged
                                && self.rep(tv) == Rep::Tagged
                                && self.rep(a0) != Rep::F64
                                && heap.push_intrinsic_bits != 0 =>
                            {
                                match self.f.captured.get(&ip) {
                                    Some(&CapturedLane::Direct { bits, helper, .. })
                                        if helper == heap.array_push && bits == heap.push_intrinsic_bits =>
                                    {
                                        Some(ArrPushPopFast::PushCaptured {
                                            callee_v,
                                            recv_v: tv,
                                            arg0_v: a0,
                                            want_bits: bits,
                                        })
                                    }
                                    _ if super::opt_prop_push_fast_enabled() => {
                                        let push_slot = super::super::emit_misc::arr_proto_fast_index("push")
                                            .map(|k| heap.arr_proto_slot_ptrs[k])
                                            .unwrap_or(0);
                                        let from_arr_push_prop = push_slot != 0
                                            && matches!(
                                                self.f.insts[callee_v as usize].op,
                                                Op::CallOut {
                                                    lane: CallLane::Prop { arr_slot_ptr, .. },
                                                    ..
                                                } if arr_slot_ptr == push_slot
                                            );
                                        from_arr_push_prop.then_some(ArrPushPopFast::PushCaptured {
                                            callee_v,
                                            recv_v: tv,
                                            arg0_v: a0,
                                            want_bits: heap.push_intrinsic_bits,
                                        })
                                    }
                                    _ => None,
                                }
                            }
                            CallLane::Method {
                                obj_v,
                                args_v: [Some(a0), ..],
                                intr: Some(MethodIntr::Push),
                                ..
                            } if argc == 1
                                && self.rep(obj_v) == Rep::Tagged
                                && self.rep(a0) != Rep::F64
                                && heap.arr_proto_ver != u32::MAX
                                && heap.push_intrinsic_bits != 0 =>
                            {
                                let slot_ptr = super::super::emit_misc::arr_proto_fast_index("push")
                                    .map(|k| heap.arr_proto_slot_ptrs[k])
                                    .unwrap_or(0);
                                (slot_ptr != 0).then_some(ArrPushPopFast::PushMethod {
                                    recv_v: obj_v,
                                    arg0_v: a0,
                                    want_bits: heap.push_intrinsic_bits,
                                    slot_ptr,
                                    arr_proto_ver: heap.arr_proto_ver,
                                })
                            }
                            CallLane::Method {
                                obj_v,
                                intr: Some(MethodIntr::Pop),
                                ..
                            } if argc == 0
                                && self.rep(obj_v) == Rep::Tagged
                                && heap.arr_proto_ver != u32::MAX
                                && heap.pop_intrinsic_bits != 0 =>
                            {
                                let slot_ptr = super::super::emit_misc::arr_proto_fast_index("pop")
                                    .map(|k| heap.arr_proto_slot_ptrs[k])
                                    .unwrap_or(0);
                                (slot_ptr != 0).then_some(ArrPushPopFast::PopMethod {
                                    recv_v: obj_v,
                                    want_bits: heap.pop_intrinsic_bits,
                                    slot_ptr,
                                    arr_proto_ver: heap.arr_proto_ver,
                                })
                            }
                            CallLane::Method {
                                obj_v,
                                args_v: [Some(a0), ..],
                                intr: Some(MethodIntr::StrUnit(h)),
                                ..
                            } if argc == 1
                                && h == crate::vm::jit_str_at as *const () as u64
                                && self.rep(obj_v) == Rep::Tagged
                                && self.rep(a0) != Rep::F64
                                && heap.arr_proto_ver != u32::MAX
                                && heap.at_intrinsic_bits != 0 =>
                            {
                                let slot_ptr = super::super::emit_misc::arr_proto_fast_index("at")
                                    .map(|k| heap.arr_proto_slot_ptrs[k])
                                    .unwrap_or(0);
                                (slot_ptr != 0).then_some(ArrPushPopFast::AtMethod {
                                    recv_v: obj_v,
                                    arg0_v: a0,
                                    want_bits: heap.at_intrinsic_bits,
                                    slot_ptr,
                                    arr_proto_ver: heap.arr_proto_ver,
                                })
                            }
                            _ => None,
                        };
                        if let Some(fast) = fast {
                            use crate::vm::host_api::{
                                JIT_ARR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                            };
                            let hit = self.ops.new_dynamic_label();
                            let miss = self.ops.new_dynamic_label();
                            match fast {
                                ArrPushPopFast::PushCaptured {
                                    callee_v,
                                    recv_v,
                                    arg0_v,
                                    want_bits,
                                } => {
                                    let rc = self.gpr(callee_v, R10);
                                    dynasm!(self.ops
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp Rq(rc), r11
                                        ; jne => miss
                                    );
                                    self.save_vol();
                                    self.emit_d3_load_arg_non_f64(Some(recv_v), RDX);
                                    self.emit_d3_load_arg_non_f64(Some(arg0_v), 8);
                                    dynasm!(self.ops
                                        ; mov rax, QWORD self.shared.arr_push as i64
                                        ; call rax
                                    );
                                    self.restore_vol();
                                }
                                ArrPushPopFast::PushMethod {
                                    recv_v,
                                    arg0_v,
                                    want_bits,
                                    slot_ptr,
                                    arr_proto_ver,
                                } => {
                                    dynasm!(self.ops
                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                        ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                                        ; jne => miss
                                        ; mov r10, QWORD slot_ptr as i64
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp [r10], r11
                                        ; jne => miss
                                    );
                                    self.save_vol();
                                    self.emit_d3_load_arg_non_f64(Some(recv_v), RDX);
                                    self.emit_d3_load_arg_non_f64(Some(arg0_v), 8);
                                    dynasm!(self.ops
                                        ; mov rax, QWORD self.shared.arr_push as i64
                                        ; call rax
                                    );
                                    self.restore_vol();
                                }
                                ArrPushPopFast::PopMethod {
                                    recv_v,
                                    want_bits,
                                    slot_ptr,
                                    arr_proto_ver,
                                } => {
                                    dynasm!(self.ops
                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                        ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                                        ; jne => miss
                                        ; mov r10, QWORD slot_ptr as i64
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp [r10], r11
                                        ; jne => miss
                                    );
                                    self.save_vol();
                                    self.emit_d3_load_arg_non_f64(Some(recv_v), RDX);
                                    dynasm!(self.ops
                                        ; mov rax, QWORD self.shared.arr_pop as i64
                                        ; call rax
                                    );
                                    self.restore_vol();
                                }
                                ArrPushPopFast::AtMethod {
                                    recv_v,
                                    arg0_v,
                                    want_bits,
                                    slot_ptr,
                                    arr_proto_ver,
                                } => {
                                    dynasm!(self.ops
                                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                                        ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                                        ; jne => miss
                                        ; mov r10, QWORD slot_ptr as i64
                                        ; mov r11, QWORD want_bits as i64
                                        ; cmp [r10], r11
                                        ; jne => miss
                                    );
                                    self.save_vol();
                                    self.emit_d3_load_arg_non_f64(Some(recv_v), RDX);
                                    self.emit_d3_load_arg_non_f64(Some(arg0_v), 8);
                                    dynasm!(self.ops
                                        ; mov rax, QWORD self.shared.arr_at as i64
                                        ; call rax
                                    );
                                    self.restore_vol();
                                }
                            }
                            dynasm!(self.ops
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; jne => hit
                                ; => miss
                            );
                            arr_search_hit = Some(hit);
                        }
                    }
                }
                // Pre-`write_state` zero-FFI `<stub:coll_lookup>` fast path for
                // split `CallLane::Plain` `Map.get` / `Map.has` / `Set.has`
                // (`SKIP_TAGS.has(node.tagName)`, etc.). Never allocates or triggers GC.
                if arr_search_hit.is_none()
                    && argc == 1
                    && super::opt_captured_coll_stub_enabled()
                    && self.shared.coll_lookup != 0
                {
                    use super::super::inline::CapturedLane;
                    use crate::vm::captured_op as cop;
                    if let CallLane::Plain {
                        callee_v,
                        this_v: Some(tv),
                        args_v: [Some(a0), ..],
                        ..
                    } = lane
                    {
                        if self.rep(callee_v) == Rep::Tagged
                            && self.rep(tv) == Rep::Tagged
                            && self.rep(a0) != Rep::F64
                        {
                            let coll_pairs: [Option<(u64, i32)>; 2] =
                                match (self.f.captured.get(&ip), self.f.heap.as_ref()) {
                                    (Some(&CapturedLane::Proved { op }), Some(h)) => match op {
                                        cop::GET => [
                                            (h.coll_boot_bits[0] != 0)
                                                .then_some((h.coll_boot_bits[0], 0)),
                                            (crate::vm::weakmap_get_memo_enabled()
                                                && h.coll_boot_bits[7] != 0)
                                                .then_some((h.coll_boot_bits[7], 3)),
                                        ],
                                        cop::HAS => [
                                            (h.coll_boot_bits[2] != 0)
                                                .then_some((h.coll_boot_bits[2], 2)),
                                            (h.coll_boot_bits[1] != 0)
                                                .then_some((h.coll_boot_bits[1], 1)),
                                        ],
                                        _ => [None, None],
                                    },
                                    _ => [None, None],
                                };
                            if coll_pairs[0].is_some() || coll_pairs[1].is_some() {
                                let hit = self.ops.new_dynamic_label();
                                let miss = self.ops.new_dynamic_label();
                                let do_coll_stub = self.ops.new_dynamic_label();
                                let rt = self.gpr(tv, R10);
                                dynasm!(self.ops
                                    ; mov rax, Rq(rt)
                                    ; shr rax, 48
                                    ; cmp eax, 0x7FFD
                                    ; jne => miss
                                );
                                let rc = self.gpr(callee_v, R10);
                                for &(bits, coll_op) in coll_pairs.iter().flatten() {
                                    let next = self.ops.new_dynamic_label();
                                    dynasm!(self.ops
                                        ; mov r11, QWORD bits as i64
                                        ; cmp Rq(rc), r11
                                        ; jne => next
                                        ; mov ecx, coll_op
                                        ; jmp => do_coll_stub
                                        ; => next
                                    );
                                }
                                dynasm!(self.ops
                                    ; jmp => miss
                                    ; => do_coll_stub
                                );
                                self.save_vol();
                                self.emit_d3_load_arg_non_f64(Some(tv), RDX);
                                self.emit_d3_load_arg_non_f64(Some(a0), 8);
                                dynasm!(self.ops
                                    ; mov r9d, ecx
                                    ; mov rax, QWORD self.shared.coll_lookup as i64
                                    ; call rax
                                );
                                self.restore_vol();
                                dynasm!(self.ops
                                    ; .bytes crate::codegen::CMP_DEOPT
                                    ; jne => hit
                                    ; => miss
                                );
                                arr_search_hit = Some(hit);
                            }
                        }
                    }
                }
                let pure_method = matches!(
                    lane,
                    CallLane::Method { intr: Some(m), .. } if m.is_pure_no_gc()
                );
                // The lanes ahead of the helper, which leave their result in
                // the window's `dst` register.
                let join = self.ops.new_dynamic_label();
                let mut made: Vec<(DynamicLabel, u16)> = Vec::new();
                let mut wrote_state_inline = false;
                // When `arr_search_hit` is present, everything below runs ONLY
                // on the miss branch and rejoins `=> hit` afterwards — any
                // window stores below are conditional and MUST NOT mark
                // `window_known` as unconditionally written for later GC polls!
                let cond_fallback = arr_search_hit.is_some();
                if pure_method {
                    if let CallLane::Method {
                        obj,
                        obj_v,
                        arg_base,
                        args_v,
                        dst,
                        intr: Some(m),
                        ..
                    } = lane
                    {
                        if cond_fallback {
                            if !self.window_known.contains(&(obj, obj_v)) {
                                self.store_state_reg(obj, obj_v);
                                self.invalidate_window_reg(obj);
                            }
                            for (k, av) in args_v.iter().enumerate() {
                                if let Some(av) = *av {
                                    let reg = arg_base + k as u16;
                                    if !self.window_known.contains(&(reg, av)) {
                                        self.store_state_reg(reg, av);
                                        self.invalidate_window_reg(reg);
                                    }
                                }
                            }
                        } else {
                            self.ensure_window_reg(obj, obj_v);
                            for (k, av) in args_v.iter().enumerate() {
                                if let Some(av) = *av {
                                    self.ensure_window_reg(arg_base + k as u16, av);
                                }
                            }
                        }
                        if let Some(l) = self.method_intr(m, obj, arg_base, dst, ip) {
                            made.push((l, dst));
                        }
                    }
                    let has_cross = self.f.heap.is_some() && {
                        let site = self.f.cross.get(&ip).copied();
                        let dyn_ok = Self::can_cross3_dyn() && argc <= 255;
                        let own = site
                            .and_then(|s| s.cross3m)
                            .filter(|_| super::super::tierc_cross3m_enabled());
                        let has_class = site.is_some_and(|s| s.class_method)
                            && (site.is_some_and(|s| !s.cross3.is_empty() && (!dyn_ok || s.cross3.len() <= 1))
                                || (dyn_ok && (self.f.class_read.contains_key(&ip) || site.and_then(|s| s.proto_read).is_some())));
                        let has_mega = matches!(lane, CallLane::Method { mega_ok: true, .. })
                            && dyn_ok
                            && !crate::vm::icstats_enabled()
                            && self.prop_key_id((packed >> 32) as u32) != 0;
                        own.is_some() || has_class || has_mega
                    };
                    if has_cross {
                        self.write_state_cond(s);
                        wrote_state_inline = true;
                        made.extend(self.cross_lanes(lane, ip, packed, argc, false, join));
                    }
                } else {
                    if cond_fallback {
                        self.write_state_cond(s);
                    } else {
                        self.write_state(s);
                    }
                    wrote_state_inline = true;
                    if let CallLane::Method {
                        obj,
                        arg_base,
                        dst,
                        intr: Some(m),
                        ..
                    } = lane
                    {
                        if let Some(l) = self.method_intr(m, obj, arg_base, dst, ip) {
                            made.push((l, dst));
                        }
                    }
                    // A split `recv.get(k)`'s intrinsic, as Tier C calls it.
                    if let (
                        CallLane::Plain {
                            callee,
                            this: Some(this_v),
                            arg_base,
                            dst,
                            ..
                        },
                        Some(heap),
                        Some(&cl),
                    ) = (lane, self.f.heap.as_ref(), self.f.captured.get(&ip))
                    {
                        use super::super::inline::{emit_captured_builtin_lane, emit_captured_method_lane, CapturedLane};
                        let l = match cl {
                            CapturedLane::Direct { bits, helper, is_char_code_at, .. } => {
                                emit_captured_builtin_lane(&mut self.ops, callee, this_v, arg_base, dst, bits, helper, is_char_code_at, None)
                            }
                            CapturedLane::Proved { op } => {
                                emit_captured_method_lane(&mut self.ops, callee, this_v, arg_base, argc, dst, op, None, heap)
                            }
                        };
                        made.push((l, dst));
                    }
                    made.extend(self.cross_lanes(lane, ip, packed, argc, false, join));
                }
                if let Some(&(_, dst)) = made.first() {
                    let miss = self.ops.new_dynamic_label();
                    dynasm!(self.ops ; jmp => miss);
                    for &(l, _) in &made {
                        dynasm!(self.ops ; => l);
                    }
                    dynasm!(self.ops
                        ; mov rax, [rbx + 8 * dst as i32]
                        ; => join
                    );
                    self.deferred_cold.push(ColdTask::CallOutFallback {
                        lbl: miss,
                        join,
                        write_s: (!wrote_state_inline).then_some(s),
                        helper,
                        ip,
                        packed,
                        argc,
                    });
                    if !wrote_state_inline {
                        self.invalidate_window_state(s);
                    }
                    self.invalidate_window_reg(dst);
                } else {
                    if !wrote_state_inline {
                        if cond_fallback {
                            self.write_state_cond(s);
                        } else {
                            self.write_state(s);
                        }
                    }
                    self.call_written(helper, ip, packed, argc);
                }
                if let Some(hit) = arr_search_hit {
                    dynasm!(self.ops ; => hit);
                }
                if i.rep != Rep::Void {
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                }
            }
            Op::Literal {
                plan_ptr,
                shape,
                val_base,
                count,
                ip,
                vals,
            } => {
                let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                let s = i.fs.expect("a literal has a frame state");
                // SAFETY: a root function's plan, which outlives the VM (the
                // address Tier C bakes for the same literal).
                let plan = unsafe { &*(plan_ptr as *const crate::bytecode::StaticKeyPlan) };
                let packed = (u64::from(shape) << 32) | (u64::from(val_base) << 16) | u64::from(count);
                #[cfg(not(feature = "safe-sandbox"))]
                if crate::heap::ready_objects_enabled()
                    && crate::bytecode::plan_borrow_enabled()
                    && shape != crate::shape::DICT
                    && !plan.has_element_key()
                {
                    if let Some(class) = crate::heap::val_slab_class(count as usize) {
                        use crate::heap::{ReadyClass, ReadyObj};
                        use crate::vm::host_api::{
                            JIT_HOT_MIRROR_RAW_OFFSET, JIT_READY_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                        };
                        let handle = crate::bytecode::PlanHandle::borrowed_bits(plan);
                        let next_off = (JIT_READY_OFFSET
                            + (class as usize) * std::mem::size_of::<ReadyClass>())
                            as i32;
                        let miss = d3_miss.unwrap_or_else(|| self.ops.new_dynamic_label());
                        let join = d3_miss.is_none().then(|| self.ops.new_dynamic_label());
                        // Pure prefix using ONLY `rax` before `miss` so live
                        // allocator regs remain intact for `write_state_full(s)`.
                        let ready_mask: i8 = if d3_miss.is_some() {
                            (crate::heap::JIT_SLOW_GC_REQUESTED
                                | crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM) as i8
                        } else {
                            (crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM) as i8
                        };
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], ready_mask
                            ; jnz => miss
                            ; mov rax, [rdi + next_off]
                            ; cmp rax, [rdi + next_off + 8]
                            ; je => miss
                            ; lea rcx, [rax + std::mem::size_of::<ReadyObj>() as i32]
                            ; mov [rdi + next_off], rcx
                            ; mov rdx, [rax]
                            ; mov r11, [rax + 8]
                            ; mov ecx, DWORD [rax + 16]
                        );
                        let any_f64 = vals.iter().any(|&u| self.rep(u) == Rep::F64);
                        if any_f64 {
                            dynasm!(self.ops ; mov DWORD [rsp + 0], ecx);
                        }
                        for (k, &u) in vals.iter().enumerate() {
                            let src = match self.rep(u) {
                                Rep::Tagged => self.gpr(u, R10),
                                Rep::F64 => {
                                    let xu = self.xmm(u, X1);
                                    self.box_f64(xu, R10);
                                    R10
                                }
                                _ => {
                                    self.emit_d3_load_arg_non_f64(Some(u), R10);
                                    R10
                                }
                            };
                            self.emit_store_slot_disp(R11, (k as i32) * 8, src);
                        }
                        if any_f64 {
                            dynasm!(self.ops ; mov ecx, DWORD [rsp + 0]);
                        }
                        let l = crate::heap::ready_layout();
                        let n = count as i32;
                        let owner_disp = crate::heap::ready_owner_disp(n as usize);
                        dynasm!(self.ops
                            ; mov DWORD [rdx + l.shape], shape as i32
                            ; mov r10, QWORD handle as i64
                            ; mov [rdx + l.keys_all], r10
                            ; mov QWORD [rdx + l.keys_len], n
                            ; mov DWORD [rdx + l.attrs_len], n
                            ; mov r10, [rdi + crate::vm::host_api::JIT_VAL_SLAB_OFFSET as i32]
                            ; lea r10, [r10 + owner_disp]
                            ; mov [rdx + l.vals_owner_len], r10
                            ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; mov rax, rcx
                            ; shl rax, 4
                            ; mov DWORD [r10 + rax], shape as i32
                            ; mov r10, QWORD Value::heap(0).bits() as i64
                            ; mov rax, rcx
                            ; or rax, r10
                        );
                        if let Some(join) = join {
                            dynasm!(self.ops ; => join);
                            self.deferred_cold.push(ColdTask::LiteralSlow {
                                lbl: miss,
                                join,
                                s,
                                plan_ptr,
                                packed,
                                ip,
                            });
                            self.invalidate_window_state(s);
                        }
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                        return;
                    }
                }
                debug_assert!(d3_miss.is_none(), "d3_literal_ok verified fast path");
                let _ = &vals;
                self.write_state(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD plan_ptr as i64
                    ; mov r9, QWORD packed as i64
                    ; mov rax, QWORD crate::vm::jit_finalize_object_thin as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::NewArrayLit { vals, ip, a, b } => {
                let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                let s = i.fs.expect("an array literal has a frame state");
                let argc = vals.len() as u16;
                #[cfg(not(feature = "safe-sandbox"))]
                if crate::heap::ready_objects_enabled()
                    && (argc as usize) <= crate::heap::READY_ARRAY_CAP
                {
                    if let Some(al) = crate::heap::array_layout() {
                        use crate::vm::host_api::{
                            JIT_ARR_MIRROR_RAW_OFFSET, JIT_OBJS_RAW_OFFSET,
                            JIT_READY_ARRAYS_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                        };
                        let miss = d3_miss.unwrap_or_else(|| self.ops.new_dynamic_label());
                        let join = d3_miss.is_none().then(|| self.ops.new_dynamic_label());
                        let ready_mask: i8 = if d3_miss.is_some() {
                            (crate::heap::JIT_SLOW_GC_REQUESTED
                                | crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM) as i8
                        } else {
                            (crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM) as i8
                        };
                        // Pure prefix using ONLY `rax` before `miss` so live
                        // allocator regs remain intact for `write_state_full(s)`.
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], ready_mask
                            ; jnz => miss
                            ; mov rax, [rdi + JIT_READY_ARRAYS_OFFSET as i32]
                            ; cmp rax, [rdi + JIT_READY_ARRAYS_OFFSET as i32 + 8]
                            ; je => miss
                            ; lea rcx, [rax + 4]
                            ; mov [rdi + JIT_READY_ARRAYS_OFFSET as i32], rcx
                            ; mov ecx, DWORD [rax]
                        );
                        if argc > 0 {
                            dynasm!(self.ops
                                ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                                ; mov r11, rcx
                                ; shl r11, 4
                                ; mov rdx, [r10 + r11]
                                ; mov QWORD [r10 + r11 + 8], argc as i32
                            );
                            let any_f64 = vals.iter().any(|&u| self.rep(u) == Rep::F64);
                            if any_f64 {
                                dynasm!(self.ops ; mov DWORD [rsp + 0], ecx);
                            }
                            for (k, &u) in vals.iter().enumerate() {
                                if self.rep(u) == Rep::F64 {
                                    let xu = self.xmm(u, X1);
                                    self.box_f64(xu, R10);
                                } else {
                                    self.emit_d3_load_arg_non_f64(Some(u), R10);
                                }
                                dynasm!(self.ops ; mov [rdx + (k as i32) * 8], r10);
                            }
                            if any_f64 {
                                dynasm!(self.ops ; mov ecx, DWORD [rsp + 0]);
                            }
                            dynasm!(self.ops
                                ; mov rdx, rcx
                                ; shl rdx, 6
                                ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                                ; mov QWORD [rdx + al.len_off], argc as i32
                            );
                        }
                        dynasm!(self.ops
                            ; mov r10, QWORD Value::heap(0).bits() as i64
                            ; mov rax, rcx
                            ; or rax, r10
                        );
                        if let Some(join) = join {
                            dynasm!(self.ops ; => join);
                            self.deferred_cold.push(ColdTask::AllocOutSlow {
                                lbl: miss,
                                join,
                                s,
                                helper: crate::vm::jit_new_array as *const () as u64,
                                a,
                                b,
                                ip,
                            });
                            self.invalidate_window_state(s);
                        }
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                        return;
                    }
                }
                debug_assert!(d3_miss.is_none(), "d3_new_array_lit_ok verified fast path");
                let _ = &vals;
                self.write_state(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD a as i64
                    ; mov r9, QWORD b as i64
                    ; mov rax, QWORD crate::vm::jit_new_array as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::NewFlatArray { vals, stack_slot } => {
                debug_assert!(self.d3_deopt.is_none(), "NewFlatArray is never emitted in D3");
                let s = i.fs.expect("NewFlatArray has a frame state");
                self.stress_check(s);
                let n = vals.len();
                let slot_off = self.virt_stack_base + 8 * i32::from(stack_slot);
                if n <= crate::heap::READY_ARRAY_CAP {
                    if let Some(al) = crate::heap::array_layout() {
                        use crate::vm::host_api::{
                            JIT_ARR_MIRROR_RAW_OFFSET, JIT_OBJS_RAW_OFFSET,
                            JIT_READY_ARRAYS_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                        };
                        let miss = self.ops.new_dynamic_label();
                        let join = self.ops.new_dynamic_label();
                        let ready_mask = (crate::heap::JIT_SLOW_GC_STRESS
                            | crate::heap::JIT_SLOW_OBJ_REALM) as i8;
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], ready_mask
                            ; jnz => miss
                            ; mov rax, [rdi + JIT_READY_ARRAYS_OFFSET as i32]
                            ; cmp rax, [rdi + JIT_READY_ARRAYS_OFFSET as i32 + 8]
                            ; je => miss
                            ; lea rcx, [rax + 4]
                            ; mov [rdi + JIT_READY_ARRAYS_OFFSET as i32], rcx
                            ; mov ecx, DWORD [rax]
                        );
                        if n > 0 {
                            dynasm!(self.ops
                                ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                                ; mov r11, rcx
                                ; shl r11, 4
                                ; mov rdx, [r10 + r11]
                                ; mov QWORD [r10 + r11 + 8], n as i32
                            );
                            let any_f64 = vals.iter().any(|&u| self.rep(u) == Rep::F64);
                            if any_f64 {
                                dynasm!(self.ops ; mov DWORD [rsp + 0], ecx);
                            }
                            for (k, &u) in vals.iter().enumerate() {
                                if self.rep(u) == Rep::F64 {
                                    let xu = self.xmm(u, X1);
                                    self.box_f64(xu, R10);
                                } else {
                                    self.emit_d3_load_arg_non_f64(Some(u), R10);
                                }
                                dynasm!(self.ops ; mov [rdx + (k as i32) * 8], r10);
                            }
                            if any_f64 {
                                dynasm!(self.ops ; mov ecx, DWORD [rsp + 0]);
                            }
                            dynasm!(self.ops
                                ; mov rdx, rcx
                                ; shl rdx, 6
                                ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                                ; mov QWORD [rdx + al.len_off], n as i32
                            );
                        }
                        dynasm!(self.ops
                            ; mov r10, QWORD Value::heap(0).bits() as i64
                            ; mov rax, rcx
                            ; or rax, r10
                            ; => join
                            ; mov [rsp + slot_off], rax
                        );
                        self.deferred_cold.push(ColdTask::NewFlatArraySlow {
                            lbl: miss,
                            join,
                            vals,
                        });
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                        return;
                    }
                }
                let scratch = self.flat_scratch_off;
                for (k, &u) in vals.iter().enumerate() {
                    if self.rep(u) == Rep::F64 {
                        let xu = self.xmm(u, X1);
                        self.box_f64(xu, R10);
                    } else {
                        self.emit_d3_load_arg_non_f64(Some(u), R10);
                    }
                    dynasm!(self.ops ; mov [rsp + scratch + (k as i32) * 8], r10);
                }
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; lea rdx, [rsp + scratch]
                    ; mov r8d, n as i32
                    ; mov rax, QWORD crate::vm::jit_opt_new_flat_array as *const () as i64
                    ; call rax
                    ; mov [rsp + slot_off], rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::GuardArrPush {
                slot_ptr,
                want_bits,
            } => {
                use crate::vm::host_api::{
                    JIT_ARRAY_PROTO_HAS_INDEX_OFFSET, JIT_ARR_PROTO_IDX_OFFSET,
                    JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                };
                debug_assert!(self.d3_deopt.is_none(), "GuardArrPush is never emitted in D3");
                let s = i.fs.expect("GuardArrPush has a frame state");
                self.stress_check(s);
                let stub = self.use_stub(Some(s));
                let arr_proto_ver = self.f.heap.expect("Tier O has heap helpers").arr_proto_ver;
                dynasm!(self.ops
                    ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                    ; jne => stub
                    ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
                    ; jne => stub
                    ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                    ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                    ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                    ; jne => stub
                    ; mov r10, QWORD slot_ptr as i64
                    ; mov r11, QWORD want_bits as i64
                    ; cmp [r10], r11
                    ; jne => stub
                );
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::ArrPopFlat {
                arr,
                count,
                slot_ptr,
                want_bits,
            } => {
                use crate::vm::host_api::{
                    JIT_ARRAY_PROTO_HAS_INDEX_OFFSET, JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET,
                    JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_PROTO_IDX_OFFSET,
                    JIT_OBJS_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
                    JIT_VERSIONS_RAW_OFFSET,
                };
                debug_assert!(self.d3_deopt.is_none(), "ArrPopFlat is never emitted in D3");
                let s = i.fs.expect("ArrPopFlat has a frame state");
                self.stress_check(s);
                let stub = self.use_stub(Some(s));
                let al = crate::heap::array_layout().expect("array_layout verified");
                let arr_proto_ver = self.f.heap.expect("Tier O has heap helpers").arr_proto_ver;
                dynasm!(self.ops
                    ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                    ; jne => stub
                    ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
                    ; jne => stub
                    ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                    ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                    ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                    ; jne => stub
                    ; mov r10, QWORD slot_ptr as i64
                    ; mov r11, QWORD want_bits as i64
                    ; cmp [r10], r11
                    ; jne => stub
                );
                let ra = self.gpr(arr, RAX);
                dynasm!(self.ops
                    ; mov eax, Rd(ra)
                    ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                    ; jae => stub
                    ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                    ; mov r11, rax
                    ; shl r11, 4
                    ; mov rdx, [r10 + r11]
                    ; test rdx, rdx
                    ; jz => stub
                    ; mov rcx, [r10 + r11 + 8]
                    ; cmp rcx, i32::from(count)
                    ; jb => stub
                    ; sub rcx, i32::from(count)
                    ; mov [r10 + r11 + 8], rcx
                    ; shl rax, 6
                    ; add rax, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                    ; mov [rax + al.len_off], rcx
                    ; inc QWORD [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
                    ; lea rax, [rdx + rcx * 8]
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            #[cfg(not(feature = "safe-sandbox"))]
            Op::ArrPushFlat {
                arr,
                vals,
                plan_ptr,
                shape,
                callee_reg,
                arg_reg,
                want_bits,
                ip,
            } => {
                use crate::heap::{GEN_OLD, GEN_STATE};
                use crate::vm::host_api::{
                    JIT_ARRAY_PROTO_HAS_INDEX_OFFSET, JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET,
                    JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_GEN_RAW_OFFSET,
                    JIT_OBJS_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
                };
                debug_assert!(self.d3_deopt.is_none(), "ArrPushFlat is never emitted in D3");
                let s = i.fs.expect("ArrPushFlat has a frame state");
                let al = crate::heap::array_layout().expect("array_layout verified");
                let k_len = vals.len() as i32;
                let miss = self.ops.new_dynamic_label();
                let lit_bail = self.ops.new_dynamic_label();
                let join = self.ops.new_dynamic_label();
                if self.stress {
                    let at = &super::STRESS_COUNTDOWN as *const _ as i64;
                    dynasm!(self.ops
                        ; mov rax, QWORD at
                        ; sub DWORD [rax], 1
                        ; jz => lit_bail
                    );
                }
                dynasm!(self.ops
                    ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                    ; jne => lit_bail
                    ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
                    ; jne => lit_bail
                );
                let ra = self.gpr(arr, RAX);
                dynasm!(self.ops
                    ; mov eax, Rd(ra)
                    ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                    ; jae => miss
                    ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                    ; mov r11, rax
                    ; shl r11, 4
                    ; mov rdx, [r10 + r11]
                    ; test rdx, rdx
                    ; jz => miss
                    ; mov rcx, [r10 + r11 + 8]
                    ; lea r10, [rcx + k_len]
                    ; cmp r10, i32::MAX
                    ; ja => lit_bail
                    ; mov r11, rax
                    ; shl r11, 6
                    ; add r11, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                    ; cmp r10, [r11 + al.cap_off]
                    ; ja => miss
                );
                if self.f.gen_lane {
                    let wb_ok = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov r10, [rdi + JIT_GEN_RAW_OFFSET as i32]
                        ; test r10, r10
                        ; jz => wb_ok
                        ; movzx r10d, BYTE [r10 + rax]
                        ; and r10d, GEN_STATE as i32
                        ; cmp r10d, GEN_OLD as i32
                        ; je => miss
                        ; => wb_ok
                    );
                } else {
                    dynasm!(self.ops
                        ; cmp QWORD [rdi + JIT_GEN_RAW_OFFSET as i32], 0
                        ; jne => miss
                    );
                }
                let save_idx_len = vals.iter().any(|&u| self.rep(u) != Rep::Tagged);
                dynasm!(self.ops ; lea rdx, [rdx + rcx * 8]);
                if save_idx_len {
                    dynasm!(self.ops
                        ; mov DWORD [rsp + 0], eax
                        ; mov [rsp + 8], rcx
                    );
                }
                for (k, &u) in vals.iter().enumerate() {
                    if self.rep(u) == Rep::F64 {
                        let xu = self.xmm(u, X1);
                        self.box_f64(xu, R10);
                    } else {
                        self.emit_d3_load_arg_non_f64(Some(u), R10);
                    }
                    dynasm!(self.ops ; mov [rdx + (k as i32) * 8], r10);
                }
                if save_idx_len {
                    dynasm!(self.ops
                        ; mov eax, DWORD [rsp + 0]
                        ; mov rcx, [rsp + 8]
                    );
                }
                dynasm!(self.ops
                    ; add rcx, k_len
                    ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                    ; mov r11, rax
                    ; shl r11, 4
                    ; mov [r10 + r11 + 8], rcx
                    ; shl rax, 6
                    ; add rax, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                    ; mov [rax + al.len_off], rcx
                    ; inc QWORD [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
                    ; => join
                );
                self.deferred_cold.push(ColdTask::ArrPushFlatSlow {
                    lbl: miss,
                    lit_bail,
                    join,
                    s,
                    arr,
                    vals,
                    plan_ptr,
                    shape,
                    callee_reg,
                    arg_reg,
                    want_bits,
                    ip,
                });
            }
            Op::IterPure { helper, src } => {
                let stub = self.use_stub(fs);
                let rs = self.gpr(src, RDX);
                dynasm!(self.ops ; mov rdx, Rq(rs));
                let is_iter_prime = helper == crate::vm::jit_iter_prime as *const () as usize as u64;
                let is_get_iter = helper == crate::vm::jit_get_iterator as *const () as usize as u64;
                let done = self.ops.new_dynamic_label();
                let slow = self.ops.new_dynamic_label();
                if is_iter_prime {
                    use crate::vm::host_api::{
                        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET,
                        JIT_HOT_MIRROR_RAW_OFFSET,
                    };
                    let check_hot = self.ops.new_dynamic_label();
                    let ret_undef = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov rax, rdx
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => ret_undef
                        ; mov ecx, edx
                        ; cmp ecx, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                        ; jae => check_hot
                        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                        ; mov rax, rcx
                        ; shl rax, 4
                        ; cmp QWORD [r10 + rax], 0
                        ; jne => ret_undef
                        ; => check_hot
                        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; lea r10, [r10 + rcx * 8]
                        ; mov eax, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
                        ; cmp eax, crate::heap::FID_MIRROR_STR as i32
                        ; je => ret_undef
                        ; cmp eax, crate::heap::FID_MIRROR_SET as i32
                        ; je => ret_undef
                        ; cmp eax, crate::heap::FID_MIRROR_MAP as i32
                        ; jne => slow
                        ; => ret_undef
                        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                        ; jmp => done
                        ; => slow
                    );
                } else if is_get_iter {
                    if let Some(w) = self.f.heap.and_then(|h| h.arr_iter_witness) {
                        use crate::vm::host_api::{
                            JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET,
                            JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
                            JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                        };
                        let proto_ok = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                            ; jne => slow
                            ; mov rax, rdx
                            ; shr rax, 48
                            ; cmp eax, 0x7FFD
                            ; jne => slow
                            ; mov ecx, edx
                            ; cmp ecx, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                            ; jae => slow
                            ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                            ; mov rax, rcx
                            ; shl rax, 4
                            ; cmp QWORD [r10 + rax], 0
                            ; je => slow
                            ; cmp rcx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                            ; jae => proto_ok
                            ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                            ; cmp QWORD [r10 + rcx * 8], 0
                            ; jne => slow
                            ; => proto_ok
                            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                            ; cmp DWORD [r10 + 4 * w.arr_proto as i32], w.holder_ver as i32
                            ; jne => slow
                            ; cmp DWORD [r10 + 4 * w.array_iter_proto as i32], w.proto_ver as i32
                            ; jne => slow
                        );
                        for &(ci, cver) in &w.chain[..w.chain_len as usize] {
                            dynasm!(self.ops
                                ; cmp DWORD [r10 + 4 * ci as i32], cver as i32
                                ; jne => slow
                            );
                        }
                        dynasm!(self.ops
                            ; mov r10, QWORD w.iter_slot as i64
                            ; mov r11, QWORD w.iter_bits as i64
                            ; cmp [r10], r11
                            ; jne => slow
                            ; mov r10, QWORD w.next_slot as i64
                            ; mov r11, QWORD w.next_bits as i64
                            ; cmp [r10], r11
                            ; jne => slow
                            ; mov rax, rdx
                            ; jmp => done
                            ; => slow
                        );
                    }
                }
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => stub
                    ; => done
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::IterStep {
                ip,
                packed,
                value_dst,
                done_dst,
                iter,
                idx,
            } => {
                let s = i.fs.expect("a step has a frame state");
                if let Some(&req_masks) = f.iter_spans.get(&v) {
                    // The step of a matchAll loop that reads its match
                    // through `vm.exec_spans`: the iterator and its primed
                    // `next` in the window, nothing else written. A decline
                    // has done nothing, and the interpreter runs the step.
                    self.stress_check(s);
                    let deopt = self.use_stub(Some(s));
                    let next = ((packed >> 32) & 0xFFFF) as u16;
                    self.ensure_window_state_regs(s, &[iter, next]);
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD packed as i64
                        ; mov r9, QWORD req_masks as i64
                        ; mov rax, QWORD crate::vm::jit_matchall_step_spans as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => deopt
                    );
                    self.invalidate_window_reg(value_dst);
                    self.invalidate_window_reg(done_dst);
                    self.invalidate_window_reg(idx);
                    return;
                }
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let stepped = self.ops.new_dynamic_label();
                if crate::codegen::iter_mirror_step_enabled() {
                    // Flush ONLY `iter` and `idx` before the inline mirror step;
                    // full `write_state_full(s)` runs only on the cold slow path.
                    self.ensure_window_state_regs(s, &[iter, idx]);
                    let miss = self.ops.new_dynamic_label();
                    crate::codegen::emit_arr_mirror_iter_step(&mut self.ops, value_dst, done_dst, iter, idx, stepped);
                    dynasm!(self.ops ; jmp => miss ; => stepped);
                    self.deferred_cold.push(ColdTask::IterStepSlow {
                        lbl: miss,
                        done: stepped,
                        s,
                        packed,
                        idx,
                        ip,
                    });
                } else {
                    self.write_state(s);
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD packed as i64
                        ; mov r9d, idx as i32
                        ; mov rax, QWORD heap.iter_next as i64
                        ; call rax
                    );
                    self.leave_on_sentinel(ip);
                }
                self.invalidate_window_reg(value_dst);
                self.invalidate_window_reg(done_dst);
                self.invalidate_window_reg(idx);
            }
            Op::Handler { helper, packed } => {
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                );
            }
            Op::EndFinally { kind, val, ip } => {
                let s = i.fs.expect("a finally's end has a frame state");
                self.ensure_window_state_regs(s, &[kind]);
                let cont = self.ops.new_dynamic_label();
                let slow = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, [rbx + 8 * kind as i32]
                    ; mov rcx, rax
                    ; shr rcx, 48
                    ; cmp ecx, crate::codegen::INT_TAG_HI as i32
                    ; jne => slow
                    ; test al, 3
                    ; jnz => slow
                    ; => cont
                );
                self.deferred_cold.push(ColdTask::EndFinallySlow {
                    lbl: slow,
                    cont,
                    s,
                    kind,
                    val,
                    ip,
                });
            }
            Op::IterCloseFin { iter, kind, ip } => {
                let s = i.fs.expect("an iterator close has a frame state");
                self.ensure_window_state_regs(s, &[kind]);
                let cont = self.ops.new_dynamic_label();
                let slow = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, [rbx + 8 * kind as i32]
                    ; mov rcx, rax
                    ; shr rcx, 48
                    ; cmp ecx, crate::codegen::INT_TAG_HI as i32
                    ; jne => slow
                    ; inc eax
                    ; test al, 2
                    ; jnz => slow
                    ; => cont
                );
                self.deferred_cold.push(ColdTask::IterCloseFinSlow {
                    lbl: slow,
                    cont,
                    s,
                    iter,
                    kind,
                    ip,
                });
            }
            Op::JumpFinally {
                target,
                floor,
                back,
                mode,
            } => {
                let s = i.fs.expect("a routed jump has a frame state");
                match mode {
                    JumpFinallyMode::LazyBail { ip } => {
                        self.write_state(s);
                        let exit = self.exit_for_ip(ip);
                        self.store_bail_imm(ip as i32);
                        dynasm!(self.ops
                            ; xor eax, eax
                            ; jmp => exit
                        );
                    }
                    JumpFinallyMode::LazyBackPoll => {
                        use crate::vm::host_api::{
                            JIT_GC_REQUESTED_OFFSET, JIT_GC_STRESS_OFFSET,
                        };
                        if let Some(d3_t) = self.d3_deopt_transient.or(self.d3_deopt) {
                            dynasm!(self.ops
                                ; cmp BYTE [rdi + JIT_GC_REQUESTED_OFFSET as i32], 0
                                ; jne => d3_t
                                ; cmp BYTE [rdi + JIT_GC_STRESS_OFFSET as i32], 0
                                ; jne => d3_t
                            );
                        } else {
                            let poll_bail = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; cmp BYTE [rdi + JIT_GC_REQUESTED_OFFSET as i32], 0
                                ; jne => poll_bail
                                ; cmp BYTE [rdi + JIT_GC_STRESS_OFFSET as i32], 0
                                ; jne => poll_bail
                            );
                            self.deferred_cold.push(ColdTask::JumpFinallyBackBail {
                                lbl: poll_bail,
                                s,
                                target,
                            });
                        }
                    }
                    JumpFinallyMode::Helper => {
                        self.write_state(s);
                        let cont = self.ops.new_dynamic_label();
                        let routed = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; mov rcx, rdi
                            ; mov edx, target as i32
                            ; mov r8d, floor as i32
                            ; mov rax, QWORD crate::vm::jit_jump_finally_opt as *const () as i64
                            ; call rax
                            ; cmp rax, -3                         // FINALLY_JUMP_DIRECT
                            ; jne => routed
                        );
                        if back {
                            use crate::vm::host_api::{
                                JIT_GC_REQUESTED_OFFSET, JIT_GC_STRESS_OFFSET,
                            };
                            let exit = self.exit_for_ip(target);
                            let poll_bail = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; cmp BYTE [rdi + JIT_GC_REQUESTED_OFFSET as i32], 0
                                ; jne => poll_bail
                                ; cmp BYTE [rdi + JIT_GC_STRESS_OFFSET as i32], 0
                                ; je => cont
                                ; => poll_bail
                            );
                            self.store_bail_imm(target as i32);
                            dynasm!(self.ops
                                ; xor eax, eax
                                ; jmp => exit
                            );
                        } else {
                            dynasm!(self.ops ; jmp => cont);
                        }
                        dynasm!(self.ops ; => routed);
                        self.route_exit();
                        dynasm!(self.ops ; => cont);
                    }
                }
            }
            Op::Throw { v: x, ip } => {
                if let Some(d3) = self.d3_deopt {
                    dynasm!(self.ops ; jmp => d3);
                    return;
                }
                // The value pending, the bail a committed throw the
                // interpreter unwinds from.
                let s = i.fs.expect("a throw has a frame state");
                self.write_state(s);
                let rx = self.gpr(x, RDX);
                let exit = self.exit_for_ip(ip);
                dynasm!(self.ops
                    ; mov rdx, Rq(rx)
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_throw as *const () as i64
                    ; call rax
                );
                self.store_bail_imm(ip as i32);
                dynasm!(self.ops
                    ; xor eax, eax
                    ; jmp => exit
                );
            }
            Op::ReturnFinally {
                v: x,
                ip,
                lazy_iters,
                must_bail,
                has_pushed,
            } => {
                let s = i.fs.expect("a return has a frame state");
                if must_bail {
                    self.write_state(s);
                    let exit = self.exit_for_ip(ip);
                    self.store_bail_imm(ip as i32);
                    dynasm!(self.ops
                        ; xor eax, eax
                        ; jmp => exit
                    );
                } else {
                    if !lazy_iters.is_empty() {
                        let bail_lbl = self.ops.new_dynamic_label();
                        for iter_v in lazy_iters {
                            let r_it = self.gpr(iter_v, RDX);
                            self.save_vol();
                            dynasm!(self.ops
                                ; mov rdx, Rq(r_it)
                                ; mov rcx, rdi
                                ; mov rax, QWORD crate::vm::jit_iter_close_is_noop as *const () as i64
                                ; call rax
                            );
                            self.restore_vol();
                            dynasm!(self.ops
                                ; test eax, eax
                                ; jz => bail_lbl
                            );
                        }
                        self.deferred_cold.push(ColdTask::ReturnIterBail {
                            lbl: bail_lbl,
                            s,
                            ip,
                        });
                    }
                    if has_pushed {
                        self.write_state(s);
                        let rx = self.gpr(x, RDX);
                        let cont = self.ops.new_dynamic_label();
                        let inter = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; mov rdx, Rq(rx)
                            ; mov rcx, rdi
                            ; mov rax, QWORD crate::vm::jit_return_finally_opt as *const () as i64
                            ; call rax
                            ; cmp rax, -2                         // FINALLY_RETURN
                            ; je => cont
                            ; jmp => inter
                            ; => inter
                        );
                        self.route_exit();
                        dynasm!(self.ops ; => cont);
                    }
                }
            }
            Op::WindowLoad(r) => {
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), [rbx + 8 * r as i32]);
                self.done_gpr(d, st);
                self.invalidate_window_reg(r);
            }
            Op::AllocOut { helper, ip, a, b } => {
                // The collector may run: the state roots every heap value.
                let s = i.fs.expect("an allocation has a frame state");
                #[cfg(not(feature = "safe-sandbox"))]
                if helper == crate::vm::jit_new_array as *const () as u64
                    && crate::heap::ready_objects_enabled()
                {
                    let arg_base = ((a >> 16) & 0xFFFF) as u16;
                    let argc = (a & 0xFFFF) as u16;
                    if (argc as usize) <= crate::heap::READY_ARRAY_CAP {
                        if let Some(al) = crate::heap::array_layout() {
                            use crate::vm::host_api::{
                                JIT_ARR_MIRROR_RAW_OFFSET, JIT_GC_STRESS_OFFSET,
                                JIT_OBJ_REALM_NONEMPTY_OFFSET, JIT_OBJS_RAW_OFFSET,
                                JIT_READY_ARRAYS_OFFSET,
                            };
                            if argc > 0 {
                                for &(r, sv) in &f.states[s as usize].regs {
                                    if r >= arg_base && r < arg_base + argc {
                                        self.ensure_window_reg(r, sv);
                                    }
                                }
                            }
                            let miss = self.ops.new_dynamic_label();
                            let join = self.ops.new_dynamic_label();
                            // Pure prefix using ONLY `rax` before `miss` so live
                            // volatile SSA regs remain intact for `write_state_full(s)`.
                            dynasm!(self.ops
                                ; cmp BYTE [rdi + JIT_GC_STRESS_OFFSET as i32], 0
                                ; jne => miss
                                ; cmp BYTE [rdi + JIT_OBJ_REALM_NONEMPTY_OFFSET as i32], 0
                                ; jne => miss
                                ; mov rax, [rdi + JIT_READY_ARRAYS_OFFSET as i32]
                                ; cmp rax, [rdi + JIT_READY_ARRAYS_OFFSET as i32 + 8]
                                ; je => miss
                                ; lea rcx, [rax + 4]
                                ; mov [rdi + JIT_READY_ARRAYS_OFFSET as i32], rcx
                                ; mov eax, DWORD [rax]
                            );
                            if argc > 0 {
                                dynasm!(self.ops
                                    ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                                    ; mov r11, rax
                                    ; shl r11, 4
                                    ; mov rdx, [r10 + r11]
                                    ; mov QWORD [r10 + r11 + 8], argc as i32
                                );
                                for k in 0..argc {
                                    let src_off = 8 * (arg_base + k) as i32;
                                    let dst_off = 8 * k as i32;
                                    dynasm!(self.ops
                                        ; mov rcx, [rbx + src_off]
                                        ; mov [rdx + dst_off], rcx
                                    );
                                }
                                dynasm!(self.ops
                                    ; mov rdx, rax
                                    ; shl rdx, 6
                                    ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                                    ; mov QWORD [rdx + al.len_off], argc as i32
                                );
                            }
                            dynasm!(self.ops
                                ; mov rcx, QWORD Value::heap(0).bits() as i64
                                ; or rax, rcx
                                ; => join
                            );
                            self.deferred_cold.push(ColdTask::AllocOutSlow {
                                lbl: miss,
                                join,
                                s,
                                helper,
                                a,
                                b,
                                ip,
                            });
                            self.invalidate_window_state(s);
                            if i.rep != Rep::Void {
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), rax);
                                self.done_gpr(d, st);
                            }
                            return;
                        }
                    }
                }
                self.write_state(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD a as i64
                    ; mov r9, QWORD b as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                if i.rep != Rep::Void {
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                } else {
                    // Void AllocOut (`jit_make_cell`) writes the new cell into `[rbx + 8*reg]`.
                    self.window_known.clear();
                }
            }
            Op::NewLane {
                lane,
                callee,
                arg_base,
                dst,
                ip,
                packed,
                argc,
            } => {
                // Tier C's allocation lane over the window the state fills:
                // the instance made in compiled code, else out-of-line `jit_new_ic`.
                let s = i.fs.expect("a `new` has a frame state");
                self.write_state(s);
                let miss = self.ops.new_dynamic_label();
                let join = self.ops.new_dynamic_label();
                // The hot lane already leaves the tagged instance in rax.
                super::super::emit_misc::emit_new_lane_into(
                    &mut self.ops, lane, callee, arg_base, dst, miss,
                );
                dynasm!(self.ops ; => join);
                self.deferred_cold.push(ColdTask::NewLaneSlow {
                    lbl: miss,
                    join,
                    ip,
                    packed,
                    argc,
                });
                self.invalidate_window_reg(dst);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::NewEmptyColl {
                callee,
                ctor_bits,
                is_set,
                ip,
                packed,
            } => {
                let s = i.fs.expect("a `new` has a frame state");
                let slow = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let rc = self.gpr(callee, RDX);
                let nogc_helper = if is_set {
                    crate::vm::jit_alloc_empty_set_nogc as *const () as i64
                } else {
                    crate::vm::jit_alloc_empty_map_nogc as *const () as i64
                };
                dynasm!(self.ops
                    ; mov r10, QWORD ctor_bits as i64
                    ; cmp Rq(rc), r10
                    ; jne => slow
                    ; movzx eax, BYTE [rdi + crate::vm::host_api::JIT_GC_REQUESTED_OFFSET as i32]
                    ; or al, BYTE [rdi + crate::vm::host_api::JIT_OBJ_REALM_NONEMPTY_OFFSET as i32]
                    ; jnz => slow
                    ; mov rcx, rdi
                    ; mov rax, QWORD nogc_helper
                    ; call rax
                    ; => done
                );
                self.deferred_cold.push(ColdTask::CallOutFallback {
                    lbl: slow,
                    join: done,
                    write_s: Some(s),
                    helper: crate::vm::jit_new_ic as *const () as u64,
                    ip,
                    packed,
                    argc: 0,
                });
                self.invalidate_window_state(s);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::NewClass {
                callee,
                arg_base,
                ip,
                packed,
                argc,
            } => {
                let s = i.fs.expect("a `new` has a frame state");
                self.write_state(s);
                let miss = self.ops.new_dynamic_label();
                let join = self.ops.new_dynamic_label();
                let bail = self.add_raw_bail(ip);
                let stub = self.shared.new_class as i64;
                let reg_hi = self.reg_hi();
                dynasm!(self.ops
                    ; mov rax, [rbx + 8 * callee as i32]
                    ; lea r8, [rbx + 8 * arg_base as i32]
                    ; mov ecx, (reg_hi | argc as i32)
                    ; mov r10, QWORD stub
                    ; call r10
                    ;; crate::codegen::emit_call_exits(&mut self.ops, miss, bail)
                    ; => join
                );
                self.deferred_cold.push(ColdTask::CallOutFallback {
                    lbl: miss,
                    join,
                    write_s: None,
                    helper: crate::vm::jit_new_ic as *const () as u64,
                    ip,
                    packed,
                    argc,
                });
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::SetPropShape {
                obj,
                val,
                shape,
                slot,
                ip,
                packed,
            } => {
                let s = i.fs.expect("a store has a frame state");
                let ro = self.gpr(obj, RDX);
                let rv = self.gpr(val, R11);
                let miss = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                let done = self.ops.new_dynamic_label();
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                let need_barrier = !self.is_known_non_heap(val);
                dynasm!(self.ops
                    ; mov rax, Rq(ro)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => miss
                    ; mov ecx, Rd(ro)
                    ; mov r10, [rdi + hot_off]
                    ; lea r10, [r10 + rcx*8]
                    ; cmp DWORD [r10 + rcx*8], shape as i32
                    ; jne => miss
                    ; mov r10, [BYTE r10 + rcx*8 + HOT_VALS_DISP]
                );
                if let Some(uk) = self.d3_undo_slot(v) {
                    let uoff = self.d3_undo_base + 16 * uk as i32;
                    let undo_deopt = self.d3_deopt_transient.expect("D3 undo requires transient deopt");
                    self.emit_load_slot_disp(RAX, R10, 8 * slot as i32);
                    dynasm!(self.ops
                        ; mov [rsp + uoff + 8], rax
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; je => undo_deopt
                        ; mov DWORD [rsp + uoff], ecx
                    );
                }
                self.emit_store_slot_disp(R10, 8 * slot as i32, rv);
                if need_barrier {
                    let barrier = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        // A primitive needs no barrier.
                        ; mov rax, Rq(rv)
                        ; mov rcx, rax
                        ; shr rcx, 48
                        ; cmp ecx, 0x7FFD
                        ; je => barrier
                    );
                    self.deferred_cold.push(ColdTask::StoreBarrierNoVol {
                        lbl: barrier,
                        done,
                        obj: Some(obj),
                    });
                }
                dynasm!(self.ops ; => done);
                if self.d3_deopt.is_none() {
                    self.deferred_cold.push(ColdTask::SetPropSlow {
                        lbl: miss,
                        done,
                        obj,
                        val,
                        s,
                        ip,
                        packed,
                        ways_len: 1,
                    });
                    self.invalidate_window_state(s);
                }
            }
            Op::SetPropPoly {
                obj,
                val,
                ways,
                ip,
                packed,
            } => {
                let s = i.fs.expect("a store has a frame state");
                let ro = self.gpr(obj, RDX);
                let rv = self.gpr(val, R11);
                let miss = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                let after_store = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov rax, Rq(ro)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => miss
                    ; mov ecx, Rd(ro)
                    ; mov r10, [rdi + hot_off]
                    ; add rcx, rcx
                    ; mov eax, DWORD [r10 + rcx*8]
                    ; mov r10, [BYTE r10 + rcx*8 + HOT_VALS_DISP]
                );
                let slot_arms = self.emit_slot_arms(&ways, miss, false);
                for (k, &(slot, arm)) in slot_arms.iter().enumerate() {
                    dynasm!(self.ops ; => arm);
                    self.emit_store_slot_disp(R10, 8 * slot as i32, rv);
                    if k + 1 < slot_arms.len() {
                        dynasm!(self.ops ; jmp => after_store);
                    }
                }
                let need_barrier = !self.is_known_non_heap(val);
                dynasm!(self.ops ; => after_store);
                if need_barrier {
                    let barrier = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov rax, Rq(rv)
                        ; mov rcx, rax
                        ; shr rcx, 48
                        ; cmp ecx, 0x7FFD
                        ; je => barrier
                    );
                    self.deferred_cold.push(ColdTask::StoreBarrierNoVol {
                        lbl: barrier,
                        done,
                        obj: Some(obj),
                    });
                }
                dynasm!(self.ops ; => done);
                if self.d3_deopt.is_none() {
                    self.deferred_cold.push(ColdTask::SetPropSlow {
                        lbl: miss,
                        done,
                        obj,
                        val,
                        s,
                        ip,
                        packed,
                        ways_len: ways.len() as u8,
                    });
                    self.invalidate_window_state(s);
                }
            }
            Op::SetPropAdd {
                obj,
                val,
                ip,
                packed,
            } => {
                let s = i.fs.expect("a write has a frame state");
                let name = (packed >> 32) as u32;
                let key_id = self.prop_key_id(name);
                if let Some(&(ic_site, _)) = self
                    .f
                    .ic_sites
                    .get(&ip)
                    .filter(|_| !crate::vm::icstats_enabled() && key_id != 0)
                {
                    let ro = self.gpr(obj, RDX);
                    let rv = self.gpr(val, 8);
                    let mega_addr = self.mega_set_addr(false);
                    let packed_fn = ((f.func_id as u64) << 32) | name as u64;
                    let miss = self.ops.new_dynamic_label();
                    let done = self.ops.new_dynamic_label();
                    if ro == 8 && rv == RDX {
                        dynasm!(self.ops ; xchg rdx, r8);
                    } else if ro == 8 {
                        dynasm!(self.ops
                            ; mov rdx, r8
                            ; mov r8, Rq(rv)
                        );
                    } else {
                        if rv != 8 {
                            dynasm!(self.ops ; mov r8, Rq(rv));
                        }
                        if ro != RDX {
                            dynasm!(self.ops ; mov rdx, Rq(ro));
                        }
                    }
                    dynasm!(self.ops
                        ; mov r9, QWORD packed_fn as i64
                        ; mov QWORD [rsp + 32], ic_site as i32
                        ; mov ecx, key_id as i32
                        ; mov r10, QWORD mega_addr
                        ; call r10
                        ; test rax, rax
                        ; jnz => miss
                        ; => done
                    );
                    self.deferred_cold.push(ColdTask::SetPropAddSlow {
                        lbl: miss,
                        done,
                        s,
                        ip,
                        packed,
                    });
                    self.invalidate_window_state(s);
                } else {
                    self.write_state_full(s);
                    self.call_written(crate::vm::jit_set_prop_slow as *const () as u64, ip, packed, 0);
                }
            }
            Op::UpvalGet(idx) => {
                let (d, st) = self.dst_gpr(v);
                if f.upval_vals {
                    if self.d3_deopt.is_some() {
                        // D3 mode pins pre-scaled closure offset/pointer in `rbx`.
                        self.emit_d3_load_upval_val(idx, d);
                    } else if let Some((_, _, _, slot)) = self.window_predicate.filter(|p| p.1 == v) {
                        dynasm!(self.ops ; mov Rq(d), [rsp + slot]);
                    } else {
                        let stub = self.use_stub(fs);
                        if let Some((_, _, _, slot)) = self.window_predicate.filter(|_| self.window_self.is_some()) {
                            dynasm!(self.ops ; mov rax, [rsp + slot + 8]);
                        } else {
                            let act = crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32;
                            dynasm!(self.ops ; mov rax, [rdi + act]);
                        }
                        dynasm!(self.ops ; test rax, rax ; jz => stub);
                        if let Some((_, _, right, slot)) = self.window_predicate.filter(|p| p.0 == v) {
                            // Both values are immutable captures in the same live closure.
                            // Save the tagged value and identity only. Reload the actual
                            // entry and check the slow flags after the first call.
                            let layout = crate::heap::closure_layout().unwrap();
                            let left = (layout.vals_off + i32::from(idx) * 8) as i8;
                            dynasm!(self.ops
                                ; mov eax, eax
                                ; shl rax, 6
                                ; add rax, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
                                ; mov rcx, [BYTE rax + right]
                                ; mov Rq(d), [BYTE rax + left]
                            );
                            save_right_predicate(&mut self.ops, slot);
                        } else {
                            super::super::emit_misc::emit_load_upval_val(&mut self.ops, 0, idx, d);
                        }
                    }
                } else {
                    let stub = self.use_stub(fs);
                    let mirror = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                    if self.d3_deopt.is_some() {
                        // D3 mode pins the callee's encoded `upvals_mirror` word in `rbx`.
                        super::super::emit_misc::emit_load_upval_cell(
                            &mut self.ops,
                            3,
                            f.upval_count as usize,
                            idx,
                            0,
                        );
                        dynasm!(self.ops
                            ; mov rcx, [rdi + mirror]
                            ; mov Rq(d), [rcx + rax * 8]
                            ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                            ; cmp Rq(d), rax
                            ; je => stub
                        );
                    } else {
                        let act = crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32;
                        dynasm!(self.ops
                            // The running closure's cells (none: the interpreter's).
                            ; mov rax, [rdi + act]
                            ; test rax, rax
                            ; jz => stub
                        );
                        super::super::emit_misc::emit_load_upval_cell(
                            &mut self.ops,
                            0,
                            f.upval_count as usize,
                            idx,
                            0,
                        );
                        dynasm!(self.ops
                            ; mov rcx, [rdi + mirror]
                            ; mov Rq(d), [rcx + rax * 8]
                            ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                            ; cmp Rq(d), rax
                            ; je => stub
                        );
                    }
                }
                self.done_gpr(d, st);
            }
            Op::StoreGlobal(idx, x) => {
                let stub = self.use_stub(fs);
                let rx = self.gpr(x, RDX);
                let base = crate::vm::host_api::JIT_GLOBALS_RAW_OFFSET as i32;
                let off = 8 * idx as i32;
                dynasm!(self.ops
                    // The slot, as Tier C writes it (routes are checked at
                    // entry, and a change since is the interpreter's:
                    // `Vm::jit_route_dirty`); one in its TDZ or never made
                    // is the interpreter's to write.
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_ROUTE_DIRTY_OFFSET as i32], 0
                    ; jne => stub
                    ; mov rax, [rdi + base]
                    ; mov rcx, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp [rax + off], rcx
                    ; je => stub
                    ; mov [rax + off], Rq(rx)
                );
            }
            Op::MathGuard { recv, gidx, op } => {
                let stub = self.use_stub(fs);
                let g = f.math.expect("a Math guard has the intrinsic Math");
                let (bits, ver, slot) = (
                    g.op_callee_bits[op as usize],
                    g.op_callee_ver[op as usize],
                    g.op_slot[op as usize],
                );
                match recv {
                    Some(o) => {
                        let ro = self.gpr(o, RDX);
                        dynasm!(self.ops ; mov rax, Rq(ro));
                    }
                    None => {
                        let base = crate::vm::host_api::JIT_GLOBALS_RAW_OFFSET as i32;
                        dynasm!(self.ops
                            // `Math` by its slot, while that is its route.
                            ; cmp BYTE [rdi + crate::vm::host_api::JIT_ROUTE_DIRTY_OFFSET as i32], 0
                            ; jne => stub
                            ; mov rax, [rdi + base]
                            ; mov rax, [rax + 8 * gidx as i32]
                        );
                    }
                }
                let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
                dynasm!(self.ops
                    // The intrinsic `Math`, its shape as it was...
                    ; mov r10, QWORD g.receiver_bits as i64
                    ; cmp rax, r10
                    ; jne => stub
                    ; mov ecx, eax
                    ; mov r11, [rdi + versions]
                    ; cmp DWORD [r11 + rcx * 4], g.receiver_ver as i32
                    ; jne => stub
                    // ...holding the intrinsic method.
                    ; mov rcx, QWORD g.receiver_vals as i64
                    ; mov rax, [rcx + (slot as i32) * 8]
                    ; mov r10, QWORD bits as i64
                    ; cmp rax, r10
                    ; jne => stub
                    ; mov ecx, eax
                    ; cmp DWORD [r11 + rcx * 4], ver as i32
                    ; jne => stub
                );
            }
            Op::GuardCallee { v: x, op } => {
                let stub = self.use_stub(fs);
                let g = f.math.expect("a Math guard has the intrinsic Math");
                let rx = self.gpr(x, RDX);
                let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov r10, QWORD g.op_callee_bits[op as usize] as i64
                    ; cmp Rq(rx), r10
                    ; jne => stub
                    ; mov ecx, Rd(rx)
                    ; mov r11, [rdi + versions]
                    ; cmp DWORD [r11 + rcx * 4], g.op_callee_ver[op as usize] as i32
                    ; jne => stub
                );
            }
            Op::GuardBits { v: x, bits, ip, inlined } => {
                let s = i.fs.expect("GuardBits has a frame state");
                let bail = if inlined {
                    self.use_stub(fs)
                } else {
                    self.add_plain_bail(s, ip)
                };
                let rx = self.gpr(x, RDX);
                dynasm!(self.ops
                    ; mov r10, QWORD bits as i64
                    ; cmp Rq(rx), r10
                    ; jne => bail
                );
            }
            Op::MathF1(op, a) => {
                let xa = self.xmm(a, X1);
                let (d, st) = self.dst_xmm(v);
                match op {
                    MathFn::Sqrt => dynasm!(self.ops ; sqrtsd Rx(d), Rx(xa)),
                    MathFn::Abs => dynasm!(self.ops
                        ; movq rax, Rx(xa)
                        ; btr rax, 63
                        ; movq Rx(d), rax
                    ),
                    // roundsd's immediate: bit 3 keeps the precision
                    // exception quiet, bits 0-1 the mode.
                    MathFn::Floor => dynasm!(self.ops ; roundsd Rx(d), Rx(xa), 9),
                    MathFn::Ceil => dynasm!(self.ops ; roundsd Rx(d), Rx(xa), 10),
                    MathFn::Trunc => dynasm!(self.ops ; roundsd Rx(d), Rx(xa), 11),
                    _ => unreachable!("not a one-instruction Math op: {op:?}"),
                }
                self.done_xmm(d, st);
            }
            Op::MathCall1(op, a) => {
                let xa = self.xmm(a, X1);
                dynasm!(self.ops
                    ; movq rdx, Rx(xa)
                    ; mov ecx, op as i32
                    ; mov rax, QWORD crate::vm::jit_math_unary as *const () as i64
                    ; call rax
                );
                let (d, st) = self.dst_xmm(v);
                dynasm!(self.ops ; movq Rx(d), rax);
                self.done_xmm(d, st);
            }
            Op::MathCall2(op, a, b) => {
                let xa = self.xmm(a, X1);
                let xb = self.xmm(b, X2);
                dynasm!(self.ops
                    ; movq rdx, Rx(xa)
                    ; movq r8, Rx(xb)
                    ; mov ecx, op as i32
                    ; mov rax, QWORD crate::vm::jit_math_two as *const () as i64
                    ; call rax
                );
                let (d, st) = self.dst_xmm(v);
                dynasm!(self.ops ; movq Rx(d), rax);
                self.done_xmm(d, st);
            }
            Op::ImulI(a, b) => {
                let ra = self.gpr(a, RDX);
                let rb = self.gpr(b, R11);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov eax, Rd(ra)
                    ; imul eax, Rd(rb)
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::ModF(a, b) => {
                let xa = self.xmm(a, X1);
                let xb = self.xmm(b, X2);
                let (d, st) = self.dst_xmm(v);
                let slow = self.ops.new_dynamic_label();
                let conv = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    // Two integral Numbers, a divisor neither 0 nor -1: the
                    // integer remainder, which has the dividend's sign.
                    ; cvttsd2si rax, Rx(xa)
                    ; cvttsd2si rcx, Rx(xb)
                    ; test rcx, rcx
                    ; jz => slow
                    ; cmp rcx, -1
                    ; je => slow
                    ; cvtsi2sd xmm0, rax
                    ; ucomisd xmm0, Rx(xa)
                    ; jp => slow
                    ; jne => slow
                    ; cvtsi2sd xmm0, rcx
                    ; ucomisd xmm0, Rx(xb)
                    ; jp => slow
                    ; jne => slow
                    ; cqo
                    ; idiv rcx
                    ; test rdx, rdx
                    ; jnz => conv
                    // A zero remainder of a negative dividend is -0.
                    ; movq rax, Rx(xa)
                    ; test rax, rax
                    ; js => slow
                    ; => conv
                    ; cvtsi2sd Rx(d), rdx
                    ; => done
                );
                self.deferred_cold.push(ColdTask::ModFSlow {
                    lbl: slow,
                    done,
                    a,
                    b,
                    d,
                });
                self.done_xmm(d, st);
            }
            // HotMirror entries span two words. Double the zero-extended
            // index in parallel with loading the table base. Keep it 64-bit
            // so the high bit of the original u32 index is not lost.
            Op::ShapeVals { obj, shape } => {
                let stub = self.use_stub(fs);
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov rax, Rq(ro)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => stub
                    ; mov ecx, Rd(ro)
                    ; mov r11, [rdi + hot_off]
                    ; add rcx, rcx
                    ; cmp DWORD [r11 + rcx*8], shape as i32
                    ; jne => stub
                    ; mov Rq(d), [BYTE r11 + rcx*8 + HOT_VALS_DISP]
                );
                self.done_gpr(d, st);
            }
            Op::TryShapeVals { obj, shape } => {
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                dynasm!(self.ops
                    // Save the tag and index before clearing d, which can alias ro.
                    ; mov rax, Rq(ro)
                    ; mov ecx, Rd(ro)
                    ; xor Rd(d), Rd(d)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne BYTE > tsv_done
                    ; mov r11, [rdi + hot_off]
                    ; add rcx, rcx
                    ; cmp DWORD [r11 + rcx*8], shape as i32
                    ; jne BYTE > tsv_done
                    ; mov Rq(d), [BYTE r11 + rcx*8 + HOT_VALS_DISP]
                    ; tsv_done:
                );
                self.done_gpr(d, st);
            }
            Op::ReadD3EvictGen => {
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov Rd(d), DWORD [rdi + crate::vm::host_api::JIT_D3_EVICT_GEN_OFFSET as i32]
                );
                self.done_gpr(d, st);
            }
            Op::TryD3Target(callee) => {
                use crate::vm::host_api::{
                    JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET,
                    JIT_HOT_MIRROR_RAW_OFFSET,
                };
                let rc = self.gpr(callee, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov rax, Rq(rc)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne > td3_miss
                    ; mov ecx, Rd(rc)
                    ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                    ; add rcx, rcx
                    ; mov eax, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
                    ; cmp eax, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
                    ; jae > td3_miss
                    ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
                    ; mov Rq(d), [r11 + rax * 8]
                    ; jmp > td3_done
                    ; td3_miss:
                    ; xor Rd(d), Rd(d)
                    ; td3_done:
                );
                self.done_gpr(d, st);
            }
            Op::HotVals(obj) => {
                let (d, st) = self.dst_gpr(v);
                // Only an immediately preceding GuardClass in this block leaves
                // the exact mirror address live. A stress check may use scratch.
                if guarded_obj != Some(obj) || fs.is_some() {
                    let ro = self.gpr(obj, RDX);
                    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                    dynasm!(self.ops
                        ; mov ecx, Rd(ro)
                        ; mov r11, [rdi + hot_off]
                        ; add rcx, rcx
                    );
                }
                dynasm!(self.ops ; mov Rq(d), [BYTE r11 + rcx*8 + HOT_VALS_DISP]);
                self.done_gpr(d, st);
            }
            Op::LoadSlot { vals, slot } => {
                let rv = self.gpr(vals, RDX);
                let (d, st) = self.dst_gpr(v);
                self.emit_load_slot_disp(d, rv, 8 * slot as i32);
                self.done_gpr(d, st);
            }
            Op::LoadSlotOrSlow { vals, obj, slot, slow } => {
                let rv = self.gpr(vals, RDX);
                let (d, st) = self.dst_gpr(v);
                let off = 8 * slot as i32;
                let miss = match slow {
                    PropSlow::Deopt => self.use_stub(fs),
                    PropSlow::Top { .. } | PropSlow::InlineMega { .. } => self.ops.new_dynamic_label(),
                };
                dynasm!(self.ops
                    ; test Rq(rv), Rq(rv)
                    ; jz => miss
                );
                self.emit_load_slot_disp(d, rv, off);
                match slow {
                    PropSlow::Deopt => {}
                    PropSlow::Top { ip, packed } => {
                        let done = self.ops.new_dynamic_label();
                        let slow_done = self.poly_slow_done.take().unwrap_or(done);
                        dynasm!(self.ops ; => done);
                        if let Some(d3_deopt) = self.d3_deopt {
                            let name = (packed >> 32) as u32;
                            let key_id = self.prop_key_id(name);
                            self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                                lbl: miss,
                                done: slow_done,
                                obj,
                                d,
                                stub: d3_deopt,
                                try_mega: key_id != 0,
                                d3_getter: key_id != 0,
                                getter_lbl: None,
                                key_id,
                                callee_fid: f.func_id,
                                callee_ip: ip,
                                name,
                                ways_len: 1,
                            });
                        } else {
                            let s = i.fs.expect("a read has a frame state");
                            self.deferred_cold.push(ColdTask::GetPropSlow {
                                lbl: miss,
                                done: slow_done,
                                obj,
                                d,
                                s,
                                ip,
                                packed,
                                ways_len: 1,
                            });
                            self.invalidate_window_state(s);
                        }
                    }
                    PropSlow::InlineMega {
                        key_id,
                        callee_fid,
                        callee_ip,
                        name,
                    } => {
                        let stub = self.use_stub(fs);
                        let done = self.ops.new_dynamic_label();
                        let slow_done = self.poly_slow_done.take().unwrap_or(done);
                        dynasm!(self.ops ; => done);
                        self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                            lbl: miss,
                            done: slow_done,
                            obj,
                            d,
                            stub,
                            try_mega: true,
                            d3_getter: super::opt_d3_enabled(),
                            getter_lbl: None,
                            key_id,
                            callee_fid,
                            callee_ip,
                            name,
                            ways_len: 1,
                        });
                    }
                }
                self.done_gpr(d, st);
            }
            Op::StoreSlot { vals, obj, val, slot } => {
                let rv = self.gpr(vals, RDX);
                let rx = self.gpr(val, R11);
                if let Some(uk) = self.d3_undo_slot(v) {
                    let ro = self.gpr(obj, R10);
                    let uoff = self.d3_undo_base + 16 * uk as i32;
                    let undo_deopt = self.d3_deopt_transient.expect("D3 undo requires transient deopt");
                    self.emit_load_slot_disp(RAX, rv, 8 * slot as i32);
                    dynasm!(self.ops
                        ; mov [rsp + uoff + 8], rax
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; je => undo_deopt
                        ; mov DWORD [rsp + uoff], Rd(ro)
                    );
                }
                self.emit_store_slot_disp(rv, 8 * slot as i32, rx);
                if !self.is_known_non_heap(val) {
                    let barrier = self.ops.new_dynamic_label();
                    let done = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        // A primitive needs no barrier.
                        ; mov rax, Rq(rx)
                        ; mov rcx, rax
                        ; shr rcx, 48
                        ; cmp ecx, 0x7FFD
                        ; je => barrier
                        ; => done
                    );
                    self.deferred_cold.push(ColdTask::StoreBarrierNoVol {
                        lbl: barrier,
                        done,
                        obj: Some(obj),
                    });
                }
            }
            Op::StoreSlotOrSlow {
                vals,
                obj,
                val,
                slot,
                ip,
                packed,
            } => {
                let s = i.fs.expect("a store has a frame state");
                let rvals = self.gpr(vals, RDX);
                let rval = self.gpr(val, R11);
                let miss = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; test Rq(rvals), Rq(rvals)
                    ; jz => miss
                );
                if let Some(uk) = self.d3_undo_slot(v) {
                    let ro = self.gpr(obj, R10);
                    let uoff = self.d3_undo_base + 16 * uk as i32;
                    let undo_deopt = self.d3_deopt_transient.expect("D3 undo requires transient deopt");
                    self.emit_load_slot_disp(RAX, rvals, (slot as i32) * 8);
                    dynasm!(self.ops
                        ; mov [rsp + uoff + 8], rax
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; je => undo_deopt
                        ; mov DWORD [rsp + uoff], Rd(ro)
                    );
                }
                self.emit_store_slot_disp(rvals, (slot as i32) * 8, rval);
                if !self.is_known_non_heap(val) {
                    let barrier = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        // A primitive needs no barrier.
                        ; mov rax, Rq(rval)
                        ; mov rcx, rax
                        ; shr rcx, 48
                        ; cmp ecx, 0x7FFD
                        ; je => barrier
                    );
                    self.deferred_cold.push(ColdTask::StoreBarrierNoVol {
                        lbl: barrier,
                        done,
                        obj: Some(obj),
                    });
                }
                dynasm!(self.ops ; => done);
                if self.d3_deopt.is_none() {
                    self.deferred_cold.push(ColdTask::SetPropSlow {
                        lbl: miss,
                        done,
                        obj,
                        val,
                        s,
                        ip,
                        packed,
                        ways_len: 1,
                    });
                    self.invalidate_window_state(s);
                }
            }
            Op::GetPropShape { obj, shape, slot, slow } => {
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                let off = 8 * slot as i32;
                let miss = match slow {
                    PropSlow::Deopt => self.use_stub(fs),
                    PropSlow::Top { .. } | PropSlow::InlineMega { .. } => self.ops.new_dynamic_label(),
                };
                dynasm!(self.ops
                    ; mov rax, Rq(ro)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => miss
                    ; mov ecx, Rd(ro)
                    ; mov r11, [rdi + hot_off]
                    ; add rcx, rcx
                    ; cmp DWORD [r11 + rcx*8], shape as i32
                    ; jne => miss
                    ; mov r11, [BYTE r11 + rcx*8 + HOT_VALS_DISP]
                );
                self.emit_load_slot_disp(d, R11, off);
                match slow {
                    PropSlow::Deopt => {}
                    PropSlow::Top { ip, packed } => {
                        let done = self.ops.new_dynamic_label();
                        let slow_done = self.poly_slow_done.take().unwrap_or(done);
                        dynasm!(self.ops ; => done);
                        if let Some(d3_deopt) = self.d3_deopt {
                            let name = (packed >> 32) as u32;
                            let key_id = self.prop_key_id(name);
                            self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                                lbl: miss,
                                done: slow_done,
                                obj,
                                d,
                                stub: d3_deopt,
                                try_mega: key_id != 0,
                                d3_getter: key_id != 0,
                                getter_lbl: None,
                                key_id,
                                callee_fid: f.func_id,
                                callee_ip: ip,
                                name,
                                ways_len: 1,
                            });
                        } else {
                            let s = i.fs.expect("a read has a frame state");
                            self.deferred_cold.push(ColdTask::GetPropSlow {
                                lbl: miss,
                                done: slow_done,
                                obj,
                                d,
                                s,
                                ip,
                                packed,
                                ways_len: 1,
                            });
                            self.invalidate_window_state(s);
                        }
                    }
                    PropSlow::InlineMega {
                        key_id,
                        callee_fid,
                        callee_ip,
                        name,
                    } => {
                        let stub = self.use_stub(fs);
                        let done = self.ops.new_dynamic_label();
                        let slow_done = self.poly_slow_done.take().unwrap_or(done);
                        dynasm!(self.ops ; => done);
                        self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                            lbl: miss,
                            done: slow_done,
                            obj,
                            d,
                            stub,
                            try_mega: true,
                            d3_getter: super::opt_d3_enabled(),
                            getter_lbl: None,
                            key_id,
                            callee_fid,
                            callee_ip,
                            name,
                            ways_len: 1,
                        });
                    }
                }
                self.done_gpr(d, st);
            }
            Op::Length { obj, ip, packed, pure_deopt } => {
                let s = i.fs.expect("a read has a frame state");
                let is_i32 = self.rep(v) == Rep::I32;
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                let arr_raw = crate::vm::host_api::JIT_ARR_MIRROR_RAW_OFFSET as i32;
                let arr_len = crate::vm::host_api::JIT_ARR_MIRROR_LEN_OFFSET as i32;
                let hot_raw = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                let hot_len = crate::vm::host_api::JIT_HOT_MIRROR_LEN_OFFSET as i32;
                let upvals_raw = crate::vm::host_api::JIT_UPVALS_MIRROR_RAW_OFFSET as i32;
                let this_raw = crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32;
                let slow = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                if super::opt_str_len_fast_enabled() && self.is_str_hinted(obj) {
                    let arr_chk = self.ops.new_dynamic_label();
                    let empty_or_slow = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        // String-first inline `.length` (for `str` receivers also
                        // used by charCodeAt / string ops): zero taken branches and
                        // no `arr_mirror` touch on flat non-empty strings.
                        ; mov rax, Rq(ro)
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => slow
                        ; mov ecx, Rd(ro)
                        ; mov r10, [rdi + hot_raw]
                        ; lea r10, [r10 + rcx * 8]
                        ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                        ; jne => arr_chk
                        ; mov r10, [rdi + upvals_raw]
                        ; cmp QWORD [r10 + rcx * 8], 0
                        ; je => empty_or_slow
                        ; mov r10, [rdi + this_raw]
                        ; mov r10, [r10 + rcx * 8]
                    );
                    if is_i32 {
                        dynasm!(self.ops
                            ; cmp r10, i32::MAX
                            ; ja => slow
                            ; mov Rd(d), r10d
                            ; jmp => done
                        );
                    } else {
                        dynasm!(self.ops
                            ; mov rax, QWORD TAG_INT as i64
                            ; or rax, r10
                            ; mov Rq(d), rax
                            ; jmp => done
                        );
                    }
                    dynasm!(self.ops
                        ; => empty_or_slow
                        ; cmp ecx, crate::heap::INTERN_EMPTY as i32
                        ; jne => slow
                    );
                    if is_i32 {
                        dynasm!(self.ops
                            ; xor Rd(d), Rd(d)
                            ; jmp => done
                        );
                    } else {
                        dynasm!(self.ops
                            ; mov Rq(d), QWORD TAG_INT as i64
                            ; jmp => done
                        );
                    }
                    dynasm!(self.ops
                        ; => arr_chk
                        ; cmp ecx, [rdi + arr_len]
                        ; jae => slow
                        ; mov r10, [rdi + arr_raw]
                        ; mov r11d, ecx
                        ; shl r11, 4
                        ; add r10, r11
                        ; cmp QWORD [r10], 0
                        ; je => slow
                        ; mov r10, [r10 + 8]
                        ; cmp r10, i32::MAX
                        ; ja => slow
                    );
                    if is_i32 {
                        dynasm!(self.ops
                            ; mov Rd(d), r10d
                            ; => done
                        );
                    } else {
                        dynasm!(self.ops
                            ; mov rax, QWORD TAG_INT as i64
                            ; or rax, r10
                            ; mov Rq(d), rax
                            ; => done
                        );
                    }
                } else {
                    let (str_chk, empty_str) = (
                        self.ops.new_dynamic_label(),
                        self.ops.new_dynamic_label(),
                    );
                    dynasm!(self.ops
                        // Fast inline `.length`: dense Array (`arr_mirror`), empty
                        // string (`INTERN_EMPTY`), or pinned flat String (`hot_mirror`
                        // + `upvals_mirror != 0` -> `this_mirror[idx]`).
                        ; mov rax, Rq(ro)
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => slow
                        ; mov ecx, Rd(ro)
                        ; cmp ecx, [rdi + arr_len]
                        ; jae => str_chk
                        ; mov r10, [rdi + arr_raw]
                        ; mov r11d, ecx
                        ; shl r11, 4
                        ; add r10, r11
                        ; cmp QWORD [r10], 0
                        ; je => str_chk
                        ; mov r10, [r10 + 8]
                        ; cmp r10, i32::MAX
                        ; ja => slow
                    );
                    if is_i32 {
                        dynasm!(self.ops
                            ; mov Rd(d), r10d
                            ; jmp => done
                        );
                    } else {
                        dynasm!(self.ops
                            ; mov rax, QWORD TAG_INT as i64
                            ; or rax, r10
                            ; mov Rq(d), rax
                            ; jmp => done
                        );
                    }
                    if super::opt_str_len_fast_enabled() {
                        dynasm!(self.ops
                            ; => str_chk
                            ; mov r10, [rdi + hot_raw]
                            ; lea r10, [r10 + rcx * 8]
                            ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                            ; jne => slow
                            ; mov r10, [rdi + upvals_raw]
                            ; cmp QWORD [r10 + rcx * 8], 0
                            ; je => empty_str
                            ; mov r10, [rdi + this_raw]
                            ; mov r10, [r10 + rcx * 8]
                        );
                        if is_i32 {
                            dynasm!(self.ops
                                ; cmp r10, i32::MAX
                                ; ja => slow
                                ; mov Rd(d), r10d
                                ; jmp => done
                                ; => empty_str
                                ; cmp ecx, crate::heap::INTERN_EMPTY as i32
                                ; jne => slow
                                ; xor Rd(d), Rd(d)
                                ; => done
                            );
                        } else {
                            dynasm!(self.ops
                                ; mov rax, QWORD TAG_INT as i64
                                ; or rax, r10
                                ; mov Rq(d), rax
                                ; jmp => done
                                ; => empty_str
                                ; cmp ecx, crate::heap::INTERN_EMPTY as i32
                                ; jne => slow
                                ; mov Rq(d), QWORD TAG_INT as i64
                                ; => done
                            );
                        }
                    } else {
                        dynasm!(self.ops
                            ; => str_chk
                            ; cmp ecx, crate::heap::INTERN_EMPTY as i32
                            ; je => empty_str
                            ; cmp ecx, [rdi + hot_len]
                            ; jae => slow
                            ; mov r10, [rdi + hot_raw]
                            ; mov r11d, ecx
                            ; shl r11, 4
                            ; cmp DWORD [BYTE r10 + r11 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                            ; jne => slow
                            ; mov r10, [rdi + upvals_raw]
                            ; cmp QWORD [r10 + rcx * 8], 0
                            ; je => slow
                            ; mov r10, [rdi + this_raw]
                            ; mov r10, [r10 + rcx * 8]
                        );
                        if is_i32 {
                            dynasm!(self.ops
                                ; cmp r10, i32::MAX
                                ; ja => slow
                                ; mov Rd(d), r10d
                                ; jmp => done
                                ; => empty_str
                                ; xor Rd(d), Rd(d)
                                ; => done
                            );
                        } else {
                            dynasm!(self.ops
                                ; mov rax, QWORD TAG_INT as i64
                                ; or rax, r10
                                ; mov Rq(d), rax
                                ; jmp => done
                                ; => empty_str
                                ; mov Rq(d), QWORD TAG_INT as i64
                                ; => done
                            );
                        }
                    }
                }
                let pure_deopt = pure_deopt || self.d3_deopt.is_some();
                self.deferred_cold.push(ColdTask::LengthSlow {
                    lbl: slow,
                    done,
                    obj,
                    d,
                    s,
                    ip,
                    packed,
                    pure_deopt,
                    is_i32,
                });
                if !pure_deopt {
                    self.invalidate_window_state(s);
                }
                self.done_gpr(d, st);
            }
            Op::CharCodeStr(obj) | Op::GuardCharCodeStr(obj) => {
                use crate::vm::host_api::{
                    JIT_HOT_MIRROR_RAW_OFFSET,
                    JIT_STR_PROTO_CCA_FN_BITS_OFFSET, JIT_STR_PROTO_CCA_SLOT_PTR_OFFSET,
                    JIT_STR_PROTO_FLAGS_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET,
                };
                let guarded = matches!(i.op, Op::GuardCharCodeStr(_));
                let fail = if guarded { self.use_stub(fs) } else { self.ops.new_dynamic_label() };
                let pin = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                debug_assert_ne!(ro, d, "the pin helper needs the original receiver");
                // Only flat strings have a readable string mirror. Its two
                // slow values are 0 and 1; unsigned > 1 accepts both packed
                // ASCII (high bit set) and a pinned ASCII buffer.
                dynasm!(self.ops
                    ; mov r10, Rq(ro)
                    ; shr r10, 48
                    ; cmp r10d, 0x7FFD
                    ; jne => fail
                    ; mov ecx, Rd(ro)
                    ; test BYTE [rdi + JIT_STR_PROTO_FLAGS_OFFSET as i32], crate::heap::STR_PROTO_CCA_CLEAN as i8
                    ; jz => fail
                    ; mov r11, [rdi + JIT_STR_PROTO_CCA_SLOT_PTR_OFFSET as i32]
                    ; mov r10, [r11]
                    ; cmp r10, [rdi + JIT_STR_PROTO_CCA_FN_BITS_OFFSET as i32]
                    ; jne => fail
                    ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                    ; lea r10, [r10 + rcx * 8]
                    ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                    ; jne => pin
                    ; mov r10, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                    ; mov Rq(d), [r10 + rcx * 8]
                    ; cmp Rq(d), 1
                    ; jbe => pin
                    ; => done
                );
                self.deferred_cold.push(ColdTask::CharCodeStrPin {
                    lbl: pin,
                    done,
                    obj,
                    d,
                    fail,
                    guarded,
                });
                self.done_gpr(d, st);
            }
            Op::CharCodeAt { ptr, obj, idx } => {
                use crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET;
                let stub = self.use_stub(fs);
                let is_tagged = i.rep == Rep::Tagged;
                let (d, st) = self.dst_gpr(v);
                let slow = self.ops.new_dynamic_label();
                let chk_packed = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                self.index_to_rax(idx, slow);
                let rp = self.gpr(ptr, R11);
                dynasm!(self.ops
                    ; cmp Rq(rp), 1
                    ; jle => chk_packed
                );
                let ro = self.gpr(obj, RDX);
                if is_tagged {
                    let oob = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov ecx, Rd(ro)
                        ; mov r10, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; cmp rax, [r10 + rcx * 8]
                        ; jae => oob
                        ; movzx eax, BYTE [Rq(rp) + rax]
                        ; mov r10, QWORD TAG_INT as i64
                        ; or rax, r10
                        ; mov Rq(d), rax
                        ; jmp => done
                        ; => oob
                        ; mov Rq(d), QWORD QNAN as i64
                        ; => done
                    );
                } else {
                    dynasm!(self.ops
                        ; mov ecx, Rd(ro)
                        ; mov r10, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; cmp rax, [r10 + rcx * 8]
                        ; jae => slow
                        ; movzx Rd(d), BYTE [Rq(rp) + rax]
                        ; => done
                    );
                }
                self.deferred_cold.push(ColdTask::CharCodeAtSlow {
                    lbl: slow,
                    chk_packed,
                    done,
                    ptr,
                    obj,
                    idx,
                    d,
                    stub,
                    is_tagged,
                });
                self.done_gpr(d, st);
            }
            Op::StrCase {
                obj,
                upper,
                ip,
                packed,
                inlined,
            } => {
                use crate::vm::host_api::{
                    JIT_HOT_MIRROR_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
                    JIT_STR_PROTO_FLAGS_OFFSET, JIT_STR_PROTO_IDX_OFFSET,
                    JIT_UPVALS_MIRROR_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                };
                let s = i.fs.expect("StrCase has a frame state");
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                let slow = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                let done = self.ops.new_dynamic_label();
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let method_name = if upper { "toUpperCase" } else { "toLowerCase" };
                let fn_bits = if upper {
                    heap.str_to_upper_intrinsic_bits
                } else {
                    heap.str_to_lower_intrinsic_bits
                };
                let slot_ptr = super::super::emit_misc::str_proto_fast_index(method_name)
                    .map(|k| heap.str_proto_slot_ptrs[k])
                    .unwrap_or(0);
                if heap.str_proto_ver != u32::MAX && fn_bits != 0 && slot_ptr != 0 {
                    let chk_heap = self.ops.new_dynamic_label();
                    let unchanged = self.ops.new_dynamic_label();
                    let (swar_lo, swar_hi, ch_lo): (u64, u64, i32) = if upper {
                        (0x1F1F_1F1F_1F1F_1F1F, 0x0505_0505_0505_0505, b'a' as i32)
                    } else {
                        (0x3F3F_3F3F_3F3F_3F3F, 0x2525_2525_2525_2525, b'A' as i32)
                    };
                    dynasm!(self.ops
                        ; mov rax, Rq(ro)
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => slow
                    );
                    if heap.str_proto_setup_clean {
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_STR_PROTO_FLAGS_OFFSET as i32], crate::heap::STR_PROTO_SETUP_CLEAN as i8
                            ; jz => slow
                        );
                    } else {
                        dynasm!(self.ops
                            ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                            ; jne => slow
                            ; mov eax, DWORD [rdi + JIT_STR_PROTO_IDX_OFFSET as i32]
                            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                            ; cmp DWORD [r10 + rax * 4], heap.str_proto_ver as i32
                            ; jne => slow
                        );
                    }
                    dynasm!(self.ops
                        ; mov r10, QWORD slot_ptr as i64
                        ; mov rax, QWORD fn_bits as i64
                        ; cmp [r10], rax
                        ; jne => slow
                        ; mov ecx, Rd(ro)
                        ; cmp ecx, crate::heap::INTERN_EMPTY as i32
                        ; je => unchanged
                        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; lea r10, [r10 + rcx * 8]
                        ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                        ; jne => slow
                        ; mov r11, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                        ; mov r11, [r11 + rcx * 8]
                        ; test r11, r11
                        ; jns => chk_heap
                        // Each ASCII byte plus either bias fits in one byte.
                        // The sums differ in bit 7 exactly inside the letter range.
                        // The packed marker in bit 63 toggles both signs, so it
                        // cancels in the XOR and stays intact in r11.
                        ; mov rax, QWORD swar_lo as i64
                        ; add rax, r11
                        ; mov r10, QWORD swar_hi as i64
                        ; add r10, r11
                        ; xor rax, r10
                        ; mov r10, QWORD 0x8080_8080_8080_8080u64 as i64
                        ; and rax, r10
                        ; jz => unchanged
                        // A letter to convert. The 128 one-character ASCII
                        // strings are the heap's first 128 slots, each at
                        // its own code, so the other case of one of them is
                        // the slot 0x20 away: no call for `c.toUpperCase()`
                        // on the character a scan or a replace handed over.
                        ; cmp ecx, 128
                    );
                    #[cfg(not(feature = "safe-sandbox"))]
                    if crate::vm::opt_strcase_packed_swar_enabled() {
                        let one_char = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; jb => one_char
                            // 2..=8B flat ASCII SWAR case flip + `packed_ascii_slots` lookup (38C).
                            ; shr rax, 2
                            ; xor r11, rax
                        );
                        if super::opt_strict_eq_fid_first_enabled() {
                            dynasm!(self.ops
                                ; mov rdx, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
                                ; mov r10, [rdx + rcx * 8]
                                ; mov rax, QWORD 0x9e37_79b9_7f4a_7c15u64 as i64
                                ; imul rax, r11
                                ; shr rax, crate::heap::PACKED_ASCII_SLOTS_SHIFT as i8
                                ; mov rcx, [rdi + crate::vm::host_api::JIT_PACKED_ASCII_SLOTS_RAW_OFFSET as i32]
                                ; mov ecx, DWORD [rcx + rax * 4]
                                ; cmp [rdx + rcx * 8], r10
                                ; jne => slow
                                ; mov rax, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                ; cmp [rax + rcx * 8], r11
                                ; jne => slow
                            );
                        } else {
                            dynasm!(self.ops
                                ; mov r10, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
                                ; mov r10, [r10 + rcx * 8]
                                ; mov rax, QWORD 0x9e37_79b9_7f4a_7c15u64 as i64
                                ; imul rax, r11
                                ; shr rax, crate::heap::PACKED_ASCII_SLOTS_SHIFT as i8
                                ; mov rdx, [rdi + crate::vm::host_api::JIT_PACKED_ASCII_SLOTS_RAW_OFFSET as i32]
                                ; mov ecx, DWORD [rdx + rax * 4]
                                ; mov rax, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                ; cmp [rax + rcx * 8], r11
                                ; jne => slow
                                ; mov rax, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
                                ; cmp [rax + rcx * 8], r10
                                ; jne => slow
                            );
                        }
                        dynasm!(self.ops
                            ; mov rax, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; lea rax, [rax + rcx * 8]
                            ; cmp DWORD [BYTE rax + rcx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                            ; jne => slow
                            ; mov rax, QWORD (0x7FFDu64 << 48) as i64
                            ; or rax, rcx
                            ; mov Rq(d), rax
                            ; jmp => done
                            ; => one_char
                        );
                    } else {
                        dynasm!(self.ops ; jae => slow);
                    }
                    #[cfg(feature = "safe-sandbox")]
                    dynasm!(self.ops ; jae => slow);
                    dynasm!(self.ops
                        ; xor ecx, 0x20
                        ; mov rax, QWORD (0x7FFDu64 << 48) as i64
                        ; or rax, rcx
                        ; mov Rq(d), rax
                        ; jmp => done
                        ; => unchanged
                        ; mov Rq(d), Rq(ro)
                        ; => done
                    );
                    self.deferred_cold.push(ColdTask::StrCaseHeapScan {
                        lbl: chk_heap,
                        slow,
                        unchanged,
                        ch_lo,
                    });
                } else {
                    dynasm!(self.ops ; jmp => slow ; => done);
                }
                if self.d3_deopt.is_none() {
                    self.deferred_cold.push(ColdTask::StrCaseSlow {
                        lbl: slow,
                        done,
                        obj,
                        upper,
                        d,
                        s,
                        ip,
                        packed,
                        inlined,
                    });
                    if !inlined {
                        self.invalidate_window_state(s);
                    }
                }
                self.done_gpr(d, st);
            }
            Op::GetPropPoly { obj, ways, slow } => {
                let s = i.fs.expect("a read has a frame state");
                let ro = self.gpr(obj, RDX);
                let (d, st) = self.dst_gpr(v);
                let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                let miss = match slow {
                    PropSlow::Deopt => self.use_stub(fs),
                    PropSlow::Top { .. } | PropSlow::InlineMega { .. } => self.ops.new_dynamic_label(),
                };
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(ro)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => miss
                    ; mov ecx, Rd(ro)
                    ; mov r11, [rdi + hot_off]
                    // Scale the zero-extended heap index independently of
                    // the mirror base load, as for a single shape.
                    ; add rcx, rcx
                    ; mov eax, DWORD [r11 + rcx*8]
                    // Read the two mirror fields together. Only dereference
                    // the values pointer after a shape has matched.
                    ; mov r10, [BYTE r11 + rcx*8 + HOT_VALS_DISP]
                );
                let slot_arms = self.emit_slot_arms(&ways, miss, false);
                for (k, &(slot, arm)) in slot_arms.iter().enumerate() {
                    if slot == crate::codegen::SHAPE_PAIR_ABSENT_SLOT {
                        use crate::vm::host_api::{
                            JIT_OBJ_PROTO_IDX_OFFSET,
                            JIT_OBJ_PROTO_SETUP_VER_OFFSET, JIT_PROTO_LEN_OFFSET,
                            JIT_PROTO_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
                            JIT_VERSIONS_RAW_OFFSET,
                        };
                        let absent_ok = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; => arm
                            ; cmp DWORD [BYTE r11 + rcx*8 + HOT_FID_DISP], crate::heap::FID_MIRROR_NONE as i32
                            ; jne => miss
                            // The prototype table has 8-byte entries.
                            ; shr rcx, 1
                            ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
                            ; jne => miss
                            ; mov eax, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
                            ; test eax, eax
                            ; jz => miss
                            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                            ; mov eax, DWORD [r10 + rax*4]
                            ; cmp eax, DWORD [rdi + JIT_OBJ_PROTO_SETUP_VER_OFFSET as i32]
                            ; jne => miss
                            ; cmp rcx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                            ; jae => absent_ok
                            ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                            ; cmp QWORD [r10 + rcx*8], 0
                            ; jne => miss
                            ; => absent_ok
                            ; mov Rq(d), QWORD Value::UNDEFINED.bits() as i64
                        );
                    } else {
                        dynasm!(self.ops ; => arm);
                        self.emit_load_slot_disp(d, R10, 8 * slot as i32);
                    }
                    if k + 1 < slot_arms.len() {
                        dynasm!(self.ops ; jmp => done);
                    }
                }
                dynasm!(self.ops ; => done);
                let slow_done = self.poly_slow_done.take().unwrap_or(done);
                let ways_len = ways.len().min(255) as u8;
                match slow {
                    PropSlow::Deopt => {}
                    PropSlow::Top { ip, packed } => {
                        if let Some(d3_deopt) = self.d3_deopt {
                            let name = (packed >> 32) as u32;
                            let key_id = self.prop_key_id(name);
                            self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                                lbl: miss,
                                done: slow_done,
                                obj,
                                d,
                                stub: d3_deopt,
                                try_mega: key_id != 0,
                                d3_getter: key_id != 0,
                                getter_lbl: None,
                                key_id,
                                callee_fid: f.func_id,
                                callee_ip: ip,
                                name,
                                ways_len,
                            });
                        } else {
                            self.deferred_cold.push(ColdTask::GetPropSlow {
                                lbl: miss,
                                done: slow_done,
                                obj,
                                d,
                                s,
                                ip,
                                packed,
                                ways_len,
                            });
                            self.invalidate_window_state(s);
                        }
                    }
                    PropSlow::InlineMega {
                        key_id,
                        callee_fid,
                        callee_ip,
                        name,
                    } => {
                        let stub = self.use_stub(fs);
                        self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                            lbl: miss,
                            done: slow_done,
                            obj,
                            d,
                            stub,
                            try_mega: true,
                            d3_getter: super::opt_d3_enabled(),
                            getter_lbl: None,
                            key_id,
                            callee_fid,
                            callee_ip,
                            name,
                            ways_len,
                        });
                    }
                }
                self.done_gpr(d, st);
            }
            Op::InlineMegaGetProp {
                obj,
                key_id,
                callee_fid,
                callee_ip,
                name,
            } => {
                let stub = self.use_stub(fs);
                let (d, st) = self.dst_gpr(v);
                if key_id != 0 {
                    let ro = self.gpr(obj, RDX);
                    let cold = self.ops.new_dynamic_label();
                    let done = self.ops.new_dynamic_label();
                    let getter_lbl = super::opt_d3_enabled().then(|| self.ops.new_dynamic_label());
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                    self.probe_mega_prop(key_id, cold, getter_lbl);
                    if self.f.harvest_poly && !self.stress {
                        self.emit_opt_poly_harvest_hook(obj, callee_fid, callee_ip, name);
                    }
                    dynasm!(self.ops
                        ; mov Rq(d), rax
                        ; => done
                    );
                    self.deferred_cold.push(ColdTask::InlineMegaGetPropSlow {
                        lbl: cold,
                        done,
                        obj,
                        d,
                        stub,
                        try_mega: false,
                        d3_getter: false,
                        getter_lbl,
                        key_id: 0,
                        callee_fid,
                        callee_ip,
                        name,
                        ways_len: 0,
                    });
                } else {
                    self.save_vol();
                    let ro = self.gpr(obj, RDX);
                    let packed = ((u64::from(callee_fid) << 32) | u64::from(name)) as i64;
                    dynasm!(self.ops
                        ; mov rdx, Rq(ro)
                        ; mov rcx, rdi
                        ; mov r8, QWORD packed
                        ; mov rax, QWORD crate::vm::jit_inline_mega_get_prop as *const () as i64
                        ; call rax
                    );
                    self.restore_vol();
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => stub
                        ; mov Rq(d), rax
                    );
                }
                self.done_gpr(d, st);
            }
            Op::StrAppend(a, b) => {
                let s = i.fs.expect("a `StrAppend` has a frame state");
                let ip = f.states[s as usize].ip;
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let miss = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let dst_reg = (i.rep != Rep::Void).then(|| self.dst_gpr(v));
                self.write_state_full(s);
                // The helper declines an operand it cannot append without
                // running code (an object, a Symbol), and the slow path then
                // reads both operands again: one whose last use is this
                // append may sit in r8 or r9, which the call does not keep.
                // `out += list.pop()` appended "\0" for every object popped,
                // its `toString` never called: the operand read after the
                // call was whatever the helper left in the register.
                self.save_vol();
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops ; mov rax, Rq(ra));
                let rb = self.gpr(b, R11);
                dynasm!(self.ops
                    ; mov r8, Rq(rb)
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.str_append as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => miss
                );
                if let Some((d, _)) = dst_reg {
                    dynasm!(self.ops ; mov Rq(d), rax);
                }
                dynasm!(self.ops ; => done);
                self.deferred_cold.push(ColdTask::AddTSlow {
                    lbl: miss,
                    done,
                    a,
                    b,
                    dst: dst_reg.map(|(d, _)| d),
                    s,
                    ip,
                });
                self.invalidate_window_state(s);
                if let Some((d, st)) = dst_reg {
                    self.done_gpr(d, st);
                }
            }
            Op::AddStrPure(a, b) => {
                #[cfg(feature = "safe-sandbox")]
                {
                    let _ = (a, b);
                    unreachable!("AddStrPure is never built under safe-sandbox");
                }
                #[cfg(not(feature = "safe-sandbox"))]
                {
                let s = i.fs.expect("AddStrPure has a frame state");
                let call_ip = f.states[s as usize].ip;
                let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                let gc_miss = d3_miss.unwrap_or_else(|| self.add_plain_bail(s, call_ip));
                let type_miss = d3_miss.unwrap_or_else(|| self.use_stub(Some(s)));
                let dst_reg = (i.rep != Rep::Void).then(|| self.dst_gpr(v));
                const GC_MASK: i8 =
                    (crate::heap::JIT_SLOW_GC_REQUESTED | crate::heap::JIT_SLOW_GC_STRESS) as i8;
                dynasm!(self.ops
                    ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], GC_MASK
                    ; jnz => gc_miss
                );
                let ra = self.gpr(a, RDX);
                let rb = self.gpr(b, R11);
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => type_miss
                    ; mov r10, Rq(rb)
                    ; shr r10, 48
                    ; cmp r10d, 0x7FFD
                    ; jne => type_miss
                );
                self.save_vol();
                if ra == RDX && rb == 8 {
                    // already in rdx, r8
                } else if ra == 8 && rb == RDX {
                    dynasm!(self.ops ; xchg rdx, r8);
                } else if rb == RDX {
                    dynasm!(self.ops ; mov r8, rdx ; mov rdx, Rq(ra));
                } else {
                    if ra != RDX {
                        dynasm!(self.ops ; mov rdx, Rq(ra));
                    }
                    if rb != 8 {
                        dynasm!(self.ops ; mov r8, Rq(rb));
                    }
                }
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_d3_str_concat as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => type_miss
                );
                if let Some((d, st)) = dst_reg {
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                }
                }
            }
            Op::AddT(a, b) => {
                let s = i.fs.expect("a `+` has a frame state");
                let ip = f.states[s as usize].ip;
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    use crate::vm::host_api::{
                        JIT_CONCAT_MEMO_RAW_OFFSET, JIT_HOT_MIRROR_LEN_OFFSET,
                        JIT_SLOW_FLAGS_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                    };
                    let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                    if let Some(miss) = d3_miss.filter(|_| !d3_add_t_is_int(f, b)) {
                        let dst_reg = (i.rep != Rep::Void).then(|| self.dst_gpr(v));
                        const GC_MASK: i8 =
                            (crate::heap::JIT_SLOW_GC_REQUESTED | crate::heap::JIT_SLOW_GC_STRESS) as i8;
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], GC_MASK
                            ; jnz => miss
                        );
                        let ra = self.gpr(a, RDX);
                        let rb = self.gpr(b, R11);
                        dynasm!(self.ops
                            ; mov rax, Rq(ra)
                            ; shr rax, 48
                            ; cmp eax, 0x7FFD
                            ; jne => miss
                            ; mov r10, Rq(rb)
                            ; shr r10, 48
                            ; cmp r10d, 0x7FFD
                            ; jne => miss
                        );
                        self.save_vol();
                        if ra == RDX && rb == 8 {
                            // already in rdx, r8
                        } else if ra == 8 && rb == RDX {
                            dynasm!(self.ops ; xchg rdx, r8);
                        } else if rb == RDX {
                            dynasm!(self.ops ; mov r8, rdx ; mov rdx, Rq(ra));
                        } else {
                            if ra != RDX {
                                dynasm!(self.ops ; mov rdx, Rq(ra));
                            }
                            if rb != 8 {
                                dynasm!(self.ops ; mov r8, Rq(rb));
                            }
                        }
                        dynasm!(self.ops
                            ; mov rcx, rdi
                            ; mov rax, QWORD crate::vm::jit_d3_str_concat as *const () as i64
                            ; call rax
                        );
                        self.restore_vol();
                        dynasm!(self.ops
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => miss
                        );
                        if let Some((d, st)) = dst_reg {
                            dynasm!(self.ops ; mov Rq(d), rax);
                            self.done_gpr(d, st);
                        }
                        return;
                    }
                    let miss = d3_miss.unwrap_or_else(|| self.ops.new_dynamic_label());
                    let done = d3_miss.is_none().then(|| self.ops.new_dynamic_label());
                    let dst_reg = (i.rep != Rep::Void).then(|| self.dst_gpr(v));
                    // Register-only inline `concat_memo` probe (touches only
                    // `rax, rcx, rdx, r10, r11`, preserving all allocator regs
                    // for out-of-line `write_state_full(s)` on miss).
                    const GC_MASK: i8 =
                        (crate::heap::JIT_SLOW_GC_REQUESTED | crate::heap::JIT_SLOW_GC_STRESS) as i8;
                    dynasm!(self.ops
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], GC_MASK
                        ; jnz => miss
                        ; mov r11, [rdi + JIT_CONCAT_MEMO_RAW_OFFSET as i32]
                        ; test r11, r11
                        ; jz => miss
                    );
                    let ra = self.gpr(a, RDX);
                    dynasm!(self.ops
                        ; mov rax, Rq(ra)
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, 0x7FFD
                        ; jne => miss
                    );
                    let rb = self.gpr(b, RDX);
                    dynasm!(self.ops
                        ; mov rcx, Rq(rb)
                        ; mov r10, rcx
                        ; shr r10, 48
                        ; cmp r10d, 0x7FF9
                        ; jne => miss
                        ; mov eax, eax
                        ; cmp eax, [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => miss
                        ; imul r10d, ecx, DWORD -1640531535
                        ; xor r10d, eax
                        ; and r10d, 2047
                        ; lea r10, [r10 + r10 * 4]
                        ; shl r10, 2
                        ; add r11, r10
                        ; cmp [r11], eax
                        ; jne => miss
                        ; cmp [r11 + 8], ecx
                        ; jne => miss
                        ; mov rcx, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                        ; mov edx, [r11 + 4]
                        ; cmp edx, [rcx + rax * 4]
                        ; jne => miss
                        ; mov eax, [r11 + 12]
                        ; cmp eax, [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => miss
                        ; mov edx, [r11 + 16]
                        ; cmp edx, [rcx + rax * 4]
                        ; jne => miss
                        ; mov r10, QWORD crate::codegen::HEAP_TAG as i64
                        ; or rax, r10
                    );
                    if let Some((d, _)) = dst_reg {
                        dynasm!(self.ops ; mov Rq(d), rax);
                    }
                    if let Some(done) = done {
                        dynasm!(self.ops ; => done);
                        self.deferred_cold.push(ColdTask::AddTSlow {
                            lbl: miss,
                            done,
                            a,
                            b,
                            dst: dst_reg.map(|(d, _)| d),
                            s,
                            ip,
                        });
                        self.invalidate_window_state(s);
                    }
                    if let Some((d, st)) = dst_reg {
                        self.done_gpr(d, st);
                    }
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    self.write_state(s);
                    let ra = self.gpr(a, RDX);
                    let rb = self.gpr(b, R11);
                    dynasm!(self.ops
                        ; mov rax, Rq(ra)
                        ; mov r8, Rq(rb)
                        ; mov rdx, rax
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_concat as *const () as i64
                        ; call rax
                    );
                    self.leave_on_sentinel(ip);
                    if i.rep != Rep::Void {
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                    }
                }
            }
            Op::UpvalSet(idx, x) => {
                let rx = self.gpr(x, R11);
                let mirror = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                let const_ne = crate::vm::host_api::JIT_CONST_CELLS_NE_OFFSET as i32;
                let fn_name_ne = crate::vm::host_api::JIT_FN_NAME_CELLS_NE_OFFSET as i32;
                if let Some(deopt) = self.d3_deopt {
                    // D3 `CommitTailMut` mode: `rbx` holds the callee's encoded
                    // `upvals_mirror` word. All guards (and `stress_check`, run
                    // before `match i.op`) exit cleanly to `deopt` BEFORE the
                    // single primitive cell write so a failed guard has zero
                    // side effects.
                    super::super::emit_misc::emit_load_upval_cell(
                        &mut self.ops,
                        3,
                        f.upval_count as usize,
                        idx,
                        1,
                    );
                    dynasm!(self.ops
                        ; cmp BYTE [rdi + const_ne], 0
                        ; jne => deopt
                        ; cmp BYTE [rdi + fn_name_ne], 0
                        ; jne => deopt
                        ; mov rax, Rq(rx)
                        ; mov rdx, rax
                        ; shr rdx, 48
                        ; cmp edx, 0x7FFD
                        ; je => deopt
                        ; mov r10, [rdi + mirror]
                        ; mov rdx, QWORD Value::UNINITIALIZED.bits() as i64
                        ; cmp [r10 + rcx * 8], rdx
                        ; je => deopt
                        ; mov [r10 + rcx * 8], rax
                    );
                } else {
                    let s = i.fs.expect("a captured write has a frame state");
                    let slow = self.ops.new_dynamic_label();
                    let done = self.ops.new_dynamic_label();
                    let act = crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32;
                    dynasm!(self.ops
                        // A primitive into a cell that is neither const nor in
                        // its TDZ, through the cell-value mirror (Tier C's lane);
                        // anything else through out-of-line `jit_tierc_upval_set`.
                        ; mov rax, [rdi + act]
                        ; test rax, rax
                        ; jz => slow
                    );
                    super::super::emit_misc::emit_load_upval_cell(
                        &mut self.ops,
                        0,
                        f.upval_count as usize,
                        idx,
                        1,
                    );
                    dynasm!(self.ops
                        ; cmp BYTE [rdi + const_ne], 0
                        ; jne => slow
                        ; cmp BYTE [rdi + fn_name_ne], 0
                        ; jne => slow
                        ; mov rax, Rq(rx)
                        ; mov rdx, rax
                        ; shr rdx, 48
                        ; cmp edx, 0x7FFD
                        ; je => slow
                        ; mov r10, [rdi + mirror]
                        ; mov rdx, QWORD Value::UNINITIALIZED.bits() as i64
                        ; cmp [r10 + rcx * 8], rdx
                        ; je => slow
                        ; mov [r10 + rcx * 8], rax
                        ; => done
                    );
                    self.deferred_cold.push(ColdTask::UpvalSetSlow {
                        lbl: slow,
                        done,
                        idx,
                        x,
                        s,
                    });
                    self.invalidate_window_state(s);
                }
            }
            Op::GetIndex {
                obj,
                key,
                ip,
                packed,
                ta,
                inlined,
                keyed,
                ..
            } => {
                let s = i.fs.expect("a read has a frame state");
                let slow = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let inlined = inlined || self.d3_deopt.is_some();
                let ta = if self.d3_deopt.is_some() && self.ta_base == 0 {
                    None
                } else {
                    ta
                };
                let ta_lane = ta.map(|k| (self.ta_base + TA_RECORD * i32::from(k), self.ops.new_dynamic_label()));
                let is_ta_pinned = self
                    .ta_pinned_insts
                    .get(v as usize)
                    .copied()
                    .unwrap_or(false);
                if i.rep == Rep::F64 {
                    let (d, st) = self.dst_xmm(v);
                    let stub = self.use_stub(fs);
                    let oob = self.ops.new_dynamic_label();
                    let arr_int = self.ops.new_dynamic_label();
                    let mut ta_fill = None;
                    let mut ta_other = None;
                    self.index_to_rax(key, slow);
                    let pinned_other = if is_ta_pinned {
                        if let Some((rec, _)) = ta_lane {
                            let unpinned_arr = self.ops.new_dynamic_label();
                            let p_chk_f32 = self.ops.new_dynamic_label();
                            let p_chk_i32 = self.ops.new_dynamic_label();
                            let p_other = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; cmp BYTE [rsp + rec + 25], 0
                                ; je => unpinned_arr
                                ; cmp rax, [rsp + rec + 16]
                                ; jae => slow
                                ; mov r10, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; cmp ecx, 8
                                ; jne => p_chk_f32
                                ; movsd Rx(d), QWORD [r10 + rax * 8]
                                ; jmp => done
                                ; => p_chk_f32
                                ; cmp ecx, 7
                                ; jne => p_chk_i32
                                ; movss Rx(d), DWORD [r10 + rax * 4]
                                ; cvtss2sd Rx(d), Rx(d)
                                ; jmp => done
                                ; => p_chk_i32
                                ; cmp ecx, 5
                                ; jne => p_other
                                ; xorps Rx(d), Rx(d)
                                ; cvtsi2sd Rx(d), DWORD [r10 + rax * 4]
                                ; jmp => done
                                ; => unpinned_arr
                            );
                            Some(p_other)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let ro = self.gpr(obj, RDX);
                    self.mirror_entry_split(ro, slow, ta_lane.map_or(oob, |(_, l)| l));
                    dynasm!(self.ops
                        ; mov r10, [r10 + rax * 8]
                        ; mov rcx, r10
                        ; shr rcx, 48
                        ; cmp ecx, 0x7FF9
                        ; je => arr_int
                        ; sub ecx, 0x7FF9
                        ; cmp ecx, 4
                        ; jbe => slow
                        ; movq Rx(d), r10
                        ; jmp => done
                        ; => arr_int
                        ; xorps Rx(d), Rx(d)
                        ; cvtsi2sd Rx(d), r10d
                    );
                    if let Some((rec, lane)) = ta_lane {
                        let fill = self.ops.new_dynamic_label();
                        let other = pinned_other.unwrap_or_else(|| self.ops.new_dynamic_label());
                        let chk_f64 = self.ops.new_dynamic_label();
                        let chk_i32 = self.ops.new_dynamic_label();
                        ta_fill = Some((fill, rec));
                        ta_other = Some(other);
                        dynasm!(self.ops
                            ; jmp => done
                            ; => lane
                        );
                        self.ta_record_check_split(ro, rec, oob, fill, slow);
                        dynasm!(self.ops
                            ; cmp rax, r11
                            ; jae => slow
                            ; mov r10, [rsp + rec + 8]
                            ; movzx ecx, BYTE [rsp + rec + 24]
                            ; cmp ecx, 7
                            ; jne => chk_f64
                            ; movss Rx(d), DWORD [r10 + rax * 4]
                            ; cvtss2sd Rx(d), Rx(d)
                            ; jmp => done
                            ; => chk_f64
                            ; cmp ecx, 8
                            ; jne => chk_i32
                            ; movsd Rx(d), QWORD [r10 + rax * 8]
                            ; jmp => done
                            ; => chk_i32
                            ; cmp ecx, 5
                            ; jne => other
                            ; xorps Rx(d), Rx(d)
                            ; cvtsi2sd Rx(d), DWORD [r10 + rax * 4]
                        );
                        if super::opt_f64_fs_fuse_enabled() {
                            // Also inline common integer TypedArray kinds (Uint8/Clamped/Int8/Int16/Uint16/Uint32)
                            // on the `Rep::F64` lane before falling back to `<stub:ta_read>`.
                            let chk_i16 = self.ops.new_dynamic_label();
                            let chk_u16 = self.ops.new_dynamic_label();
                            let chk_u32 = self.ops.new_dynamic_label();
                            let chk_i8 = self.ops.new_dynamic_label();
                            let load_u8 = self.ops.new_dynamic_label();
                            let real_other = self.ops.new_dynamic_label();
                            ta_other = Some(real_other);
                            dynasm!(self.ops
                                ; jmp => done
                                ; => other
                                ; cmp ecx, 1
                                ; je => load_u8
                                ; cmp ecx, 2
                                ; jne => chk_i16
                                ; => load_u8
                                ; movzx ecx, BYTE [r10 + rax]
                                ; xorps Rx(d), Rx(d)
                                ; cvtsi2sd Rx(d), ecx
                                ; jmp => done
                                ; => chk_i16
                                ; cmp ecx, 3
                                ; jne => chk_u16
                                ; movsx ecx, WORD [r10 + rax * 2]
                                ; xorps Rx(d), Rx(d)
                                ; cvtsi2sd Rx(d), ecx
                                ; jmp => done
                                ; => chk_u16
                                ; cmp ecx, 4
                                ; jne => chk_u32
                                ; movzx ecx, WORD [r10 + rax * 2]
                                ; xorps Rx(d), Rx(d)
                                ; cvtsi2sd Rx(d), ecx
                                ; jmp => done
                                ; => chk_u32
                                ; cmp ecx, 6
                                ; jne => chk_i8
                                ; mov ecx, DWORD [r10 + rax * 4]
                                ; xorps Rx(d), Rx(d)
                                ; cvtsi2sd Rx(d), rcx
                                ; jmp => done
                                ; => chk_i8
                                ; cmp ecx, 0
                                ; jne => real_other
                                ; movsx ecx, BYTE [r10 + rax]
                                ; xorps Rx(d), Rx(d)
                                ; cvtsi2sd Rx(d), ecx
                            );
                        }
                    }
                    dynasm!(self.ops ; => done);
                    self.deferred_cold.push(ColdTask::GetIndexF64Slow {
                        lbl: slow,
                        done,
                        oob,
                        ta_fill,
                        ta_other,
                        stub,
                        obj,
                        key,
                        d,
                    });
                    self.done_xmm(d, st);
                    return;
                }
                if i.rep == Rep::I32 {
                    let (d, st) = self.dst_gpr(v);
                    let stub = self.use_stub(fs);
                    let oob = self.ops.new_dynamic_label();
                    let mut ta_fill = None;
                    let mut ta_other = None;
                    self.index_to_rax(key, slow);
                    let pinned_other = if is_ta_pinned {
                        if let Some((rec, _)) = ta_lane {
                            let unpinned_arr = self.ops.new_dynamic_label();
                            let p_load_u8 = self.ops.new_dynamic_label();
                            let p_load_32 = self.ops.new_dynamic_label();
                            let p_other = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; cmp BYTE [rsp + rec + 25], 0
                                ; je => unpinned_arr
                                ; cmp rax, [rsp + rec + 16]
                                ; jae => slow
                                ; mov r10, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; cmp ecx, 1
                                ; je => p_load_u8
                                ; cmp ecx, 6
                                ; je => p_load_32
                                ; cmp ecx, 5
                                ; je => p_load_32
                                ; cmp ecx, 2
                                ; jne => p_other
                                ; => p_load_u8
                                ; movzx Rd(d), BYTE [r10 + rax]
                                ; jmp => done
                                ; => p_load_32
                                ; mov Rd(d), DWORD [r10 + rax * 4]
                                ; jmp => done
                                ; => unpinned_arr
                            );
                            Some(p_other)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let ro = self.gpr(obj, RDX);
                    self.mirror_entry_split(ro, slow, ta_lane.map_or(oob, |(_, l)| l));
                    dynasm!(self.ops
                        ; mov r10, [r10 + rax * 8]
                        ; mov rcx, r10
                        ; shr rcx, 48
                        ; cmp ecx, 0x7FF9
                        ; jne => slow
                        ; mov Rd(d), r10d
                    );
                    let mut ta_check_i32 = None;
                    if let Some((rec, lane)) = ta_lane {
                        let fill = self.ops.new_dynamic_label();
                        let other = pinned_other.unwrap_or_else(|| self.ops.new_dynamic_label());
                        ta_fill = Some((fill, rec));
                        ta_other = Some(other);
                        if super::opt_ta_outline_enabled() {
                            ta_check_i32 = Some((lane, fill, other, rec, ro));
                        } else {
                            let load_32 = self.ops.new_dynamic_label();
                            let chk_u8 = self.ops.new_dynamic_label();
                            let load_u8 = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; jmp => done
                                ; => lane
                            );
                            self.ta_record_check_split(ro, rec, oob, fill, slow);
                            dynasm!(self.ops
                                ; cmp rax, r11
                                ; jae => slow
                                ; mov r10, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; cmp ecx, 6
                                ; je => load_32
                                ; cmp ecx, 5
                                ; jne => chk_u8
                                ; => load_32
                                ; mov Rd(d), DWORD [r10 + rax * 4]
                                ; jmp => done
                                ; => chk_u8
                                ; cmp ecx, 1
                                ; je => load_u8
                                ; cmp ecx, 2
                                ; jne => other
                                ; => load_u8
                                ; movzx Rd(d), BYTE [r10 + rax]
                            );
                        }
                    }
                    dynasm!(self.ops ; => done);
                    self.deferred_cold.push(ColdTask::GetIndexI32Slow {
                        lbl: slow,
                        done,
                        oob,
                        ta_fill,
                        ta_other,
                        ta_check: ta_check_i32,
                        stub,
                        obj,
                        key,
                        d,
                    });
                    self.done_gpr(d, st);
                    return;
                }
                let (d, st) = self.dst_gpr(v);
                // Inline constant-key shaped read (`ownerDocument[MIME]`, `this[NEXT]`,
                // `next[NEXT]`) ahead of the integer array lane so Symbol/string sites
                // bypass `index_to_rax`, `ColdTask::GetIndexSlow`, and `keyed_slot_memo`.
                let keyed_ways_len = keyed.as_ref().map_or(0, |kg| kg.ways.len().min(255) as u8);
                let key_const_match = keyed.as_ref().is_some_and(|kg| {
                    !kg.ways.is_empty()
                        && self.rep(key) == Rep::Tagged
                        && matches!(f.insts[key as usize].op, Op::ConstTagged(bits) if bits == kg.key_bits)
                });
                if let Some(kg) = keyed.filter(|k| !k.ways.is_empty() && self.rep(key) == Rep::Tagged) {
                    let try_int = (!key_const_match).then(|| self.ops.new_dynamic_label());
                    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                    let ver_off = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
                    if let Some(try_int) = try_int {
                        let rk = self.gpr(key, RDX);
                        dynasm!(self.ops
                            ; mov r10, QWORD kg.key_bits as i64
                            ; cmp Rq(rk), r10
                            ; jne => try_int
                        );
                    }
                    if !(key_const_match && kg.key_immutable) {
                        dynasm!(self.ops
                            ; mov r11, [rdi + ver_off]
                            ; cmp DWORD [r11 + (kg.key_idx as i32) * 4], kg.key_ver as i32
                            ; jne => slow
                        );
                    }
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops
                        ; mov rax, Rq(ro)
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => slow
                        ; mov ecx, Rd(ro)
                        ; mov r11, [rdi + hot_off]
                        ; add rcx, rcx
                        ; mov eax, DWORD [r11 + rcx * 8]
                    );
                    let known = self.keyed_edges.iter().find(|&&(u, _)| u == v).map(|&(_, l)| l);
                    dynasm!(self.ops ; mov r10, [BYTE r11 + rcx * 8 + HOT_VALS_DISP]);
                    let arms = self.emit_slot_arms(&kg.ways, slow, known.is_some());
                    let loaded = self.ops.new_dynamic_label();
                    for (idx, &(slot, arm)) in arms.iter().enumerate() {
                        let last = idx + 1 == arms.len();
                        if let Some(label) = known.filter(|_| last) {
                            // Every incoming shape is covered. Jump directly
                            // to the earlier slots, otherwise take this one.
                            dynasm!(self.ops ; => label);
                            for &(shape, other) in &kg.ways {
                                if other != slot {
                                    let &(_, target) = arms.iter().find(|&&(s, _)| s == other).unwrap();
                                    dynasm!(self.ops ; cmp eax, shape as i32 ; je => target);
                                }
                            }
                        }
                        dynasm!(self.ops ; => arm);
                        self.emit_load_slot_disp(R10, R10, 8 * slot as i32);
                        if !last {
                            dynasm!(self.ops ; jmp => loaded);
                        }
                    }
                    dynasm!(self.ops
                        ; => loaded
                        ; mov rcx, QWORD Value::UNINITIALIZED.bits() as i64
                        ; cmp r10, rcx
                        ; je => slow
                        ; mov Rq(d), r10
                    );
                    if !key_const_match {
                        dynasm!(self.ops ; jmp => done);
                    }
                    if let Some(try_int) = try_int {
                        dynasm!(self.ops ; => try_int);
                    }
                }
                let mut oob_or_str = None;
                let mut ta_fill = None;
                let mut ta_check = None;
                if !key_const_match {
                    let oob = self.ops.new_dynamic_label();
                    oob_or_str = Some(oob);
                    self.index_to_rax(key, slow);
                    let ro = self.gpr(obj, RDX);
                    self.mirror_entry_split(ro, slow, ta_lane.map_or(oob, |(_, l)| l));
                    dynasm!(self.ops
                        ; mov r10, [r10 + rax * 8]
                        ; mov rcx, QWORD crate::codegen::ARR_HOLE_BITS as i64
                        ; cmp r10, rcx
                        ; je => slow
                        ; mov Rq(d), r10
                    );
                    if let Some((rec, lane)) = ta_lane {
                        let fill = self.ops.new_dynamic_label();
                        ta_fill = Some((fill, rec));
                        if super::opt_ta_outline_enabled() {
                            ta_check = Some((lane, fill, rec, ro));
                        } else {
                            let stub_ta = self.shared.ta_read as i64;
                            dynasm!(self.ops
                                ; jmp => done
                                ; => lane
                            );
                            self.ta_record_check_split(ro, rec, oob, fill, slow);
                            let vs = self.vol_save;
                            dynasm!(self.ops
                                ; cmp rax, r11
                                ; jae => slow
                                ; mov rdx, rax
                            );
                            if self.uses_r9 {
                                dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                            }
                            dynasm!(self.ops
                                ; mov r9, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; mov r10, QWORD stub_ta
                                ; call r10
                            );
                            if self.uses_r9 {
                                dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                            }
                            dynasm!(self.ops ; mov Rq(d), rax);
                        }
                    }
                }
                dynasm!(self.ops ; => done);
                self.deferred_cold.push(ColdTask::GetIndexSlow {
                    lbl: slow,
                    done,
                    oob_or_str,
                    ta_fill,
                    ta_check,
                    obj,
                    key,
                    d,
                    s,
                    ip,
                    packed,
                    inlined,
                    keyed_ways_len,
                });
                if !inlined {
                    self.invalidate_window_state(s);
                }
                self.done_gpr(d, st);
            }
            Op::SetIndex {
                obj,
                key,
                val,
                ip,
                packed,
                ta,
                keyed,
            } => {
                let s = i.fs.expect("a write has a frame state");
                let slow = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                let need_barrier = !self.is_known_non_heap(val);
                let barrier = need_barrier.then(|| self.ops.new_dynamic_label());
                let done = self.ops.new_dynamic_label();
                let ta = if self.d3_deopt.is_some() { None } else { ta };
                let ta_lane = ta.map(|k| (self.ta_base + TA_RECORD * i32::from(k), self.ops.new_dynamic_label()));
                // Inline constant-key writable shaped store (`node[NEXT] = next`,
                // `node[PREV] = prev`) ahead of the integer array lane, bypassing
                // `index_to_rax`, `ColdTask::SetIndexSlow`, and `<stub:keyed_set>`.
                let key_const_match = keyed.as_ref().is_some_and(|kg| {
                    !kg.ways.is_empty()
                        && self.rep(key) == Rep::Tagged
                        && matches!(f.insts[key as usize].op, Op::ConstTagged(bits) if bits == kg.key_bits)
                });
                if let Some(kg) = keyed.filter(|k| !k.ways.is_empty() && self.rep(key) == Rep::Tagged) {
                    let try_int = (!key_const_match).then(|| self.ops.new_dynamic_label());
                    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                    let ver_off = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
                    if let Some(try_int) = try_int {
                        let rk = self.gpr(key, RDX);
                        dynasm!(self.ops
                            ; mov r10, QWORD kg.key_bits as i64
                            ; cmp Rq(rk), r10
                            ; jne => try_int
                        );
                    }
                    if !(key_const_match && kg.key_immutable) {
                        dynasm!(self.ops
                            ; mov r11, [rdi + ver_off]
                            ; cmp DWORD [r11 + (kg.key_idx as i32) * 4], kg.key_ver as i32
                            ; jne => slow
                        );
                    }
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops
                        ; mov rax, Rq(ro)
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => slow
                        ; mov ecx, Rd(ro)
                        ; mov r11, [rdi + hot_off]
                        ; add rcx, rcx
                        ; mov eax, DWORD [r11 + rcx * 8]
                    );
                    dynasm!(self.ops ; mov r10, [BYTE r11 + rcx * 8 + HOT_VALS_DISP]);
                    // Select the address once, then share the TDZ check,
                    // store and write barrier across all matching shapes.
                    let arms = self.emit_slot_arms(&kg.ways, slow, false);
                    let store = self.ops.new_dynamic_label();
                    for (idx, &(slot, arm)) in arms.iter().enumerate() {
                        dynasm!(self.ops ; => arm);
                        match i8::try_from(slot * 8) {
                            Ok(0) => {}
                            Ok(off) => dynasm!(self.ops ; lea r10, [BYTE r10 + off]),
                            Err(_) => dynasm!(self.ops ; lea r10, [r10 + 8 * slot as i32]),
                        }
                        if idx + 1 < arms.len() {
                            dynasm!(self.ops ; jmp => store);
                        }
                    }
                    dynasm!(self.ops
                        ; => store
                        ; mov rcx, QWORD Value::UNINITIALIZED.bits() as i64
                        ; cmp [r10], rcx
                        ; je => slow
                    );
                    let rv = self.gpr(val, RDX);
                    dynasm!(self.ops ; mov [r10], Rq(rv));
                    if let Some(barrier) = barrier {
                        dynasm!(self.ops
                            ; mov rax, Rq(rv)
                            ; mov rcx, rax
                            ; shr rcx, 48
                            ; cmp ecx, 0x7FFD
                            ; je => barrier
                        );
                    }
                    if !key_const_match {
                        dynasm!(self.ops ; jmp => done);
                    }
                    if let Some(try_int) = try_int {
                        dynasm!(self.ops ; => try_int);
                    }
                }
                let mut arr_append = None;
                let mut ta_fill = None;
                if !key_const_match {
                    let append_lbl = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                    arr_append = self.d3_deopt.is_none().then_some(append_lbl);
                    self.index_to_rax(key, slow);
                    let ro = self.gpr(obj, RDX);
                    self.mirror_entry_split(ro, slow, ta_lane.map_or(append_lbl, |(_, l)| l));
                    dynasm!(self.ops
                        ; lea r10, [r10 + rax * 8]
                        ; mov rcx, QWORD crate::codegen::ARR_HOLE_BITS as i64
                        ; cmp [r10], rcx
                        ; je => slow                          // a hole: not an overwrite
                    );
                    if self.rep(val) == Rep::F64 {
                        let xv = self.xmm(val, X1);
                        self.box_f64(xv, R11);
                        dynasm!(self.ops ; mov [r10], r11);
                    } else {
                        let rv = self.gpr(val, 1);
                        dynasm!(self.ops ; mov [r10], Rq(rv));
                        if let Some(barrier) = barrier {
                            dynasm!(self.ops
                                ; mov rax, Rq(rv)
                                ; mov rcx, rax
                                ; shr rcx, 48
                                ; cmp ecx, 0x7FFD
                                ; je => barrier                       // heap value: out-of-line barrier
                            );
                        }
                    }
                    if let Some((rec, lane)) = ta_lane {
                        let fill = self.ops.new_dynamic_label();
                        ta_fill = Some((fill, rec));
                        let stub_ta = self.shared.ta_write as i64;
                        let vs = self.vol_save;
                        dynasm!(self.ops
                            ; jmp => done
                            ; => lane
                        );
                        let ro = self.gpr(obj, RDX);
                        self.ta_record_check_split(ro, rec, append_lbl, fill, slow);
                        dynasm!(self.ops
                            ; cmp BYTE [rsp + rec + 25], 0
                            ; je => slow
                            ; cmp rax, r11
                            ; jae => slow
                        );
                        if self.rep(val) == Rep::F64 {
                            let chk_f64 = self.ops.new_dynamic_label();
                            let other_ta_w = self.ops.new_dynamic_label();
                            let xv = self.xmm(val, X1);
                            dynasm!(self.ops
                                ; mov r10, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; cmp ecx, 7
                                ; jne => chk_f64
                                ; cvtsd2ss xmm0, Rx(xv)
                                ; movss DWORD [r10 + rax * 4], xmm0
                                ; jmp => done
                                ; => chk_f64
                                ; cmp ecx, 8
                                ; jne => other_ta_w
                                ; movsd QWORD [r10 + rax * 8], Rx(xv)
                                ; jmp => done
                                ; => other_ta_w
                            );
                            if self.uses_r8 {
                                dynasm!(self.ops ; mov [rsp + vs], r8);
                            }
                            if self.uses_r9 {
                                dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                            }
                            dynasm!(self.ops ; mov rdx, rax);
                            let xv2 = self.xmm(val, X1);
                            self.box_f64(xv2, 8);
                            dynasm!(self.ops
                                ; mov r9, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; mov r10, QWORD stub_ta
                                ; call r10
                            );
                            if self.uses_r8 {
                                dynasm!(self.ops ; mov r8, [rsp + vs]);
                            }
                            if self.uses_r9 {
                                dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                            }
                            dynasm!(self.ops
                                ; test eax, eax
                                ; jz => slow
                            );
                        } else {
                            if self.uses_r8 {
                                dynasm!(self.ops ; mov [rsp + vs], r8);
                            }
                            if self.uses_r9 {
                                dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                            }
                            let rv = self.gpr(val, 8);
                            dynasm!(self.ops
                                ; mov r8, Rq(rv)
                                ; mov rdx, rax
                                ; mov r9, [rsp + rec + 8]
                                ; movzx ecx, BYTE [rsp + rec + 24]
                                ; mov r10, QWORD stub_ta
                                ; call r10
                            );
                            if self.uses_r8 {
                                dynasm!(self.ops ; mov r8, [rsp + vs]);
                            }
                            if self.uses_r9 {
                                dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                            }
                            dynasm!(self.ops
                                ; test eax, eax
                                ; jz => slow
                            );
                        }
                    }
                }
                dynasm!(self.ops ; => done);
                if let Some(barrier) = barrier {
                    self.deferred_cold.push(ColdTask::StoreBarrierNoVol {
                        lbl: barrier,
                        done,
                        obj: Some(obj),
                    });
                }
                if self.d3_deopt.is_none() {
                    self.deferred_cold.push(ColdTask::SetIndexSlow {
                        lbl: slow,
                        done,
                        arr_append,
                        ta_fill,
                        obj,
                        key,
                        val,
                        s,
                        ip,
                        packed,
                    });
                    self.invalidate_window_state(s);
                }
            }
            Op::CmpT(c, x, y) => {
                let stub = self.use_stub(fs);
                let ra = self.gpr(x, RDX);
                let rb = self.gpr(y, R11);
                let (d, st) = self.dst_gpr(v);
                let l: Vec<DynamicLabel> = (0..6).map(|_| self.ops.new_dynamic_label()).collect();
                let (a_int, a_ok, b_int, b_ok, strs, done) = (l[0], l[1], l[2], l[3], l[4], l[5]);
                let (a_null, a_ok_nan, b_null, b_ok_nan) = (
                    self.ops.new_dynamic_label(),
                    self.ops.new_dynamic_label(),
                    self.ops.new_dynamic_label(),
                    self.ops.new_dynamic_label(),
                );
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; mov rcx, Rq(rb)
                    // Each operand's ToNumber into xmm0 / xmm1 when it runs
                    // no code: a Number, a boolean, `null` (0), `undefined`
                    // (NaN); a heap value may be a string.
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; cmp edx, 0x7FF9
                    ; je => a_int
                    ; cmp edx, 0x7FFA
                    ; je => a_int                         // a boolean's 0 or 1
                    ; cmp edx, 0x7FFC
                    ; je => a_ok_nan
                    ; cmp edx, 0x7FFB
                    ; je => a_null
                    ; sub edx, 0x7FF9
                    ; cmp edx, 4
                    ; jbe => strs
                    ; movq xmm0, rax
                    ; jmp => a_ok
                    ; => a_null
                    ; mov rdx, QWORD TAG_NULL as i64
                    ; cmp rax, rdx
                    ; jne => strs                         // a small BigInt
                    ; xorps xmm0, xmm0
                    ; jmp => a_ok
                    ; => a_ok_nan
                    ; mov rdx, QWORD QNAN as i64
                    ; movq xmm0, rdx
                    ; jmp => a_ok
                    ; => a_int
                    ; cvtsi2sd xmm0, eax
                    ; => a_ok
                    ; mov rdx, rcx
                    ; shr rdx, 48
                    ; cmp edx, 0x7FF9
                    ; je => b_int
                    ; cmp edx, 0x7FFA
                    ; je => b_int
                    ; cmp edx, 0x7FFC
                    ; je => b_ok_nan
                    ; cmp edx, 0x7FFB
                    ; je => b_null
                    ; sub edx, 0x7FF9
                    ; cmp edx, 4
                    ; jbe => strs
                    ; movq xmm1, rcx
                    ; jmp => b_ok
                    ; => b_null
                    ; mov rdx, QWORD TAG_NULL as i64
                    ; cmp rcx, rdx
                    ; jne => strs
                    ; xorps xmm1, xmm1
                    ; jmp => b_ok
                    ; => b_ok_nan
                    ; mov rdx, QWORD QNAN as i64
                    ; movq xmm1, rdx
                    ; jmp => b_ok
                    ; => b_int
                    ; cvtsi2sd xmm1, ecx
                    ; => b_ok
                );
                match c {
                    Cmp::Lt => dynasm!(self.ops ; ucomisd xmm1, xmm0 ; seta al),
                    Cmp::Le => dynasm!(self.ops ; ucomisd xmm1, xmm0 ; setae al),
                    Cmp::Gt => dynasm!(self.ops ; ucomisd xmm0, xmm1 ; seta al),
                    Cmp::Ge => dynasm!(self.ops ; ucomisd xmm0, xmm1 ; setae al),
                    Cmp::Eq | Cmp::Ne => unreachable!("a relational compare"),
                }
                let op = match c {
                    Cmp::Lt => 0,
                    Cmp::Le => 1,
                    Cmp::Gt => 2,
                    _ => 3,
                };
                dynasm!(self.ops
                    ; movzx eax, al
                    ; mov Rd(d), eax
                    ; => done
                );
                self.deferred_cold.push(ColdTask::CmpTSlow {
                    lbl: strs,
                    done,
                    op,
                    d,
                    stub,
                });
                self.done_gpr(d, st);
            }
            Op::ClassConst { bits, epoch } => {
                let stub = self.use_stub(fs);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; cmp DWORD [rdi + crate::vm::host_api::JIT_MI_CLASS_EPOCH_OFFSET as i32], epoch as i32
                    ; jne => stub
                    ; mov Rq(d), QWORD bits as i64
                );
                self.done_gpr(d, st);
            }
            Op::StrictEqH(eq, x, y) => {
                let (d, st) = self.dst_gpr(v);
                self.emit_strict_eq_h(eq, x, y, Some(d), None, None);
                self.done_gpr(d, st);
            }
            Op::StrictEqBits(eq, a, bits) => {
                let (d, st) = self.dst_gpr(v);
                self.compare_primitive_const(a, bits);
                if eq {
                    dynasm!(self.ops ; sete al);
                } else {
                    dynasm!(self.ops ; setne al);
                }
                dynasm!(self.ops ; movzx eax, al ; mov Rd(d), eax);
                self.done_gpr(d, st);
            }
            Op::IsAtomOrPrim(a) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                let yes = self.ops.new_dynamic_label();
                let no = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => yes
                    ; mov ecx, Rd(ra)
                    ; mov r10, rcx
                    ; shr r10, 6
                    ; cmp r10, [rdi + crate::vm::host_api::JIT_ATOMS_WORDS_OFFSET as i32]
                    ; jae => no
                    ; mov r11, [rdi + crate::vm::host_api::JIT_ATOMS_RAW_OFFSET as i32]
                    ; mov r10, [r11 + r10 * 8]
                    ; bt r10, rcx
                    ; setc al
                    ; movzx eax, al
                    ; mov Rd(d), eax
                    ; jmp => done
                    ; => yes
                    ; mov Rd(d), 1
                    ; jmp => done
                    ; => no
                    ; xor Rd(d), Rd(d)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::StrictEqAtom {
                eq,
                a,
                atom_bits,
                atom_ok,
            } => {
                let ra = self.gpr(a, RDX);
                let rok = self.gpr(atom_ok, R11);
                let (d, st) = self.dst_gpr(v);
                let cold = self.ops.new_dynamic_label();
                let is_eq = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rcx, QWORD atom_bits as i64
                    ; cmp Rq(ra), rcx
                    ; je => is_eq
                    ; test Rd(rok), Rd(rok)
                    ; jz => cold
                    ; mov Rd(d), i32::from(!eq)
                    ; jmp => done
                    ; => is_eq
                    ; mov Rd(d), i32::from(eq)
                    ; => done
                );
                self.deferred_cold.push(ColdTask::StrictEqAtom {
                    lbl: cold,
                    a,
                    eq,
                    dst: Some((d, done)),
                    branch: None,
                });
                self.done_gpr(d, st);
            }
            Op::IsIdentityVal(a) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                let yes = self.ops.new_dynamic_label();
                let no = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                // 0x7FFA (Bool), 0x7FFB (Null / canonical small BigInt), 0x7FFC (Undefined),
                // or 0x7FFD heap object whose HotMirror excludes Str and BigInt.
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; shr rax, 48
                    ; lea ecx, [eax - 0x7FFA]
                    ; cmp ecx, 2
                    ; jbe => yes
                    ; cmp eax, 0x7FFD
                    ; jne => no
                    ; mov ecx, Rd(ra)
                    ; mov r10, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
                    ; shl rcx, 4
                    ; add r10, rcx
                    ; cmp DWORD [r10], 0
                    ; jne => yes
                    ; mov eax, DWORD [BYTE r10 + HOT_FID_DISP]
                    ; cmp eax, crate::heap::FID_MIRROR_STR as i32
                    ; je => no
                    ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
                    ; jne => yes
                    ; cmp QWORD [BYTE r10 + HOT_VALS_DISP], 0
                    ; setne al
                    ; movzx eax, al
                    ; mov Rd(d), eax
                    ; jmp => done
                    ; => yes
                    ; mov Rd(d), 1
                    ; jmp => done
                    ; => no
                    ; xor Rd(d), Rd(d)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::StrictEqId { eq, a, b, b_id } => {
                let rid = self.gpr(b_id, RAX);
                let ra = self.gpr(a, RDX);
                let rb = self.gpr(b, R11);
                let (d, st) = self.dst_gpr(v);
                let cold = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; test Rd(rid), Rd(rid)
                    ; jz => cold
                    ; cmp Rq(ra), Rq(rb)
                );
                if eq {
                    dynasm!(self.ops ; sete al);
                } else {
                    dynasm!(self.ops ; setne al);
                }
                dynasm!(self.ops
                    ; movzx eax, al
                    ; mov Rd(d), eax
                    ; => done
                );
                self.deferred_cold.push(ColdTask::StrictEqIdSlow {
                    lbl: cold,
                    a,
                    b,
                    eq,
                    dst: Some((d, done)),
                    branch: None,
                });
                self.done_gpr(d, st);
            }
            Op::BitNotI(a) => {
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; mov eax, Rd(ra)
                    ; not eax
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::IsNullish { is_ne, a, ip, inlined } => {
                let s = i.fs.expect("IsNullish has a frame state");
                let bail = if inlined {
                    self.use_stub(fs)
                } else {
                    self.add_plain_bail(s, ip)
                };
                let ra = self.gpr(a, RDX);
                let (d, st) = self.dst_gpr(v);
                let is_null = self.ops.new_dynamic_label();
                let not_null = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_HTMLDDA_SCALAR_ENABLED_OFFSET as i32], 0
                    ; je => bail
                    ; mov rax, Rq(ra)
                    ; mov rcx, QWORD Value::UNDEFINED.bits() as i64
                    ; cmp rax, rcx
                    ; je => is_null
                    ; mov rcx, QWORD Value::NULL.bits() as i64
                    ; cmp rax, rcx
                    ; je => is_null
                    ; mov rcx, rax
                    ; shr rcx, 48
                    ; cmp ecx, 0x7FFD
                    ; jne => not_null
                    ; cmp eax, DWORD [rdi + crate::vm::host_api::JIT_HTMLDDA_IDX_OFFSET as i32]
                    ; je => is_null
                    ; => not_null
                    ; mov Rd(d), i32::from(is_ne)
                    ; jmp => done
                    ; => is_null
                    ; mov Rd(d), i32::from(!is_ne)
                    ; => done
                );
                self.done_gpr(d, st);
            }
            Op::LooseEq { is_ne, a, b, ip, inlined } => {
                let s = i.fs.expect("LooseEq has a frame state");
                let bail = if inlined {
                    self.use_stub(fs)
                } else {
                    self.add_plain_bail(s, ip)
                };
                let lstub = self.shared.loose_eq as i64;
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops ; mov rax, Rq(ra));
                let rb = self.gpr(b, R11);
                dynasm!(self.ops
                    ; mov r11, Rq(rb)
                    ; mov rdx, rax
                    ; mov r8, r11
                    ; mov r9d, i32::from(is_ne)
                    ; mov r10, QWORD lstub
                    ; call r10
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; and eax, 1
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::IsArray { val, callee, this_v, ip, inlined } => {
                let s = i.fs.expect("IsArray has a frame state");
                let bail = if inlined {
                    self.use_stub(fs)
                } else {
                    self.add_plain_bail(s, ip)
                };
                let astub = self.shared.is_array as i64;
                let rv = self.gpr(val, RDX);
                dynasm!(self.ops ; mov rax, Rq(rv));
                let rc = self.gpr(callee, R10);
                dynasm!(self.ops ; mov r10, Rq(rc));
                let rt = self.gpr(this_v, R11);
                dynasm!(self.ops
                    ; mov r11, Rq(rt)
                    ; mov rdx, rax
                    ; mov r8, r10
                    ; mov r9, r11
                    ; mov r10, QWORD astub
                    ; call r10
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; and eax, 1
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::InstanceOf { val, ctor, ip, packed } => {
                let s = i.fs.expect("InstanceOf has a frame state");
                let (d, st) = self.dst_gpr(v);
                if let Some(d3_deopt) = self.d3_deopt {
                    #[cfg(not(feature = "safe-sandbox"))]
                    if crate::vm::instanceof_memo_enabled() {
                        let stub = self.shared.instanceof_pair as i64;
                        let rv = self.gpr(val, RDX);
                        dynasm!(self.ops ; mov rax, Rq(rv));
                        let rc = self.gpr(ctor, R11);
                        dynasm!(self.ops
                            ; mov r11, Rq(rc)
                            ; mov rdx, rax
                            ; mov r8, r11
                            ; mov r10, QWORD stub
                            ; call r10
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => d3_deopt
                            ; mov Rq(d), rax
                        );
                        self.done_gpr(d, st);
                        return;
                    }
                    dynasm!(self.ops ; jmp => d3_deopt);
                    return;
                }
                #[cfg(not(feature = "safe-sandbox"))]
                if crate::vm::instanceof_memo_enabled() {
                    let stub = self.shared.instanceof_pair as i64;
                    let miss = self.ops.new_dynamic_label();
                    let done = self.ops.new_dynamic_label();
                    let rv = self.gpr(val, RDX);
                    dynasm!(self.ops ; mov rax, Rq(rv));
                    let rc = self.gpr(ctor, R11);
                    dynasm!(self.ops
                        ; mov r11, Rq(rc)
                        ; mov rdx, rax
                        ; mov r8, r11
                        ; mov r10, QWORD stub
                        ; call r10
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => miss
                        ; mov Rq(d), rax
                        ; => done
                    );
                    self.deferred_cold.push(ColdTask::InstanceOfSlow {
                        lbl: miss,
                        done,
                        d,
                        s,
                        ip,
                        packed,
                    });
                    self.invalidate_window_state(s);
                    self.done_gpr(d, st);
                    return;
                }
                self.call_out(s, crate::vm::jit_instanceof_ic as *const () as u64, ip, packed, 0);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::TypeOf(a) => {
                let s = i.fs.expect("TypeOf has a frame state");
                let heap = f.heap.expect("Tier O bodies have their helpers");
                self.write_state(s);
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(ra)
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.typeof_str as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::TypeOfIs { a, code, neg } => {
                let (d, st) = self.dst_gpr(v);
                self.emit_typeof_is(a, code, neg, Some(d), None);
                self.done_gpr(d, st);
            }
            Op::TypeOfSame { a, b, neg } => {
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops ; mov rax, Rq(ra));
                let rb = self.gpr(b, R11);
                dynasm!(self.ops
                    ; mov r11, Rq(rb)
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8, r11
                    ; mov r9d, i32::from(neg)
                    ; mov rax, QWORD heap.typeof_same as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; and eax, 1
                    ; mov Rd(d), eax
                );
                self.done_gpr(d, st);
            }
            Op::LoadGlobalOrUndef(idx) => {
                let stub = self.use_stub(fs);
                let (d, st) = self.dst_gpr(v);
                let base = crate::vm::host_api::JIT_GLOBALS_RAW_OFFSET as i32;
                let off = 8 * idx as i32;
                dynasm!(self.ops
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_ROUTE_DIRTY_OFFSET as i32], 0
                    ; jne => stub
                    ; mov rax, [rdi + base]
                    ; mov Rq(d), [rax + off]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; mov rcx, QWORD Value::UNDEFINED.bits() as i64
                    ; cmp Rq(d), rax
                    ; cmove Rq(d), rcx
                );
                self.done_gpr(d, st);
            }
            Op::LoadCallee { ip } => {
                let s = i.fs.expect("LoadCallee has a frame state");
                let bail = self.add_plain_bail(s, ip);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_load_callee as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::LoadNewTarget { ip } => {
                let s = i.fs.expect("LoadNewTarget has a frame state");
                let bail = self.add_plain_bail(s, ip);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_load_new_target as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::TailCallGuard { ip } => {
                // Pure D3 prologues already guard `call_depth < native_call_cap()`
                // on entry, and D3 tail calls decrement `d3_tail_budget` + `call_depth`.
                if self.d3_tail_epilogue.is_some() {
                    return;
                }
                let s = i.fs.expect("TailCallGuard has a frame state");
                let bail = self.add_plain_bail(s, ip);
                let depth_off = crate::vm::host_api::JIT_CALL_DEPTH_OFFSET as i32;
                dynasm!(self.ops
                    ; mov eax, [rdi + depth_off]
                    ; cmp eax, crate::vm::native_call_cap() as i32
                    ; jae => bail
                );
            }
            Op::CheckCoercible { src, ip, inlined } => {
                let s = i.fs.expect("CheckCoercible has a frame state");
                let bail = if inlined {
                    self.use_stub(fs)
                } else {
                    self.add_plain_bail(s, ip)
                };
                let rx = self.gpr(src, RDX);
                dynasm!(self.ops
                    ; mov rax, QWORD Value::NULL.bits() as i64
                    ; cmp Rq(rx), rax
                    ; je => bail
                    ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                    ; cmp Rq(rx), rax
                    ; je => bail
                );
            }
            Op::BailOnly { ip } => {
                if let Some(d3) = self.d3_deopt {
                    dynasm!(self.ops ; jmp => d3);
                    return;
                }
                let s = i.fs.expect("BailOnly has a frame state");
                let exit = self.exit_for_ip(ip);
                self.write_state(s);
                self.store_bail_imm(ip as i32);
                dynasm!(self.ops
                    ; xor eax, eax
                    ; jmp => exit
                );
            }
            Op::ConcatChain {
                a,
                b,
                next_leaf,
                hint,
                ip,
            } => {
                let s = i.fs.expect("ConcatChain has a frame state");
                self.write_state(s);
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops ; mov rax, Rq(ra));
                let rb = self.gpr(b, R11);
                dynasm!(self.ops
                    ; mov r11, Rq(rb)
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8, r11
                    ; mov r9d, hint as i32
                );
                if let Some(next_b) = next_leaf {
                    let helper_ready = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov rax, QWORD crate::vm::jit_concat_chain_fast as *const () as i64
                        ; mov r10, [rbx + 8 * next_b as i32]
                        ; shr r10, 48
                        ; cmp r10d, 0x7FF9
                        ; jne => helper_ready
                        ; mov rax, QWORD crate::vm::jit_concat_chain_suffix_fast as *const () as i64
                        ; => helper_ready
                    );
                } else {
                    dynasm!(self.ops
                        ; mov rax, QWORD crate::vm::jit_concat_chain_fast as *const () as i64
                    );
                }
                dynasm!(self.ops ; call rax);
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::CellGet { cell, ip } => {
                let s = i.fs.expect("CellGet has a frame state");
                let bail = self.add_plain_bail(s, ip);
                let rc = self.gpr(cell, RDX);
                let (d, st) = self.dst_gpr(v);
                let mirror = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov eax, Rd(rc)
                    ; mov rcx, [rdi + mirror]
                    ; mov Rq(d), [rcx + rax * 8]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp Rq(d), rax
                    ; je => bail
                );
                self.done_gpr(d, st);
            }
            Op::CellSet { cell, src, checked, ip } => {
                let rc = self.gpr(cell, RDX);
                dynasm!(self.ops ; mov rax, Rq(rc));
                let rs = self.gpr(src, R11);
                if checked {
                    let s = i.fs.expect("CellSetChecked has a frame state");
                    let bail = self.add_plain_bail(s, ip);
                    dynasm!(self.ops
                        ; mov r11, Rq(rs)
                        ; mov rcx, rdi
                        ; mov rdx, rax
                        ; mov r8, r11
                        ; mov rax, QWORD crate::vm::jit_cell_set_tdz_checked as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                    );
                } else {
                    let mirror = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                    dynasm!(self.ops
                        ; mov r11, Rq(rs)
                        ; mov edx, eax
                        ; mov rcx, [rdi + mirror]
                        ; mov [rcx + rdx * 8], r11
                    );
                    if !self.is_known_non_heap(src) {
                        let barrier = self.ops.new_dynamic_label();
                        let done = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; mov rax, r11
                            ; mov rcx, rax
                            ; shr rcx, 48
                            ; cmp ecx, 0x7FFD
                            ; je => barrier
                            ; => done
                        );
                        self.deferred_cold.push(ColdTask::StoreBarrierNoVol {
                            lbl: barrier,
                            done,
                            obj: None,
                        });
                    }
                }
            }
            Op::MakeCell {
                reg,
                init,
                tdz,
                fn_name,
                ip,
            } => {
                if let Some(d3_deopt) = self.d3_deopt_transient.or(self.d3_deopt) {
                    use crate::vm::host_api::{
                        JIT_CELL_MIRROR_RAW_OFFSET, JIT_READY_CELLS_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                    };
                    const CELL_MASK: i8 =
                        (crate::heap::JIT_SLOW_GC_REQUESTED | crate::heap::JIT_SLOW_GC_STRESS) as i8;
                    dynasm!(self.ops
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], CELL_MASK
                        ; jnz => d3_deopt
                        ; mov r10, [rdi + JIT_READY_CELLS_OFFSET as i32]
                        ; cmp r10, [rdi + JIT_READY_CELLS_OFFSET as i32 + 8]
                        ; je => d3_deopt
                    );
                    if tdz {
                        dynasm!(self.ops ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64);
                    } else if let Some(iv) = init {
                        if self.rep(iv) == Rep::F64 {
                            let xv = self.xmm(iv, X1);
                            self.box_f64(xv, R11);
                        } else {
                            self.emit_d3_load_arg_non_f64(Some(iv), R11);
                        }
                    } else {
                        dynasm!(self.ops ; mov r11, QWORD Value::UNDEFINED.bits() as i64);
                    }
                    dynasm!(self.ops
                        ; mov rax, [rdi + JIT_READY_CELLS_OFFSET as i32]
                        ; lea rcx, [rax + 4]
                        ; mov [rdi + JIT_READY_CELLS_OFFSET as i32], rcx
                        ; mov eax, DWORD [rax]
                        ; mov rcx, [rdi + JIT_CELL_MIRROR_RAW_OFFSET as i32]
                        ; mov [rcx + rax * 8], r11
                        ; mov r11, QWORD Value::heap(0).bits() as i64
                        ; or rax, r11
                    );
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                    return;
                }
                let s = i.fs.expect("MakeCell has a frame state");
                let ready = if !fn_name {
                    if let Some(iv) = init {
                        self.ensure_window_reg(reg, iv);
                    }
                    super::super::emit_misc::emit_ready_make_cell(&mut self.ops, reg, tdz)
                } else {
                    None
                };
                if let Some(done) = ready {
                    let miss = self.ops.new_dynamic_label();
                    dynasm!(self.ops ; jmp => miss ; => done);
                    self.deferred_cold.push(ColdTask::MakeHelperSlow {
                        lbl: miss,
                        done,
                        helper: crate::vm::jit_make_cell as *const () as u64,
                        s,
                        ip,
                    });
                    self.invalidate_window_state(s);
                } else {
                    self.write_state(s);
                    let fip = ((f.func_id as u64) << 32) | ip as u64;
                    let window = u64::from(f.reg_count.max(1));
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD fip as i64
                        ; mov r9, QWORD window as i64
                        ; mov rax, QWORD crate::vm::jit_make_cell as *const () as i64
                        ; call rax
                    );
                    self.leave_on_sentinel(ip);
                }
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), [rbx + 8 * reg as i32]);
                self.done_gpr(d, st);
                self.invalidate_window_reg(reg);
            }
            Op::MakeClosure {
                dst,
                ip,
                captures,
                inlined_plan,
            } => {
                let fast_miss = if let Some(d3_deopt) = self.d3_deopt_transient.or(self.d3_deopt) {
                    Some(d3_deopt)
                } else if inlined_plan.is_some() {
                    let s = i.fs.expect("inlined MakeClosure has a frame state");
                    let call_ip = f.states[s as usize].ip;
                    Some(self.add_plain_bail(s, call_ip))
                } else {
                    None
                };
                if let Some(miss) = fast_miss {
                    use crate::bytecode::UpvalSource;
                    use crate::heap::UPVAL_MIRROR_PACKED_BIT;
                    use crate::vm::host_api::{
                        JIT_HOT_MIRROR_RAW_OFFSET, JIT_OBJS_RAW_OFFSET,
                        JIT_READY_CLOSURES_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                        JIT_THIS_MIRROR_RAW_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET,
                    };
                    let plan = f
                        .plain_closure_plan(ip, inlined_plan)
                        .expect("fast MakeClosure verified plan");
                    let cl = crate::heap::closure_layout()
                        .expect("fast MakeClosure verified layout");
                    // Pure prefix: verify rare-state flags and ready slot availability
                    // before popping `ready_closures.next`.
                    const CLOSURE_MASK: i8 = (crate::heap::JIT_SLOW_GC_REQUESTED
                        | crate::heap::JIT_SLOW_GC_STRESS
                        | crate::heap::JIT_SLOW_OBJ_REALM
                        | crate::heap::JIT_SLOW_EVAL_SCOPE) as i8;
                    dynasm!(self.ops
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], CLOSURE_MASK
                        ; jnz => miss
                        ; mov r10, [rdi + JIT_READY_CLOSURES_OFFSET as i32]
                        ; cmp r10, [rdi + JIT_READY_CLOSURES_OFFSET as i32 + 8]
                        ; je => miss
                    );
                    // Both refill and nursery recycling set this_val and this_mirror
                    // to undefined. Only an arrow capturing another value needs stores.
                    let this_capture = plan
                        .this_reg
                        .map(|tr| {
                            captures
                                .iter()
                                .find_map(|&(r, v)| (r == tr).then_some(v))
                                .expect("this_reg present in captures")
                        })
                        .filter(|&tv| self.imm_boxed_bits(tv) != Some(Value::UNDEFINED.bits()));
                    // closure_layout() verifies a 64-byte slot. Staging takes at most
                    // 40 bytes of captures plus 8 for this, so both regions fit disp8.
                    let this_stage_off = (crate::heap::INLINE_VAL_UPVALS_CAP * 8) as i8;
                    let n = plan.upvalues.len();
                    let direct_vals_ok = plan.is_vals
                        && super::opt_d3_make_closure_reg_enabled()
                        && plan.upvalues.iter().all(|src| match *src {
                            UpvalSource::ParentLocalVal(reg) => captures
                                .iter()
                                .find_map(|&(r, v)| (r == reg).then_some(v))
                                .is_some_and(|cv| self.rep(cv) == Rep::Tagged),
                            UpvalSource::ParentUpvalVal(_) => {
                                matches!(self.d3_upval_mode, D3UpvalMode::DirectPtr)
                            }
                            UpvalSource::ParentLocal(_) | UpvalSource::ParentUpval(_) => false,
                        })
                        && this_capture.is_none_or(|tv| self.rep(tv) == Rep::Tagged);
                    if direct_vals_ok {
                        // Direct-write `Upvals::Vals` fast path: reuse `r10` (already holds
                        // `ready_closures.next`) and write captures straight into the closure
                        // slot with zero `OUT_AREA` stack staging or store-forwarding stalls.
                        // Safe because `alloc::GPRS` never assigns `rax`/`rcx`/`rdx`/`r10`/`r11`
                        // and `Rep::Tagged` / `DirectPtr` loads never clobber `rax`/`rdx`.
                        dynasm!(self.ops
                            ; lea rcx, [r10 + 4]
                            ; mov [rdi + JIT_READY_CLOSURES_OFFSET as i32], rcx
                            ; mov eax, DWORD [r10]
                            ; mov rdx, rax
                            ; shl rdx, 6
                            ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                            ; mov DWORD [BYTE rdx + cl.func_off as i8], plan.child as i32
                            ; mov BYTE [BYTE rdx + cl.upvals_tag_off as i8], cl.vals_tag as i8
                            ; mov BYTE [BYTE rdx + cl.vals_len_off as i8], n as i8
                        );
                        for (k, src) in plan.upvalues.iter().enumerate() {
                            let val_off = cl.vals_off as i8 + (k * 8) as i8;
                            match *src {
                                UpvalSource::ParentLocalVal(reg) => {
                                    let cv = captures
                                        .iter()
                                        .find_map(|&(r, v)| (r == reg).then_some(v))
                                        .expect("ParentLocalVal present in captures");
                                    if self.imm_boxed_bits(cv).is_none() {
                                        if let Loc::Gpr(r) = self.a.loc[cv as usize] {
                                            dynasm!(self.ops ; mov [BYTE rdx + val_off], Rq(r));
                                            continue;
                                        }
                                    }
                                    self.emit_d3_load_arg_non_f64(Some(cv), R11);
                                    dynasm!(self.ops ; mov [BYTE rdx + val_off], r11);
                                }
                                UpvalSource::ParentUpvalVal(u) => {
                                    self.emit_d3_load_upval_val(u, R11);
                                    dynasm!(self.ops ; mov [BYTE rdx + val_off], r11);
                                }
                                UpvalSource::ParentLocal(_) | UpvalSource::ParentUpval(_) => {
                                    unreachable!("Upvals::Vals plan only allows value sources")
                                }
                            }
                        }
                        if let Some(tv) = this_capture {
                            let r_this = if self.imm_boxed_bits(tv).is_none() {
                                if let Loc::Gpr(r) = self.a.loc[tv as usize] {
                                    r
                                } else {
                                    self.emit_d3_load_arg_non_f64(Some(tv), R11);
                                    R11
                                }
                            } else {
                                self.emit_d3_load_arg_non_f64(Some(tv), R11);
                                R11
                            };
                            dynasm!(self.ops
                                ; mov [BYTE rdx + cl.this_off as i8], Rq(r_this)
                                ; mov rcx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                                ; mov [rcx + rax * 8], Rq(r_this)
                            );
                        }
                        dynasm!(self.ops
                            ; mov rcx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; mov r10, rax
                            ; shl r10, 4
                            ; mov DWORD [BYTE rcx + r10 + HOT_FID_DISP], plan.child as i32
                            ; mov r11, QWORD UPVAL_MIRROR_PACKED_BIT as i64
                            ; or r11, rax
                            ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                            ; mov [rcx + rax * 8], r11
                            ; mov r11, QWORD Value::heap(0).bits() as i64
                            ; or rax, r11
                        );
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                        return;
                    }
                    if plan.is_vals {
                        for (k, src) in plan.upvalues.iter().enumerate() {
                            let off = (k * 8) as i8;
                            match *src {
                                UpvalSource::ParentLocalVal(reg) => {
                                    let cv = captures
                                        .iter()
                                        .find_map(|&(r, v)| (r == reg).then_some(v))
                                        .expect("ParentLocalVal present in captures");
                                    if self.rep(cv) == Rep::F64 {
                                        let xv = self.xmm(cv, X1);
                                        self.box_f64(xv, R11);
                                    } else {
                                        self.emit_d3_load_arg_non_f64(Some(cv), R11);
                                    }
                                    dynasm!(self.ops ; mov [BYTE rsp + off], r11);
                                }
                                UpvalSource::ParentUpvalVal(u) => {
                                    self.emit_d3_load_upval_val(u, R11);
                                    dynasm!(self.ops ; mov [BYTE rsp + off], r11);
                                }
                                UpvalSource::ParentLocal(_) | UpvalSource::ParentUpval(_) => {
                                    unreachable!("Upvals::Vals plan only allows value sources")
                                }
                            }
                        }
                    } else {
                        let heap_tag_hi16 = (Value::heap(0).bits() >> 48) as i32;
                        for (k, src) in plan.upvalues.iter().enumerate() {
                            let off = (k * 4) as i8;
                            match *src {
                                UpvalSource::ParentLocal(reg) => {
                                    let cv = captures
                                        .iter()
                                        .find_map(|&(r, v)| (r == reg).then_some(v))
                                        .expect("ParentLocal present in captures");
                                    if self.rep(cv) == Rep::F64 {
                                        let xv = self.xmm(cv, X1);
                                        self.box_f64(xv, R11);
                                    } else {
                                        self.emit_d3_load_arg_non_f64(Some(cv), R11);
                                    }
                                    dynasm!(self.ops
                                        ; mov rax, r11
                                        ; shr rax, 48
                                        ; cmp eax, heap_tag_hi16
                                        ; jne => miss
                                        ; mov DWORD [BYTE rsp + off], r11d
                                    );
                                }
                                UpvalSource::ParentUpval(u) => {
                                    super::super::emit_misc::emit_load_upval_cell(
                                        &mut self.ops,
                                        3, /* rbx */
                                        plan.parent_upval_count as usize,
                                        u,
                                        R11,
                                    );
                                    dynasm!(self.ops ; mov DWORD [BYTE rsp + off], r11d);
                                }
                                UpvalSource::ParentLocalVal(_) | UpvalSource::ParentUpvalVal(_) => {
                                    unreachable!("Upvals::Inline plan only allows cell sources")
                                }
                            }
                        }
                        if n == 3 {
                            dynasm!(self.ops
                                ; mov eax, DWORD [rsp + 0]
                                ; or eax, DWORD [rsp + 4]
                                ; or eax, DWORD [rsp + 8]
                                ; test eax, 0xFFF0_0000u32 as i32
                                ; jnz => miss
                            );
                        }
                    }
                    if let Some(tv) = this_capture {
                        if self.rep(tv) == Rep::F64 {
                            let xv = self.xmm(tv, X1);
                            self.box_f64(xv, R11);
                        } else {
                            self.emit_d3_load_arg_non_f64(Some(tv), R11);
                        }
                        dynasm!(self.ops ; mov [BYTE rsp + this_stage_off], r11);
                    }
                    // Pop ready slot and initialize `HeapObj::Closure` + mirrors.
                    dynasm!(self.ops
                        ; mov rax, [rdi + JIT_READY_CLOSURES_OFFSET as i32]
                        ; lea rcx, [rax + 4]
                        ; mov [rdi + JIT_READY_CLOSURES_OFFSET as i32], rcx
                        ; mov eax, DWORD [rax]
                        ; mov rdx, rax
                        ; shl rdx, 6
                        ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                        ; mov DWORD [BYTE rdx + cl.func_off as i8], plan.child as i32
                    );
                    if plan.is_vals {
                        dynasm!(self.ops
                            ; mov BYTE [BYTE rdx + cl.upvals_tag_off as i8], cl.vals_tag as i8
                            ; mov BYTE [BYTE rdx + cl.vals_len_off as i8], n as i8
                        );
                        for k in 0..n {
                            let off = (k * 8) as i8;
                            let val_off = cl.vals_off as i8 + off;
                            dynasm!(self.ops
                                ; mov r11, [BYTE rsp + off]
                                ; mov [BYTE rdx + val_off], r11
                            );
                        }
                    } else {
                        dynasm!(self.ops
                            ; mov BYTE [BYTE rdx + cl.inline_len_off as i8], n as i8
                        );
                        for k in 0..n {
                            let off = (k * 4) as i8;
                            let slot_off = cl.inline_slots_off as i8 + off;
                            dynasm!(self.ops
                                ; mov r11d, DWORD [BYTE rsp + off]
                                ; mov DWORD [BYTE rdx + slot_off], r11d
                            );
                        }
                    }
                    if this_capture.is_some() {
                        dynasm!(self.ops
                            ; mov r11, [BYTE rsp + this_stage_off]
                            ; mov [BYTE rdx + cl.this_off as i8], r11
                            ; mov rcx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                            ; mov [rcx + rax * 8], r11
                        );
                    }
                    dynasm!(self.ops
                        ; mov rcx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; mov r10, rax
                        ; shl r10, 4
                        ; mov DWORD [BYTE rcx + r10 + HOT_FID_DISP], plan.child as i32
                    );
                    if plan.is_vals {
                        dynasm!(self.ops
                            ; mov r11, QWORD UPVAL_MIRROR_PACKED_BIT as i64
                            ; or r11, rax
                            ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                            ; mov [rcx + rax * 8], r11
                        );
                    } else {
                        match n {
                            0 => {
                                dynasm!(self.ops
                                    ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                    ; mov QWORD [rcx + rax * 8], 0
                                );
                            }
                            1 => {
                                dynasm!(self.ops
                                    ; mov r11d, DWORD [rsp + 0]
                                    ; mov r10, QWORD UPVAL_MIRROR_PACKED_BIT as i64
                                    ; or r11, r10
                                    ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                    ; mov [rcx + rax * 8], r11
                                );
                            }
                            2 => {
                                dynasm!(self.ops
                                    ; mov r11d, DWORD [rsp + 4]
                                    ; shl r11, 32
                                    ; mov r10d, DWORD [rsp + 0]
                                    ; or r11, r10
                                    ; mov r10, QWORD UPVAL_MIRROR_PACKED_BIT as i64
                                    ; or r11, r10
                                    ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                    ; mov [rcx + rax * 8], r11
                                );
                            }
                            3 => {
                                dynasm!(self.ops
                                    ; mov r11d, DWORD [rsp + 0]
                                    ; mov r10d, DWORD [rsp + 4]
                                    ; shl r10, 20
                                    ; or r11, r10
                                    ; mov r10d, DWORD [rsp + 8]
                                    ; shl r10, 40
                                    ; or r11, r10
                                    ; mov r10, QWORD crate::heap::UPVAL_MIRROR_PACKED3_BIT as i64
                                    ; or r11, r10
                                    ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                    ; mov [rcx + rax * 8], r11
                                );
                            }
                            4..=crate::heap::INLINE_UPVALS_CAP => {
                                dynasm!(self.ops
                                    ; mov r11, QWORD crate::heap::UPVAL_MIRROR_INLINE_IDX_BIT as i64
                                    ; or r11, rax
                                    ; mov rcx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                                    ; mov [rcx + rax * 8], r11
                                );
                            }
                            _ => unreachable!("Upvals::Inline MakeClosure exceeds INLINE_UPVALS_CAP"),
                        }
                    }
                    dynasm!(self.ops
                        ; mov r11, QWORD Value::heap(0).bits() as i64
                        ; or rax, r11
                    );
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                    return;
                }
                let s = i.fs.expect("MakeClosure has a frame state");
                let ready = if let Some(plan) = f.plain_closures.get(&ip) {
                    for &(r, cv) in &captures {
                        self.ensure_window_reg(r, cv);
                    }
                    super::super::emit_misc::emit_ready_make_closure(&mut self.ops, plan, dst)
                } else {
                    None
                };
                if let Some(done) = ready {
                    let miss = self.ops.new_dynamic_label();
                    dynasm!(self.ops ; jmp => miss ; => done);
                    self.deferred_cold.push(ColdTask::MakeHelperSlow {
                        lbl: miss,
                        done,
                        helper: crate::vm::jit_make_closure as *const () as u64,
                        s,
                        ip,
                    });
                    self.invalidate_window_state(s);
                } else {
                    self.write_state(s);
                    let fip = ((f.func_id as u64) << 32) | ip as u64;
                    let window = u64::from(f.reg_count.max(1));
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD fip as i64
                        ; mov r9, QWORD window as i64
                        ; mov rax, QWORD crate::vm::jit_make_closure as *const () as i64
                        ; call rax
                    );
                    self.leave_on_sentinel(ip);
                }
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
                self.invalidate_window_reg(dst);
            }
            Op::ThisCheck { src, ip } => {
                let s = i.fs.expect("ThisCheck has a frame state");
                let bail = self.add_plain_bail(s, ip);
                let rx = self.gpr(src, RDX);
                let (d, st) = self.dst_gpr(v);
                let tc_slow = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                let tc_done = self.ops.new_dynamic_label();
                let tdz_off = crate::vm::host_api::JIT_THIS_TDZ_LEN_OFFSET as i32;
                let st_off = crate::vm::host_api::JIT_SUPER_THIS_NE_OFFSET as i32;
                dynasm!(self.ops
                    ; mov rax, Rq(rx)
                    ; cmp QWORD [rdi + tdz_off], 0
                    ; jne => tc_slow
                    ; cmp BYTE [rdi + st_off], 0
                    ; jne => tc_slow
                    ; mov Rq(d), rax
                    ; => tc_done
                );
                if self.d3_deopt.is_none() {
                    self.deferred_cold.push(ColdTask::ThisCheckSlow {
                        lbl: tc_slow,
                        done: tc_done,
                        d,
                        bail,
                    });
                }
                self.done_gpr(d, st);
            }
            Op::SuperCtorFetch {
                home_class_id,
                baked,
                epoch,
            } => {
                let (d, st) = self.dst_gpr(v);
                if let Some((home_idx, parent_bits)) = baked {
                    let scf_done = self.ops.new_dynamic_label();
                    let scf_slow = self.ops.new_dynamic_label();
                    let scf_baked = self.ops.new_dynamic_label();
                    let epoch_off = crate::vm::host_api::JIT_MI_CLASS_EPOCH_OFFSET as i32;
                    let proto_len_off = crate::vm::host_api::JIT_PROTO_LEN_OFFSET as i32;
                    let proto_raw_off = crate::vm::host_api::JIT_PROTO_RAW_OFFSET as i32;
                    dynasm!(self.ops
                        ; cmp DWORD [rdi + epoch_off], epoch as i32
                        ; jne => scf_slow
                        ; mov eax, home_idx as i32
                        ; cmp rax, QWORD [rdi + proto_len_off]
                        ; jae => scf_baked
                        ; mov r11, [rdi + proto_raw_off]
                        ; mov r10, [r11 + rax * 8]
                        ; test r10, r10
                        ; jz => scf_baked
                        ; mov Rq(d), r10
                        ; jmp => scf_done
                        ; => scf_baked
                        ; mov Rq(d), QWORD parent_bits as i64
                        ; => scf_done
                    );
                    self.deferred_cold.push(ColdTask::SuperCtorFetchSlow {
                        lbl: scf_slow,
                        done: scf_done,
                        d,
                        home_class_id,
                    });
                } else {
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov edx, home_class_id as i32
                        ; mov rax, QWORD crate::vm::jit_super_ctor_fetch as *const () as i64
                        ; call rax
                        ; mov Rq(d), rax
                    );
                }
                self.done_gpr(d, st);
            }
            Op::SuperCtorDirect {
                plan,
                ctor,
                arg_base,
                argc,
                ip,
                packed,
            } => {
                let s = i.fs.expect("SuperCtor has a frame state");
                self.write_state(s);
                let miss = self.ops.new_dynamic_label();
                let join = self.ops.new_dynamic_label();
                let bail = self.add_raw_bail(ip);
                let stub = self.shared.super_ctor as i64;
                let reg_hi = self.reg_hi();
                dynasm!(self.ops
                    ; mov rax, [rbx + 8 * ctor as i32]
                    ; mov rdx, QWORD (plan as *const crate::codegen::SuperCtorPlan as usize) as i64
                    ; lea r8, [rbx + 8 * arg_base as i32]
                    ; mov ecx, (reg_hi | argc as i32)
                    ; mov r10, QWORD stub
                    ; call r10
                    ;; crate::codegen::emit_call_exits(&mut self.ops, miss, bail)
                    ; => join
                );
                self.deferred_cold.push(ColdTask::CallOutFallback {
                    lbl: miss,
                    join,
                    write_s: None,
                    helper: crate::vm::jit_super_ctor_ic as *const () as u64,
                    ip,
                    packed,
                    argc,
                });
                self.invalidate_window_reg(0);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::ToPropKey { obj, src, ip } => {
                let s = i.fs.expect("ToPropKey has a frame state");
                let ro = self.gpr(obj, RDX);
                let rs = self.gpr(src, R11);
                let (d, st) = self.dst_gpr(v);
                let tpk_slow = self.ops.new_dynamic_label();
                let tpk_done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(ro)
                    ; shr rax, 48
                    ; cmp eax, 0x7FFB
                    ; je => tpk_slow
                    ; cmp eax, 0x7FFC
                    ; je => tpk_slow
                    ; mov rax, Rq(rs)
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, 0x7FFD
                    ; jne => tpk_done
                );
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    use crate::vm::host_api::{
                        JIT_HOT_MIRROR_LEN_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                    };
                    dynasm!(self.ops
                        ; mov r10d, eax
                        ; cmp r10d, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => tpk_slow
                        ; mov rcx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; shl r10, 4
                        ; cmp DWORD [BYTE rcx + r10 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                        ; jne => tpk_slow
                    );
                }
                #[cfg(feature = "safe-sandbox")]
                dynasm!(self.ops ; jmp => tpk_slow);
                dynasm!(self.ops
                    ; => tpk_done
                    ; mov Rq(d), rax
                );
                let tpk_join = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => tpk_join);
                self.deferred_cold.push(ColdTask::ColdOpSlow {
                    lbl: tpk_slow,
                    done: tpk_join,
                    d,
                    s,
                    ip,
                    cold_op: 14,
                });
                self.invalidate_window_state(s);
                self.done_gpr(d, st);
            }
            Op::ToConcatKey { src, ip } => {
                let s = i.fs.expect("ToConcatKey has a frame state");
                let rs = self.gpr(src, RDX);
                let (d, st) = self.dst_gpr(v);
                let tck_slow = self.ops.new_dynamic_label();
                let tck_done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rax, Rq(rs)
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, 0x7FFD
                    ; jne => tck_done
                );
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    use crate::vm::host_api::{
                        JIT_HOT_MIRROR_LEN_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                    };
                    dynasm!(self.ops
                        ; mov r10d, eax
                        ; cmp r10d, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => tck_slow
                        ; mov rcx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; shl r10, 4
                        ; cmp DWORD [BYTE rcx + r10 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                        ; jne => tck_slow
                    );
                }
                #[cfg(feature = "safe-sandbox")]
                dynasm!(self.ops ; jmp => tck_slow);
                dynasm!(self.ops
                    ; => tck_done
                    ; mov Rq(d), rax
                );
                let tck_join = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => tck_join);
                self.deferred_cold.push(ColdTask::ColdOpSlow {
                    lbl: tck_slow,
                    done: tck_join,
                    d,
                    s,
                    ip,
                    cold_op: 17,
                });
                self.invalidate_window_state(s);
                self.done_gpr(d, st);
            }
            Op::InitDataPropDyn {
                obj_reg,
                obj,
                key,
                val,
                ip,
            } => {
                let s = i.fs.expect("InitDataPropDyn has a frame state");
                self.write_state(s);
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rax, Rq(ro));
                let rk = self.gpr(key, R10);
                dynasm!(self.ops ; mov r10, Rq(rk));
                let rv = self.gpr(val, R11);
                let idp_done = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov r9, Rq(rv)
                    ; mov r8, r10
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_init_data_prop_dyn as *const () as i64
                    ; call rax
                    ; test rax, rax
                    ; jz => idp_done
                );
                self.call_written(crate::vm::jit_cold_op_ic as *const () as u64, ip, 0, 15);
                dynasm!(self.ops ; => idp_done);
                // Reload `obj` from the window (written by `write_state(s)` or
                // immutable read-only param) so a volatile-register `obj` is
                // never read after the native call clobbered `r8`/`r9`.
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), [rbx + 8 * obj_reg as i32]);
                self.done_gpr(d, st);
            }
            Op::MakeFunc { ip } => {
                #[cfg(not(feature = "safe-sandbox"))]
                if crate::heap::ready_objects_enabled() {
                    if let (Some(&child), Some(func_off)) =
                        (f.plain_makefunc.get(&ip), crate::heap::func_layout())
                    {
                        use crate::vm::host_api::{
                            JIT_HOT_MIRROR_RAW_OFFSET, JIT_OBJS_RAW_OFFSET,
                            JIT_READY_FUNCS_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                        };
                        let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                        let miss = d3_miss.unwrap_or_else(|| self.ops.new_dynamic_label());
                        let done = d3_miss.is_none().then(|| self.ops.new_dynamic_label());
                        let mask: i8 = if d3_miss.is_some() {
                            (crate::heap::JIT_SLOW_GC_REQUESTED
                                | crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM
                                | crate::heap::JIT_SLOW_EVAL_SCOPE) as i8
                        } else {
                            (crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM
                                | crate::heap::JIT_SLOW_EVAL_SCOPE) as i8
                        };
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], mask
                            ; jnz => miss
                            ; mov rax, [rdi + JIT_READY_FUNCS_OFFSET as i32]
                            ; cmp rax, [rdi + JIT_READY_FUNCS_OFFSET as i32 + 8]
                            ; je => miss
                            ; lea rcx, [rax + 4]
                            ; mov [rdi + JIT_READY_FUNCS_OFFSET as i32], rcx
                            ; mov eax, DWORD [rax]
                            ; mov rdx, rax
                            ; shl rdx, 6
                            ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                            ; mov DWORD [rdx + func_off], child as i32
                            ; mov rcx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; mov r10, rax
                            ; shl r10, 4
                            ; mov DWORD [BYTE rcx + r10 + HOT_FID_DISP], child as i32
                            ; mov r11, QWORD Value::heap(0).bits() as i64
                            ; or rax, r11
                        );
                        if let Some(done) = done {
                            let slow_full = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; jmp => done
                                ; => miss
                            );
                            let s = i.fs.expect("MakeFunc has a frame state");
                            self.write_state_cond(s);
                            dynasm!(self.ops
                                ; mov rcx, rdi
                                ; mov edx, child as i32
                                ; mov rax, QWORD crate::vm::jit_make_func_plain as *const () as i64
                                ; call rax
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; jne => done
                                ; => slow_full
                            );
                            let fip = ((f.func_id as u64) << 32 | ip as u64) as i64;
                            dynasm!(self.ops
                                ; mov rcx, rdi
                                ; mov rdx, QWORD fip
                                ; mov rax, QWORD crate::vm::jit_make_func as *const () as i64
                                ; call rax
                            );
                            self.leave_on_sentinel(ip);
                            dynasm!(self.ops ; => done);
                        }
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                        return;
                    }
                }
                let s = i.fs.expect("MakeFunc has a frame state");
                self.write_state(s);
                let fip = ((f.func_id as u64) << 32 | ip as u64) as i64;
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD fip
                    ; mov rax, QWORD crate::vm::jit_make_func as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::NewObject { hint, ip } => {
                let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                let s = i.fs.expect("NewObject has a frame state");
                #[cfg(not(feature = "safe-sandbox"))]
                if crate::heap::ready_objects_enabled() {
                    if let Some(class) = crate::heap::val_slab_class((hint as usize).max(1)) {
                        use crate::heap::{ReadyClass, ReadyObj};
                        use crate::vm::host_api::{JIT_READY_OFFSET, JIT_SLOW_FLAGS_OFFSET};
                        let next_off = (JIT_READY_OFFSET
                            + (class as usize) * std::mem::size_of::<ReadyClass>())
                            as i32;
                        let miss = d3_miss.unwrap_or_else(|| self.ops.new_dynamic_label());
                        let join = d3_miss.is_none().then(|| self.ops.new_dynamic_label());
                        // Pure prefix using ONLY `rax` before `miss` so live
                        // volatile SSA regs remain intact for `write_state_full(s)`.
                        let ready_mask: i8 = if d3_miss.is_some() {
                            (crate::heap::JIT_SLOW_GC_REQUESTED
                                | crate::heap::JIT_SLOW_GC_STRESS
                                | crate::heap::JIT_SLOW_OBJ_REALM) as i8
                        } else {
                            (crate::heap::JIT_SLOW_GC_STRESS | crate::heap::JIT_SLOW_OBJ_REALM)
                                as i8
                        };
                        dynasm!(self.ops
                            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], ready_mask
                            ; jnz => miss
                            ; mov rax, [rdi + next_off]
                            ; cmp rax, [rdi + next_off + 8]
                            ; je => miss
                            ; lea rcx, [rax + std::mem::size_of::<ReadyObj>() as i32]
                            ; mov [rdi + next_off], rcx
                            ; mov eax, DWORD [rax + 16]
                            ; mov rcx, QWORD Value::heap(0).bits() as i64
                            ; or rax, rcx
                        );
                        if let Some(join) = join {
                            dynasm!(self.ops ; => join);
                            self.deferred_cold.push(ColdTask::NewObjectSlow {
                                lbl: miss,
                                join,
                                s,
                                hint,
                                ip,
                            });
                            self.invalidate_window_state(s);
                        }
                        let (d, st) = self.dst_gpr(v);
                        dynasm!(self.ops ; mov Rq(d), rax);
                        self.done_gpr(d, st);
                        return;
                    }
                }
                debug_assert!(d3_miss.is_none(), "d3_new_object_ok verified fast path");
                self.write_state(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, hint as i32
                    ; mov rax, QWORD crate::vm::jit_new_object as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::NewPlannedObject { plan, ip } => {
                let s = i.fs.expect("NewPlannedObject has a frame state");
                self.write_state(s);
                let packed = ((f.func_id as u64) << 32 | plan as u64) as i64;
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed
                    ; mov rax, QWORD crate::vm::jit_new_planned_object as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::AppendDataProp { obj, name, val, ip } => {
                let s = i.fs.expect("AppendDataProp has a frame state");
                self.write_state(s);
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rax, Rq(ro));
                let rv = self.gpr(val, R11);
                let packed = ((f.func_id as u64) << 32 | name as u64) as i64;
                dynasm!(self.ops
                    ; mov r11, Rq(rv)
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8, QWORD packed
                    ; mov r9, r11
                    ; mov rax, QWORD crate::vm::jit_append_data_prop as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
            }
            Op::ObjectKeys { obj, callee, this_v, ip } => {
                let s = i.fs.expect("ObjectKeys has a frame state");
                self.write_state(s);
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rax, Rq(ro));
                let rc = self.gpr(callee, R10);
                dynasm!(self.ops ; mov r10, Rq(rc));
                let rt = self.gpr(this_v, R11);
                dynasm!(self.ops
                    ; mov r11, Rq(rt)
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8, r10
                    ; mov r9, r11
                    ; mov rax, QWORD crate::vm::jit_object_keys as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::HasProp {
                key,
                obj,
                ip,
                inlined,
                plan,
            } => {
                let (d, st) = self.dst_gpr(v);
                self.emit_has_prop(key, obj, ip, inlined, plan, fs, Some(d), None);
                self.done_gpr(d, st);
            }
            Op::TryArrSearch { arr, needle, is_includes } => {
                let (d, st) = self.dst_gpr(v);
                let arr_ok = self.f.heap.as_ref().and_then(|heap| {
                    if heap.arr_proto_ver == u32::MAX
                        || self.rep(arr) != Rep::Tagged
                        || self.rep(needle) == Rep::F64
                    {
                        return None;
                    }
                    let want_bits = if is_includes {
                        heap.arr_includes_intrinsic_bits
                    } else {
                        heap.arr_index_of_intrinsic_bits
                    };
                    let slot_ptr = super::super::emit_misc::arr_proto_fast_index(
                        if is_includes { "includes" } else { "indexOf" },
                    )
                    .map(|k| heap.arr_proto_slot_ptrs[k])
                    .unwrap_or(0);
                    (want_bits != 0 && slot_ptr != 0).then_some((heap.arr_proto_ver, slot_ptr, want_bits))
                });
                if let Some((arr_proto_ver, slot_ptr, want_bits)) = arr_ok {
                    use crate::vm::host_api::{
                        JIT_ARR_PROTO_IDX_OFFSET, JIT_VERSIONS_RAW_OFFSET,
                    };
                    let miss = self.ops.new_dynamic_label();
                    let done = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
                        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                        ; cmp DWORD [r10 + rax * 4], arr_proto_ver as i32
                        ; jne => miss
                        ; mov r10, QWORD slot_ptr as i64
                        ; mov r11, QWORD want_bits as i64
                        ; cmp [r10], r11
                        ; jne => miss
                    );
                    let arr_in_r8 = matches!(self.a.loc[arr as usize], Loc::Gpr(8));
                    if arr_in_r8 {
                        dynasm!(self.ops ; mov rdx, r8);
                        self.emit_d3_load_arg_non_f64(Some(needle), 8);
                    } else {
                        self.emit_d3_load_arg_non_f64(Some(needle), 8);
                        self.emit_d3_load_arg_non_f64(Some(arr), RDX);
                    }
                    dynasm!(self.ops
                        ; mov ecx, is_includes as i32
                        ; mov rax, QWORD self.shared.arr_search as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => done
                        ; => miss
                        ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                        ; => done
                        ; mov Rq(d), rax
                    );
                } else {
                    dynasm!(self.ops ; mov Rq(d), QWORD Value::UNINITIALIZED.bits() as i64);
                }
                self.done_gpr(d, st);
            }
            Op::LenOf { obj } => {
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(ro)
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.len_of as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::ForInKeys { obj, ip } => {
                let s = i.fs.expect("ForInKeys has a frame state");
                let heap = f.heap.expect("Tier O bodies have their helpers");
                self.write_state(s);
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(ro)
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.forin_keys as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::ForInLive { obj, key } => {
                let s = i.fs.expect("ForInLive has a frame state");
                let heap = f.heap.expect("Tier O bodies have their helpers");
                self.write_state(s);
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rax, Rq(ro));
                let rk = self.gpr(key, R11);
                dynasm!(self.ops
                    ; mov r11, Rq(rk)
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8, r11
                    ; mov rax, QWORD heap.forin_live as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::RegExpLitProbe { pattern, flags, ip } => {
                let bail = if let Some(d3) = self.d3_deopt {
                    d3
                } else {
                    let s = i.fs.expect("RegExpLitProbe has a frame state");
                    self.add_plain_bail(s, ip)
                };
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, f.func_id as i32
                    ; mov r8d, pattern as i32
                    ; mov r9d, flags as i32
                    ; mov rax, QWORD crate::vm::jit_regexp_lit_probe as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::RegExpLitTest {
                arg,
                pattern,
                flags,
                ip,
                packed,
            } => {
                let s = i.fs.expect("RegExpLitTest has a frame state");
                self.write_state(s);
                let slow = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let consts = (pattern as u64 | (flags as u64) << 32) as i64;
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, f.func_id as i32
                    ; mov r8, QWORD consts
                    ; mov r9, [rbx + 8 * arg as i32]
                    ; mov rax, QWORD crate::vm::jit_regexp_lit_test as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => slow
                );
                self.leave_on_sentinel(ip);
                dynasm!(self.ops ; jmp => done ; => slow);
                self.call_written(crate::vm::jit_regexp_lit_test_ic as *const () as u64, ip, packed, 0);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; => done
                    ; mov Rq(d), rax
                );
                self.done_gpr(d, st);
            }
            Op::RegExpMethod {
                op,
                exec_mode,
                callee,
                callee_v,
                this_v,
                this_ssa,
                arg_base,
                arg0_v,
                arg1_v,
                argc,
                ip,
                packed,
            } => {
                use crate::bytecode::RegExpMethod as R;
                if let Some(d3) = self.d3_deopt {
                    #[cfg(not(feature = "safe-sandbox"))]
                    if op == R::Replace
                        && exec_mode == RegExpExecMode::Normal
                        && argc == 2
                        && !f.rx_lit_ips.contains(&ip)
                    {
                        if let (Some(a0), Some(a1)) = (arg0_v, arg1_v) {
                            if self.rep(this_ssa) == Rep::Tagged
                                && self.rep(callee_v) == Rep::Tagged
                                && self.rep(a0) == Rep::Tagged
                                && self.rep(a1) == Rep::Tagged
                            {
                                let d3_miss = self.d3_deopt_transient.unwrap_or(d3);
                                let rc = self.gpr(callee_v, RDX);
                                dynasm!(self.ops ; mov [rsp + 32], Rq(rc));
                                self.regexp_args(this_ssa, a0, a1, None);
                                dynasm!(self.ops
                                    ; mov rcx, rdi
                                    ; mov rax, QWORD crate::vm::jit_d3_str_replace_nomatch as *const () as i64
                                    ; call rax
                                    ; .bytes crate::codegen::CMP_DEOPT
                                    ; je => d3_miss
                                );
                                let (d, st) = self.dst_gpr(v);
                                dynasm!(self.ops ; mov Rq(d), rax);
                                self.done_gpr(d, st);
                                return;
                            }
                        }
                        dynasm!(self.ops ; jmp => d3);
                        return;
                    }
                    let Some(a0) = arg0_v else {
                        dynasm!(self.ops ; jmp => d3);
                        return;
                    };
                    if op != R::Test
                        || exec_mode != RegExpExecMode::Normal
                        || argc != 1
                        || self.rep(this_ssa) != Rep::Tagged
                        || self.rep(callee_v) != Rep::Tagged
                        || self.rep(a0) != Rep::Tagged
                    {
                        dynasm!(self.ops ; jmp => d3);
                        return;
                    }
                    self.regexp_args(this_ssa, a0, callee_v, None);
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_d3_regexp_test as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => d3
                    );
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                    return;
                }
                let s = i.fs.expect("RegExpMethod has a frame state");
                #[cfg(not(feature = "safe-sandbox"))]
                let lit_packed = f.rx_lit_arg0.get(&v).copied();
                #[cfg(not(feature = "safe-sandbox"))]
                if let (R::MatchAll | R::Match, RegExpExecMode::CountOnly | RegExpExecMode::CountNonEmpty, Some(a0)) =
                    (op, exec_mode, arg0_v)
                {
                    let count_helper = match (op, lit_packed.is_some(), exec_mode == RegExpExecMode::CountNonEmpty) {
                        (R::Match, true, true) => crate::vm::jit_str_match_count_lit_reg::<true> as *const (),
                        (R::Match, false, true) => crate::vm::jit_str_match_count_reg::<true> as *const (),
                        (R::Match, true, false) => crate::vm::jit_str_match_count_lit_reg::<false> as *const (),
                        (R::Match, false, false) => crate::vm::jit_str_match_count_reg::<false> as *const (),
                        (_, true, _) => crate::vm::jit_str_matchall_count_lit_reg as *const (),
                        (_, false, _) => crate::vm::jit_str_matchall_count_reg as *const (),
                    } as i64;
                    self.stress_check(s);
                    let deopt = self.use_stub(Some(s));
                    if self.rep(this_ssa) != Rep::Tagged || self.rep(callee_v) != Rep::Tagged
                        || (lit_packed.is_none() && self.rep(a0) != Rep::Tagged)
                    {
                        dynasm!(self.ops ; jmp => deopt);
                        return;
                    }
                    self.regexp_args(this_ssa, a0, callee_v, lit_packed);
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rax, QWORD count_helper
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => deopt
                    );
                    let (d, st) = self.dst_gpr(v);
                    if i.rep == Rep::I32 {
                        dynasm!(self.ops ; mov Rd(d), eax);
                    } else {
                        let int_tag = Value::int(0).bits() as i64;
                        dynasm!(self.ops
                            ; mov r10, QWORD int_tag
                            ; or rax, r10
                            ; mov Rq(d), rax
                        );
                    }
                    self.done_gpr(d, st);
                    return;
                }
                #[cfg(not(feature = "safe-sandbox"))]
                if let (R::Match, 1, Some(a0), Some(start_v)) = (op, argc, arg0_v, arg1_v) {
                    let slice_req_masks: Option<u64> = match exec_mode {
                        RegExpExecMode::Spans {
                            req_len_mask,
                            req_num_mask,
                            req_str_mask,
                            allow_named,
                            require_arr_iter,
                        } => Some(
                            (req_len_mask as u64)
                                | ((req_num_mask as u64) << 16)
                                | ((req_str_mask as u64) << 32)
                                | (u64::from(allow_named) << 48)
                                | (u64::from(require_arr_iter) << 49),
                        ),
                        RegExpExecMode::BoolOnly => None,
                        RegExpExecMode::Normal | RegExpExecMode::CountOnly | RegExpExecMode::CountNonEmpty => unreachable!("slice_from fusion only rewrites Spans/BoolOnly"),
                    };
                    self.stress_check(s);
                    let deopt = self.use_stub(Some(s));
                    let rt = self.gpr(this_ssa, RDX);
                    dynasm!(self.ops ; mov [rsp + 0], Rq(rt));
                    if lit_packed.is_none() {
                        let ra = self.gpr(a0, RDX);
                        dynasm!(self.ops ; mov [rsp + 8], Rq(ra));
                    }
                    let rc = self.gpr(callee_v, RDX);
                    dynasm!(self.ops ; mov [rsp + 32], Rq(rc));
                    match self.rep(start_v) {
                        Rep::Tagged => {
                            let rs = self.gpr(start_v, RAX);
                            dynasm!(self.ops ; mov r8, Rq(rs));
                        }
                        Rep::I32 => {
                            let rs = self.gpr(start_v, RAX);
                            dynasm!(self.ops
                                ; mov eax, Rd(rs)
                                ; mov r10, QWORD Value::int(0).bits() as i64
                                ; or rax, r10
                                ; mov r8, rax
                            );
                        }
                        Rep::F64 => {
                            let xs = self.xmm(start_v, X1);
                            dynasm!(self.ops
                                ; movq rax, Rx(xs)
                                ; mov r10, QWORD Value::num(f64::NAN).bits() as i64
                                ; ucomisd Rx(xs), Rx(xs)
                                ; cmovp rax, r10
                                ; mov r8, rax
                            );
                        }
                        _ => unreachable!("slice_from fusion guards start_v rep"),
                    }
                    let helper_ptr = if let Some(req_masks) = slice_req_masks {
                        dynasm!(self.ops
                            ; mov r10, QWORD req_masks as i64
                            ; mov [rsp + 40], r10
                        );
                        if lit_packed.is_some() {
                            crate::vm::jit_str_slice_match_spans_lit_reg as *const () as i64
                        } else {
                            crate::vm::jit_str_slice_match_spans as *const () as i64
                        }
                    } else if lit_packed.is_some() {
                        crate::vm::jit_str_slice_match_bool_lit_reg as *const () as i64
                    } else {
                        crate::vm::jit_str_slice_match_bool as *const () as i64
                    };
                    if let Some(lp) = lit_packed {
                        dynasm!(self.ops ; mov r9, QWORD lp as i64);
                    } else {
                        dynasm!(self.ops ; mov r9, [rsp + 8]);
                    }
                    dynasm!(self.ops
                        ; mov rdx, [rsp + 0]
                        ; mov rcx, rdi
                        ; mov rax, QWORD helper_ptr
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => deopt
                    );
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                    return;
                }
                if let (
                    R::Exec | R::Match,
                    RegExpExecMode::Spans {
                        req_len_mask,
                        req_num_mask,
                        req_str_mask,
                        allow_named,
                        require_arr_iter,
                    },
                    Some(a0),
                ) = (op, exec_mode, arg0_v)
                {
                    self.stress_check(s);
                    let deopt = self.use_stub(Some(s));
                    let req_masks: u64 = (req_len_mask as u64)
                        | ((req_num_mask as u64) << 16)
                        | ((req_str_mask as u64) << 32)
                        | (u64::from(allow_named) << 48)
                        | (u64::from(require_arr_iter) << 49);
                    #[cfg(not(feature = "safe-sandbox"))]
                    let spans_lit = if op == R::Match { lit_packed } else { None };
                    #[cfg(feature = "safe-sandbox")]
                    let spans_lit: Option<u64> = None;
                    let helper_ptr = if op == R::Match {
                        #[cfg(not(feature = "safe-sandbox"))]
                        if spans_lit.is_some() {
                            crate::vm::jit_str_match_spans_lit_reg as *const () as i64
                        } else {
                            crate::vm::jit_str_match_spans as *const () as i64
                        }
                        #[cfg(feature = "safe-sandbox")]
                        {
                            crate::vm::jit_str_match_spans as *const () as i64
                        }
                    } else {
                        crate::vm::jit_regexp_exec_spans as *const () as i64
                    };
                    self.regexp_args(this_ssa, a0, callee_v, spans_lit);
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov r10, QWORD req_masks as i64
                        ; mov [rsp + 32], r10
                        ; mov rax, QWORD helper_ptr
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => deopt
                    );
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                    return;
                }
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let done = self.ops.new_dynamic_label();
                #[cfg(not(feature = "safe-sandbox"))]
                let lit_reg = lit_packed;
                #[cfg(feature = "safe-sandbox")]
                let lit_reg: Option<u64> = None;
                let reg_fast_1arg: Option<(i64, bool)> = if argc == 1 {
                    match (op, exec_mode) {
                        (R::Test, _) => Some((crate::vm::jit_d3_regexp_test as *const () as i64, false)),
                        (R::Exec, RegExpExecMode::BoolOnly) => {
                            Some((crate::vm::jit_regexp_exec_bool_reg as *const () as i64, false))
                        }
                        (R::Match, RegExpExecMode::BoolOnly) => {
                            #[cfg(not(feature = "safe-sandbox"))]
                            let h = if lit_reg.is_some() {
                                crate::vm::jit_str_match_bool_lit_reg as *const () as i64
                            } else {
                                crate::vm::jit_str_match_bool_reg as *const () as i64
                            };
                            #[cfg(feature = "safe-sandbox")]
                            let h = crate::vm::jit_str_match_bool_reg as *const () as i64;
                            Some((h, false))
                        }
                        (R::Match, RegExpExecMode::Normal) => {
                            #[cfg(not(feature = "safe-sandbox"))]
                            let h = if lit_reg.is_some() {
                                crate::vm::jit_str_match_lit_reg as *const () as i64
                            } else {
                                crate::vm::jit_str_match_direct_reg as *const () as i64
                            };
                            #[cfg(feature = "safe-sandbox")]
                            let h = crate::vm::jit_str_match_direct_reg as *const () as i64;
                            Some((h, true))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let (Some((helper_ptr, may_throw)), Some(a0)) = (reg_fast_1arg, arg0_v) {
                    if self.rep(this_ssa) == Rep::Tagged
                        && self.rep(callee_v) == Rep::Tagged
                        && (lit_reg.is_some() || self.rep(a0) == Rep::Tagged)
                    {
                        self.regexp_args(this_ssa, a0, callee_v, lit_reg);
                        dynasm!(self.ops
                            ; mov rcx, rdi
                            ; mov rax, QWORD helper_ptr
                            ; call rax
                        );
                        if may_throw {
                            let slow_flush = self.ops.new_dynamic_label();
                            let exit = self.add_raw_bail(ip);
                            dynasm!(self.ops
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; je => slow_flush
                                ; .bytes crate::codegen::CMP_THREW
                                ; jne => done
                                ; => slow_flush
                                ; mov [rsp + 40], rax
                            );
                            self.write_state_cond(s);
                            dynasm!(self.ops
                                ; mov rax, [rsp + 40]
                                ; .bytes crate::codegen::CMP_THREW
                                ; je => exit
                            );
                            #[cfg(not(feature = "safe-sandbox"))]
                            if let Some(lp) = lit_reg {
                                dynasm!(self.ops
                                    ; mov rcx, rdi
                                    ; mov rdx, QWORD lp as i64
                                    ; mov rax, QWORD crate::vm::jit_materialize_regexp_lit as *const () as i64
                                    ; call rax
                                    ; .bytes crate::codegen::CMP_THREW
                                    ; je => exit
                                    ; mov [rbx + 8 * arg_base as i32], rax
                                );
                                self.invalidate_window_reg(arg_base);
                            }
                        } else {
                            dynasm!(self.ops
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; jne => done
                            );
                            self.write_state_cond(s);
                            #[cfg(not(feature = "safe-sandbox"))]
                            if let Some(lp) = lit_reg {
                                let exit = self.add_raw_bail(ip);
                                dynasm!(self.ops
                                    ; mov rcx, rdi
                                    ; mov rdx, QWORD lp as i64
                                    ; mov rax, QWORD crate::vm::jit_materialize_regexp_lit as *const () as i64
                                    ; call rax
                                    ; .bytes crate::codegen::CMP_THREW
                                    ; je => exit
                                    ; mov [rbx + 8 * arg_base as i32], rax
                                );
                                self.invalidate_window_reg(arg_base);
                            }
                        }
                    } else {
                        debug_assert!(lit_reg.is_none());
                        self.write_state(s);
                    }
                } else if let (R::Replace, 2, Some(a0), Some(a1)) = (op, argc, arg0_v, arg1_v) {
                    if self.rep(this_ssa) == Rep::Tagged
                        && self.rep(callee_v) == Rep::Tagged
                        && (lit_reg.is_some() || self.rep(a0) == Rep::Tagged)
                        && self.rep(a1) == Rep::Tagged
                    {
                        let rt = self.gpr(this_ssa, RDX);
                        dynasm!(self.ops ; mov [rsp + 0], Rq(rt));
                        if lit_reg.is_none() {
                            let ra0 = self.gpr(a0, RDX);
                            dynasm!(self.ops ; mov [rsp + 8], Rq(ra0));
                        }
                        let ra1 = self.gpr(a1, RDX);
                        dynasm!(self.ops ; mov [rsp + 16], Rq(ra1));
                        let rc = self.gpr(callee_v, RDX);
                        let slow_flush = self.ops.new_dynamic_label();
                        let exit = self.add_raw_bail(ip);
                        #[cfg(not(feature = "safe-sandbox"))]
                        let rep_helper = if let Some(lp) = lit_reg {
                            dynasm!(self.ops ; mov r8, QWORD lp as i64);
                            crate::vm::jit_str_replace_lit_reg as *const () as i64
                        } else {
                            dynasm!(self.ops ; mov r8, [rsp + 8]);
                            crate::vm::jit_str_replace_direct_reg as *const () as i64
                        };
                        #[cfg(feature = "safe-sandbox")]
                        let rep_helper = {
                            dynasm!(self.ops ; mov r8, [rsp + 8]);
                            crate::vm::jit_str_replace_direct_reg as *const () as i64
                        };
                        dynasm!(self.ops
                            ; mov [rsp + 32], Rq(rc)
                            ; mov r9, [rsp + 16]
                            ; mov rdx, [rsp + 0]
                            ; mov rcx, rdi
                            ; mov rax, QWORD rep_helper
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => slow_flush
                            ; .bytes crate::codegen::CMP_THREW
                            ; jne => done
                            ; => slow_flush
                            ; mov [rsp + 40], rax
                        );
                        self.write_state_cond(s);
                        dynasm!(self.ops
                            ; mov rax, [rsp + 40]
                            ; .bytes crate::codegen::CMP_THREW
                            ; je => exit
                        );
                        #[cfg(not(feature = "safe-sandbox"))]
                        if let Some(lp) = lit_reg {
                            dynasm!(self.ops
                                ; mov rcx, rdi
                                ; mov rdx, QWORD lp as i64
                                ; mov rax, QWORD crate::vm::jit_materialize_regexp_lit as *const () as i64
                                ; call rax
                                ; .bytes crate::codegen::CMP_THREW
                                ; je => exit
                                ; mov [rbx + 8 * arg_base as i32], rax
                            );
                            self.invalidate_window_reg(arg_base);
                        }
                    } else {
                        debug_assert!(lit_reg.is_none());
                        self.write_state(s);
                    }
                } else {
                    debug_assert!(lit_reg.is_none());
                    self.write_state(s);
                }
                let direct_on = match op {
                    R::Test | R::Exec => crate::vm::regexp_call_direct_enabled(),
                    R::MatchAll | R::Match if argc >= 1 => crate::vm::string_regexp_call_direct_enabled(),
                    R::Replace if argc >= 2 => crate::vm::string_regexp_call_direct_enabled(),
                    _ => false,
                };
                if direct_on {
                    let slow = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + 8 * this_v as i32]
                    );
                    match op {
                        R::Test | R::Exec => {
                            if argc == 0 {
                                dynasm!(self.ops ; mov r8, QWORD Value::UNDEFINED.bits() as i64);
                            } else {
                                dynasm!(self.ops ; mov r8, [rbx + 8 * arg_base as i32]);
                            }
                            let mode_code = if op == R::Test {
                                1i32
                            } else if exec_mode == RegExpExecMode::BoolOnly {
                                2i32
                            } else {
                                0i32
                            };
                            dynasm!(self.ops
                                ; mov r9d, mode_code
                                ; mov rax, QWORD heap.regexp_call_direct as i64
                            );
                        }
                        R::MatchAll | R::Replace | R::Match => {
                            let op_code = match op {
                                R::Replace => 1,
                                R::Match => 2,
                                _ => 0,
                            };
                            dynasm!(self.ops
                                ; lea r8, [rbx + 8 * arg_base as i32]
                                ; mov r9d, op_code
                                ; mov rax, QWORD heap.string_regexp_call_direct as i64
                            );
                        }
                    }
                    dynasm!(self.ops
                        ; mov r10, [rbx + 8 * callee as i32]
                        ; mov [rsp + 32], r10
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => slow
                    );
                    self.leave_on_sentinel(ip);
                    dynasm!(self.ops ; jmp => done ; => slow);
                }
                self.call_written(crate::vm::jit_call_with_this_ic as *const () as u64, ip, packed, argc);
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops
                    ; => done
                    ; mov Rq(d), rax
                );
                self.done_gpr(d, st);
            }
            Op::ToNum { src, ip } => {
                let s = i.fs.expect("ToNum has a frame state");
                self.stress_check(s);
                let bail = self.add_plain_bail(s, ip);
                let done = self.ops.new_dynamic_label();
                let rs = self.gpr(src, RAX);
                dynasm!(self.ops
                    ; mov rax, Rq(rs)
                    ; mov rcx, rax
                    ; shr rcx, 48
                    ; sub ecx, 0x7FFA
                    ; cmp ecx, 5
                    ; ja => done
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_to_num_slow as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; => done
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::StringFromChar {
                is_code_point,
                callee,
                arg,
                ip,
                inlined,
            } => {
                let s = i.fs.expect("StringFromChar has a frame state");
                self.stress_check(s);
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let want_bits = if is_code_point {
                    heap.str_from_code_point_bits
                } else {
                    heap.str_from_char_code_bits
                };
                let d3_miss = self.d3_deopt_transient.or(self.d3_deopt);
                let slow = if let Some(m) = d3_miss {
                    m
                } else if inlined {
                    self.use_stub(Some(s))
                } else {
                    self.ops.new_dynamic_label()
                };
                let done = (d3_miss.is_none() && !inlined).then(|| self.ops.new_dynamic_label());
                let callee_proven = matches!(
                    f.insts[callee as usize].op,
                    Op::ConstTagged(bits) if bits == want_bits
                );
                if !callee_proven {
                    let rc = self.gpr(callee, RDX);
                    dynasm!(self.ops
                        ; mov r10, QWORD want_bits as i64
                        ; cmp Rq(rc), r10
                        ; jne => slow
                    );
                }
                match self.rep(arg) {
                    Rep::I32 => {
                        let ra = self.gpr(arg, RAX);
                        if ra != RAX {
                            dynasm!(self.ops ; mov eax, Rd(ra));
                        } else {
                            dynasm!(self.ops ; mov eax, eax);
                        }
                        dynasm!(self.ops
                            ; cmp eax, 127
                            ; ja => slow
                        );
                    }
                    Rep::F64 => {
                        let xa = self.xmm(arg, X1);
                        dynasm!(self.ops
                            ; cvttsd2si eax, Rx(xa)
                            ; cvtsi2sd xmm0, eax
                            ; ucomisd xmm0, Rx(xa)
                            ; jp => slow
                            ; jne => slow
                            ; cmp eax, 127
                            ; ja => slow
                        );
                    }
                    Rep::Tagged => {
                        let ra = self.gpr(arg, RDX);
                        dynasm!(self.ops
                            ; mov rax, Rq(ra)
                            ; mov r10, rax
                            ; shr r10, 48
                            ; cmp r10d, 0x7FF9
                            ; jne => slow
                            ; mov eax, eax
                            ; cmp eax, 127
                            ; ja => slow
                        );
                    }
                    Rep::Bool | Rep::Raw | Rep::Void => {
                        dynasm!(self.ops ; jmp => slow);
                    }
                }
                dynasm!(self.ops
                    ; mov r10, QWORD crate::codegen::HEAP_TAG as i64
                    ; or rax, r10
                );
                if let Some(done) = done {
                    dynasm!(self.ops ; => done);
                    self.deferred_cold.push(ColdTask::CallOutFallback {
                        lbl: slow,
                        join: done,
                        write_s: Some(s),
                        helper: crate::vm::jit_static_fn_ic as *const () as u64,
                        ip,
                        packed: 0,
                        argc: 0,
                    });
                    self.invalidate_window_state(s);
                }
                if i.rep != Rep::Void {
                    let (d, st) = self.dst_gpr(v);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.done_gpr(d, st);
                }
            }
            Op::RegExpSpanLen { exec_v, k } => {
                let s = i.fs.expect("RegExpSpanLen has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let re = self.gpr(exec_v, RAX);
                let base_off = crate::vm::host_api::JIT_EXEC_SPANS_OFFSET as i32;
                let valid_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_VALID_OFF as i32;
                let st_off = base_off + (k as i32) * 8;
                let en_off = st_off + 4;
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(re), rcx
                    ; jne => deopt
                    ; cmp DWORD [rdi + valid_off], 0
                    ; je => deopt
                    ; mov eax, DWORD [rdi + en_off]
                    ; sub eax, DWORD [rdi + st_off]
                );
                let (d, st) = self.dst_gpr(v);
                if i.rep == Rep::I32 {
                    dynasm!(self.ops ; mov Rd(d), eax);
                } else {
                    dynasm!(self.ops
                        ; mov rcx, QWORD TAG_INT as i64
                        ; or rax, rcx
                        ; mov Rq(d), rax
                    );
                }
                self.done_gpr(d, st);
            }
            Op::RegExpSpanArrLen { exec_v } => {
                let s = i.fs.expect("RegExpSpanArrLen has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let re = self.gpr(exec_v, RAX);
                let base_off = crate::vm::host_api::JIT_EXEC_SPANS_OFFSET as i32;
                let valid_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_VALID_OFF as i32;
                let ng_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_NGROUPS_OFF as i32;
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(re), rcx
                    ; jne => deopt
                    ; cmp DWORD [rdi + valid_off], 0
                    ; je => deopt
                    ; mov eax, DWORD [rdi + ng_off]
                    ; add eax, 1
                );
                let (d, st) = self.dst_gpr(v);
                if i.rep == Rep::I32 {
                    dynasm!(self.ops ; mov Rd(d), eax);
                } else {
                    dynasm!(self.ops
                        ; mov rcx, QWORD TAG_INT as i64
                        ; or rax, rcx
                        ; mov Rq(d), rax
                    );
                }
                self.done_gpr(d, st);
            }
            Op::RegExpSpanIndex { exec_v } => {
                let s = i.fs.expect("RegExpSpanIndex has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let re = self.gpr(exec_v, RAX);
                let base_off = crate::vm::host_api::JIT_EXEC_SPANS_OFFSET as i32;
                let valid_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_VALID_OFF as i32;
                let index_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_INDEX_OFF as i32;
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(re), rcx
                    ; jne => deopt
                    ; cmp DWORD [rdi + valid_off], 0
                    ; je => deopt
                    ; mov eax, DWORD [rdi + index_off]
                    ; mov rcx, QWORD TAG_INT as i64
                    ; or rax, rcx
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::RegExpSpanNum { exec_v, k } => {
                let s = i.fs.expect("RegExpSpanNum has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let re = self.gpr(exec_v, RAX);
                let base_off = crate::vm::host_api::JIT_EXEC_SPANS_OFFSET as i32;
                let valid_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_VALID_OFF as i32;
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(re), rcx
                    ; jne => deopt
                    ; cmp DWORD [rdi + valid_off], 0
                    ; je => deopt
                    ; mov rcx, rdi
                    ; mov edx, k as i32
                    ; mov rax, QWORD crate::vm::jit_exec_span_to_num as *const () as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::RegExpSpanStr { exec_v, k } => {
                let s = i.fs.expect("RegExpSpanStr has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let re = self.gpr(exec_v, RAX);
                let base_off = crate::vm::host_api::JIT_EXEC_SPANS_OFFSET as i32;
                let valid_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_VALID_OFF as i32;
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(re), rcx
                    ; jne => deopt
                    ; cmp DWORD [rdi + valid_off], 0
                    ; je => deopt
                    ; mov rcx, rdi
                    ; mov edx, k as i32
                    ; mov rax, QWORD crate::vm::jit_exec_span_str as *const () as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::RegExpSpanIter { exec_v } | Op::RegExpSpanGroups { exec_v } => {
                let s = i.fs.expect("RegExpSpanIter/Groups has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let re = self.gpr(exec_v, RAX);
                let base_off = crate::vm::host_api::JIT_EXEC_SPANS_OFFSET as i32;
                let valid_off = base_off + crate::vm::host_api::JIT_EXEC_SPANS_VALID_OFF as i32;
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(re), rcx
                    ; jne => deopt
                    ; cmp DWORD [rdi + valid_off], 0
                    ; je => deopt
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rcx);
                self.done_gpr(d, st);
            }
            Op::RegExpSpanGroupLen {
                groups_v,
                packed,
                by_shape,
            } => {
                let s = i.fs.expect("RegExpSpanGroupLen has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let rg = self.gpr(groups_v, RAX);
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(rg), rcx
                    ; jne => deopt
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov r8d, i32::from(by_shape)
                    ; mov rax, QWORD crate::vm::jit_exec_span_group_len as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => deopt
                );
                let (d, st) = self.dst_gpr(v);
                if i.rep == Rep::I32 {
                    dynasm!(self.ops ; mov Rd(d), eax);
                } else {
                    dynasm!(self.ops
                        ; mov rcx, QWORD TAG_INT as i64
                        ; or rax, rcx
                        ; mov Rq(d), rax
                    );
                }
                self.done_gpr(d, st);
            }
            Op::RegExpSpanGroupNum {
                groups_v,
                packed,
                by_shape,
            } => {
                let s = i.fs.expect("RegExpSpanGroupNum has a frame state");
                self.stress_check(s);
                let deopt = self.use_stub(Some(s));
                let rg = self.gpr(groups_v, RAX);
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::TRUE.bits() as i64
                    ; cmp Rq(rg), rcx
                    ; jne => deopt
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov r8d, i32::from(by_shape)
                    ; mov rax, QWORD crate::vm::jit_exec_span_group_num as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => deopt
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::IterProbe => {
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_iter_probe as *const () as i64
                    ; call rax
                );
                let (d, st) = self.dst_gpr(v);
                dynasm!(self.ops ; mov Rq(d), rax);
                self.done_gpr(d, st);
            }
            Op::IterToArray { src, ip, packed } => {
                let s = i.fs.expect("IterToArray has a frame state");
                let (d, st) = self.dst_gpr(v);
                let slow = self.ops.new_dynamic_label();
                let done = self.ops.new_dynamic_label();
                let rsrc = self.gpr(src, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(rsrc)
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_iter_to_array_plain as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => slow
                    ; mov Rq(d), rax
                    ; => done
                );
                self.deferred_cold.push(ColdTask::IterToArraySlow {
                    lbl: slow,
                    done,
                    d,
                    s,
                    ip,
                    packed,
                });
                self.invalidate_window_state(s);
                self.done_gpr(d, st);
            }
            Op::GetPriv { obj, ip, packed } => {
                let (d, st) = self.dst_gpr(v);
                if let Some((lane, l)) = f
                    .heap
                    .and_then(|h| h.priv_lanes)
                    .and_then(|p| p.lanes.get(&(ip as usize)).map(|la| (*la, p.layout)))
                {
                    let slow = self.d3_deopt.unwrap_or_else(|| self.ops.new_dynamic_label());
                    let done = self.d3_deopt.is_none().then(|| self.ops.new_dynamic_label());
                    let at = lane.pos as i32 * l.entry_size;
                    let (brand_at, id_at, val_at) = (at + l.brand_off, at + l.id_off, at + l.val_off);
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops
                        ; mov r10, QWORD lane.flag as i64
                        ; cmp BYTE [r10], 0
                        ; je => slow
                        ; mov rax, Rq(ro)
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, 0x7FFD
                        ; jne => slow
                        ; mov ecx, eax
                        ; cmp rcx, [rdi + l.flat_len]
                        ; jae => slow
                        ; mov r11, [rdi + l.flat_ptr]
                        ; mov r11d, DWORD [r11 + rcx * 4]
                        ; cmp r11d, -1
                        ; je => slow
                        ; imul r11, r11, l.list_size
                        ; add r11, [rdi + l.vals_ptr]
                        ; cmp QWORD [r11 + l.list_len], lane.pos as i32
                        ; jbe => slow
                        ; mov r11, [r11 + l.list_ptr]
                        ; mov r10, QWORD lane.brand as i64
                        ; cmp [r11 + brand_at], r10
                        ; jne => slow
                        ; cmp DWORD [r11 + id_at], lane.id as i32
                        ; jne => slow
                        ; mov Rq(d), [r11 + val_at]
                    );
                    if let Some(done) = done {
                        let s = i.fs.expect("GetPriv has a frame state");
                        dynasm!(self.ops ; => done);
                        self.deferred_cold.push(ColdTask::PrivSlow {
                            lbl: slow,
                            done,
                            dst: Some(d),
                            s,
                            ip,
                            packed,
                        });
                        self.invalidate_window_state(s);
                    }
                } else {
                    let s = i.fs.expect("GetPriv has a frame state");
                    self.call_out(s, crate::vm::jit_private_prop_ic as *const () as u64, ip, packed, 0);
                    dynasm!(self.ops ; mov Rq(d), rax);
                    self.invalidate_window_state(s);
                }
                self.done_gpr(d, st);
            }
            Op::SetPriv {
                obj,
                val,
                ip,
                packed,
                is_init,
            } => {
                let s = i.fs.expect("SetPriv has a frame state");
                if !is_init {
                    if let Some((lane, l)) = f
                        .heap
                        .and_then(|h| h.priv_lanes)
                        .and_then(|p| p.lanes.get(&(ip as usize)).map(|la| (*la, p.layout)))
                    {
                        let slow = self.ops.new_dynamic_label();
                        let done = self.ops.new_dynamic_label();
                        let at = lane.pos as i32 * l.entry_size;
                        let (brand_at, id_at, val_at) = (at + l.brand_off, at + l.id_off, at + l.val_off);
                        let ro = self.gpr(obj, RDX);
                        dynasm!(self.ops
                            ; mov r10, QWORD lane.flag as i64
                            ; cmp BYTE [r10], 0
                            ; je => slow
                            ; mov rax, Rq(ro)
                            ; mov r10, rax
                            ; shr r10, 48
                            ; cmp r10d, 0x7FFD
                            ; jne => slow
                            ; mov ecx, eax
                            ; cmp rcx, [rdi + l.flat_len]
                            ; jae => slow
                            ; mov r11, [rdi + l.flat_ptr]
                            ; mov r11d, DWORD [r11 + rcx * 4]
                            ; cmp r11d, -1
                            ; je => slow
                            ; imul r11, r11, l.list_size
                            ; add r11, [rdi + l.vals_ptr]
                            ; cmp QWORD [r11 + l.list_len], lane.pos as i32
                            ; jbe => slow
                            ; mov r11, [r11 + l.list_ptr]
                            ; mov r10, QWORD lane.brand as i64
                            ; cmp [r11 + brand_at], r10
                            ; jne => slow
                            ; cmp DWORD [r11 + id_at], lane.id as i32
                            ; jne => slow
                        );
                        let rv = self.gpr(val, RDX);
                        dynasm!(self.ops
                            ; mov rax, Rq(rv)
                            ; mov r10, rax
                            ; shr r10, 48
                            ; cmp r10d, 0x7FFD
                            ; je => slow
                            ; mov [r11 + val_at], rax
                            ; => done
                        );
                        self.deferred_cold.push(ColdTask::PrivSlow {
                            lbl: slow,
                            done,
                            dst: None,
                            s,
                            ip,
                            packed,
                        });
                        self.invalidate_window_state(s);
                        return;
                    }
                }
                self.call_out(s, crate::vm::jit_private_prop_ic as *const () as u64, ip, packed, 0);
                self.invalidate_window_state(s);
            }
        }
    }

    /// One move between locations of the same value class.
    fn mov(&mut self, s: Loc, d: Loc) {
        match (s, d) {
            (Loc::Gpr(a), Loc::Gpr(b)) => dynasm!(self.ops ; mov Rq(b), Rq(a)),
            (Loc::Xmm(a), Loc::Xmm(b)) => dynasm!(self.ops ; movapd Rx(b), Rx(a)),
            (Loc::Gpr(a), Loc::Xmm(b)) => dynasm!(self.ops ; movq Rx(b), Rq(a)),
            (Loc::Xmm(a), Loc::Gpr(b)) => dynasm!(self.ops ; movq Rq(b), Rx(a)),
            (Loc::Gpr(a), Loc::Slot(t)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; mov [rsp + o], Rq(a));
            }
            (Loc::Xmm(a), Loc::Slot(t)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; movsd QWORD [rsp + o], Rx(a));
            }
            (Loc::Slot(t), Loc::Gpr(b)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; mov Rq(b), [rsp + o]);
            }
            (Loc::Slot(t), Loc::Xmm(b)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; movsd Rx(b), QWORD [rsp + o]);
            }
            (Loc::Slot(t), Loc::Slot(u)) => {
                let (o, p) = (self.slot(t), self.slot(u));
                dynasm!(self.ops ; mov rcx, [rsp + o] ; mov [rsp + p], rcx);
            }
            (Loc::Param(r), Loc::Gpr(b)) => dynasm!(self.ops ; mov Rq(b), [rbx + 8 * r as i32]),
            (Loc::Param(r), Loc::Xmm(b)) => dynasm!(self.ops ; movsd Rx(b), QWORD [rbx + 8 * r as i32]),
            (Loc::Param(r), Loc::Slot(u)) => {
                let p = self.slot(u);
                dynasm!(self.ops ; mov rcx, [rbx + 8 * r as i32] ; mov [rsp + p], rcx);
            }
            (_, Loc::Param(_)) => unreachable!("Loc::Param is read-only"),
            (Loc::Imm, _) | (_, Loc::Imm) => unreachable!("Loc::Imm is materialized directly in edge_moves"),
        }
    }

    fn emit_imm_to(&mut self, v: V, d: Loc) {
        match (self.f.insts[v as usize].op.clone(), d) {
            (Op::ConstI32(c), Loc::Gpr(r)) => dynasm!(self.ops ; mov Rd(r), c),
            (Op::ConstBool(b), Loc::Gpr(r)) => dynasm!(self.ops ; mov Rd(r), i32::from(b)),
            (Op::ConstTagged(bits), Loc::Gpr(r)) => dynasm!(self.ops ; mov Rq(r), QWORD bits as i64),
            (Op::ConstI32(c), Loc::Slot(t)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; mov eax, c ; mov [rsp + o], rax);
            }
            (Op::ConstBool(b), Loc::Slot(t)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; mov eax, i32::from(b) ; mov [rsp + o], rax);
            }
            (Op::ConstTagged(bits), Loc::Slot(t)) => {
                let o = self.slot(t);
                dynasm!(self.ops ; mov rax, QWORD bits as i64 ; mov [rsp + o], rax);
            }
            _ => unreachable!("unexpected immediate edge move to {d:?}"),
        }
    }

    /// Emit `cmp` / `test` setting integer flags for `x <c> y`, folding a
    /// `ConstI32` immediate directly without materializing a register. Returns
    /// the effective comparison direction (swapped if `x` was the immediate).
    fn emit_cmp_i_flags(&mut self, c: Cmp, x: V, y: V) -> Cmp {
        if let Op::ConstI32(imm) = self.f.insts[y as usize].op {
            let ra = self.gpr(x, RDX);
            if imm == 0 {
                dynasm!(self.ops ; test Rd(ra), Rd(ra));
            } else {
                dynasm!(self.ops ; cmp Rd(ra), imm);
            }
            return c;
        }
        if let Op::ConstI32(imm) = self.f.insts[x as usize].op {
            let rb = self.gpr(y, RDX);
            if imm == 0 {
                dynasm!(self.ops ; test Rd(rb), Rd(rb));
            } else {
                dynasm!(self.ops ; cmp Rd(rb), imm);
            }
            return match c {
                Cmp::Lt => Cmp::Gt,
                Cmp::Le => Cmp::Ge,
                Cmp::Gt => Cmp::Lt,
                Cmp::Ge => Cmp::Le,
                Cmp::Eq => Cmp::Eq,
                Cmp::Ne => Cmp::Ne,
            };
        }
        let ra = self.gpr(x, RDX);
        let rb = self.gpr(y, R11);
        dynasm!(self.ops ; cmp Rd(ra), Rd(rb));
        c
    }

    /// Compact inline JS truthiness dispatch for a `Rep::Tagged` value: checks
    /// `Bool` (`false`/`true`) first, then fast `Heap` (`!= HTMLDDA &&
    /// != INTERN_EMPTY && !has_non_interned_falsy`), `undefined`, `Int`, and
    /// `null`/`SmallBigInt` (`0x7FFB` + `shl 17`), routing `Double` and slow
    /// `Heap` out-of-line to `ColdTask::TaggedTruthy`.
    fn emit_tagged_truthy_branch(
        &mut self,
        a: V,
        truthy: DynamicLabel,
        falsy: DynamicLabel,
        fallthrough: Option<DynamicLabel>,
    ) {
        let ra = self.gpr(a, RDX);
        let cold = self.ops.new_dynamic_label();
        // Keep both Boolean outcomes adjacent to the next callback. Other
        // results still take the full coercion path, with the original boxed
        // operand available to the short-circuit edge.
        let non_bool = if self.d3_register_calls && d3_predicate_bool() {
            let other = self.ops.new_dynamic_label();
            let (bits, first, second) = if fallthrough == Some(falsy) {
                (Value::TRUE.bits(), truthy, falsy)
            } else {
                (Value::FALSE.bits(), falsy, truthy)
            };
            dynasm!(self.ops
                ; mov rcx, QWORD bits as i64
                ; cmp Rq(ra), rcx
                ; je => first
                ; xor rcx, BYTE 1
                ; cmp Rq(ra), rcx
                ; jne => other
            );
            if fallthrough != Some(second) {
                dynasm!(self.ops ; jmp => second);
            }
            Some(other)
        } else {
            dynasm!(self.ops
                ; mov rcx, QWORD Value::FALSE.bits() as i64
                ; cmp Rq(ra), rcx
                ; je => falsy
                ; inc rcx
                ; cmp Rq(ra), rcx
                ; je => truthy
            );
            self.emit_non_bool_truthy(ra, cold, truthy, falsy, fallthrough);
            None
        };
        self.deferred_cold.push(ColdTask::TaggedTruthy {
            lbl: cold,
            non_bool,
            a,
            truthy,
            falsy,
        });
    }

    fn emit_non_bool_truthy(
        &mut self,
        ra: u8,
        cold: DynamicLabel,
        truthy: DynamicLabel,
        falsy: DynamicLabel,
        fallthrough: Option<DynamicLabel>,
    ) {
        dynasm!(self.ops
            ; mov rax, Rq(ra)
            ; shr rax, 48
            ; cmp eax, 0x7FFD
            ; jne > tt_non_heap
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_TRUTHY_HEAP as i8
            ; jnz => cold
            ; mov ecx, Rd(ra)
            ; cmp ecx, DWORD [rdi + crate::vm::host_api::JIT_HTMLDDA_IDX_OFFSET as i32]
            ; je => falsy
            ; cmp ecx, crate::heap::INTERN_EMPTY as i32
            ; je => falsy
            ; jmp => truthy
            ; tt_non_heap:
            ; cmp eax, 0x7FFC
            ; je => falsy
            ; cmp eax, 0x7FF9
            ; jne => cold
            ; test Rd(ra), Rd(ra)
        );
        if fallthrough == Some(falsy) {
            dynasm!(self.ops ; jnz => truthy);
        } else {
            dynasm!(self.ops ; jz => falsy);
            if fallthrough != Some(truthy) {
                dynasm!(self.ops ; jmp => truthy);
            }
        }
    }

    /// Whether `edge_moves(from, to)` will emit at least one move.
    fn has_edge_moves(&self, from: usize, to: usize) -> bool {
        if self.d3_can_ret.is_some_and(|c| !c[to]) {
            return false;
        }
        let tb = &self.f.blocks[to];
        let Some(k) = tb.preds.iter().position(|&p| p as usize == from) else {
            return false;
        };
        for &phi in &tb.insts {
            if let Op::Phi(ins) = &self.f.insts[phi as usize].op {
                let src_v = ins[k];
                let (s, d) = (self.a.loc[src_v as usize], self.a.loc[phi as usize]);
                if s == Loc::Imm || s != d {
                    return true;
                }
            }
        }
        false
    }

    /// The phi moves of the edge `from` -> `to`, as one parallel move.
    fn edge_moves(&mut self, from: usize, to: usize) {
        if self.d3_can_ret.is_some_and(|c| !c[to]) {
            return;
        }
        let tb = &self.f.blocks[to];
        let Some(k) = tb.preds.iter().position(|&p| p as usize == from) else {
            return;
        };
        let mut pending: Vec<(Loc, Loc)> = Vec::new();
        let mut imm_moves: Vec<(V, Loc)> = Vec::new();
        for &phi in &tb.insts {
            if let Op::Phi(ins) = &self.f.insts[phi as usize].op {
                let src_v = ins[k];
                let (s, d) = (self.a.loc[src_v as usize], self.a.loc[phi as usize]);
                if s == Loc::Imm {
                    imm_moves.push((src_v, d));
                } else if s != d {
                    pending.push((s, d));
                }
            }
        }
        while !pending.is_empty() {
            if let Some(i) = pending.iter().position(|&(_, d)| !pending.iter().any(|&(s, _)| s == d)) {
                let (s, d) = pending.remove(i);
                self.mov(s, d);
            } else {
                // A cycle: park one source in a temporary.
                let (s, _) = pending[0];
                let temp = if pending.iter().any(|&(a, b)| matches!(a, Loc::Xmm(_)) || matches!(b, Loc::Xmm(_))) {
                    Loc::Xmm(0)
                } else {
                    Loc::Gpr(RAX)
                };
                self.mov(s, temp);
                for m in pending.iter_mut() {
                    if m.0 == s {
                        m.0 = temp;
                    }
                }
            }
        }
        for (src_v, d) in imm_moves {
            self.emit_imm_to(src_v, d);
        }
    }

    fn emit_cold_task(&mut self, task: ColdTask) {
        let f = self.f;
        match task {
            ColdTask::StoreBarrierNoVol { lbl, done, obj } => {
                dynasm!(self.ops ; => lbl);
                if let Some(obj) = obj {
                    let ro = self.gpr(obj, 1);
                    dynasm!(self.ops ; mov edx, Rd(ro));
                }
                self.emit_store_barrier_no_vol(done);
            }
            ColdTask::CharCodeStrPin { lbl, done, obj, d, fail, guarded } => {
                if !guarded {
                    dynasm!(self.ops ; => fail ; xor Rd(d), Rd(d) ; jmp => done);
                }
                // The JS-invisible helper flattens ropes and returns zero
                // for non-strings and non-ASCII strings. A split method
                // lookup must additionally prove that the receiver really
                // was a string before allowing the call to proceed.
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(ro)
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_pin_charcode_str as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                if guarded {
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops
                        ; mov ecx, Rd(ro)
                        ; mov r10, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; lea r10, [r10 + rcx * 8]
                        ; cmp DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP],
                            crate::heap::FID_MIRROR_STR as i32
                        ; jne => fail
                    );
                }
                dynasm!(self.ops ; mov Rq(d), rax ; jmp => done);
            }
            ColdTask::CharCodeAtSlow {
                lbl,
                chk_packed,
                done,
                ptr,
                obj,
                idx,
                d,
                stub,
                is_tagged,
            } => {
                let heap = f.heap.expect("Tier O bodies have their helpers");
                dynasm!(self.ops ; => chk_packed);
                let rp = self.gpr(ptr, R11);
                if rp != R11 {
                    dynasm!(self.ops ; mov r11, Rq(rp));
                }
                dynasm!(self.ops
                    ; test r11, r11
                    ; jns => lbl
                );
                let ro = self.gpr(obj, RDX);
                if is_tagged {
                    let pk_oob = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov ecx, Rd(ro)
                        ; mov r10, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; cmp rax, [r10 + rcx * 8]
                        ; jae => pk_oob
                        ; lea ecx, [rax * 8]
                        ; shr r11, cl
                        ; movzx eax, r11b
                        ; and eax, 0x7F
                        ; mov r10, QWORD TAG_INT as i64
                        ; or rax, r10
                        ; mov Rq(d), rax
                        ; jmp => done
                        ; => pk_oob
                        ; mov Rq(d), QWORD QNAN as i64
                        ; jmp => done
                    );
                } else {
                    dynasm!(self.ops
                        ; mov ecx, Rd(ro)
                        ; mov r10, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; cmp rax, [r10 + rcx * 8]
                        ; jae => lbl
                        ; lea ecx, [rax * 8]
                        ; shr r11, cl
                        ; movzx eax, r11b
                        ; and eax, 0x7F
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                }
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                let ro2 = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro2));
                self.key_to_r8(idx);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.char_code_at as i64
                    ; call rax
                );
                self.restore_vol();
                if is_tagged {
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => stub
                        ; mov Rq(d), rax
                        ; jmp => done
                    );
                } else {
                    dynasm!(self.ops
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, 0x7FF9
                        ; jne => stub
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                }
            }
            ColdTask::StrictEqHSlow {
                lbl,
                chk_other,
                chk_atoms,
                ne_lbl,
                eq,
                dst,
                branch,
            } => {
                let stub = self.shared.strict_eq as i64;
                dynasm!(self.ops
                    ; => chk_other
                    ; cmp DWORD [BYTE r11 + rdx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_NONE as i32
                    ; jne => ne_lbl
                    ; cmp QWORD [BYTE r11 + rdx * 8 + HOT_VALS_DISP], 0
                    ; jne => ne_lbl
                    ; => chk_atoms
                    ; mov r10, [rdi + crate::vm::host_api::JIT_ATOMS_RAW_OFFSET as i32]
                    ; mov r11, [rdi + crate::vm::host_api::JIT_ATOMS_WORDS_OFFSET as i32]
                    ; shr edx, 6
                    ; cmp rdx, r11
                    ; jae => lbl
                    ; mov r8d, ecx
                    ; shr r8d, 6
                    ; cmp r8, r11
                    ; jae => lbl
                    ; mov r9, [r10 + rdx * 8]
                    ; bt r9, rax
                    ; jnc => lbl
                    ; mov r9, [r10 + r8 * 8]
                    ; bt r9, rcx
                    ; jc => ne_lbl
                    ; => lbl
                    ; mov r10, QWORD stub
                    ; call r10
                );
                if let Some((d, done)) = dst {
                    if !eq {
                        dynasm!(self.ops ; xor eax, 1);
                    }
                    dynasm!(self.ops
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                } else if let Some((eq_lbl, ne_lbl)) = branch {
                    dynasm!(self.ops
                        ; test eax, eax
                        ; jnz => eq_lbl
                        ; jmp => ne_lbl
                    );
                }
            }
            ColdTask::HasPropSlow {
                lbl,
                key,
                obj,
                bail,
                dst,
                branch,
            } => {
                dynasm!(self.ops ; => lbl);
                let rk = self.gpr(key, RDX);
                dynasm!(self.ops ; mov rax, Rq(rk));
                let ro = self.gpr(obj, R11);
                let stub = self.shared.has_prop as i64;
                dynasm!(self.ops
                    ; mov r11, Rq(ro)
                    ; mov rdx, rax
                    ; mov r8, r11
                    ; mov rax, QWORD stub
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                if let Some((d, done)) = dst {
                    dynasm!(self.ops
                        ; and eax, 1
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                } else if let Some((lt, lf)) = branch {
                    dynasm!(self.ops
                        ; test al, 1
                        ; jnz => lt
                        ; jmp => lf
                    );
                }
            }
            ColdTask::StrCaseHeapScan {
                lbl,
                slow,
                unchanged,
                ch_lo,
            } => {
                dynasm!(self.ops
                    ; => lbl
                    ; cmp r11, 1
                    ; jbe => slow
                    ; mov r10, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
                    ; mov rcx, [r10 + rcx * 8]
                    ; xor eax, eax
                    ; scan_lp:
                    ; movzx r10d, BYTE [r11 + rax]
                    ; sub r10d, ch_lo
                    ; cmp r10d, 25
                    ; jbe => slow
                    ; inc rax
                    ; cmp rax, rcx
                    ; jb < scan_lp
                    ; jmp => unchanged
                );
            }
            ColdTask::StrCaseSlow {
                lbl,
                done,
                obj,
                upper,
                d,
                s,
                ip,
                packed,
                inlined,
            } => {
                let got_restore = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(ro)
                    ; mov rcx, rdi
                    ; mov r8d, i32::from(upper)
                    ; mov rax, QWORD crate::vm::jit_str_case_pure_pin as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => got_restore
                );
                self.restore_vol();
                if inlined {
                    let stub = self.use_stub(Some(s));
                    dynasm!(self.ops ; jmp => stub);
                } else {
                    self.write_state_full(s);
                    let call_ic = self.ops.new_dynamic_label();
                    let ro2 = self.gpr(obj, RDX);
                    let packed_lane: i32 = if upper { 19 } else { 20 } | (0xff << 16);
                    dynasm!(self.ops
                        ; mov rdx, Rq(ro2)
                        ; mov rcx, rdi
                        ; lea r8, [rsp + 40]
                        ; mov r9d, packed_lane
                        ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => call_ic
                    );
                    self.leave_on_sentinel(ip);
                    dynasm!(self.ops ; jmp => got_restore ; => call_ic);
                    self.call_written(crate::vm::jit_call_method_ic as *const () as u64, ip, packed, 0);
                }
                dynasm!(self.ops ; => got_restore);
                self.restore_vol();
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::StrictEqAtom {
                lbl,
                a,
                eq,
                dst,
                branch,
            } => {
                let stub = self.shared.strict_eq as i64;
                dynasm!(self.ops ; => lbl);
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops ; mov rax, Rq(ra));
                self.save_vol();
                dynasm!(self.ops
                    ; mov r10, QWORD stub
                    ; call r10
                );
                self.restore_vol();
                if let Some((d, done)) = dst {
                    if !eq {
                        dynasm!(self.ops ; xor eax, 1);
                    }
                    dynasm!(self.ops
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                } else if let Some((eq_lbl, ne_lbl)) = branch {
                    dynasm!(self.ops
                        ; test eax, eax
                        ; jnz => eq_lbl
                        ; jmp => ne_lbl
                    );
                }
            }
            ColdTask::StrictEqBitsBranch {
                lbl,
                a,
                bits,
                eq,
                d,
                st,
                lt,
                lf,
            } => {
                dynasm!(self.ops ; => lbl);
                self.done_gpr(d, st);
                self.compare_primitive_const(a, bits);
                if eq {
                    dynasm!(self.ops ; je => lt ; jmp => lf);
                } else {
                    dynasm!(self.ops ; jne => lt ; jmp => lf);
                }
            }
            ColdTask::StrictEqIdSlow {
                lbl,
                a,
                b,
                eq,
                dst,
                branch,
            } => {
                dynasm!(self.ops ; => lbl);
                if let Some((d, done)) = dst {
                    self.emit_strict_eq_h(eq, a, b, Some(d), None, None);
                    dynasm!(self.ops ; jmp => done);
                } else if let Some((lt, lf)) = branch {
                    self.emit_strict_eq_h(eq, a, b, None, Some((lt, lf)), None);
                }
            }
            ColdTask::TaggedTruthy {
                lbl,
                non_bool,
                a,
                truthy,
                falsy,
            } => {
                let tstub = self.shared.truthy as i64;
                if let Some(other) = non_bool {
                    dynasm!(self.ops ; => other);
                    let ra = self.gpr(a, RDX);
                    self.emit_non_bool_truthy(ra, lbl, truthy, falsy, None);
                }
                dynasm!(self.ops ; => lbl);
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops
                    ; mov rax, Rq(ra)
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, 0x7FFD
                    ; je > tt_heap_stub
                    ; cmp r10d, 0x7FFB
                    ; jne > tt_double
                    // SmallBigInt (`0x7FFB_8000_0000_0000` is 0n, else non-zero).
                    ; shl rax, 17
                    ; jz => falsy
                    ; jmp => truthy
                    ; tt_double:
                    // Double: falsy iff +-0 or NaN.
                    ; shl rax, 1
                    ; jz => falsy
                    ; mov rcx, QWORD ABS2_INF as i64
                    ; cmp rax, rcx
                    ; ja => falsy
                    ; jmp => truthy
                    ; tt_heap_stub:
                );
                if self.d3_register_calls {
                    // Two pushes maintain call alignment. The shared stub
                    // supplies its own shadow space before calling Rust.
                    dynasm!(self.ops ; push r8 ; push r9);
                } else {
                    self.save_vol();
                }
                dynasm!(self.ops
                    ; mov r11, QWORD tstub
                    ; call r11
                );
                if self.d3_register_calls {
                    dynasm!(self.ops ; pop r9 ; pop r8);
                } else {
                    self.restore_vol();
                }
                dynasm!(self.ops
                    ; test eax, eax
                    ; jz => falsy
                    ; jmp => truthy
                );
            }
            ColdTask::TypeOfIs {
                lbl,
                code_neg,
                dst,
                branch,
            } => {
                let heap = f.heap.expect("Tier O bodies have their helpers");
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                dynasm!(self.ops
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov r8d, code_neg
                    ; mov rax, QWORD heap.typeof_is as i64
                    ; call rax
                );
                self.restore_vol();
                if let Some((d, done)) = dst {
                    dynasm!(self.ops
                        ; and eax, 1
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                } else if let Some((lt, lf)) = branch {
                    dynasm!(self.ops
                        ; test al, 1
                        ; jnz => lt
                        ; jmp => lf
                    );
                }
            }
            ColdTask::GetPropSlow {
                lbl,
                done,
                obj,
                d,
                s,
                ip,
                packed,
                ways_len,
            } => {
                let slow_written = self.ops.new_dynamic_label();
                let got_vol = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                let name = (packed >> 32) as u32;
                let key_id = self.prop_key_id(name);
                if let Some(&(ic_site, _)) = self
                    .f
                    .ic_sites
                    .get(&ip)
                    .filter(|_| !crate::vm::icstats_enabled() && key_id != 0)
                {
                    let heap = f.heap.expect("ic_sites requires heap helpers");
                    let slow_miss = self.ops.new_dynamic_label();
                    let slow_call_saved = self.ops.new_dynamic_label();
                    let ro2 = self.gpr(obj, RDX);
                    let packed_fn = ((f.func_id as u64) << 32) | name as u64;
                    let can_getter = Self::can_cross3_dyn();
                    let class_getter = can_getter.then(|| self.ops.new_dynamic_label());
                    dynasm!(self.ops ; mov rdx, Rq(ro2));
                    self.probe_mega_prop(key_id, slow_miss, class_getter);
                    if self.f.harvest_poly && !self.stress && ways_len < 8 {
                        self.emit_opt_poly_harvest_hook(obj, f.func_id, ip, name);
                    }
                    dynasm!(self.ops
                        ; mov Rq(d), rax
                        ; jmp => done
                    );
                    if let Some(cg) = class_getter {
                        let threw = self.add_raw_bail(ip);
                        let reg_hi = self.reg_hi();
                        let c3 = self.c3;
                        dynasm!(self.ops
                            ; => cg
                            ; mov [rsp + c3 + 48], r11
                        );
                        // `save_vol()` preserves `rdx` (`obj_bits`) and `r11` (`getter_bits`).
                        self.save_vol();
                        if super::opt_d3_enabled() {
                            let d3_getter_miss = self.ops.new_dynamic_label();
                            self.emit_d3_invoke_windowed_getter_r11(d3_getter_miss);
                            dynasm!(self.ops
                                ; jmp => got_vol
                                ; => d3_getter_miss
                            );
                        }
                        self.restore_vol();
                        self.write_state_full(s);
                        let ro3 = self.gpr(obj, RDX);
                        dynasm!(self.ops
                            ; mov rdx, Rq(ro3)
                            ; mov rax, [rsp + c3 + 48]
                            ; lea r8, [rsp + c3 + 48]
                            // The direct getter already probed D3 above.
                            ; mov ecx, (reg_hi | 0x100 | 0x400)
                            ;; self.call_cross3_dyn(slow_written, threw)
                            ; jmp => got_vol
                        );
                    }
                    dynasm!(self.ops ; => slow_miss);
                    self.save_vol();
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov r8d, ic_site as i32
                        ; mov r9, QWORD packed_fn as i64
                        ; mov rax, QWORD heap.get_prop_miss as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => slow_call_saved
                        ; mov r10, QWORD crate::codegen::PROP_VIA_IC as i64
                        ; cmp rax, r10
                        ; je => slow_call_saved
                        ; jmp => got_vol
                        ; => slow_call_saved
                    );
                    self.restore_vol();
                } else {
                    self.save_vol();
                }
                self.write_state_full(s);
                dynasm!(self.ops ; => slow_written);
                self.call_written(crate::vm::jit_opt_get_prop_slow as *const () as u64, ip, packed, 0);
                dynasm!(self.ops ; => got_vol);
                self.restore_vol();
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::InlineMegaGetPropSlow {
                lbl,
                done,
                obj,
                d,
                stub,
                try_mega,
                d3_getter,
                getter_lbl,
                key_id,
                callee_fid,
                callee_ip,
                name,
                ways_len,
            } => {
                let got = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                let mut emit_cg = getter_lbl;
                if try_mega && key_id != 0 {
                    let slow_vol = self.ops.new_dynamic_label();
                    let call_getter = d3_getter.then(|| self.ops.new_dynamic_label());
                    if call_getter.is_some() {
                        emit_cg = call_getter;
                    }
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                    self.probe_mega_prop(key_id, slow_vol, call_getter);
                    if self.f.harvest_poly && !self.stress && ways_len < 8 {
                        self.emit_opt_poly_harvest_hook(obj, callee_fid, callee_ip, name);
                    }
                    dynasm!(self.ops
                        ; mov Rq(d), rax
                        ; jmp => done
                    );
                    dynasm!(self.ops ; => slow_vol);
                }
                self.save_vol();
                let ro = self.gpr(obj, RDX);
                let packed = ((u64::from(callee_fid) << 32) | u64::from(name)) as i64;
                dynasm!(self.ops
                    ; mov rdx, Rq(ro)
                    ; mov rcx, rdi
                    ; mov r8, QWORD packed
                    ; mov rax, QWORD crate::vm::jit_inline_mega_get_prop as *const () as i64
                    ; call rax
                    ; => got
                );
                self.restore_vol();
                let fail_tgt = if self.d3_deopt == Some(stub) && crate::vm::d3_getter_warm_enabled() {
                    self.d3_child_deopt.unwrap_or(stub)
                } else {
                    stub
                };
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => fail_tgt
                    ; mov Rq(d), rax
                    ; jmp => done
                );
                if let Some(cg) = emit_cg {
                    dynasm!(self.ops ; => cg);
                    self.save_vol();
                    let ro2 = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro2));
                    if self.d3_deopt == Some(stub) && crate::vm::d3_getter_warm_enabled() {
                        self.emit_d3_invoke_getter_r11(stub);
                        dynasm!(self.ops ; jmp => got);
                    } else {
                        let getter_miss = self.ops.new_dynamic_label();
                        self.emit_d3_invoke_getter_r11(getter_miss);
                        dynasm!(self.ops
                            ; jmp => got
                            ; => getter_miss
                            ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
                            ; jmp => got
                        );
                    }
                }
            }
            ColdTask::SetPropSlow {
                lbl,
                done,
                obj,
                val,
                s,
                ip,
                packed,
                ways_len,
            } => {
                dynasm!(self.ops ; => lbl);
                let name = (packed >> 32) as u32;
                let key_id = self.prop_key_id(name);
                if let Some(&(ic_site, _)) = self
                    .f
                    .ic_sites
                    .get(&ip)
                    .filter(|_| !crate::vm::icstats_enabled() && key_id != 0)
                {
                    let mega_ok = self.ops.new_dynamic_label();
                    self.save_vol();
                    let mega_addr = self.mega_set_addr(true);
                    let ro2 = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro2));
                    let rv2 = self.gpr(val, R11);
                    let packed_fn = ((f.func_id as u64) << 32) | name as u64;
                    dynasm!(self.ops
                        ; mov r8, Rq(rv2)
                        ; mov r9, QWORD packed_fn as i64
                        ; mov QWORD [rsp + 32], ic_site as i32
                        ; mov ecx, key_id as i32
                        ; mov r10, QWORD mega_addr
                        ; call r10
                        ; test rax, rax
                        ; jz => mega_ok
                    );
                    self.restore_vol();
                    self.write_state_full(s);
                    self.call_written(crate::vm::jit_set_prop_slow as *const () as u64, ip, packed, 0);
                    // The store op is not one of `Op::calls()`: a value that
                    // lives across it may sit in r8/r9/xmm4/xmm5, which the
                    // general store (a setter, any user code) does not keep.
                    // The slot `save_vol` filled above still holds them.
                    self.restore_vol();
                    dynasm!(self.ops
                        ; jmp => done
                        ; => mega_ok
                    );
                    self.restore_vol();
                    if self.f.harvest_poly && !self.stress && ways_len < 8 {
                        self.emit_opt_poly_harvest_hook(
                            obj,
                            f.func_id,
                            ip | crate::vm::POLY_HARVEST_SET_BIT,
                            name,
                        );
                    }
                    dynasm!(self.ops ; jmp => done);
                } else {
                    self.save_vol();
                    self.write_state_full(s);
                    self.call_written(crate::vm::jit_set_prop_slow as *const () as u64, ip, packed, 0);
                    self.restore_vol();
                    dynasm!(self.ops ; jmp => done);
                }
            }
            ColdTask::SetPropAddSlow {
                lbl,
                done,
                s,
                ip,
                packed,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                self.call_written(crate::vm::jit_set_prop_slow as *const () as u64, ip, packed, 0);
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::CallOutPropMiss {
                lbl,
                join,
                obj,
                obj_v,
                name,
                s,
                ip,
                packed,
                helper,
                argc,
                ic_miss,
            } => {
                use super::super::PROP_VIA_IC;
                let slow_written = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                if let Some((site, direct)) = ic_miss {
                    let heap = f.heap.expect("ic_miss requires heap helpers");
                    let key_id = self.prop_key_id(name);
                    let mega_addr = (!crate::vm::icstats_enabled() && key_id != 0).then(|| self.mega_prop_addr(direct));
                    let decline = self.ops.new_dynamic_label();
                    let packed_fn = ((f.func_id as u64) << 32) | name as u64;
                    let c3 = self.c3;
                    if let Some(maddr) = mega_addr {
                        dynasm!(self.ops
                            ; mov rdx, rax
                            ; mov r8d, site as i32
                            ; mov r9, QWORD packed_fn as i64
                            ; mov ecx, key_id as i32
                            ; mov r10, QWORD maddr
                            ; call r10
                        );
                    } else {
                        let miss_fn = heap.get_prop_miss;
                        dynasm!(self.ops
                            ; mov rcx, rdi
                            ; mov rdx, rax
                            ; mov r8d, site as i32
                            ; mov r9, QWORD packed_fn as i64
                            ; mov rax, QWORD miss_fn as i64
                            ; call rax
                        );
                    }
                    let can_getter = mega_addr.is_some() && Self::can_cross3_dyn();
                    let class_getter = can_getter.then(|| self.ops.new_dynamic_label());
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => decline
                        ; mov r10, QWORD PROP_VIA_IC as i64
                        ; cmp rax, r10
                        ; je => decline
                        ; mov r10, QWORD crate::codegen::PROP_CLASS_GETTER as i64
                        ; cmp rax, r10
                    );
                    if let Some(cg) = class_getter {
                        dynasm!(self.ops ; je => cg);
                    } else {
                        dynasm!(self.ops ; je => decline);
                    }
                    if self.save_ic_r13 {
                        dynasm!(self.ops ; mov r13, [rsp + c3]);
                    }
                    if self.save_ic_r14 {
                        dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
                    }
                    if self.f.harvest_poly && !self.stress && mega_addr.is_some() {
                        self.emit_opt_poly_harvest_hook(obj_v, f.func_id, ip, name);
                    }
                    dynasm!(self.ops ; jmp => join);
                    if let Some(cg) = class_getter {
                        let threw = self.add_raw_bail(ip);
                        let reg_hi = self.reg_hi();
                        dynasm!(self.ops
                            ; => cg
                            ; mov [rsp + c3 + 48], r11
                        );
                        if self.save_ic_r13 {
                            dynasm!(self.ops ; mov r13, [rsp + c3]);
                        }
                        if self.save_ic_r14 {
                            dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
                        }
                        if super::opt_d3_enabled() {
                            let d3_getter_miss = self.ops.new_dynamic_label();
                            dynasm!(self.ops ; mov rdx, [rbx + 8 * obj as i32]);
                            self.emit_d3_invoke_windowed_getter_r11(d3_getter_miss);
                            dynasm!(self.ops
                                ; jmp => join
                                ; => d3_getter_miss
                            );
                        }
                        self.write_state_full(s);
                        dynasm!(self.ops
                            ; mov rax, [rsp + c3 + 48]
                            ; mov rdx, [rbx + 8 * obj as i32]
                            ; lea r8, [rbx + 8 * obj as i32]
                            // The direct getter already probed D3 above.
                            ; mov ecx, (reg_hi | 0x100 | 0x400)
                            ;; self.call_cross3_dyn(slow_written, threw)
                            ; jmp => join
                        );
                    }
                    dynasm!(self.ops ; => decline);
                    if self.save_ic_r13 {
                        dynasm!(self.ops ; mov r13, [rsp + c3]);
                    }
                    if self.save_ic_r14 {
                        dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
                    }
                }
                self.write_state_full(s);
                dynasm!(self.ops ; => slow_written);
                self.call_written(helper, ip, packed, argc);
                dynasm!(self.ops ; jmp => join);
            }
            ColdTask::CallOutSetPropMiss {
                lbl,
                done,
                obj_v,
                val,
                name,
                s,
                ip,
                packed,
                helper,
                argc,
                ic_site,
                ic_direct,
            } => {
                use super::super::PROP_VIA_IC;
                let heap = f.heap.expect("set_prop_ic requires heap helpers");
                let key_id = self.prop_key_id(name);
                let mega_addr = (!crate::vm::icstats_enabled() && key_id != 0).then(|| self.mega_set_addr(ic_direct));
                let decline = self.ops.new_dynamic_label();
                let packed_fn = ((f.func_id as u64) << 32) | name as u64;
                let c3 = self.c3;
                dynasm!(self.ops ; => lbl);
                if let Some(maddr) = mega_addr {
                    dynasm!(self.ops
                        ; mov rdx, rax
                        ; mov r8, [rbx + 8 * val as i32]
                        ; mov r9, QWORD packed_fn as i64
                        ; mov QWORD [rsp + 32], ic_site as i32
                        ; mov ecx, key_id as i32
                        ; mov r10, QWORD maddr
                        ; call r10
                    );
                } else {
                    let miss_fn = heap.set_prop_miss;
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, rax
                        ; mov r8, [rbx + 8 * val as i32]
                        ; mov r9, QWORD packed_fn as i64
                        ; mov QWORD [rsp + 32], ic_site as i32
                        ; mov rax, QWORD miss_fn as i64
                        ; call rax
                    );
                }
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => decline
                    ; mov r10, QWORD PROP_VIA_IC as i64
                    ; cmp rax, r10
                    ; je => decline
                );
                if self.save_ic_r13 {
                    dynasm!(self.ops ; mov r13, [rsp + c3]);
                }
                if self.save_ic_r14 {
                    dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
                }
                if self.f.harvest_poly && !self.stress && mega_addr.is_some() {
                    self.emit_opt_poly_harvest_hook(
                        obj_v,
                        f.func_id,
                        ip | crate::vm::POLY_HARVEST_SET_BIT,
                        name,
                    );
                }
                dynasm!(self.ops
                    ; jmp => done
                    ; => decline
                );
                if self.save_ic_r13 {
                    dynasm!(self.ops ; mov r13, [rsp + c3]);
                }
                if self.save_ic_r14 {
                    dynasm!(self.ops ; mov r14, [rsp + c3 + 8]);
                }
                self.write_state_full(s);
                self.call_written(helper, ip, packed, argc);
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::CallOutFallback {
                lbl,
                join,
                write_s,
                helper,
                ip,
                packed,
                argc,
            } => {
                dynasm!(self.ops ; => lbl);
                if let Some(s) = write_s {
                    self.write_state_full(s);
                }
                self.call_written(helper, ip, packed, argc);
                dynasm!(self.ops ; jmp => join);
            }
            ColdTask::CallOutD3Miss {
                lbl,
                miss_resolved,
                miss_d3_deopt,
                join,
                lane,
                s,
                ip,
                packed,
                helper,
                argc,
            } => {
                use crate::vm::host_api::{
                    JIT_D3_LAST_DEOPT_TAINTED_OFFSET, JIT_D3_TAINTED_OFFSET,
                };
                let slow_written = self.ops.new_dynamic_label();
                if let (Some(mr), CallLane::Method { obj, arg_base, .. }) = (miss_resolved, lane) {
                    if let Some(md) = miss_d3_deopt {
                        dynasm!(self.ops ; => md);
                        if !self.stress {
                            let no_taint = self.ops.new_dynamic_label();
                            let do_taint = self.ops.new_dynamic_label();
                            let c3 = self.c3;
                            dynasm!(self.ops
                                ; cmp BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
                                ; je => no_taint
                                ; mov ecx, DWORD [rsp + c3 + 48]
                                ; mov r10, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                ; lea r10, [r10 + rcx * 8]
                                ; mov eax, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
                                ; cmp eax, DWORD [rdi + crate::vm::host_api::JIT_CROSS_TABLE_LEN_OFFSET as i32]
                                ; jae => do_taint
                                ; shl rax, 5
                                ; mov r10, [rdi + crate::vm::host_api::JIT_CROSS_TABLE_RAW_OFFSET as i32]
                                ; test DWORD [r10 + rax + 12], crate::codegen::CROSS_DYN_D3_SWITCH as i32
                                ; jnz => no_taint
                                ; => do_taint
                                ; mov eax, ecx
                                ; and eax, 255
                                ; mov DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
                                ; => no_taint
                            );
                        }
                    }
                    if Self::can_cross3_dyn() && argc <= 255 {
                        let bail = self.add_raw_bail(ip);
                        let reg_hi = self.reg_hi();
                        let c3 = self.c3;
                        dynasm!(self.ops ; => mr);
                        self.write_state_full(s);
                        dynasm!(self.ops
                            ; mov rax, [rsp + c3 + 48]
                            ; mov rdx, [rbx + 8 * obj as i32]
                            ; lea r8, [rbx + 8 * arg_base as i32]
                            ; mov ecx, (reg_hi | 0x100 | 0x400 | argc as i32)
                            ;; self.call_cross3_dyn(slow_written, bail)
                            ; jmp => join
                        );
                    } else {
                        dynasm!(self.ops ; => mr ; jmp => lbl);
                    }
                } else if let Some(md) = miss_d3_deopt {
                    dynasm!(self.ops ; => md);
                    if !self.stress {
                        if let CallLane::Plain { callee_v, .. } = lane {
                            let no_taint = self.ops.new_dynamic_label();
                            let do_taint = self.ops.new_dynamic_label();
                            dynasm!(self.ops
                                ; cmp BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
                                ; je => no_taint
                            );
                            let rcal = self.gpr(callee_v, RAX);
                            dynasm!(self.ops
                                ; mov ecx, Rd(rcal)
                                ; mov r10, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
                                ; lea r10, [r10 + rcx * 8]
                                ; mov eax, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
                                ; cmp eax, DWORD [rdi + crate::vm::host_api::JIT_CROSS_TABLE_LEN_OFFSET as i32]
                                ; jae => do_taint
                                ; shl rax, 5
                                ; mov r10, [rdi + crate::vm::host_api::JIT_CROSS_TABLE_RAW_OFFSET as i32]
                                ; test DWORD [r10 + rax + 12], crate::codegen::CROSS_DYN_D3_SWITCH as i32
                                ; jnz => no_taint
                                ; => do_taint
                                ; mov eax, ecx
                                ; and eax, 255
                                ; mov DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
                                ; => no_taint
                            );
                        }
                    }
                }
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                if let Some((cross_done, dst)) = self.cross_lanes(lane, ip, packed, argc, true, join) {
                    dynasm!(self.ops ; => slow_written);
                    self.call_written(helper, ip, packed, argc);
                    dynasm!(self.ops
                        ; jmp => join
                        ; => cross_done
                        ; mov rax, [rbx + 8 * dst as i32]
                        ; jmp => join
                    );
                } else {
                    dynasm!(self.ops ; => slow_written);
                    self.call_written(helper, ip, packed, argc);
                    dynasm!(self.ops ; jmp => join);
                }
            }
            ColdTask::LengthSlow {
                lbl,
                done,
                obj,
                d,
                s,
                ip,
                packed,
                pure_deopt,
                is_i32,
            } => {
                let heap = f.heap.expect("Tier O bodies have their helpers");
                let got = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops
                    ; mov rdx, Rq(ro)
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.quick_len as i64
                    ; call rax
                );
                if is_i32 {
                    // Reject both `SELF_CALL_DEOPT` and non-Int lengths
                    // (e.g. mutated `arguments.length` or array length >= 2^31).
                    dynasm!(self.ops
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, 0x7FF9
                        ; je => got
                    );
                } else {
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => got
                    );
                }
                self.restore_vol();
                if pure_deopt {
                    let stub = self.use_stub(Some(s));
                    dynasm!(self.ops ; jmp => stub);
                } else {
                    self.write_state_full(s);
                    self.call_written(crate::vm::jit_opt_get_prop_slow as *const () as u64, ip, packed, 0);
                }
                dynasm!(self.ops ; => got);
                self.restore_vol();
                if is_i32 {
                    dynasm!(self.ops
                        ; mov Rd(d), eax
                        ; jmp => done
                    );
                } else {
                    dynasm!(self.ops
                        ; mov Rq(d), rax
                        ; jmp => done
                    );
                }
            }
            ColdTask::GetIndexSlow {
                lbl,
                done,
                oob_or_str,
                ta_fill,
                ta_check,
                obj,
                key,
                d,
                s,
                ip,
                packed,
                inlined,
                keyed_ways_len,
            } => {
                if let (Some((lane, fill, rec, ro)), Some(oob)) = (ta_check, oob_or_str) {
                    let stub_ta = self.shared.ta_read as i64;
                    let vs = self.vol_save;
                    dynasm!(self.ops ; => lane);
                    self.ta_record_check_split(ro, rec, oob, fill, lbl);
                    dynasm!(self.ops
                        ; cmp rax, r11
                        ; jae => lbl
                        ; mov rdx, rax
                    );
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                    }
                    dynasm!(self.ops
                        ; mov r9, [rsp + rec + 8]
                        ; movzx ecx, BYTE [rsp + rec + 24]
                        ; mov r10, QWORD stub_ta
                        ; call r10
                    );
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                    }
                    dynasm!(self.ops
                        ; mov Rq(d), rax
                        ; jmp => done
                    );
                }
                if let Some(oob) = oob_or_str {
                    use crate::vm::host_api::{
                        JIT_ARRAY_PROTO_HAS_INDEX_OFFSET,
                        JIT_HOT_MIRROR_RAW_OFFSET, JIT_PROTO_LEN_OFFSET,
                        JIT_PROTO_RAW_OFFSET, JIT_THIS_MIRROR_RAW_OFFSET,
                        JIT_UPVALS_MIRROR_RAW_OFFSET,
                    };
                    let try_str = self.ops.new_dynamic_label();
                    let arr_oob_undef = self.ops.new_dynamic_label();
                    let str_heap_ptr = self.ops.new_dynamic_label();
                    let not_str = if ta_fill.is_some() {
                        self.ops.new_dynamic_label()
                    } else {
                        lbl
                    };
                    dynasm!(self.ops
                        ; => oob
                        ; cmp QWORD [r10], 0
                        ; je => try_str
                        // Out-of-bounds plain dense Array (`arr_mirror[idx].ptr != 0`, `i >= len`):
                        // returns `undefined` inline when neither `%Array.prototype%` nor a
                        // custom prototype can supply an indexed property.
                        ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
                        ; jne => lbl
                        ; shr rcx, 4
                        ; cmp rcx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                        ; jae => arr_oob_undef
                        ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                        ; cmp QWORD [r11 + rcx * 8], 0
                        ; jne => lbl
                        ; => arr_oob_undef
                        ; mov r10, QWORD Value::UNDEFINED.bits() as i64
                        ; mov Rq(d), r10
                        ; jmp => done
                        // Pinned flat-ASCII string (`str[i]`): zero-FFI single-char interned lookup.
                        // A non-string / non-array receiver (`fid != FID_MIRROR_STR`) may be a
                        // TypedArray on first visit; plain `Object`s (`hot_mirror.vals != 0`)
                        // skip `ta_fill` and go straight to `lbl`.
                        ; => try_str
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; cmp DWORD [BYTE r11 + rcx + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                        ; jne => not_str
                        ; shr rcx, 4
                        ; mov r11, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                        ; mov r10, [r11 + rcx * 8]
                        ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; cmp r10, 1
                        ; jg => str_heap_ptr
                        ; test r10, r10
                        ; jns => lbl
                        // Inline-packed `1..=8`B ASCII string (`STR_MIRROR_INLINE_BIT | bytes_le`).
                        ; cmp rax, [r11 + rcx * 8]
                        ; jae => lbl
                        ; mov ecx, eax
                        ; shl ecx, 3
                        ; shr r10, cl
                        ; and r10d, 0x7F
                        ; mov rcx, QWORD Value::heap(0).bits() as i64
                        ; or r10, rcx
                        ; mov Rq(d), r10
                        ; jmp => done
                        // Pinned heap flat-ASCII string (`r10` = byte pointer).
                        ; => str_heap_ptr
                        ; cmp rax, [r11 + rcx * 8]
                        ; jae => lbl
                        ; movzx r10d, BYTE [r10 + rax]
                        ; mov rcx, QWORD Value::heap(0).bits() as i64
                        ; or r10, rcx
                        ; mov Rq(d), r10
                        ; jmp => done
                    );
                    if ta_fill.is_some() {
                        dynasm!(self.ops
                            ; => not_str
                            ; cmp QWORD [BYTE r11 + rcx + HOT_VALS_DISP], 0
                            ; jne => lbl
                        );
                    }
                }
                let full = self.ops.new_dynamic_label();
                let got = self.ops.new_dynamic_label();
                if let Some((fill, rec)) = ta_fill {
                    dynasm!(self.ops ; => fill);
                    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                    if crate::codegen::ta_read_cache_jit_enabled() {
                        let fill_miss = self.ops.new_dynamic_label();
                        let vs = self.vol_save;
                        if self.uses_r8 {
                            dynasm!(self.ops ; mov [rsp + vs], r8);
                        }
                        if self.uses_r9 {
                            dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                        }
                        let ro = self.gpr(obj, RDX);
                        dynasm!(self.ops ; mov rdx, Rq(ro));
                        self.key_to_r8(key);
                        dynasm!(self.ops
                            ; lea r9, [rsp + rec]
                            ; mov r10, QWORD self.shared.ta_fill_cache as i64
                            ; call r10
                        );
                        if self.uses_r8 {
                            dynasm!(self.ops ; mov r8, [rsp + vs]);
                        }
                        if self.uses_r9 {
                            dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                        }
                        dynasm!(self.ops
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => fill_miss
                            ; mov Rq(d), rax
                            ; jmp => done
                            ; => fill_miss
                        );
                    }
                    self.save_vol();
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                    self.key_to_r8(key);
                    dynasm!(self.ops
                        ; lea r9, [rsp + rec]
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_get_index_ta_fill as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => got
                        ; jmp => full
                    );
                }
                let kstub_pure = self.shared.keyed_get_pure as i64;
                let heap_get_index = f.heap.expect("Tier O bodies have their helpers").get_index as i64;
                let cold_miss = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                // `<stub:keyed_get_pure>` touches only `rax, rcx, rdx, r9, r10, r11`
                // (never XMMs; `r8` is input-only). Save only `r8`/`r9` around the
                // fast memo probe and defer full `save_vol()` to actual misses.
                let vs = self.vol_save;
                if self.uses_r8 {
                    dynasm!(self.ops ; mov [rsp + vs], r8);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                }
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov r10, QWORD kstub_pure
                    ; call r10
                );
                if self.uses_r8 {
                    dynasm!(self.ops ; mov r8, [rsp + vs]);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                }
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => cold_miss
                );
                if self.f.harvest_poly
                    && !self.stress
                    && !inlined
                    && keyed_ways_len < 8
                    && super::opt_keyed_harvest_enabled()
                {
                    self.emit_opt_keyed_get_harvest_hook(obj, key, ip);
                }
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                    ; => cold_miss
                );
                self.save_vol();
                let ro2 = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro2));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap_get_index
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => got
                    ; => full
                );
                self.restore_vol();
                if inlined {
                    let deopt_lbl = self.use_stub(Some(s));
                    dynasm!(self.ops ; jmp => deopt_lbl);
                } else {
                    self.write_state_full(s);
                    self.call_written(crate::vm::jit_opt_index_full as *const () as u64, ip, packed, 0);
                }
                dynasm!(self.ops ; => got);
                self.restore_vol();
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::GetIndexF64Slow {
                lbl,
                done,
                oob,
                ta_fill,
                ta_other,
                stub,
                obj,
                key,
                d,
            } => {
                use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
                let unbox_rax = self.ops.new_dynamic_label();
                let unbox_int = self.ops.new_dynamic_label();
                let vs = self.vol_save;
                if let Some(other) = ta_other {
                    let stub_ta = self.shared.ta_read as i64;
                    dynasm!(self.ops ; => other);
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                    }
                    dynasm!(self.ops
                        ; mov rdx, rax
                        ; mov r9, r10
                        ; mov r10, QWORD stub_ta
                        ; call r10
                    );
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                    }
                    dynasm!(self.ops ; jmp => unbox_rax);
                }
                dynasm!(self.ops
                    ; => oob
                    ; cmp QWORD [r10], 0
                    ; jne => stub
                );
                if let Some((fill, rec)) = ta_fill {
                    dynasm!(self.ops
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; cmp QWORD [BYTE r11 + rcx + HOT_VALS_DISP], 0
                        ; jne => lbl
                        ; => fill
                    );
                    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                    if crate::codegen::ta_read_cache_jit_enabled() {
                        if self.uses_r8 {
                            dynasm!(self.ops ; mov [rsp + vs], r8);
                        }
                        if self.uses_r9 {
                            dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                        }
                        let ro = self.gpr(obj, RDX);
                        dynasm!(self.ops ; mov rdx, Rq(ro));
                        self.key_to_r8(key);
                        dynasm!(self.ops
                            ; lea r9, [rsp + rec]
                            ; mov r10, QWORD self.shared.ta_fill_cache as i64
                            ; call r10
                        );
                        if self.uses_r8 {
                            dynasm!(self.ops ; mov r8, [rsp + vs]);
                        }
                        if self.uses_r9 {
                            dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                        }
                        dynasm!(self.ops
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; jne => unbox_rax
                        );
                    }
                    self.save_vol();
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                    self.key_to_r8(key);
                    dynasm!(self.ops
                        ; lea r9, [rsp + rec]
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_get_index_ta_fill as *const () as i64
                        ; call rax
                    );
                    self.restore_vol();
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => unbox_rax
                    );
                }
                let kstub_pure = self.shared.keyed_get_pure as i64;
                let heap_get_index = f.heap.expect("Tier O bodies have their helpers").get_index as i64;
                dynasm!(self.ops ; => lbl);
                if self.uses_r8 {
                    dynasm!(self.ops ; mov [rsp + vs], r8);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                }
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov r10, QWORD kstub_pure
                    ; call r10
                );
                if self.uses_r8 {
                    dynasm!(self.ops ; mov r8, [rsp + vs]);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                }
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => unbox_rax
                );
                self.save_vol();
                let ro2 = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro2));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap_get_index
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => stub
                    ; => unbox_rax
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, 0x7FF9
                    ; je => unbox_int
                    ; sub r10d, 0x7FF9
                    ; cmp r10d, 4
                    ; jbe => stub
                    ; movq Rx(d), rax
                    ; jmp => done
                    ; => unbox_int
                    ; xorps Rx(d), Rx(d)
                    ; cvtsi2sd Rx(d), eax
                    ; jmp => done
                );
            }
            ColdTask::GetIndexI32Slow {
                lbl,
                done,
                oob,
                ta_fill,
                ta_other,
                ta_check,
                stub,
                obj,
                key,
                d,
            } => {
                use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
                let unbox_rax = self.ops.new_dynamic_label();
                let unbox_dbl = self.ops.new_dynamic_label();
                let vs = self.vol_save;
                if let Some((lane, fill, other, rec, ro)) = ta_check {
                    let load_32 = self.ops.new_dynamic_label();
                    let chk_u8 = self.ops.new_dynamic_label();
                    let load_u8 = self.ops.new_dynamic_label();
                    dynasm!(self.ops ; => lane);
                    self.ta_record_check_split(ro, rec, oob, fill, lbl);
                    dynasm!(self.ops
                        ; cmp rax, r11
                        ; jae => lbl
                        ; mov r10, [rsp + rec + 8]
                        ; movzx ecx, BYTE [rsp + rec + 24]
                        ; cmp ecx, 6
                        ; je => load_32
                        ; cmp ecx, 5
                        ; jne => chk_u8
                        ; => load_32
                        ; mov Rd(d), DWORD [r10 + rax * 4]
                        ; jmp => done
                        ; => chk_u8
                        ; cmp ecx, 1
                        ; je => load_u8
                        ; cmp ecx, 2
                        ; jne => other
                        ; => load_u8
                        ; movzx Rd(d), BYTE [r10 + rax]
                        ; jmp => done
                    );
                }
                if let Some(other) = ta_other {
                    let stub_ta = self.shared.ta_read as i64;
                    dynasm!(self.ops ; => other);
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                    }
                    dynasm!(self.ops
                        ; mov rdx, rax
                        ; mov r9, r10
                        ; mov r10, QWORD stub_ta
                        ; call r10
                    );
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                    }
                    dynasm!(self.ops ; jmp => unbox_rax);
                }
                dynasm!(self.ops
                    ; => oob
                    ; cmp QWORD [r10], 0
                    ; jne => stub
                );
                if let Some((fill, rec)) = ta_fill {
                    dynasm!(self.ops
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; cmp QWORD [BYTE r11 + rcx + HOT_VALS_DISP], 0
                        ; jne => lbl
                        ; => fill
                    );
                    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                    if crate::codegen::ta_read_cache_jit_enabled() {
                        if self.uses_r8 {
                            dynasm!(self.ops ; mov [rsp + vs], r8);
                        }
                        if self.uses_r9 {
                            dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                        }
                        let ro = self.gpr(obj, RDX);
                        dynasm!(self.ops ; mov rdx, Rq(ro));
                        self.key_to_r8(key);
                        dynasm!(self.ops
                            ; lea r9, [rsp + rec]
                            ; mov r10, QWORD self.shared.ta_fill_cache as i64
                            ; call r10
                        );
                        if self.uses_r8 {
                            dynasm!(self.ops ; mov r8, [rsp + vs]);
                        }
                        if self.uses_r9 {
                            dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                        }
                        dynasm!(self.ops
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; jne => unbox_rax
                        );
                    }
                    self.save_vol();
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                    self.key_to_r8(key);
                    dynasm!(self.ops
                        ; lea r9, [rsp + rec]
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_get_index_ta_fill as *const () as i64
                        ; call rax
                    );
                    self.restore_vol();
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => unbox_rax
                    );
                }
                let kstub_pure = self.shared.keyed_get_pure as i64;
                let heap_get_index = f.heap.expect("Tier O bodies have their helpers").get_index as i64;
                dynasm!(self.ops ; => lbl);
                if self.uses_r8 {
                    dynasm!(self.ops ; mov [rsp + vs], r8);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                }
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov r10, QWORD kstub_pure
                    ; call r10
                );
                if self.uses_r8 {
                    dynasm!(self.ops ; mov r8, [rsp + vs]);
                }
                if self.uses_r9 {
                    dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                }
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => unbox_rax
                );
                self.save_vol();
                let ro2 = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro2));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap_get_index
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => stub
                    ; => unbox_rax
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, 0x7FF9
                    ; jne => unbox_dbl
                    ; mov Rd(d), eax
                    ; jmp => done
                    ; => unbox_dbl
                    ; sub r10d, 0x7FF9
                    ; cmp r10d, 4
                    ; jbe => stub
                    ; movq xmm0, rax
                    ; cvttsd2si rax, xmm0
                    ; mov rcx, QWORD SIGN as i64
                    ; cmp rax, rcx
                    ; je => stub
                    ; mov Rd(d), eax
                    ; jmp => done
                );
            }
            ColdTask::SetIndexSlow {
                lbl,
                done,
                arr_append,
                ta_fill,
                obj,
                key,
                val,
                s,
                ip,
                packed,
            } => {
                // Zero-FFI dense Array append (`a[a.length] = v`) via shared `<stub:arr_push>`:
                // entered from `mirror_entry_split` (or `ta_record_check_split` on receiver
                // mismatch) with `r10 = &arr_mirror[idx]` and `rax = i >= arr_mirror[idx].len`.
                // Non-arrays (`[r10] == 0`) route to `ta_fill` when present so TypedArray
                // loops still populate their stack cache on first visit; plain `Object`s
                // (`hot_mirror.vals != 0`) skip `ta_fill` and go straight to `lbl`.
                let not_arr = if ta_fill.is_some() {
                    self.ops.new_dynamic_label()
                } else {
                    lbl
                };
                if let Some(arr_append) = arr_append {
                    let pstub = self.shared.arr_push as i64;
                    let vs = self.vol_save;
                    dynasm!(self.ops
                        ; => arr_append
                        ; cmp QWORD [r10], 0
                        ; je => not_arr
                        ; cmp rax, [r10 + 8]
                        ; jne => lbl
                    );
                    if self.uses_r8 {
                        dynasm!(self.ops ; mov [rsp + vs], r8);
                    }
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov [rsp + vs + 8], r9);
                    }
                    if self.rep(val) == Rep::F64 {
                        let xv = self.xmm(val, X1);
                        self.box_f64(xv, R10);
                    } else {
                        let rv = self.gpr(val, RAX);
                        dynasm!(self.ops ; mov r10, Rq(rv));
                    }
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops
                        ; mov rdx, Rq(ro)
                        ; mov r8, r10
                        ; mov r10, QWORD pstub
                        ; call r10
                    );
                    if self.uses_r8 {
                        dynasm!(self.ops ; mov r8, [rsp + vs]);
                    }
                    if self.uses_r9 {
                        dynasm!(self.ops ; mov r9, [rsp + vs + 8]);
                    }
                    dynasm!(self.ops
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => done
                        ; jmp => lbl
                    );
                }
                let full = self.ops.new_dynamic_label();
                let ok = self.ops.new_dynamic_label();
                if let Some((fill, rec)) = ta_fill {
                    use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
                    dynasm!(self.ops
                        ; => not_arr
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; cmp QWORD [BYTE r11 + rcx + HOT_VALS_DISP], 0
                        ; jne => lbl
                        ; => fill
                    );
                    self.save_vol();
                    if self.rep(val) == Rep::F64 {
                        let xv = self.xmm(val, X1);
                        self.box_f64(xv, R10);
                        dynasm!(self.ops ; mov [rsp + 40], r10);
                    } else {
                        let rv = self.gpr(val, RAX);
                        dynasm!(self.ops ; mov [rsp + 40], Rq(rv));
                    }
                    let ro = self.gpr(obj, RDX);
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                    self.key_to_r8(key);
                    dynasm!(self.ops
                        ; mov r9, [rsp + 40]
                        ; lea r10, [rsp + rec]
                        ; mov [rsp + 32], r10
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_set_index_ta_fill as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => ok
                        ; jmp => full
                    );
                }
                let kstub = self.shared.keyed_set as i64;
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                if self.rep(val) == Rep::F64 {
                    let xv = self.xmm(val, X1);
                    self.box_f64(xv, R10);
                    dynasm!(self.ops ; mov [rsp + 40], r10);
                } else {
                    let rv = self.gpr(val, RAX);
                    dynasm!(self.ops ; mov [rsp + 40], Rq(rv));
                }
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops ; mov rdx, Rq(ro));
                self.key_to_r8(key);
                dynasm!(self.ops
                    ; mov r9, [rsp + 40]
                    ; mov r10, QWORD kstub
                    ; call r10
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => ok
                    ; => full
                );
                self.restore_vol();
                self.write_state_full(s);
                self.call_written(crate::vm::jit_opt_index_full as *const () as u64, ip, packed, 0);
                dynasm!(self.ops ; => ok);
                self.restore_vol();
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::AddTSlow {
                lbl,
                done,
                a,
                b,
                dst,
                s,
                ip,
            } => {
                dynasm!(self.ops ; => lbl);
                #[cfg(not(feature = "safe-sandbox"))]
                if super::opt_bigram_fast_enabled()
                    && self.rep(a) == Rep::Tagged
                    && self.rep(b) == Rep::Tagged
                {
                    use crate::vm::host_api::{
                        JIT_HOT_MIRROR_RAW_OFFSET,
                        JIT_PACKED_ASCII_SLOTS_RAW_OFFSET, JIT_SLOW_FLAGS_OFFSET,
                        JIT_THIS_MIRROR_RAW_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET,
                    };
                    const GC_MASK: i8 = (crate::heap::JIT_SLOW_GC_REQUESTED
                        | crate::heap::JIT_SLOW_GC_STRESS) as i8;
                    let slow_concat = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], GC_MASK
                        ; jnz => slow_concat
                    );
                    let ra = self.gpr(a, RDX);
                    dynasm!(self.ops
                        ; mov rax, Rq(ra)
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, 0x7FFD
                        ; jne => slow_concat
                    );
                    let rb = self.gpr(b, R11);
                    dynasm!(self.ops
                        ; mov rcx, Rq(rb)
                        ; mov r10, rcx
                        ; shr r10, 48
                        ; cmp r10d, 0x7FFD
                        ; jne => slow_concat
                        ; mov eax, eax
                        ; mov ecx, ecx
                        ; mov r10d, eax
                        ; or r10d, ecx
                        ; cmp r10d, 128
                        ; jae => slow_concat
                        ; mov rdx, [rdi + JIT_PACKED_ASCII_SLOTS_RAW_OFFSET as i32]
                        ; test rdx, rdx
                        ; jz => slow_concat
                        ; shl ecx, 8
                        ; or eax, ecx
                        ; mov r11, QWORD crate::heap::STR_MIRROR_INLINE_BIT as i64
                        ; or r11, rax
                        ; mov rax, QWORD 0x9e37_79b9_7f4a_7c15u64 as i64
                        ; imul rax, r11
                        ; shr rax, crate::heap::PACKED_ASCII_SLOTS_SHIFT as i8
                        ; mov eax, DWORD [rdx + rax * 4]
                        ; mov rdx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                        ; cmp [rdx + rax * 8], r11
                        ; jne => slow_concat
                        ; mov rdx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; cmp QWORD [rdx + rax * 8], 2
                        ; jne => slow_concat
                        ; mov rdx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; lea rdx, [rdx + rax * 8]
                        ; cmp DWORD [BYTE rdx + rax * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
                        ; jne => slow_concat
                        ; mov r10, QWORD crate::codegen::HEAP_TAG as i64
                        ; or rax, r10
                    );
                    if let Some(d) = dst {
                        dynasm!(self.ops ; mov Rq(d), rax);
                    }
                    dynasm!(self.ops
                        ; jmp => done
                        ; => slow_concat
                    );
                }
                self.save_vol();
                self.write_state_full(s);
                let ra = self.gpr(a, RDX);
                dynasm!(self.ops ; mov rax, Rq(ra));
                let rb = self.gpr(b, R11);
                dynasm!(self.ops
                    ; mov r8, Rq(rb)
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_concat as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                self.restore_vol();
                if let Some(d) = dst {
                    dynasm!(self.ops ; mov Rq(d), rax);
                }
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::UpvalSetSlow { lbl, done, idx, x, s } => {
                let ok = self.ops.new_dynamic_label();
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                self.write_state_full(s);
                let rx = self.gpr(x, R11);
                dynasm!(self.ops
                    ; mov r8, Rq(rx)
                    ; mov edx, idx as i32
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_tierc_upval_set as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => ok
                );
                self.leave_counted(s);
                dynasm!(self.ops ; => ok);
                self.restore_vol();
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::ModFSlow { lbl, done, a, b, d } => {
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                let xa = self.xmm(a, X1);
                let xb = self.xmm(b, X2);
                dynasm!(self.ops
                    ; movq rcx, Rx(xa)
                    ; movq rdx, Rx(xb)
                    ; mov rax, QWORD crate::vm::jit_opt_fmod as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; movq Rx(d), rax
                    ; jmp => done
                );
            }
            ColdTask::CmpTSlow {
                lbl,
                done,
                op,
                d,
                stub,
            } => {
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                dynasm!(self.ops
                    ; mov r8, rcx
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov r9d, op
                    ; mov rax, QWORD crate::vm::jit_str_relational as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; cmp eax, 2
                    ; je => stub
                    ; mov Rd(d), eax
                    ; jmp => done
                );
            }
            ColdTask::InstanceOfSlow {
                lbl,
                done,
                d,
                s,
                ip,
                packed,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                self.call_written(crate::vm::jit_instanceof_ic as *const () as u64, ip, packed, 0);
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::MakeHelperSlow {
                lbl,
                done,
                helper,
                s,
                ip,
            } => {
                let fip = ((f.func_id as u64) << 32) | ip as u64;
                let window = u64::from(f.reg_count.max(1));
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD fip as i64
                    ; mov r9, QWORD window as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::AddRunProve {
                prove,
                checked,
                lf,
                obj,
                site,
            } => {
                dynasm!(self.ops ; => prove);
                self.save_vol();
                let ro = self.gpr(obj, RDX);
                if ro != RDX {
                    dynasm!(self.ops ; mov rdx, Rq(ro));
                }
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov r8, QWORD site as i64
                    ; mov rax, QWORD crate::vm::jit_add_run_prove as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; test rax, rax
                    ; jz => lf
                    ; mov r11, rax
                    ; jmp => checked
                );
            }
            ColdTask::LiteralSlow {
                lbl,
                join,
                s,
                plan_ptr,
                packed,
                ip,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD plan_ptr as i64
                    ; mov r9, QWORD packed as i64
                    ; mov rax, QWORD crate::vm::jit_finalize_object_thin as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                dynasm!(self.ops ; jmp => join);
            }
            ColdTask::AllocOutSlow {
                lbl,
                join,
                s,
                helper,
                a,
                b,
                ip,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD a as i64
                    ; mov r9, QWORD b as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                dynasm!(self.ops ; jmp => join);
            }
            #[cfg(not(feature = "safe-sandbox"))]
            ColdTask::NewFlatArraySlow { lbl, join, vals } => {
                let scratch = self.flat_scratch_off;
                dynasm!(self.ops ; => lbl);
                for (k, &u) in vals.iter().enumerate() {
                    if self.rep(u) == Rep::F64 {
                        let xu = self.xmm(u, X1);
                        self.box_f64(xu, R10);
                    } else {
                        self.emit_d3_load_arg_non_f64(Some(u), R10);
                    }
                    dynasm!(self.ops ; mov [rsp + scratch + (k as i32) * 8], r10);
                }
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; lea rdx, [rsp + scratch]
                    ; mov r8d, vals.len() as i32
                    ; mov rax, QWORD crate::vm::jit_opt_new_flat_array as *const () as i64
                    ; call rax
                    ; jmp => join
                );
            }
            #[cfg(not(feature = "safe-sandbox"))]
            ColdTask::ArrPushFlatSlow {
                lbl,
                lit_bail,
                join,
                s,
                arr,
                vals,
                plan_ptr,
                shape,
                callee_reg,
                arg_reg,
                want_bits,
                ip,
            } => {
                let scratch = self.flat_scratch_off;
                let need_bail = self.ops.new_dynamic_label();
                let raw_bail = self.add_raw_bail(ip);
                let packed_sc = (u64::from(shape) << 32) | (vals.len() as u64);
                dynasm!(self.ops ; => lbl);
                // Stage operands before `save_vol` so values held in volatile GPRs/XMMs are intact.
                for (k, &u) in vals.iter().enumerate() {
                    if self.rep(u) == Rep::F64 {
                        let xu = self.xmm(u, X1);
                        self.box_f64(xu, R10);
                    } else {
                        self.emit_d3_load_arg_non_f64(Some(u), R10);
                    }
                    dynasm!(self.ops ; mov [rsp + scratch + (k as i32) * 8], r10);
                }
                self.emit_d3_load_arg_non_f64(Some(arr), R10);
                dynasm!(self.ops ; mov [rsp + scratch + 32], r10);
                self.save_vol();
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, [rsp + scratch + 32]
                    ; lea r8, [rsp + scratch]
                    ; mov r9d, vals.len() as i32
                    ; mov rax, QWORD crate::vm::jit_opt_arr_push_flat as *const () as i64
                    ; call rax
                    ; test rax, rax
                    ; jnz => need_bail
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; jmp => join
                    ; => need_bail
                );
                self.restore_vol();
                dynasm!(self.ops ; => lit_bail);
                for (k, &u) in vals.iter().enumerate() {
                    if self.rep(u) == Rep::F64 {
                        let xu = self.xmm(u, X1);
                        self.box_f64(xu, R10);
                    } else {
                        self.emit_d3_load_arg_non_f64(Some(u), R10);
                    }
                    dynasm!(self.ops ; mov [rsp + scratch + (k as i32) * 8], r10);
                }
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD plan_ptr as i64
                    ; mov r8, QWORD packed_sc as i64
                    ; lea r9, [rsp + scratch]
                    ; mov rax, QWORD crate::vm::jit_opt_materialize_literal as *const () as i64
                    ; call rax
                    ; mov [rbx + 8 * arg_reg as i32], rax
                );
                if callee_reg != u16::MAX {
                    dynasm!(self.ops
                        ; mov rax, QWORD want_bits as i64
                        ; mov [rbx + 8 * callee_reg as i32], rax
                    );
                }
                dynasm!(self.ops ; jmp => raw_bail);
            }
            ColdTask::NewObjectSlow {
                lbl,
                join,
                s,
                hint,
                ip,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, hint as i32
                    ; mov rax, QWORD crate::vm::jit_new_object as *const () as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                dynasm!(self.ops ; jmp => join);
            }
            ColdTask::NewLaneSlow {
                lbl,
                join,
                ip,
                packed,
                argc,
            } => {
                dynasm!(self.ops ; => lbl);
                self.call_written(crate::vm::jit_new_ic as *const () as u64, ip, packed, argc);
                dynasm!(self.ops ; jmp => join);
            }
            ColdTask::IterStepSlow {
                lbl,
                done,
                s,
                packed,
                idx,
                ip,
            } => {
                let heap = f.heap.expect("Tier O bodies have their helpers");
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed as i64
                    ; mov r9d, idx as i32
                    ; mov rax, QWORD heap.iter_next as i64
                    ; call rax
                );
                self.leave_on_sentinel(ip);
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::EndFinallySlow {
                lbl,
                cont,
                s,
                kind,
                val,
                ip,
            } => {
                let exit = self.exit_for_ip(ip);
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                // A frame-free body or an `EndFinally` inside a lazy bracket
                // cannot call `jit_end_finally_route` (which pops from the top
                // frame): bail at `ip` through `exit` so the interpreter
                // materializes the frame / lazy handlers first.
                if self.f.lazy_ff || exit != self.epilogue {
                    self.store_bail_imm(ip as i32);
                    dynasm!(self.ops
                        ; xor eax, eax
                        ; jmp => exit
                    );
                } else {
                    let here = self.ops.new_dynamic_label();
                    dynasm!(self.ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + 8 * kind as i32]
                        ; mov r8, [rbx + 8 * val as i32]
                        ; mov rax, QWORD crate::vm::jit_end_finally_route as *const () as i64
                        ; call rax
                        ; cmp rax, -1                         // a normal completion
                        ; je => cont
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => here                          // a return or throw
                    );
                    self.route_exit();
                    dynasm!(self.ops ; => here);
                    self.store_bail_imm(ip as i32);
                    dynasm!(self.ops
                        ; xor eax, eax
                        ; jmp => exit
                    );
                }
            }
            ColdTask::IterCloseFinSlow {
                lbl,
                cont,
                s,
                iter,
                kind,
                ip,
            } => {
                let exit = self.exit_for_ip(ip);
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + 8 * kind as i32]
                    ; mov r8, [rbx + 8 * iter as i32]
                    ; mov rax, QWORD crate::vm::jit_iter_close_finally_fast as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => cont
                );
                self.store_bail_imm(ip as i32);
                dynasm!(self.ops
                    ; xor eax, eax
                    ; jmp => exit
                );
            }
            ColdTask::ReturnIterBail { lbl, s, ip } => {
                let exit = self.exit_for_ip(ip);
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                self.store_bail_imm(ip as i32);
                dynasm!(self.ops
                    ; xor eax, eax
                    ; jmp => exit
                );
            }
            ColdTask::JumpFinallyBackBail { lbl, s, target } => {
                let exit = self.exit_for_ip(target);
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                self.store_bail_imm(target as i32);
                dynasm!(self.ops
                    ; xor eax, eax
                    ; jmp => exit
                );
            }
            ColdTask::ThisCheckSlow { lbl, done, d, bail } => {
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                dynasm!(self.ops
                    ; mov rdx, rax
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_this_check_ic as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::SuperCtorFetchSlow {
                lbl,
                done,
                d,
                home_class_id,
            } => {
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                dynasm!(self.ops
                    ; mov rcx, rdi
                    ; mov edx, home_class_id as i32
                    ; mov rax, QWORD crate::vm::jit_super_ctor_fetch as *const () as i64
                    ; call rax
                );
                self.restore_vol();
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::ColdOpSlow {
                lbl,
                done,
                d,
                s,
                ip,
                cold_op,
            } => {
                dynasm!(self.ops ; => lbl);
                self.save_vol();
                self.write_state_full(s);
                self.call_written(crate::vm::jit_cold_op_ic as *const () as u64, ip, 0, cold_op);
                self.restore_vol();
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
            ColdTask::TaggedToI32Prim {
                lbl,
                done,
                stub,
                ra,
                d,
            } => {
                let is_bool = self.ops.new_dynamic_label();
                let is_zero = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; => lbl
                    ; cmp eax, 1
                    ; je => is_bool
                    ; cmp eax, 3
                    ; je => is_zero
                    ; cmp eax, 2
                    ; jne => stub
                    // 0x7FFB holds both `null` (exact `Value::NULL.bits()`) and
                    // small BigInts (`bit 47` set), which must still deopt and
                    // throw `TypeError`.
                    ; mov rcx, QWORD Value::NULL.bits() as i64
                    ; cmp Rq(ra), rcx
                    ; jne => stub
                    ; => is_zero
                    ; xor Rd(d), Rd(d)
                    ; jmp => done
                    ; => is_bool
                    ; mov Rd(d), Rd(ra)
                    ; and Rd(d), 1
                    ; jmp => done
                );
            }
            ColdTask::PrivSlow {
                lbl,
                done,
                dst,
                s,
                ip,
                packed,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                self.call_written(crate::vm::jit_private_prop_ic as *const () as u64, ip, packed, 0);
                if let Some(d) = dst {
                    dynasm!(self.ops ; mov Rq(d), rax);
                }
                dynasm!(self.ops ; jmp => done);
            }
            ColdTask::IterToArraySlow {
                lbl,
                done,
                d,
                s,
                ip,
                packed,
            } => {
                dynasm!(self.ops ; => lbl);
                self.write_state_full(s);
                self.call_written(crate::vm::jit_iter_to_array_ic as *const () as u64, ip, packed, 0);
                dynasm!(self.ops
                    ; mov Rq(d), rax
                    ; jmp => done
                );
            }
        }
    }

    /// Set ZF when the boxed operand strictly equals this primitive constant.
    /// Every i32 is exactly representable as a double. Zero has two double
    /// encodings, which agree after shifting out their sign bit.
    fn compare_primitive_const(&mut self, operand: V, bits: u64) {
        let reg = self.gpr(operand, RDX);
        dynasm!(self.ops
            ; mov rcx, QWORD bits as i64
            ; cmp Rq(reg), rcx
        );
        let value = Value::from_bits(bits);
        if value.is_int() {
            let done = self.ops.new_dynamic_label();
            dynasm!(self.ops ; je => done);
            let n = value.as_int();
            if n == 0 {
                dynasm!(self.ops ; mov rcx, Rq(reg) ; add rcx, rcx);
            } else {
                dynasm!(self.ops
                    ; mov rcx, QWORD (n as f64).to_bits() as i64
                    ; cmp Rq(reg), rcx
                );
            }
            dynasm!(self.ops ; => done);
        }
    }

    /// Emit `Op::StrictEqH(eq, x, y)` either producing a `0/1` boolean in `dst`
    /// or branching directly to `branch = Some((lt, lf))`. Fast-paths equal
    /// non-float bits, mixed non-float tags, and distinct interned string atoms
    /// (`Heap::atoms`) completely inline; defers `<stub:strict_eq>` to `ColdTask`.
    fn emit_strict_eq_h(
        &mut self,
        eq: bool,
        x: V,
        y: V,
        dst: Option<u8>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
        fallthrough: Option<DynamicLabel>,
    ) {
        let ra = self.gpr(x, RDX);
        let rb = self.gpr(y, R11);
        let chk_other = self.ops.new_dynamic_label();
        let chk_atoms = self.ops.new_dynamic_label();
        let do_stub = self.ops.new_dynamic_label();
        let fid_first = super::opt_strict_eq_fid_first_enabled();
        let (eq_lbl, ne_lbl, done_opt) = if let Some((lt, lf)) = branch {
            if eq {
                (lt, lf, None)
            } else {
                (lf, lt, None)
            }
        } else {
            (
                self.ops.new_dynamic_label(),
                self.ops.new_dynamic_label(),
                Some(self.ops.new_dynamic_label()),
            )
        };
        dynasm!(self.ops
            ; mov rax, Rq(ra)
            ; mov rcx, Rq(rb)
            ; mov rdx, rax
            ; shr rdx, 48
            ; sub edx, 0x7FF9
            // A double (including a same-bit NaN) needs the numeric path.
            ; cmp edx, BYTE 4
            ; ja => do_stub
            ; cmp rax, rcx
            ; je => eq_lbl
            ; mov r8, rcx
            ; shr r8, 48
            ; sub r8d, 0x7FF9
            ; cmp r8d, BYTE 4
            ; ja => do_stub
            ; and edx, r8d
            ; test dl, 4
            ; jz => ne_lbl
            ; mov edx, eax
            ; mov r10, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r11, [r10 + rdx * 8]
            ; cmp DWORD [r11 + rdx * 8], 0
            ; jne => ne_lbl
            ; cmp DWORD [BYTE r11 + rdx * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
            ; jne => chk_other
        );
        dynasm!(self.ops
            ; mov r11, [rdi + crate::vm::host_api::JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
            ; mov r8, [r11 + rdx * 8]
            ; mov r9d, ecx
            ; mov r9, [r11 + r9 * 8]
            ; mov r11, r8
            ; and r11, r9
            ; jns => chk_atoms
            ; cmp r8, r9
            ; jne => ne_lbl
            // The RHS could be a closure with the same packed word.
            ; mov r8d, ecx
            ; lea r11, [r10 + r8 * 8]
            ; cmp DWORD [BYTE r11 + r8 * 8 + HOT_FID_DISP], crate::heap::FID_MIRROR_STR as i32
            ; jne => ne_lbl
            ; mov r10, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; mov r11, [r10 + rdx * 8]
            ; cmp r11, [r10 + r8 * 8]
        );
        if let Some(d) = dst {
            let done = done_opt.expect("dst mode allocates done label");
            dynasm!(self.ops
                ; je => eq_lbl
                ; => ne_lbl
                ; mov Rd(d), i32::from(!eq)
                ; jmp => done
                ; => eq_lbl
                ; mov Rd(d), i32::from(eq)
                ; => done
            );
            self.deferred_cold.push(ColdTask::StrictEqHSlow {
                lbl: do_stub,
                chk_other,
                chk_atoms,
                ne_lbl,
                eq,
                dst: Some((d, done)),
                branch: None,
            });
        } else {
            let _ = branch.expect("branch mode");
            if fid_first && fallthrough == Some(ne_lbl) {
                dynasm!(self.ops ; je => eq_lbl);
            } else if fid_first && fallthrough == Some(eq_lbl) {
                dynasm!(self.ops ; jne => ne_lbl);
            } else {
                dynasm!(self.ops
                    ; je => eq_lbl
                    ; jmp => ne_lbl
                );
            }
            self.deferred_cold.push(ColdTask::StrictEqHSlow {
                lbl: do_stub,
                chk_other,
                chk_atoms,
                ne_lbl,
                eq,
                dst: None,
                branch: Some((eq_lbl, ne_lbl)),
            });
        }
    }

    /// Emit `Op::HasProp` (`key in obj`, non-brand), supporting both materialized
    /// boolean `dst` and direct branch fusion `branch = Some((lt, lf))`. When
    /// `plan` is `Some(pi)`, dispatches cached `HasPropWay` entries inline using
    /// only scratch registers `rax, rcx, rdx, r10, r11` before falling back to
    /// `ColdTask::HasPropSlow` (`<stub:has_prop>`).
    #[allow(clippy::too_many_arguments)]
    fn emit_has_prop(
        &mut self,
        key: V,
        obj: V,
        ip: u32,
        inlined: bool,
        plan: Option<u16>,
        fs: Option<u32>,
        dst: Option<u8>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    ) {
        let s = fs.expect("HasProp has a frame state");
        let bail = if inlined {
            self.use_stub(fs)
        } else {
            self.add_plain_bail(s, ip)
        };
        let Some(pi) = plan.filter(|_| super::opt_has_prop_inline_enabled()) else {
            let rk = self.gpr(key, RDX);
            dynasm!(self.ops ; mov rax, Rq(rk));
            let ro = self.gpr(obj, R11);
            let stub = self.shared.has_prop as i64;
            dynasm!(self.ops
                ; mov r11, Rq(ro)
                ; mov rdx, rax
                ; mov r8, r11
                ; mov rax, QWORD stub
                ; call rax
                ; .bytes crate::codegen::CMP_DEOPT
                ; je => bail
            );
            if let Some(d) = dst {
                dynasm!(self.ops
                    ; and eax, 1
                    ; mov Rd(d), eax
                );
            } else if let Some((lt, lf)) = branch {
                dynasm!(self.ops
                    ; test al, 1
                    ; jnz => lt
                    ; jmp => lf
                );
            }
            return;
        };
        use super::HasPropWay;
        use crate::vm::host_api::{
            JIT_ARR_PROTO_IDX_OFFSET, JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET,
            JIT_GLOBAL_THIS_IDX_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
            JIT_OBJ_PROTO_IDX_OFFSET, JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
            JIT_SLOW_FLAGS_OFFSET, JIT_VERSIONS_RAW_OFFSET,
        };
        debug_assert_eq!(crate::vm::host_api::JIT_HOT_FID_OFF, 4);
        let slow = self.ops.new_dynamic_label();
        let (true_lbl, false_lbl, done_opt) = if let Some((lt, lf)) = branch {
            (lt, lf, None)
        } else {
            (
                self.ops.new_dynamic_label(),
                self.ops.new_dynamic_label(),
                Some(self.ops.new_dynamic_label()),
            )
        };
        let ro = self.gpr(obj, RAX);
        if ro != RAX {
            dynasm!(self.ops ; mov rax, Rq(ro));
        }
        dynasm!(self.ops
            ; mov rcx, rax
            ; shr rcx, 48
            ; cmp ecx, 0x7FFD
            ; jne => slow
            ; mov ecx, eax
            ; cmp ecx, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
            ; je => slow
            ; cmp ecx, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
            ; je => slow
            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_DEFERRED_NS as i8
            ; jnz => slow
            ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r10, [r10 + rcx * 8]
            ; lea r10, [r10 + rcx * 8]
            ; mov rdx, [r10]
            ; test rdx, rdx
            ; jns => slow
        );
        let f = self.f;
        let ways = &f.has_prop_plans[pi as usize].ways;
        // 1. Own data ways (neither `JIT_SLOW_REALM_GLOBALS` nor `proto_of` needed).
        for &way in ways {
            if let HasPropWay::Own { shape, slot } = way {
                let next = self.ops.new_dynamic_label();
                let off = (slot * 8) as i32;
                dynasm!(self.ops
                    ; cmp edx, shape as i32
                    ; jne => next
                    ; mov r11, [BYTE r10 + HOT_VALS_DISP]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp [r11 + off], rax
                    ; je => slow
                    ; jmp => true_lbl
                    ; => next
                );
            }
        }
        // 2. Shared non-own prologue for `Class` and `PlainAbsentDefault` ways:
        //    both require `JIT_SLOW_REALM_GLOBALS == 0` and `!proto_of.has(oidx)`.
        let first_class = ways.iter().find_map(|w| match *w {
            HasPropWay::Class {
                proto_epoch,
                chain_epoch,
                ..
            } => Some((proto_epoch, chain_epoch)),
            _ => None,
        });
        let first_plain_absent = ways.iter().find_map(|w| match *w {
            HasPropWay::PlainAbsentDefault { obj_proto_ver, .. } => Some(obj_proto_ver),
            _ => None,
        });
        if first_class.is_some() || first_plain_absent.is_some() {
            let proto_ok = self.ops.new_dynamic_label();
            dynasm!(self.ops
                ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_REALM_GLOBALS as i8
                ; jnz => slow
            );
            if first_plain_absent.is_none() && crate::vm::class_reproto_latch_enabled() {
                dynasm!(self.ops
                    ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CLASS_REPROTO as i8
                    ; jz => proto_ok
                );
            }
            dynasm!(self.ops
                ; cmp rcx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                ; jae => proto_ok
                ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                ; cmp QWORD [r11 + rcx * 8], 0
                ; jne => slow
                ; => proto_ok
            );
        }
        // 3. Class inherited-present / absent ways (shared epoch check + versions base).
        if let Some((proto_epoch, chain_epoch)) = first_class {
            let after_class = if first_plain_absent.is_some() {
                self.ops.new_dynamic_label()
            } else {
                slow
            };
            dynasm!(self.ops
                ; cmp DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32], proto_epoch as i32
                ; jne => after_class
                ; cmp DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32], chain_epoch as i32
                ; jne => after_class
                ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            );
            for &way in ways {
                if let HasPropWay::Class {
                    shape,
                    fid,
                    cidx_ver,
                    present,
                    ..
                } = way
                {
                    let next = self.ops.new_dynamic_label();
                    let packed = (shape as u64) | ((fid as u64) << 32);
                    let cidx_off = (4 * (fid & 0x7FFF_FFFF)) as i32;
                    let out_lbl = if present { true_lbl } else { false_lbl };
                    dynasm!(self.ops
                        ; mov rax, QWORD packed as i64
                        ; cmp rdx, rax
                        ; jne => next
                        ; cmp DWORD [r11 + cidx_off], cidx_ver as i32
                        ; je => out_lbl
                        ; jmp => slow
                        ; => next
                    );
                }
            }
            if first_plain_absent.is_some() {
                dynasm!(self.ops ; => after_class);
            }
        }
        // 4. Plain-object absent on default `%Object.prototype%` (shared proto guard).
        if let Some(obj_proto_ver) = first_plain_absent {
            let obj_proto_ok = self.ops.new_dynamic_label();
            dynasm!(self.ops
                ; mov eax, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
                ; test eax, eax
                ; jz => slow
                ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                ; cmp DWORD [r11 + rax * 4], obj_proto_ver as i32
                ; jne => slow
                ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                ; jae => obj_proto_ok
                ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                ; cmp QWORD [r11 + rax * 8], 0
                ; jne => slow
                ; => obj_proto_ok
            );
            for &way in ways {
                if let HasPropWay::PlainAbsentDefault { shape, .. } = way {
                    let packed = (shape as u64) | ((crate::heap::FID_MIRROR_NONE as u64) << 32);
                    dynasm!(self.ops
                        ; mov rax, QWORD packed as i64
                        ; cmp rdx, rax
                        ; je => false_lbl
                    );
                }
            }
        }
        dynasm!(self.ops ; jmp => slow);
        if let Some(d) = dst {
            let done = done_opt.expect("dst mode allocates done label");
            dynasm!(self.ops
                ; => false_lbl
                ; xor Rd(d), Rd(d)
                ; jmp => done
                ; => true_lbl
                ; mov Rd(d), 1
                ; => done
            );
            self.deferred_cold.push(ColdTask::HasPropSlow {
                lbl: slow,
                key,
                obj,
                bail,
                dst: Some((d, done)),
                branch: None,
            });
        } else {
            let _ = branch.expect("branch mode");
            self.deferred_cold.push(ColdTask::HasPropSlow {
                lbl: slow,
                key,
                obj,
                bail,
                dst: None,
                branch,
            });
        }
    }

    /// Specialized `typeof a === <lit>` (or `!==` when `neg`), supporting both
    /// materialized boolean `dst` and direct branch fusion `branch = Some((lt, lf))`.
    fn emit_typeof_is(
        &mut self,
        a: V,
        code: u8,
        neg: bool,
        dst: Option<u8>,
        branch: Option<(DynamicLabel, DynamicLabel)>,
    ) {
        let ra = self.gpr(a, RDX);
        let lit = crate::bytecode::TYPEOF_NAMES.get(code as usize).copied();
        let code_neg = (code as u32 | ((neg as u32) << 8)) as i32;
        let done_opt = dst.map(|_| self.ops.new_dynamic_label());
        let (res_true, res_false) = match branch {
            Some((lt, lf)) => (lt, lf),
            None => (self.ops.new_dynamic_label(), self.ops.new_dynamic_label()),
        };
        let (on_match, on_miss) = if neg {
            (res_false, res_true)
        } else {
            (res_true, res_false)
        };
        let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
        let arr_off = crate::vm::host_api::JIT_ARR_MIRROR_RAW_OFFSET as i32;
        let arr_len = crate::vm::host_api::JIT_ARR_MIRROR_LEN_OFFSET as i32;
        let special_max = crate::vm::host_api::JIT_TYPEOF_SPECIAL_MAX_OFFSET as i32;
        let htmldda_off = crate::vm::host_api::JIT_HTMLDDA_IDX_OFFSET as i32;
        let mut need_helper: Option<DynamicLabel> = None;

        dynasm!(self.ops ; mov rax, Rq(ra));
        match lit {
            Some("number") => {
                dynasm!(self.ops
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; sub edx, 0x7FF9
                    ; cmp edx, 4
                    ; ja => on_match
                    ; test edx, edx
                    ; jz => on_match
                    ; jmp => on_miss
                );
            }
            Some("boolean") => {
                dynasm!(self.ops
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; cmp edx, 0x7FFA
                    ; je => on_match
                    ; jmp => on_miss
                );
            }
            Some("undefined") => {
                let helper_call = self.ops.new_dynamic_label();
                need_helper = Some(helper_call);
                dynasm!(self.ops
                    ; mov rcx, QWORD Value::UNDEFINED.bits() as i64
                    ; cmp rax, rcx
                    ; je => on_match
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; cmp edx, 0x7FFD
                    ; jne => on_miss
                    ; cmp DWORD [rdi + special_max], -1
                    ; je => helper_call
                    ; cmp eax, DWORD [rdi + htmldda_off]
                    ; je => on_match
                    ; jmp => on_miss
                );
            }
            Some("string") => {
                let helper_call = self.ops.new_dynamic_label();
                let chk_none = self.ops.new_dynamic_label();
                need_helper = Some(helper_call);
                dynasm!(self.ops
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; cmp edx, 0x7FFD
                    ; jne => on_miss
                    ; mov ecx, eax
                    ; mov r10, [rdi + hot_off]
                    ; lea r10, [r10 + rcx * 8]
                    ; cmp DWORD [r10 + rcx * 8], 0
                    ; jne => on_miss
                    ; mov r11d, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
                    ; cmp r11d, crate::heap::FID_MIRROR_STR as i32
                    ; ja => chk_none
                    ; jb => on_miss
                    ; cmp DWORD [rdi + special_max], -1
                    ; je => helper_call
                    ; jmp => on_match
                    // `shape == 0 && fid > FID_MIRROR_STR`: dict objects (`vals != 0`)
                    // and dense Arrays (`arr_mirror[idx].ptr != 0`) are never strings.
                    ; => chk_none
                    ; cmp QWORD [BYTE r10 + rcx * 8 + HOT_VALS_DISP], 0
                    ; jne => on_miss
                    ; cmp ecx, DWORD [rdi + arr_len]
                    ; jae => helper_call
                    ; mov r10, [rdi + arr_off]
                    ; shl rcx, 4
                    ; cmp QWORD [r10 + rcx], 0
                    ; jne => on_miss
                    ; jmp => helper_call
                );
            }
            None => dynasm!(self.ops ; jmp => on_miss),
            _ => {
                // Object, function, symbol and bigint share the heap probe.
                // Among immediate values only null and a small BigInt can
                // match. Both carry the null tag, so check the full word.
                let is_obj = if lit == Some("object") { on_match } else { on_miss };
                let is_fn = if lit == Some("function") { on_match } else { on_miss };
                let helper_call = self.ops.new_dynamic_label();
                let immediate = self.ops.new_dynamic_label();
                let dict = self.ops.new_dynamic_label();
                let is_str_check = self.ops.new_dynamic_label();
                let chk_arr = self.ops.new_dynamic_label();
                need_helper = Some(helper_call);
                dynasm!(self.ops
                    ; mov rdx, rax
                    ; shr rdx, 48
                    ; cmp edx, 0x7FFD
                    ; jne => immediate
                    ; mov ecx, eax
                    ; mov r10, [rdi + hot_off]
                    ; lea r10, [r10 + rcx * 8]
                    ; mov edx, DWORD [r10 + rcx * 8]
                    ; mov r11d, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
                    ; test edx, edx
                    ; jz => dict
                    ; js => helper_call
                    ; test r11d, r11d
                    ; jns => helper_call
                    ; cmp ecx, DWORD [rdi + special_max]
                    ; ja => is_obj
                    ; jmp => helper_call
                    ; => dict
                    ; cmp r11d, crate::heap::FID_MIRROR_STR as i32
                    ; ja => chk_arr
                    ; je => is_str_check
                    ; cmp ecx, DWORD [rdi + special_max]
                    ; jbe => helper_call
                    ; cmp r11d, crate::heap::FID_MIRROR_FUNC_MAX as i32
                    ; jae => is_obj
                    ; jmp => is_fn
                    ; => chk_arr
                    ; cmp ecx, DWORD [rdi + special_max]
                    ; jbe => helper_call
                    ; cmp ecx, DWORD [rdi + arr_len]
                    ; jae => helper_call
                    ; mov r10, [rdi + arr_off]
                    ; shl rcx, 4
                    ; cmp QWORD [r10 + rcx], 0
                    ; jne => is_obj
                    ; jmp => helper_call
                    ; => is_str_check
                    ; cmp DWORD [rdi + special_max], -1
                    ; je => helper_call
                    ; jmp => on_miss
                    ; => immediate
                    ; cmp edx, 0x7FFB
                    ; jne => on_miss
                    ; mov rcx, QWORD TAG_NULL as i64
                    ; cmp rax, rcx
                    ; je => is_obj
                    ; jmp => helper_call
                );
            }
        }
        if let Some(d) = dst {
            let done = done_opt.expect("dst allocates done");
            dynasm!(self.ops
                ; => res_false
                ; mov Rd(d), 0
                ; jmp => done
                ; => res_true
                ; mov Rd(d), 1
                ; => done
            );
            if let Some(helper_call) = need_helper {
                self.deferred_cold.push(ColdTask::TypeOfIs {
                    lbl: helper_call,
                    code_neg,
                    dst: Some((d, done)),
                    branch: None,
                });
            }
        } else if let Some(helper_call) = need_helper {
            self.deferred_cold.push(ColdTask::TypeOfIs {
                lbl: helper_call,
                code_neg,
                dst: None,
                branch,
            });
        }
    }

    /// Load an immutable D3 `Upvals::Vals[idx]` using `rbx` pre-scaled in the D3 prologue.
    /// Clobbers at most `rax` and `d` (`DirectPtr` clobbers only `d`).
    fn emit_d3_load_upval_val(&mut self, idx: u16, d: u8) {
        let cl = crate::heap::closure_layout().expect("closure_layout verified on x86_64");
        let val_off = cl.vals_off + (idx as i32) * 8;
        match self.d3_upval_mode {
            D3UpvalMode::DirectPtr => {
                dynasm!(self.ops ; mov Rq(d), [rbx + val_off]);
            }
            D3UpvalMode::Offset => {
                let objs_off = crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32;
                dynasm!(self.ops
                    ; mov rax, [rdi + objs_off]
                    ; mov Rq(d), [rax + rbx + val_off]
                );
            }
            D3UpvalMode::None => {
                super::super::emit_misc::emit_load_upval_val(&mut self.ops, 3, idx, d);
            }
        }
    }

    /// Load a non-`Rep::F64` SSA argument (or `undefined` when `None`) boxed into `dst`.
    /// Clobbers ONLY `rax` and `dst` (preserves `rcx`, `rdx`, `r8`, `r9`, `r10`, `r11`).
    fn emit_d3_load_arg_non_f64(&mut self, opt: Option<V>, dst: u8) {
        let Some(u) = opt else {
            dynasm!(self.ops ; mov Rq(dst), QWORD Value::UNDEFINED.bits() as i64);
            return;
        };
        if let Some(bits) = self.imm_boxed_bits(u) {
            dynasm!(self.ops ; mov Rq(dst), QWORD bits as i64);
            return;
        }
        match self.rep(u) {
            Rep::Tagged => match self.a.loc[u as usize] {
                Loc::Gpr(r) if r == dst => {}
                Loc::Gpr(r) => dynasm!(self.ops ; mov Rq(dst), Rq(r)),
                Loc::Slot(s) => {
                    let off = self.slot(s);
                    dynasm!(self.ops ; mov Rq(dst), [rsp + off]);
                }
                Loc::Param(p) => {
                    let off = 8 * p as i32;
                    frame_mov!(self.ops, rbx, off, dst, load);
                }
                Loc::Imm | Loc::Xmm(_) => unreachable!("tagged arg not in GPR/slot/param"),
            },
            rep @ (Rep::I32 | Rep::Bool) => {
                let tag = if rep == Rep::I32 { TAG_INT } else { TAG_BOOL };
                match self.a.loc[u as usize] {
                    Loc::Gpr(r) => dynasm!(self.ops ; mov eax, Rd(r)),
                    Loc::Slot(s) => {
                        let off = self.slot(s);
                        dynasm!(self.ops ; mov eax, DWORD [rsp + off]);
                    }
                    Loc::Param(p) => {
                        let off = 8 * p as i32;
                        dynasm!(self.ops ; mov eax, DWORD [rbx + off]);
                    }
                    Loc::Imm | Loc::Xmm(_) => unreachable!("int/bool arg not in GPR/slot/param"),
                }
                dynasm!(self.ops
                    ; mov Rq(dst), QWORD tag as i64
                    ; or Rq(dst), rax
                );
            }
            Rep::F64 | Rep::Void | Rep::Raw => unreachable!("non-f64 helper received {u}"),
        }
    }

    /// Resolve a `CallLane::Method` callee from `obj_v` into `rax` without touching
    /// `vm.regs`, preserving all allocator registers (including `r8`/`r9`).
    /// Jumps to `miss` if no own/class/megamorphic data property answers.
    #[allow(clippy::too_many_arguments)]
    fn emit_d3_method_resolve(
        &mut self,
        ip: u32,
        packed: u64,
        obj_v: V,
        mega_ok: bool,
        class_proven: bool,
        miss: DynamicLabel,
        stash_off: Option<i32>,
    ) -> D3Resolve {
        let class_guard = self.f.class_read.get(&ip).copied();
        if class_proven {
            if let Some(cl) = class_guard {
                dynasm!(self.ops ; mov rax, QWORD cl.value as i64);
                if let Some(off) = stash_off {
                    dynasm!(self.ops ; mov [rsp + off], rax);
                }
                if Value::from_bits(cl.value).is_heap() && cl.fid < crate::heap::FID_MIRROR_FUNC_MAX {
                    dynasm!(self.ops
                        ; mov ecx, (cl.value as u32) as i32
                        ; mov r10d, cl.fid as i32
                    );
                    return D3Resolve::KnownReady;
                }
                return D3Resolve::Dynamic;
            }
        }
        if self.rep(obj_v) != Rep::Tagged {
            dynasm!(self.ops ; jmp => miss);
            return D3Resolve::Dynamic;
        }
        let cross3m = self
            .f
            .cross
            .get(&ip)
            .and_then(|s| s.cross3m)
            .filter(|_| super::super::tierc_cross3m_enabled());
        let key_id = if mega_ok && !crate::vm::icstats_enabled() {
            self.prop_key_id((packed >> 32) as u32)
        } else {
            0
        };
        if cross3m.is_none() && class_guard.is_none() && key_id == 0 {
            dynasm!(self.ops ; jmp => miss);
            return D3Resolve::Dynamic;
        }
        let have_callee = self.ops.new_dynamic_label();
        let mut known_fid_lbl: Option<DynamicLabel> = None;
        let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
        if let Some(mp) = cross3m {
            let next = if class_guard.is_some() || key_id != 0 {
                self.ops.new_dynamic_label()
            } else {
                miss
            };
            let ro = self.gpr(obj_v, RDX);
            dynasm!(self.ops
                ; mov rax, Rq(ro)
                ; shr rax, 48
                ; cmp eax, 0x7FFD
                ; jne => next
                ; mov ecx, Rd(ro)
                ; mov r11, [rdi + hot_off]
                ; add rcx, rcx
                ; cmp DWORD [r11 + rcx * 8], mp.shape as i32
                ; jne => next
                ; mov r11, [BYTE r11 + rcx * 8 + HOT_VALS_DISP]
            );
            self.emit_load_slot_disp(RAX, R11, 8 * mp.slot as i32);
            dynasm!(self.ops ; jmp => have_callee);
            if next != miss {
                dynasm!(self.ops ; => next);
            }
        }
        if let Some(cl) = class_guard {
            let next = if key_id != 0 {
                self.ops.new_dynamic_label()
            } else {
                miss
            };
            let ro = self.gpr(obj_v, RDX);
            emit_class_guard(&mut self.ops, ro, cl.recv_shape, cl.class, cl.ver, cl.epoch, next);
            dynasm!(self.ops
                ; mov rax, QWORD cl.value as i64
            );
            if Value::from_bits(cl.value).is_heap() && cl.fid < crate::heap::FID_MIRROR_FUNC_MAX {
                let lbl = self.ops.new_dynamic_label();
                known_fid_lbl = Some(lbl);
                if let Some(off) = stash_off {
                    dynasm!(self.ops ; mov [rsp + off], rax);
                }
                dynasm!(self.ops
                    ; mov ecx, (cl.value as u32) as i32
                    ; mov r10d, cl.fid as i32
                    ; jmp => lbl
                );
            } else {
                dynasm!(self.ops ; jmp => have_callee);
            }
            if next != miss {
                dynasm!(self.ops ; => next);
            }
        }
        if key_id != 0 {
            let ro = self.gpr(obj_v, RDX);
            dynasm!(self.ops ; mov rdx, Rq(ro));
            self.probe_mega_prop(key_id, miss, None);
        }
        dynasm!(self.ops ; => have_callee);
        if let Some(off) = stash_off {
            dynasm!(self.ops ; mov [rsp + off], rax);
        }
        match known_fid_lbl {
            Some(lbl) => D3Resolve::KnownLabel(lbl),
            None => D3Resolve::Dynamic,
        }
    }

    /// Cold-path hook after a `<stub:mega_prop>` hit on a `< 8`-way `GetProp`:
    /// while `vm.opt_harvest_budget[caller_fid] > 0`, calls `jit_opt_poly_harvest`
    /// to record the missed `(shape, slot)` pair and schedule a single replan to
    /// `Op::GetPropPoly`. Preserves `rax` (fetched value) and all volatile regs.
    fn emit_opt_poly_harvest_hook(
        &mut self,
        obj: V,
        target_fid: u32,
        target_ip: u32,
        name: u32,
    ) {
        // A receiver the body holds unboxed (a number's method read) has no
        // shape to harvest, and no boxed value in a register to pass: an
        // unboxed double lives in an xmm register, which `gpr` cannot name.
        if self.rep(obj) != Rep::Tagged {
            return;
        }
        let caller_fid = self.f.func_id;
        let skip = self.ops.new_dynamic_label();
        let off = (caller_fid as i32) * 4;
        dynasm!(self.ops
            ; mov r10, [rdi + crate::vm::host_api::JIT_OPT_HARVEST_RAW_OFFSET as i32]
            ; test r10, r10
            ; jz => skip
            ; cmp DWORD [r10 + off], 0
            ; je => skip
        );
        self.save_vol();
        let ro = self.gpr(obj, RDX);
        if ro != RDX {
            dynasm!(self.ops ; mov rdx, Rq(ro));
        }
        let packed_fids = ((u64::from(caller_fid) << 32) | u64::from(target_fid)) as i64;
        let packed_ip_name = ((u64::from(target_ip) << 32) | u64::from(name)) as i64;
        dynasm!(self.ops
            ; push rax
            ; sub rsp, 40
            ; mov rcx, rdi
            ; mov r8, QWORD packed_fids
            ; mov r9, QWORD packed_ip_name
            ; mov rax, QWORD crate::vm::jit_opt_poly_harvest as *const () as i64
            ; call rax
            ; add rsp, 40
            ; pop rax
        );
        self.restore_vol();
        dynasm!(self.ops ; => skip);
    }

    /// Cold-path hook after a `<stub:keyed_get_pure>` hit on a `< 8`-way or
    /// unseeded constant-key `Op::GetIndex`: while `vm.opt_harvest_budget[caller_fid] > 0`,
    /// calls `jit_opt_keyed_get_harvest` to record `(shape, slot)` in `keyed_get_ic`
    /// and schedule a single replan. Preserves `rax` (fetched value) and all volatile regs.
    fn emit_opt_keyed_get_harvest_hook(&mut self, obj: V, key: V, ip: u32) {
        if self.rep(obj) != Rep::Tagged || self.rep(key) != Rep::Tagged {
            return;
        }
        let caller_fid = self.f.func_id;
        let skip = self.ops.new_dynamic_label();
        let off = (caller_fid as i32) * 4;
        dynasm!(self.ops
            ; mov r10, [rdi + crate::vm::host_api::JIT_OPT_HARVEST_RAW_OFFSET as i32]
            ; test r10, r10
            ; jz => skip
            ; cmp DWORD [r10 + off], 0
            ; je => skip
        );
        // Only heap keys (string/symbol) can populate `keyed_get_ic`: skip Int
        // TypedArray hits inline without saving volatile regs or burning budget.
        let rk0 = self.gpr(key, R10);
        dynasm!(self.ops
            ; mov r10, Rq(rk0)
            ; shr r10, 48
            ; cmp r10d, 0x7FFD
            ; jne => skip
        );
        self.save_vol();
        // Load `obj` -> `rdx` BEFORE `key` -> `r8` (and both BEFORE moving `rsp`),
        // so stack-spilled operands read valid slots and an `r8`-allocated `obj`
        // is safely copied before `r8` is overwritten.
        let ro = self.gpr(obj, RDX);
        if ro != RDX {
            dynasm!(self.ops ; mov rdx, Rq(ro));
        }
        let rk = self.gpr(key, 8);
        if rk != 8 {
            dynasm!(self.ops ; mov r8, Rq(rk));
        }
        let packed_fid_ip = ((u64::from(caller_fid) << 32) | u64::from(ip)) as i64;
        dynasm!(self.ops
            ; push rax
            ; sub rsp, 40
            ; mov rcx, rdi
            ; mov r9, QWORD packed_fid_ip
            ; mov rax, QWORD crate::vm::jit_opt_keyed_get_harvest as *const () as i64
            ; call rax
            ; add rsp, 40
            ; pop rax
        );
        self.restore_vol();
        dynasm!(self.ops ; => skip);
    }

    /// Marshal `(this_v, args_v[0..argc])` into D3 registers `(rdx, r8, r9, r10)`
    /// without aliasing, reusing a single `Value::UNDEFINED` register across
    /// omitted arguments to avoid redundant 10-byte `movabs` immediates.
    fn emit_d3_marshal_args(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
    ) {
        let a0 = if argc >= 1 { args_v[0] } else { None };
        let a1 = if argc >= 2 { args_v[1] } else { None };
        let a2 = if argc >= 3 { args_v[2] } else { None };
        let any_f64 = [this_v, a0, a1, a2]
            .into_iter()
            .flatten()
            .any(|u| self.rep(u) == Rep::F64);
        if any_f64 {
            dynasm!(self.ops
                ; mov [rsp + 0], r11
                ; mov [rsp + 8], rcx
            );
            for (off, opt) in [(16i32, this_v), (24, a0), (32, a1), (40, a2)] {
                match opt {
                    Some(u) if self.rep(u) == Rep::F64 => {
                        let xu = self.xmm(u, X1);
                        self.box_f64(xu, RDX);
                    }
                    _ => self.emit_d3_load_arg_non_f64(opt, RDX),
                }
                dynasm!(self.ops ; mov [rsp + off], rdx);
            }
            dynasm!(self.ops
                ; mov r11, [rsp + 0]
                ; mov ecx, DWORD [rsp + 8]
                ; mov rdx, [rsp + 16]
                ; mov r8, [rsp + 24]
                ; mov r9, [rsp + 32]
                ; mov r10, [rsp + 40]
            );
            return;
        }
        let mut undef_reg: Option<u8> = None;
        let mut load_or_undef = |em: &mut Self, opt: Option<V>, dst: u8| {
            if opt.is_none() {
                if let Some(ur) = undef_reg {
                    dynasm!(em.ops ; mov Rq(dst), Rq(ur));
                } else {
                    em.emit_d3_load_arg_non_f64(None, dst);
                    undef_reg = Some(dst);
                }
            } else {
                em.emit_d3_load_arg_non_f64(opt, dst);
            }
        };
        load_or_undef(self, this_v, RDX);
        load_or_undef(self, a2, R10);
        let a0_in_r9 = a0.is_some_and(|u| self.a.loc[u as usize] == Loc::Gpr(9));
        let a1_in_r8 = a1.is_some_and(|u| self.a.loc[u as usize] == Loc::Gpr(8));
        if a0_in_r9 && a1_in_r8 {
            let u0 = a0.expect("checked");
            let u1 = a1.expect("checked");
            if self.rep(u0) == Rep::Tagged && self.rep(u1) == Rep::Tagged {
                dynasm!(self.ops ; xchg r8, r9);
            } else {
                dynasm!(self.ops ; mov [rsp + 0], r8);
                self.emit_d3_load_arg_non_f64(a0, 8);
                match self.rep(u1) {
                    Rep::Tagged => dynasm!(self.ops ; mov r9, [rsp + 0]),
                    rep @ (Rep::I32 | Rep::Bool) => {
                        let tag = if rep == Rep::I32 { TAG_INT } else { TAG_BOOL };
                        dynasm!(self.ops
                            ; mov eax, DWORD [rsp + 0]
                            ; mov r9, QWORD tag as i64
                            ; or r9, rax
                        );
                    }
                    _ => unreachable!(),
                }
            }
        } else if a1_in_r8 {
            load_or_undef(self, a1, 9);
            load_or_undef(self, a0, 8);
        } else {
            load_or_undef(self, a0, 8);
            load_or_undef(self, a1, 9);
        }
    }

    /// Probe `d3_table` for the callee Value bits currently in `rax`, marshal
    /// `(this_v, args_v[0..argc])` into `(rdx, r8, r9, r10)` without register
    /// aliasing, invoke `d3_fast_entry`, and jump to `miss` on miss/deopt.
    /// On fallthrough, `rax` holds the boxed return Value bits.
    fn emit_d3_invoke_callee_rax(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
    ) {
        self.emit_d3_invoke_callee_rax_inner(
            this_v,
            args_v,
            argc,
            check_rare_flags,
            miss,
            None,
            None,
            true,
        );
    }

    fn emit_d3_invoke_resolved(
        &mut self,
        resolve: D3Resolve,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
    ) {
        self.emit_d3_invoke_resolved_ext(resolve, this_v, args_v, argc, check_rare_flags, miss, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_invoke_resolved_ext(
        &mut self,
        resolve: D3Resolve,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        call_deopt_miss: Option<DynamicLabel>,
    ) {
        match resolve {
            D3Resolve::KnownReady => {
                self.emit_d3_invoke_known_fid(
                    this_v,
                    args_v,
                    argc,
                    check_rare_flags,
                    miss,
                    call_deopt_miss,
                    false,
                );
            }
            D3Resolve::KnownLabel(lbl) => {
                self.emit_d3_invoke_callee_rax_inner(
                    this_v,
                    args_v,
                    argc,
                    check_rare_flags,
                    miss,
                    Some(lbl),
                    call_deopt_miss,
                    false,
                );
            }
            D3Resolve::Dynamic => {
                self.emit_d3_invoke_callee_rax_inner(
                    this_v,
                    args_v,
                    argc,
                    check_rare_flags,
                    miss,
                    None,
                    call_deopt_miss,
                    false,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_invoke_callee_rax_inner(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        known_fid_lbl: Option<DynamicLabel>,
        call_deopt_miss: Option<DynamicLabel>,
        check_taint: bool,
    ) {
        use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
        dynasm!(self.ops
            ; mov r10, rax
            ; shr r10, 48
            ; cmp r10d, 0x7FFD
            ; jne => miss
            ; mov ecx, eax
            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r11, [r11 + rcx * 8]
            ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
        );
        if let Some(lbl) = known_fid_lbl {
            dynasm!(self.ops ; => lbl);
        }
        self.emit_d3_invoke_known_fid_opt(
            this_v,
            args_v,
            argc,
            check_rare_flags,
            miss,
            call_deopt_miss,
            check_taint,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_invoke_known_fid(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        call_deopt_miss: Option<DynamicLabel>,
        check_taint: bool,
    ) {
        self.emit_d3_invoke_known_fid_opt(
            this_v,
            args_v,
            argc,
            check_rare_flags,
            miss,
            call_deopt_miss,
            check_taint,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_invoke_known_fid_opt(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        call_deopt_miss: Option<DynamicLabel>,
        check_taint: bool,
        allow_self_direct: bool,
    ) {
        use crate::vm::host_api::{
            JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET, JIT_SLOW_FLAGS_OFFSET,
        };
        if allow_self_direct && super::opt_d3_self_call_direct_enabled() {
            if let Some(self_entry) = self.d3_self_entry {
                let non_self = self.ops.new_dynamic_label();
                let after_call = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; cmp r10d, self.f.func_id as i32
                    ; jne => non_self
                );
                if check_rare_flags {
                    dynasm!(self.ops
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
                        ; jnz => miss
                    );
                }
                let slim_self_01 = !self.d3_reads_this
                    && self.d3_param_v[0].is_none()
                    && self.d3_param_v[2].is_none()
                    && self.d3_param_v[3].is_none()
                    && match self.d3_param_v[1] {
                        None => true,
                        Some(_) => {
                            argc == 0
                                || args_v[0]
                                    .is_some_and(|a0| self.rep(a0) == Rep::Tagged)
                        }
                    };
                if slim_self_01 {
                    if self.d3_param_v[1].is_some() {
                        if argc >= 1 {
                            if let Some(a0) = args_v[0] {
                                let ra0 = self.gpr(a0, 8);
                                if ra0 != 8 {
                                    dynasm!(self.ops ; mov r8, Rq(ra0));
                                }
                            }
                        } else {
                            dynasm!(self.ops ; mov r8, QWORD Value::UNDEFINED.bits() as i64);
                        }
                    }
                } else {
                    self.emit_d3_marshal_args(this_v, args_v, argc);
                }
                if !self.d3_prologue_depth {
                    let depth_miss = self.d3_deopt_transient.unwrap_or(miss);
                    let depth_off = crate::vm::host_api::JIT_CALL_DEPTH_OFFSET as i32;
                    let cap = crate::vm::native_call_cap().saturating_sub(1) as i32;
                    dynasm!(self.ops
                        ; mov eax, DWORD [rdi + depth_off]
                        ; cmp eax, cap
                        ; jae => depth_miss
                        ; inc eax
                        ; mov DWORD [rdi + depth_off], eax
                        ; call => self_entry
                        ; dec DWORD [rdi + depth_off]
                    );
                } else {
                    dynasm!(self.ops ; call => self_entry);
                }
                dynasm!(self.ops
                    ; jmp => after_call
                    ; => non_self
                    ; cmp r10d, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
                    ; jae => miss
                    ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
                    ; mov r11, [r11 + r10 * 8]
                    ; test r11, r11
                    ; jz => miss
                );
                self.emit_d3_invoke_entry_r11_after(
                    this_v,
                    args_v,
                    argc,
                    check_rare_flags,
                    miss,
                    call_deopt_miss,
                    check_taint,
                    Some(after_call),
                );
                return;
            }
        }
        dynasm!(self.ops
            ; cmp r10d, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
            ; jae => miss
            ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
            ; mov r11, [r11 + r10 * 8]
            ; test r11, r11
            ; jz => miss
        );
        self.emit_d3_invoke_entry_r11(
            this_v,
            args_v,
            argc,
            check_rare_flags,
            miss,
            call_deopt_miss,
            check_taint,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_invoke_entry_r11(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        call_deopt_miss: Option<DynamicLabel>,
        check_taint: bool,
    ) {
        self.emit_d3_invoke_entry_r11_after(
            this_v,
            args_v,
            argc,
            check_rare_flags,
            miss,
            call_deopt_miss,
            check_taint,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_invoke_entry_r11_after(
        &mut self,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        call_deopt_miss: Option<DynamicLabel>,
        check_taint: bool,
        after_call: Option<DynamicLabel>,
    ) {
        use crate::vm::host_api::{JIT_D3_TAIL_BUDGET_OFFSET, JIT_SLOW_FLAGS_OFFSET};
        if self.d3_deopt.is_some() {
            if self.d3_is_mut && self.d3_cur_commit_tail && super::opt_d3_mut_tail_enabled() {
                // Commit-tail D3 caller at a commit-tail call site (zero deopts
                // reachable after this call): strip bit 0 to chain directly into
                // pure or commit-tail mutating D3 callees.
                dynasm!(self.ops ; and r11, -2);
            } else {
                // Pure/D3 callers (or non-commit-tail call sites) may replay on
                // a later deopt, so reject commit-tail mutating D3 entries (bit 0).
                dynasm!(self.ops
                    ; test r11b, 1
                    ; jnz => miss
                );
            }
        } else {
            // Windowed Tier O callers never replay a completed call; strip
            // bit 0 to invoke both pure and commit-tail mutating D3 callees.
            dynasm!(self.ops
                ; and r11, -2
            );
            if check_taint && super::opt_d3_self_tail_enabled() {
                // Skip arg marshaling and the futile `call r11` -> `d3_ret_tainted`
                // roundtrip when a dynamic Plain closure is already tainted.
                dynasm!(self.ops
                    ; mov eax, ecx
                    ; and eax, 255
                    ; cmp DWORD [rdi + crate::vm::host_api::JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
                    ; je => miss
                );
            }
        }
        if check_rare_flags {
            dynasm!(self.ops
                ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
                ; jnz => miss
            );
        }
        self.emit_d3_marshal_args(this_v, args_v, argc);
        if self.d3_deopt.is_none() {
            dynasm!(self.ops ; mov WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], 2048);
        }
        let deopt_tgt = if self.d3_deopt == Some(miss) {
            self.d3_child_deopt.unwrap_or(miss)
        } else {
            call_deopt_miss.unwrap_or(miss)
        };
        if self.d3_deopt.is_some() && !self.d3_prologue_depth {
            let depth_miss = self.d3_deopt_transient.unwrap_or(miss);
            let depth_off = crate::vm::host_api::JIT_CALL_DEPTH_OFFSET as i32;
            let cap = crate::vm::native_call_cap().saturating_sub(1) as i32;
            dynasm!(self.ops
                ; mov eax, DWORD [rdi + depth_off]
                ; cmp eax, cap
                ; jae => depth_miss
                ; inc eax
                ; mov DWORD [rdi + depth_off], eax
                ; call r11
                ; dec DWORD [rdi + depth_off]
            );
        } else {
            dynasm!(self.ops ; call r11);
        }
        if let Some(ac) = after_call {
            dynasm!(self.ops ; => ac);
        }
        dynasm!(self.ops
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => deopt_tgt
        );
    }

    /// Invoke a 0-arg class/ES5 getter whose closure Value bits are in `r11`
    /// and whose receiver (`this`) Value bits are in `rdx`, directly via
    /// `d3_table` from a pure D3 caller. Jumps to `miss` on non-D3 / mutating
    /// getter or D3 deopt; on fallthrough `rax` holds the getter's return bits.
    fn emit_d3_invoke_getter_r11(&mut self, miss: DynamicLabel) {
        use crate::vm::host_api::{
            JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET, JIT_D3_TAIL_BUDGET_OFFSET,
            JIT_HOT_MIRROR_RAW_OFFSET, JIT_SLOW_FLAGS_OFFSET,
        };
        let deopt_tgt = if self.d3_deopt == Some(miss) {
            self.d3_child_deopt.unwrap_or(miss)
        } else {
            miss
        };
        dynasm!(self.ops
            ; mov r10, r11
            ; shr r10, 48
            ; cmp r10d, 0x7FFD
            ; jne => miss
            ; mov ecx, r11d
            ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r10, [r10 + rcx * 8]
            ; mov eax, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
            ; cmp eax, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
            ; jae => miss
            ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
            ; mov r11, [r11 + rax * 8]
            ; test r11, r11
            ; jz => miss
            ; test r11b, 1
            ; jnz => miss
        );
        if self.d3_deopt.is_none() {
            dynasm!(self.ops
                ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
                ; jnz => miss
                ; mov WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], 2048
            );
        }
        if self.d3_deopt.is_some() && !self.d3_prologue_depth {
            let depth_miss = self.d3_deopt_transient.unwrap_or(miss);
            let depth_off = crate::vm::host_api::JIT_CALL_DEPTH_OFFSET as i32;
            let cap = crate::vm::native_call_cap().saturating_sub(1) as i32;
            dynasm!(self.ops
                ; mov eax, DWORD [rdi + depth_off]
                ; cmp eax, cap
                ; jae => depth_miss
                ; inc eax
                ; mov DWORD [rdi + depth_off], eax
                ; mov r8, QWORD Value::UNDEFINED.bits() as i64
                ; mov r9, r8
                ; mov r10, r8
                ; call r11
                ; dec DWORD [rdi + depth_off]
            );
        } else {
            dynasm!(self.ops
                ; mov r8, QWORD Value::UNDEFINED.bits() as i64
                ; mov r9, r8
                ; mov r10, r8
                ; call r11
            );
        }
        dynasm!(self.ops
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => deopt_tgt
        );
    }

    /// Invoke a 0-arg class/ES5 getter whose closure Value bits are in `r11`
    /// and whose receiver (`this`) Value bits are in `rdx`, directly via
    /// `d3_table` from a windowed Tier O caller (skips `write_state_full` and
    /// `<stub:cross3_dyn>`). Checks rare VM flags and accepts both pure and
    /// commit-tail mutating D3 getters (`and r11, -2`). Jumps to `miss` on
    /// non-D3 getter or D3 deopt.
    fn emit_d3_invoke_windowed_getter_r11(&mut self, miss: DynamicLabel) {
        use crate::vm::host_api::{
            JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET, JIT_D3_TAIL_BUDGET_OFFSET,
            JIT_HOT_MIRROR_RAW_OFFSET, JIT_SLOW_FLAGS_OFFSET,
        };
        dynasm!(self.ops
            ; mov r10, r11
            ; shr r10, 48
            ; cmp r10d, 0x7FFD
            ; jne => miss
            ; mov ecx, r11d
            ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r10, [r10 + rcx * 8]
            ; mov eax, DWORD [BYTE r10 + rcx * 8 + HOT_FID_DISP]
            ; cmp eax, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
            ; jae => miss
            ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
            ; mov r11, [r11 + rax * 8]
            ; test r11, r11
            ; jz => miss
            ; and r11, -2
            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
            ; jnz => miss
            ; mov r8, QWORD Value::UNDEFINED.bits() as i64
            ; mov r9, r8
            ; mov r10, r8
            ; mov WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], 2048
            ; call r11
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => miss
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_d3_direct_call_ext(
        &mut self,
        callee_v: V,
        this_v: Option<V>,
        args_v: [Option<V>; 3],
        argc: u16,
        check_rare_flags: bool,
        miss: DynamicLabel,
        call_deopt_miss: Option<DynamicLabel>,
        d3_cached: Option<(V, V)>,
    ) {
        if let Some((tgt_v, gen_v)) = d3_cached {
            let rtgt = self.gpr(tgt_v, R11);
            if rtgt != R11 {
                dynasm!(self.ops ; mov r11, Rq(rtgt));
            }
            dynasm!(self.ops
                ; test r11, r11
                ; jz => miss
            );
            let rgen = self.gpr(gen_v, R10);
            dynasm!(self.ops
                ; cmp DWORD [rdi + crate::vm::host_api::JIT_D3_EVICT_GEN_OFFSET as i32], Rd(rgen)
                ; jne => miss
            );
            let rcal = self.gpr(callee_v, RAX);
            dynasm!(self.ops ; mov ecx, Rd(rcal));
            self.emit_d3_invoke_entry_r11(
                this_v,
                args_v,
                argc,
                check_rare_flags,
                miss,
                call_deopt_miss,
                true,
            );
            return;
        }
        if let Op::ConstTagged(bits) = self.f.insts[callee_v as usize].op {
            if let Some(&fid) = self.f.const_global_fids.get(&bits) {
                dynasm!(self.ops
                    ; mov ecx, (bits as u32) as i32
                    ; mov r10d, fid as i32
                );
                self.emit_d3_invoke_known_fid(
                    this_v,
                    args_v,
                    argc,
                    check_rare_flags,
                    miss,
                    call_deopt_miss,
                    false,
                );
                return;
            }
        }
        if self.rep(callee_v) != Rep::Tagged {
            dynasm!(self.ops ; jmp => miss);
            return;
        }
        let rcal = self.gpr(callee_v, RAX);
        if let Some((_, _, _, slot)) = self.window_predicate.filter(|p| p.1 == callee_v) {
            dynasm!(self.ops
                ; mov ecx, Rd(rcal)
                ; mov r10d, DWORD [rsp + slot + 8]
            );
            self.emit_d3_invoke_known_fid(
                this_v, args_v, argc, check_rare_flags, miss, call_deopt_miss, true,
            );
            return;
        }
        if self.d3_deopt == Some(miss) && rcal != RAX && super::opt_d3_self_call_direct_enabled() {
            use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
            dynasm!(self.ops
                ; mov r10, Rq(rcal)
                ; shr r10, 48
                ; cmp r10d, 0x7FFD
                ; jne => miss
                ; mov ecx, Rd(rcal)
                ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                ; lea r11, [r11 + rcx * 8]
                ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
            );
            self.emit_d3_invoke_known_fid_opt(
                this_v,
                args_v,
                argc,
                check_rare_flags,
                miss,
                call_deopt_miss,
                true,
                true,
            );
            return;
        }
        if rcal != RAX {
            dynasm!(self.ops ; mov rax, Rq(rcal));
        }
        self.emit_d3_invoke_callee_rax_inner(
            this_v,
            args_v,
            argc,
            check_rare_flags,
            miss,
            None,
            call_deopt_miss,
            true,
        );
    }

    /// Emit a zero-frame pure-D3 tail call (`jmp => d3_tail_epilogue` -> frame
    /// teardown + `jmp r11`) for a `CallOut` (`Plain` non-captured or `Method`
    /// with `intr: None`, `argc <= 3`) whose result is immediately returned.
    /// Decrements `d3_tail_budget` before tearing down the frame so infinite
    /// tail recursion falls back via `d3_deopt_transient` to windowed `RangeError`.
    /// Emit `Op::InBitmaskI(x, base, mask)` setup: jumps to `lf` on out-of-range
    /// or non-matching tag/double; falls through with `CF` holding bit `(x - base)`
    /// of `mask` (Step 39A). Uses `rax`, `rcx`, `rdx` (only if `x` is spilled),
    /// `r10`, and `xmm0`/`xmm1` (scratch, never allocated by `alloc.rs`).
    fn emit_in_bitmask_cf(&mut self, x: V, base: i32, mask: u64, lf: DynamicLabel) {
        debug_assert!(mask != 0, "InBitmaskI mask must be non-zero");
        let span = (63 - mask.leading_zeros()) as i32;
        let rx = self.gpr(x, RDX);
        if self.rep(x) == Rep::I32 {
            dynasm!(self.ops ; mov eax, Rd(rx));
            if base != 0 {
                dynasm!(self.ops ; sub eax, base);
            }
            dynasm!(self.ops ; cmp eax, span ; ja => lf);
        } else {
            debug_assert_eq!(self.rep(x), Rep::Tagged);
            if base >= 0 && i64::from(base) + i64::from(span) <= i64::from(i32::MAX) {
                // Single 64-bit unsigned subtraction verifies both `TAG_INT` and `0..=span`.
                let base_bits = Value::int(base).bits() as i64;
                let test_bit = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov r10, QWORD base_bits
                    ; mov rax, Rq(rx)
                    ; sub rax, r10
                    ; cmp rax, span
                    ; jbe => test_bit
                    ; mov rcx, Rq(rx)
                    ; shr rcx, 48
                    ; sub ecx, 0x7FF8
                    ; cmp ecx, 5
                    ; jbe => lf
                    ; movq xmm0, Rq(rx)
                    ; cvttsd2si eax, xmm0
                    ; cvtsi2sd xmm1, eax
                    ; ucomisd xmm0, xmm1
                    ; jp => lf
                    ; jne => lf
                );
                if base != 0 {
                    dynasm!(self.ops ; sub eax, base);
                }
                dynasm!(self.ops
                    ; cmp eax, span
                    ; ja => lf
                    ; => test_bit
                );
            } else {
                let int_chk = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; mov rcx, Rq(rx)
                    ; shr rcx, 48
                    ; cmp ecx, 0x7FF9
                    ; je => int_chk
                    ; sub ecx, 0x7FF8
                    ; cmp ecx, 5
                    ; jbe => lf
                    ; movq xmm0, Rq(rx)
                    ; cvttsd2si eax, xmm0
                    ; cvtsi2sd xmm1, eax
                    ; ucomisd xmm0, xmm1
                    ; jp => lf
                    ; jne => lf
                    ; jmp > range_chk
                    ; => int_chk
                    ; mov eax, Rd(rx)
                    ; range_chk:
                    ; sub eax, base
                    ; cmp eax, span
                    ; ja => lf
                );
            }
        }
        if mask <= u32::MAX as u64 {
            dynasm!(self.ops ; mov r10d, mask as u32 as i32 ; bt r10d, eax);
        } else {
            dynasm!(self.ops ; mov r10, QWORD mask as i64 ; bt r10, rax);
        }
    }

    /// Overlap the second closure's identity lookup with the first call in a
    /// short-circuit expression. r12 holds (fid << 32) | closure_index. A
    /// primitive gets a guaranteed out-of-range fid, checked only if called.
    /// Never carry a raw heap pointer or D3 entry over the first call.
    fn prepare_d3_predicate(&mut self, idx: u16) {
        use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
        self.emit_d3_load_upval_val(idx, 12);
        dynasm!(self.ops
            ; mov r10, r12
            ; shr r10, 48
            ; cmp r10d, 0x7FFD
            ; jne BYTE > primitive
            ; mov ecx, r12d
            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r11, [r11 + rcx * 8]
            ; mov r12d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
            ; shl r12, 32
            ; or r12, rcx
            ; jmp BYTE > ready
            ; primitive:
            ; or r12, BYTE -1
            ; ready:
        );
    }

    fn emit_d3_tail_call(&mut self, v: V, void_only: bool, prepared: bool) {
        use crate::vm::host_api::{
            JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET, JIT_D3_TAIL_BUDGET_OFFSET,
            JIT_HOT_MIRROR_RAW_OFFSET,
        };
        let d3_deopt_raw = self.d3_deopt.expect("emit_d3_tail_call only in D3");
        let d3_transient = self.d3_deopt_transient.unwrap_or(d3_deopt_raw);
        let d3_deopt = if self.d3_is_mut && self.d3_in_switch_arm {
            d3_transient
        } else {
            d3_deopt_raw
        };
        let tail_epilogue = self.d3_tail_epilogue.expect("emit_d3_tail_call requires tail epilogue");
        let Op::CallOut {
            ip,
            packed,
            argc,
            lane,
            ..
        } = self.f.insts[v as usize].op
        else {
            unreachable!("d3_tail_v verified CallOut");
        };
        let mut entry_loaded_r11 = false;
        let (this_v, args_v): (Option<V>, [Option<V>; 3]) = match lane {
            CallLane::Plain {
                callee_v,
                this_v,
                args_v,
                d3_cached,
                ..
            } => {
                if prepared {
                    // The table entry, its purity bit and the recursion budget
                    // are still validated at the actual tail call below.
                    dynasm!(self.ops
                        ; mov ecx, r12d
                        ; mov r10, r12
                        ; shr r10, 32
                    );
                } else if let Some((tgt_v, gen_v)) = d3_cached {
                    let rtgt = self.gpr(tgt_v, R11);
                    if rtgt != R11 {
                        dynasm!(self.ops ; mov r11, Rq(rtgt));
                    }
                    dynasm!(self.ops
                        ; test r11, r11
                        ; jz => d3_deopt
                    );
                    let rgen = self.gpr(gen_v, R10);
                    dynasm!(self.ops
                        ; cmp DWORD [rdi + crate::vm::host_api::JIT_D3_EVICT_GEN_OFFSET as i32], Rd(rgen)
                        ; jne => d3_deopt
                    );
                    let rcal = self.gpr(callee_v, RAX);
                    dynasm!(self.ops ; mov ecx, Rd(rcal));
                    entry_loaded_r11 = true;
                } else {
                    let mut resolved_fid = false;
                    if let Op::ConstTagged(bits) = self.f.insts[callee_v as usize].op {
                        if let Some(&fid) = self.f.const_global_fids.get(&bits) {
                            dynasm!(self.ops
                                ; mov ecx, (bits as u32) as i32
                                ; mov r10d, fid as i32
                            );
                            resolved_fid = true;
                        }
                    }
                    if !resolved_fid {
                        if self.rep(callee_v) != Rep::Tagged {
                            dynasm!(self.ops ; jmp => d3_deopt);
                            return;
                        }
                        let rcal = self.gpr(callee_v, RAX);
                        dynasm!(self.ops
                            ; mov r10, Rq(rcal)
                            ; shr r10, 48
                            ; cmp r10d, 0x7FFD
                            ; jne => d3_deopt
                            ; mov ecx, Rd(rcal)
                            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; lea r11, [r11 + rcx * 8]
                            ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
                        );
                    }
                }
                (this_v, args_v)
            }
            CallLane::Method {
                obj_v,
                args_v,
                mega_ok,
                class_proven,
                ..
            } if void_only => {
                // Strictly verify `class_read` proves `cl.fid` (in `d3_void_callees`)
                // so an overridden/own method returning non-`undefined` bails cleanly.
                let cl = self.f.class_read[&ip];
                if !class_proven {
                    if self.rep(obj_v) != Rep::Tagged {
                        dynasm!(self.ops ; jmp => d3_deopt);
                        return;
                    }
                    let ro = self.gpr(obj_v, RDX);
                    emit_class_guard(
                        &mut self.ops, ro, cl.recv_shape, cl.class, cl.ver, cl.epoch, d3_deopt,
                    );
                }
                dynasm!(self.ops
                    ; mov ecx, (cl.value as u32) as i32
                    ; mov r10d, cl.fid as i32
                );
                let _ = mega_ok;
                (Some(obj_v), [args_v[0], args_v[1], args_v[2]])
            }
            CallLane::Method {
                obj_v,
                args_v,
                mega_ok,
                class_proven,
                ..
            } => {
                let resolve = self.emit_d3_method_resolve(
                    ip,
                    packed,
                    obj_v,
                    mega_ok,
                    class_proven,
                    d3_deopt,
                    None,
                );
                match resolve {
                    D3Resolve::KnownReady => {}
                    D3Resolve::KnownLabel(lbl) => {
                        dynasm!(self.ops
                            ; mov r10, rax
                            ; shr r10, 48
                            ; cmp r10d, 0x7FFD
                            ; jne => d3_deopt
                            ; mov ecx, eax
                            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; lea r11, [r11 + rcx * 8]
                            ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
                            ; => lbl
                        );
                    }
                    D3Resolve::Dynamic => {
                        dynasm!(self.ops
                            ; mov r10, rax
                            ; shr r10, 48
                            ; cmp r10d, 0x7FFD
                            ; jne => d3_deopt
                            ; mov ecx, eax
                            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                            ; lea r11, [r11 + rcx * 8]
                            ; mov r10d, DWORD [BYTE r11 + rcx * 8 + HOT_FID_DISP]
                        );
                    }
                }
                (Some(obj_v), [args_v[0], args_v[1], args_v[2]])
            }
            _ => unreachable!("d3_tail_v verified Plain or Method"),
        };
        if !entry_loaded_r11 {
            if let Some(self_loop) = self.d3_self_tail_loop {
                let non_self = self.ops.new_dynamic_label();
                dynasm!(self.ops
                    ; cmp r10d, self.f.func_id as i32
                    ; jne => non_self
                    ; sub WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], 1
                    ; jbe => d3_transient
                );
                let is_preserved_loc = |loc: Loc| match loc {
                    Loc::Slot(_) => true,
                    Loc::Gpr(r) => matches!(r, 5 | 6 | 12 | 13 | 14 | 15),
                    _ => false,
                };
                let trim_on = super::opt_d3_self_tail_trim_enabled();
                let this_unchanged = !self.d3_reads_this
                    || (self.f.is_strict
                        && !self.f.lexical_this
                        && self.d3_param_v[0].is_some_and(|pv| {
                            this_v == Some(pv) && is_preserved_loc(self.a.loc[pv as usize])
                        }));
                let args_unchanged = (0..3).all(|k| match self.d3_param_v[k + 1] {
                    None => true,
                    Some(pv) => {
                        (argc as usize) > k
                            && args_v[k] == Some(pv)
                            && is_preserved_loc(self.a.loc[pv as usize])
                    }
                });
                let inline_uv_ok = (!self.d3_needs_upvals && !self.d3_use_taint)
                    || (self.d3_val_uv_direct
                        && (self.d3_upval_mode == D3UpvalMode::Offset || !self.d3_use_taint));
                if trim_on
                    && !self.d3_has_ta
                    && this_unchanged
                    && args_unchanged
                    && inline_uv_ok
                    && self.d3_self_b0.is_some()
                {
                    let b0_lbl = self.d3_self_b0.expect("checked");
                    if let Some(st_taint) = self.d3_self_tainted {
                        self.d3_self_tainted_used = true;
                        dynasm!(self.ops
                            ; mov eax, ecx
                            ; and eax, 255
                            ; cmp DWORD [rdi + crate::vm::host_api::JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
                            ; je => st_taint
                        );
                    }
                    if self.d3_needs_upvals {
                        dynasm!(self.ops
                            ; mov ebx, ecx
                            ; shl rbx, 6
                        );
                        if self.d3_upval_mode == D3UpvalMode::DirectPtr {
                            dynasm!(self.ops
                                ; add rbx, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
                            );
                        }
                    }
                    dynasm!(self.ops
                        ; jmp => b0_lbl
                        ; => non_self
                    );
                } else {
                    self.emit_d3_marshal_args(this_v, args_v, argc);
                    self.d3_self_tail_used = true;
                    dynasm!(self.ops
                        ; jmp => self_loop
                        ; => non_self
                    );
                }
            }
            dynasm!(self.ops
                ; cmp r10d, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
                ; jae => d3_deopt
                ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
                ; mov r11, [r11 + r10 * 8]
                ; test r11, r11
                ; jz => d3_deopt
            );
        }
        if self.d3_is_mut {
            dynasm!(self.ops
                ; and r11, -2
                ; sub WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], 1
                ; jbe => d3_transient
            );
        } else {
            dynasm!(self.ops
                ; test r11b, 1
                ; jnz => d3_deopt
                ; sub WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], 1
                ; jbe => d3_transient
            );
        }
        self.emit_d3_marshal_args(this_v, args_v, argc);
        self.d3_tail_used = true;
        dynasm!(self.ops ; jmp => tail_epilogue);
    }

    /// `Op::AddRun`: to `lt` with the run's values appended to `obj`, to
    /// `lf` with nothing changed.
    ///
    /// The checks are those each store's own stub makes before it appends
    /// (`emit_mega_set_prop_stub`'s add way, `emit_keyed_memo_set_stub`'s),
    /// made once: an instance of a class, with a shape, no [[Prototype]] of
    /// its own and none of the realm's special objects; the proof the VM
    /// holds for the site, the shape and the class (`Vm::add_run_memo`),
    /// with the class and the chain as they were when it was made, asked
    /// for when there is none (`jit_add_run_prove`); the map
    /// in the representation an inline append needs, extensible, with the
    /// length the proof expects and room in its slab for every value; and
    /// young, so that no store needs a barrier. After the first value is
    /// stored nothing can fail. Uses `rax`, `rcx`, `rdx`, `r10`, `r11`.
    fn emit_add_run(&mut self, obj: V, vals: &[V], site: u64, lt: DynamicLabel, lf: DynamicLabel) {
        debug_assert!(self.d3_deopt.is_none(), "AddRun is not a D3 op");
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = (obj, vals, site, lt);
            dynasm!(self.ops ; jmp => lf);
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            use crate::vm::host_api::{
                JIT_ADD_RUN_MEMO_RAW_OFFSET, JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET,
                JIT_GEN_RAW_OFFSET, JIT_GLOBAL_THIS_IDX_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                JIT_OBJ_PROTO_IDX_OFFSET, JIT_OBJS_RAW_OFFSET, JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
                JIT_SLOW_FLAGS_OFFSET, JIT_VERSIONS_RAW_OFFSET,
            };
            if !self.f.gen_lane || vals.is_empty() {
                dynasm!(self.ops ; jmp => lf);
                return;
            }
            let rl = crate::heap::ready_layout();
            let n = vals.len() as i32;
            let salt = crate::vm::add_run_salt(site) as i32;
            let slow_mask = (crate::heap::JIT_SLOW_DEFERRED_NS | crate::heap::JIT_SLOW_REALM_GLOBALS) as i8;
            let prove = self.ops.new_dynamic_label();
            let checked = self.ops.new_dynamic_label();
            let way1 = self.ops.new_dynamic_label();
            let found = self.ops.new_dynamic_label();
            let proto_ok = self.ops.new_dynamic_label();
            let chain_ok = self.ops.new_dynamic_label();
            let ro = self.gpr(obj, RDX);
            dynasm!(self.ops
                ; mov rax, QWORD site as i64
                ; cmp DWORD [rax], 0
                ; jne => lf
                ; mov rax, Rq(ro)
                ; shr rax, 48
                ; cmp eax, 0x7FFD
                ; jne => lf
                ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], slow_mask
                ; jnz => lf
                ; mov edx, Rd(ro)
                ; cmp edx, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
                ; je => lf
                ; cmp edx, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
                ; je => lf
                ; cmp rdx, [rdi + JIT_PROTO_LEN_OFFSET as i32]
                ; jae => proto_ok
                ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
                ; cmp QWORD [r11 + rdx * 8], 0
                ; jne => lf
                ; => proto_ok
                // The mirror word: the shape, and above it the fid word,
                // which names the class of a class's instance.
                ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                ; lea r10, [r10 + rdx * 8]
                ; mov rcx, [r10 + rdx * 8]
                ; test ecx, ecx
                ; jz => lf
                ; mov rax, rcx
                ; shr rax, 32
                ; test eax, eax
                ; jns => lf
                ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
                ; je => lf
                // The proof's set (`helpers_misc::add_run_set`).
                ; imul eax, eax, 0x85EB_CA77u32 as i32
                ; imul r11d, ecx, 0x9E37_79B1u32 as i32
                ; xor eax, r11d
                ; xor eax, salt
                ; imul eax, eax, 0x27D4_EB2Fu32 as i32
                ; shr eax, 21
                ; shl rax, 7
                ; mov r11, [rdi + JIT_ADD_RUN_MEMO_RAW_OFFSET as i32]
                ; test r11, r11
                ; jz => prove
                ; add r11, rax
                ; mov rax, QWORD site as i64
                ; cmp [r11], rax
                ; jne => way1
                ; cmp [r11 + 8], rcx
                ; je => found
                ; => way1
                ; add r11, 64
                ; cmp [r11], rax
                ; jne => prove
                ; cmp [r11 + 8], rcx
                ; jne => prove
                ; => found
                // The class and the chain as they were when it was made.
                ; mov eax, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
                ; cmp DWORD [r11 + 24], eax
                ; jne => prove
                ; shr rcx, 32
                ; and ecx, 0x7FFF_FFFF
                ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                ; mov eax, DWORD [r10 + rcx * 4]
                ; cmp DWORD [r11 + 20], eax
                ; jne => prove
                ; test BYTE [r11 + 44], 1
                ; jz => chain_ok
                ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
                ; cmp DWORD [r11 + 28], eax
                ; jne => prove
                ; => chain_ok
                // The note that the run is not one for this class and shape.
                ; cmp QWORD [r11 + 32], 0
                ; je => lf
                // From here `r11` is the proof and nothing else is carried.
                ; => checked
            );
            let ro = self.gpr(obj, RDX);
            dynasm!(self.ops
                ; mov edx, Rd(ro)
                ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                ; cmp DWORD [r10 + rdx * 4], 0x7FFF_FFFF - n
                ; ja => lf
                ; mov rax, rdx
            );
            if rl.obj_stride > 0 && (rl.obj_stride as u32).is_power_of_two() {
                let sh = rl.obj_stride.trailing_zeros() as i8;
                dynasm!(self.ops ; shl rax, sh);
            } else {
                dynasm!(self.ops ; imul rax, rax, rl.obj_stride);
            }
            dynasm!(self.ops
                ; add rax, [rdi + JIT_OBJS_RAW_OFFSET as i32]
                ; mov r10, [rax + rl.obj_box_off]
                ; test BYTE [r10 + rl.extra_flags], crate::heap::OBJ_FLAG_INLINE_ADD as i8
                ; jz => lf
                ; mov eax, DWORD [r11 + 8]
                ; cmp DWORD [r10 + rl.shape], eax
                ; jne => lf
                ; cmp BYTE [r10 + rl.extensible], 0
                ; je => lf
                ; cmp BYTE [r10 + rl.is_ctor], 0
                ; jne => lf
                ; cmp BYTE [r10 + rl.class_proto], 0
                ; jne => lf
                ; mov rax, [r10 + rl.vals_owner_len]
                ; mov ecx, eax
                ; and ecx, crate::heap::VAL_SLAB_OWNER_LEN_MASK as i32
                ; cmp ecx, DWORD [r11 + 40]
                ; jne => lf
                ; and rax, !(crate::heap::VAL_SLAB_OWNER_LEN_MASK as i32)
                ; lea edx, [rcx + n]
                ; cmp rdx, [rax + rl.val_slab_cap_off]
                ; ja => lf
            );
            // A young object's stores need no barrier; a constant that is
            // no heap value needs none anywhere.
            let may_heap = vals.iter().any(|&u| match self.imm_boxed_bits(u) {
                Some(bits) => Value::from_bits(bits).is_heap(),
                None => true,
            });
            if may_heap {
                let ro = self.gpr(obj, RDX);
                dynasm!(self.ops
                    ; mov edx, Rd(ro)
                    ; mov rax, [rdi + JIT_GEN_RAW_OFFSET as i32]
                    ; test BYTE [rax + rdx], crate::heap::JIT_GEN_STATE_MASK as i8
                    ; jnz => lf
                );
            }
            dynasm!(self.ops
                ; mov rax, [r10 + rl.vals_base]
                ; lea rax, [rax + rcx * 8]
            );
            for (k, &u) in vals.iter().enumerate() {
                let rv = self.gpr(u, RDX);
                self.emit_store_slot_disp(RAX, (k as i32) * 8, rv);
            }
            let ro = self.gpr(obj, RDX);
            dynasm!(self.ops
                ; add QWORD [r10 + rl.vals_owner_len], n
                ; mov rax, [r11 + 32]
                ; mov [r10 + rl.keys_all], rax
                ; add ecx, n
                ; mov [r10 + rl.keys_len], rcx
                ; mov DWORD [r10 + rl.attrs_len], ecx
                ; mov eax, DWORD [r11 + 16]
                ; mov DWORD [r10 + rl.shape], eax
                ; mov ecx, Rd(ro)
                ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                ; mov rdx, rcx
                ; shl rdx, 4
                ; mov DWORD [r10 + rdx], eax
                ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
                ; add DWORD [r10 + rcx * 4], n
                ; jmp => lt
            );
            self.deferred_cold.push(ColdTask::AddRunProve {
                prove,
                checked,
                lf,
                obj,
                site,
            });
        }
    }

    fn emit_is_class_poly(
        &mut self,
        obj: V,
        ways: &[(u32, u32, u32)],
        epoch: u32,
        lt: DynamicLabel,
        lf: DynamicLabel,
    ) {
        debug_assert_eq!(crate::vm::host_api::JIT_HOT_FID_OFF, 4);
        let ro = self.gpr(obj, RDX);
        // One way can fall through to the inlined body on success.
        if let &[(shape, class, ver)] = ways {
            emit_class_guard(&mut self.ops, ro, shape, class, ver, epoch, lf);
            return;
        }
        let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
        let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
        let epoch_off = crate::vm::host_api::JIT_CLASS_PROTO_EPOCH_OFFSET as i32;
        dynasm!(self.ops
            ; mov rax, Rq(ro)
            ; shr rax, 48
            ; cmp eax, 0x7FFD
            ; jne => lf
            ; cmp DWORD [rdi + epoch_off], epoch as i32
            ; jne => lf
            ; mov ecx, Rd(ro)
            ; mov r11, [rdi + hot_off]
            ; add rcx, rcx
            ; mov rax, [r11 + rcx*8]
            ; mov r11, [rdi + versions]
        );
        for &(recv_shape, class, ver) in ways {
            let class_word = crate::heap::class_mirror_fid(class);
            let packed = (recv_shape as u64) | ((class_word as u64) << 32);
            let class_ver = 4 * class as i32;
            let next = self.ops.new_dynamic_label();
            dynasm!(self.ops
                ; mov rcx, QWORD packed as i64
                ; cmp rax, rcx
                ; jne => next
                ; cmp DWORD [r11 + class_ver], ver as i32
                ; je => lt
                ; jmp => lf
                ; => next
            );
        }
        dynasm!(self.ops ; jmp => lf);
    }

    fn emit_all_blocks(
        &mut self,
        block_labels: &[DynamicLabel],
        uses: &[u32],
        predicate: Option<(V, u16)>,
    ) {
        let f = self.f;
        let stress = self.stress;
        let epilogue = self.epilogue;
        let has_prop_fuse = super::opt_has_prop_inline_enabled();
        let fused = |b: &super::build::Block| -> Option<V> {
            let Term::Branch { cond, .. } = b.term else {
                return None;
            };
            (uses[cond as usize] == 1
                && b.insts.last() == Some(&cond)
                && (!stress || f.insts[cond as usize].fs.is_none())
                && (matches!(
                    f.insts[cond as usize].op,
                    Op::CmpF(..)
                        | Op::CmpI(..)
                        | Op::InRangeI(..)
                        | Op::InBitmaskI(..)
                        | Op::CmpB(..)
                        | Op::NotB(..)
                        | Op::I32Truthy(..)
                        | Op::F64Truthy(..)
                        | Op::TaggedTruthy(..)
                        | Op::StrictEqH(..)
                        | Op::StrictEqId { .. }
                        | Op::StrictEqBits(..)
                        | Op::StrictEqAtom { .. }
                        | Op::IsNullish { .. }
                        | Op::TypeOfIs { .. }
                        | Op::IsFid { .. }
                        | Op::IsClassPoly { .. }
                        | Op::AddRun { .. }
                ) || (has_prop_fuse
                    && matches!(f.insts[cond as usize].op, Op::HasProp { .. }))))
            .then_some(cond)
        };
        for (bi, b) in f.blocks.iter().enumerate() {
            self.window_known.clear();
            dynasm!(self.ops ; => block_labels[bi]);
            if let (Some(d3), Some(can_ret)) = (self.d3_deopt, self.d3_can_ret) {
                if !can_ret[bi] {
                    let target = self
                        .d3_partial_deopt
                        .or(self.d3_deopt_transient)
                        .unwrap_or(d3);
                    dynasm!(self.ops ; jmp => target);
                    continue;
                }
            }
            let fuse = fused(b);
            let d3_tail_v: Option<(V, bool)> = if self.d3_tail_epilogue.is_some() {
                b.insts.last().copied().and_then(|lv| {
                    let inst = &f.insts[lv as usize];
                    if inst.rep != Rep::Tagged {
                        return None;
                    }
                    if self.d3_is_mut {
                        if !self.d3_commit_tail.is_some_and(|ct| ct[lv as usize])
                            || self.d3_mut_before.is_some_and(|mb| mb[bi])
                            || b.insts[..b.insts.len() - 1]
                                .iter()
                                .any(|&u| d3_is_mut_op(f, &f.insts[u as usize].op))
                        {
                            return None;
                        }
                    }
                    let (is_tail_call, void_method_ok) = match inst.op {
                        Op::CallOut {
                            ip,
                            argc,
                            lane: CallLane::Plain { .. },
                            ..
                        } => (argc <= 3 && !f.captured.contains_key(&ip), false),
                        Op::CallOut {
                            ip,
                            argc,
                            lane: CallLane::Method { intr: None, .. },
                            ..
                        } => {
                            let vok = self.d3_is_mut
                                && f.class_read.get(&ip).is_some_and(|cl| {
                                    f.d3_void_callees.contains(&cl.fid)
                                        && Value::from_bits(cl.value).is_heap()
                                        && cl.fid < crate::heap::FID_MIRROR_FUNC_MAX
                                });
                            (argc <= 3, vok)
                        }
                        _ => (false, false),
                    };
                    if !is_tail_call {
                        return None;
                    }
                    let is_undef_v = |rv: V| {
                        matches!(
                            f.insts[rv as usize].op,
                            Op::ConstTagged(bits) if bits == Value::UNDEFINED.bits()
                        )
                    };
                    match b.term {
                        Term::Return(rv) if rv == lv => Some((lv, false)),
                        Term::Return(rv) if void_method_ok && is_undef_v(rv) => Some((lv, true)),
                        Term::Jump(tgt) => {
                            let tb = &f.blocks[tgt as usize];
                            if !tb
                                .insts
                                .iter()
                                .all(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                            {
                                return None;
                            }
                            match tb.term {
                                Term::Return(rv) if rv == lv => Some((lv, false)),
                                Term::Return(rv) if void_method_ok && is_undef_v(rv) => {
                                    Some((lv, true))
                                }
                                Term::Return(rv) => {
                                    if let Op::Phi(ref ins) = f.insts[rv as usize].op {
                                        let inc = tb
                                            .preds
                                            .iter()
                                            .position(|&p| p as usize == bi)
                                            .and_then(|k| ins.get(k).copied());
                                        if inc == Some(lv) {
                                            Some((lv, false))
                                        } else if void_method_ok && inc.is_some_and(is_undef_v) {
                                            Some((lv, true))
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    }
                })
            } else {
                None
            };
            // 23C: fast-way-only edge threading for consecutive identical
            // `GetPropPoly`/`GetPropShape` + `StrictEqBits` branch tests (e.g.
            // `node.nodeType === 1` false edge in `querySelectorAll`). When
            // `gp1` hits a pure own-data fast way, bypass the redundant check
            // in `mid`; on a `slow` hit (getter/dict/proxy), branch via
            // `slow_done` to the un-bypassed `(lt, lf)` so getters still fire.
            let poly_thread: Option<(V, Option<usize>, Option<usize>, DynamicLabel)> =
                if d3_tail_v.is_none() && super::opt_poly_false_thread_enabled() {
                    if let (Some(c), &Term::Branch { t, f: fb, .. }) = (fuse, &b.term) {
                        if let Op::StrictEqBits(eq1, gp1, bits1) = f.insts[c as usize].op {
                            let is_prev =
                                b.insts.len() >= 2 && b.insts[b.insts.len() - 2] == gp1;
                            let slow_key = |slow: &PropSlow| -> u32 {
                                match *slow {
                                    PropSlow::Top { packed, .. } => {
                                        self.prop_key_id((packed >> 32) as u32)
                                    }
                                    PropSlow::InlineMega { key_id, .. } => key_id,
                                    PropSlow::Deopt => 0,
                                }
                            };
                            let gp1_info = if is_prev {
                                match &f.insts[gp1 as usize].op {
                                    Op::GetPropPoly { obj, slow, .. }
                                    | Op::GetPropShape { obj, slow, .. } => {
                                        let k1 = slow_key(slow);
                                        (k1 != 0).then_some((*obj, k1))
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            };
                            if let Some((o1, k1)) = gp1_info {
                                let int_hi = Value::int(0).bits() >> 48;
                                let distinct_bits = |a: u64, b: u64| -> bool {
                                    if a == b {
                                        return false;
                                    }
                                    let ta = a >> 48;
                                    let tb = b >> 48;
                                    let is_id = |tg: u64| {
                                        tg == int_hi || (0x7FFA..=0x7FFC).contains(&tg)
                                    };
                                    is_id(ta) && is_id(tb)
                                };
                                let find_bypass = |mid: usize, want_eq: bool| -> Option<usize> {
                                    if mid == bi || self.has_edge_moves(bi, mid) {
                                        return None;
                                    }
                                    let mb = &f.blocks[mid];
                                    if mb.insts.len() != 2 {
                                        return None;
                                    }
                                    let gp2 = mb.insts[0];
                                    let c2 = mb.insts[1];
                                    let gp2_ok = match &f.insts[gp2 as usize].op {
                                        Op::GetPropPoly { obj, slow, .. }
                                        | Op::GetPropShape { obj, slow, .. } => {
                                            *obj == o1 && slow_key(slow) == k1
                                        }
                                        _ => false,
                                    };
                                    if !gp2_ok {
                                        return None;
                                    }
                                    let Op::StrictEqBits(eq2, a2, bits2) =
                                        f.insts[c2 as usize].op
                                    else {
                                        return None;
                                    };
                                    if a2 != gp2 {
                                        return None;
                                    }
                                    let Term::Branch {
                                        cond: bc2,
                                        t: mt,
                                        f: mf,
                                    } = mb.term
                                    else {
                                        return None;
                                    };
                                    if bc2 != c2 {
                                        return None;
                                    }
                                    let known_c2 = if bits1 == bits2 {
                                        want_eq == eq2
                                    } else if want_eq && distinct_bits(bits1, bits2) {
                                        !eq2
                                    } else {
                                        return None;
                                    };
                                    let bypass = if known_c2 { mt as usize } else { mf as usize };
                                    if bypass == mid
                                        || self.has_edge_moves(mid, bypass)
                                        || f.blocks[bypass]
                                            .insts
                                            .iter()
                                            .any(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                                    {
                                        return None;
                                    }
                                    let is_mid_val = |u: V| u == gp2 || u == c2;
                                    for (obi, ob) in f.blocks.iter().enumerate() {
                                        if obi == mid {
                                            continue;
                                        }
                                        for &iv in &ob.insts {
                                            let mut used = false;
                                            match &f.insts[iv as usize].op {
                                                Op::Phi(ins) => {
                                                    used = ins.iter().any(|&u| is_mid_val(u));
                                                }
                                                op => op.for_each_operand(|u| {
                                                    if is_mid_val(u) {
                                                        used = true;
                                                    }
                                                }),
                                            }
                                            if used {
                                                return None;
                                            }
                                            if let Some(sid) = f.insts[iv as usize].fs {
                                                f.states[sid as usize].for_each_val(|u| {
                                                    if is_mid_val(u) {
                                                        used = true;
                                                    }
                                                });
                                                if used {
                                                    return None;
                                                }
                                            }
                                        }
                                        match ob.term {
                                            Term::Branch { cond: u, .. }
                                            | Term::Switch { val: u, .. }
                                            | Term::Return(u)
                                                if is_mid_val(u) =>
                                            {
                                                return None;
                                            }
                                            _ => {}
                                        }
                                        if let Some((_, ref regs)) = ob.entry_state {
                                            if regs.iter().any(|&(_, u)| is_mid_val(u)) {
                                                return None;
                                            }
                                        }
                                    }
                                    Some(bypass)
                                };
                                let tb = find_bypass(t as usize, eq1);
                                let fb_bp = find_bypass(fb as usize, !eq1);
                                if tb.is_some() || fb_bp.is_some() {
                                    Some((gp1, tb, fb_bp, self.ops.new_dynamic_label()))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
            self.d3_in_switch_arm = self.d3_has_switch && bi != 0;
            let d3_tail_inst = d3_tail_v.map(|(tv, _)| tv);
            if bi == 0 {
                // This label also handles self-tail re-entry with a new closure.
                if let Some((_, idx)) = predicate {
                    self.prepare_d3_predicate(idx);
                }
            }
            let prepared = predicate.filter(|&(callee, _)| {
                d3_tail_inst.is_some_and(|tv| matches!(f.insts[tv as usize].op,
                    Op::CallOut { lane: CallLane::Plain { callee_v, .. }, .. }
                        if callee_v == callee))
            });
            let mut guarded_obj = None;
            for &v in &b.insts {
                if Some(v) != fuse && Some(v) != d3_tail_inst
                    && !prepared.is_some_and(|(callee, _)| callee == v)
                {
                    self.d3_cur_commit_tail =
                        self.d3_commit_tail.is_some_and(|ct| ct[v as usize]);
                    if let Some((gp1, _, _, slow_done)) = poly_thread {
                        if v == gp1 {
                            self.poly_slow_done = Some(slow_done);
                        }
                    }
                    self.inst(v, guarded_obj);
                    guarded_obj = match f.insts[v as usize].op {
                        Op::GuardClass { obj, .. } => Some(obj),
                        _ => None,
                    };
                    debug_assert!(self.poly_slow_done.is_none());
                    self.d3_cur_commit_tail = false;
                }
            }
            if let Some((tv, void_only)) = d3_tail_v {
                self.emit_d3_tail_call(tv, void_only, prepared.is_some());
                self.d3_in_switch_arm = false;
                continue;
            }
            self.d3_in_switch_arm = false;
            if let (Some(c), Term::Branch { t, f: fb, .. }) = (fuse, &b.term) {
                let t_idx = *t as usize;
                let f_idx = *fb as usize;
                let t_moves = self.has_edge_moves(bi, t_idx);
                let f_moves = self.has_edge_moves(bi, f_idx);
                let lt = if t_moves {
                    self.ops.new_dynamic_label()
                } else {
                    block_labels[t_idx]
                };
                let lf = if f_moves {
                    self.ops.new_dynamic_label()
                } else {
                    block_labels[f_idx]
                };
                // When the false target is the very next block and neither edge
                // needs phi moves, invert simple branch conditions to jump to
                // `lt` and fall straight through to `f_idx` with zero `jmp`.
                let invert_fallthrough = !t_moves && !f_moves && f_idx == bi + 1 && t_idx != bi + 1;
                let mut explicit_both = false;
                let mut inverted_emitted = false;
                match &f.insts[c as usize].op {
                    &Op::CmpF(cmp, x, y) => {
                        let xa = self.xmm(x, X1);
                        let xb = self.xmm(y, X2);
                        if invert_fallthrough {
                            match cmp {
                                Cmp::Lt => {
                                    dynasm!(self.ops ; ucomisd Rx(xb), Rx(xa) ; ja => lt);
                                    inverted_emitted = true;
                                }
                                Cmp::Le => {
                                    dynasm!(self.ops ; ucomisd Rx(xb), Rx(xa) ; jae => lt);
                                    inverted_emitted = true;
                                }
                                Cmp::Gt => {
                                    dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; ja => lt);
                                    inverted_emitted = true;
                                }
                                Cmp::Ge => {
                                    dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jae => lt);
                                    inverted_emitted = true;
                                }
                                Cmp::Eq => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jne => lf ; jp => lf),
                                Cmp::Ne => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jp => lt ; je => lf),
                            }
                        } else {
                            match cmp {
                                Cmp::Lt => dynasm!(self.ops ; ucomisd Rx(xb), Rx(xa) ; jbe => lf),
                                Cmp::Le => dynasm!(self.ops ; ucomisd Rx(xb), Rx(xa) ; jb => lf),
                                Cmp::Gt => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jbe => lf),
                                Cmp::Ge => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jb => lf),
                                Cmp::Eq => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jne => lf ; jp => lf),
                                Cmp::Ne => dynasm!(self.ops ; ucomisd Rx(xa), Rx(xb) ; jp => lt ; je => lf),
                            }
                        }
                    }
                    &Op::CmpI(cmp, x, y) => {
                        let cmp = self.emit_cmp_i_flags(cmp, x, y);
                        if invert_fallthrough {
                            match cmp {
                                Cmp::Lt => dynasm!(self.ops ; jl => lt),
                                Cmp::Le => dynasm!(self.ops ; jle => lt),
                                Cmp::Gt => dynasm!(self.ops ; jg => lt),
                                Cmp::Ge => dynasm!(self.ops ; jge => lt),
                                Cmp::Eq => dynasm!(self.ops ; je => lt),
                                Cmp::Ne => dynasm!(self.ops ; jne => lt),
                            }
                            inverted_emitted = true;
                        } else {
                            match cmp {
                                Cmp::Lt => dynasm!(self.ops ; jge => lf),
                                Cmp::Le => dynasm!(self.ops ; jg => lf),
                                Cmp::Gt => dynasm!(self.ops ; jle => lf),
                                Cmp::Ge => dynasm!(self.ops ; jl => lf),
                                Cmp::Eq => dynasm!(self.ops ; jne => lf),
                                Cmp::Ne => dynasm!(self.ops ; je => lf),
                            }
                        }
                    }
                    &Op::InRangeI(x, lo, hi) => {
                        let rx = self.gpr(x, RAX);
                        let span = (hi as u32).wrapping_sub(lo as u32) as i32;
                        if lo == 0 {
                            dynasm!(self.ops ; cmp Rd(rx), span);
                        } else {
                            dynasm!(self.ops ; mov eax, Rd(rx) ; sub eax, lo ; cmp eax, span);
                        }
                        if invert_fallthrough {
                            dynasm!(self.ops ; jbe => lt);
                            inverted_emitted = true;
                        } else {
                            dynasm!(self.ops ; ja => lf);
                        }
                    }
                    &Op::InBitmaskI(x, base, mask) => {
                        self.emit_in_bitmask_cf(x, base, mask, lf);
                        if invert_fallthrough {
                            dynasm!(self.ops ; jc => lt);
                            inverted_emitted = true;
                        } else {
                            dynasm!(self.ops ; jnc => lf);
                        }
                    }
                    &Op::CmpB(eq, x, y) => {
                        let ra = self.gpr(x, RDX);
                        let rb = self.gpr(y, R11);
                        dynasm!(self.ops ; cmp Rd(ra), Rd(rb));
                        if invert_fallthrough {
                            if eq {
                                dynasm!(self.ops ; je => lt);
                            } else {
                                dynasm!(self.ops ; jne => lt);
                            }
                            inverted_emitted = true;
                        } else if eq {
                            dynasm!(self.ops ; jne => lf);
                        } else {
                            dynasm!(self.ops ; je => lf);
                        }
                    }
                    &Op::NotB(x) => {
                        let ra = self.gpr(x, RDX);
                        dynasm!(self.ops ; test Rd(ra), Rd(ra));
                        if invert_fallthrough {
                            dynasm!(self.ops ; jz => lt);
                            inverted_emitted = true;
                        } else {
                            dynasm!(self.ops ; jnz => lf);
                        }
                    }
                    &Op::I32Truthy(x) => {
                        let ra = self.gpr(x, RDX);
                        dynasm!(self.ops ; test Rd(ra), Rd(ra));
                        if invert_fallthrough {
                            dynasm!(self.ops ; jnz => lt);
                            inverted_emitted = true;
                        } else {
                            dynasm!(self.ops ; jz => lf);
                        }
                    }
                    &Op::F64Truthy(x) => {
                        let xa = self.xmm(x, X1);
                        dynasm!(self.ops
                            ; movq rax, Rx(xa)
                            ; shl rax, 1
                            ; jz => lf
                            ; mov rcx, QWORD ABS2_INF as i64
                            ; cmp rax, rcx
                            ; ja => lf
                        );
                    }
                    &Op::TaggedTruthy(a) => {
                        let tt_fallthrough = if t_moves {
                            Some(lt)
                        } else if f_moves {
                            Some(lf)
                        } else if t_idx == bi + 1 {
                            Some(lt)
                        } else if f_idx == bi + 1 {
                            Some(lf)
                        } else {
                            None
                        };
                        self.emit_tagged_truthy_branch(a, lt, lf, tt_fallthrough);
                        explicit_both = true;
                    }
                    &Op::StrictEqH(eq, x, y) => {
                        let se_fallthrough = if t_moves {
                            Some(lt)
                        } else if f_moves {
                            Some(lf)
                        } else if t_idx == bi + 1 {
                            Some(lt)
                        } else if f_idx == bi + 1 {
                            Some(lf)
                        } else {
                            None
                        };
                        self.emit_strict_eq_h(eq, x, y, None, Some((lt, lf)), se_fallthrough);
                        explicit_both = true;
                    }
                    &Op::StrictEqId { eq, a, b, b_id } => {
                        let rid = self.gpr(b_id, RAX);
                        let ra = self.gpr(a, RDX);
                        let rb = self.gpr(b, R11);
                        let cold = self.ops.new_dynamic_label();
                        dynasm!(self.ops
                            ; test Rd(rid), Rd(rid)
                            ; jz => cold
                            ; cmp Rq(ra), Rq(rb)
                        );
                        if invert_fallthrough {
                            if eq {
                                dynasm!(self.ops ; je => lt);
                            } else {
                                dynasm!(self.ops ; jne => lt);
                            }
                            inverted_emitted = true;
                        } else if eq {
                            dynasm!(self.ops ; jne => lf);
                        } else {
                            dynasm!(self.ops ; je => lf);
                        }
                        self.deferred_cold.push(ColdTask::StrictEqIdSlow {
                            lbl: cold,
                            a,
                            b,
                            eq,
                            dst: None,
                            branch: Some((lt, lf)),
                        });
                    }
                    &Op::StrictEqBits(eq, a, bits) => {
                        if let Some((gp1, t_bp, f_bp, slow_done)) = poly_thread {
                            debug_assert_eq!(gp1, a);
                            let (d, st) = self.dst_gpr(gp1);
                            let mut fast_edge = |idx| {
                                self.keyed_edge(gp1, bi, idx).unwrap_or(block_labels[idx])
                            };
                            let fast_lt = t_bp.map_or(lt, &mut fast_edge);
                            let fast_lf = f_bp.map_or(lf, fast_edge);
                            let eff_t = t_bp.unwrap_or(t_idx);
                            let eff_f = f_bp.unwrap_or(f_idx);
                            self.compare_primitive_const(a, bits);
                            if !t_moves && !f_moves && eff_t == bi + 1 && eff_f != bi + 1 {
                                if eq {
                                    dynasm!(self.ops ; jne => fast_lf);
                                } else {
                                    dynasm!(self.ops ; je => fast_lf);
                                }
                            } else if !t_moves && !f_moves && eff_f == bi + 1 && eff_t != bi + 1 {
                                if eq {
                                    dynasm!(self.ops ; je => fast_lt);
                                } else {
                                    dynasm!(self.ops ; jne => fast_lt);
                                }
                            } else if eq {
                                dynasm!(self.ops ; jne => fast_lf ; jmp => fast_lt);
                            } else {
                                dynasm!(self.ops ; je => fast_lf ; jmp => fast_lt);
                            }
                            self.deferred_cold.push(ColdTask::StrictEqBitsBranch {
                                lbl: slow_done,
                                a,
                                bits,
                                eq,
                                d,
                                st,
                                lt,
                                lf,
                            });
                            explicit_both = true;
                        } else {
                            self.compare_primitive_const(a, bits);
                            if invert_fallthrough {
                                if eq {
                                    dynasm!(self.ops ; je => lt);
                                } else {
                                    dynasm!(self.ops ; jne => lt);
                                }
                                inverted_emitted = true;
                            } else if eq {
                                dynasm!(self.ops ; jne => lf);
                            } else {
                                dynasm!(self.ops ; je => lf);
                            }
                        }
                    }
                    &Op::StrictEqAtom {
                        eq,
                        a,
                        atom_bits,
                        atom_ok,
                    } => {
                        let ra = self.gpr(a, RDX);
                        let rok = self.gpr(atom_ok, R11);
                        let cold = self.ops.new_dynamic_label();
                        let (eq_lbl, ne_lbl) = if eq { (lt, lf) } else { (lf, lt) };
                        dynasm!(self.ops
                            ; mov rcx, QWORD atom_bits as i64
                            ; cmp Rq(ra), rcx
                            ; je => eq_lbl
                            ; test Rd(rok), Rd(rok)
                            ; jz => cold
                            ; jmp => ne_lbl
                        );
                        self.deferred_cold.push(ColdTask::StrictEqAtom {
                            lbl: cold,
                            a,
                            eq,
                            dst: None,
                            branch: Some((eq_lbl, ne_lbl)),
                        });
                        explicit_both = true;
                    }
                    &Op::IsNullish { is_ne, a, ip, inlined } => {
                        let s = f.insts[c as usize].fs.expect("IsNullish has a frame state");
                        let bail = if inlined {
                            self.use_stub(Some(s))
                        } else {
                            self.add_plain_bail(s, ip)
                        };
                        let ra = self.gpr(a, RDX);
                        let (null_lbl, non_null_lbl) = if is_ne { (lf, lt) } else { (lt, lf) };
                        dynasm!(self.ops
                            ; cmp BYTE [rdi + crate::vm::host_api::JIT_HTMLDDA_SCALAR_ENABLED_OFFSET as i32], 0
                            ; je => bail
                            ; mov rax, Rq(ra)
                            ; mov rcx, QWORD Value::UNDEFINED.bits() as i64
                            ; cmp rax, rcx
                            ; je => null_lbl
                            ; mov rcx, QWORD Value::NULL.bits() as i64
                            ; cmp rax, rcx
                            ; je => null_lbl
                            ; mov rcx, rax
                            ; shr rcx, 48
                            ; cmp ecx, 0x7FFD
                            ; jne => non_null_lbl
                            ; cmp eax, DWORD [rdi + crate::vm::host_api::JIT_HTMLDDA_IDX_OFFSET as i32]
                            ; je => null_lbl
                            ; jmp => non_null_lbl
                        );
                        explicit_both = true;
                    }
                    &Op::TypeOfIs { a, code, neg } => {
                        self.emit_typeof_is(a, code, neg, None, Some((lt, lf)));
                        explicit_both = true;
                    }
                    &Op::IsFid { v: x, fid } => {
                        let rx = self.gpr(x, RDX);
                        let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
                        dynasm!(self.ops
                            ; mov rax, Rq(rx)
                            ; shr rax, 48
                            ; cmp eax, 0x7FFD
                            ; jne => lf
                            ; mov ecx, Rd(rx)
                            ; mov r11, [rdi + hot_off]
                            ; lea r11, [r11 + rcx*8]
                            ; cmp DWORD [BYTE r11 + rcx*8 + HOT_FID_DISP], fid as i32
                            ; jne => lf
                        );
                    }
                    Op::IsClassPoly { obj, ways, epoch } => {
                        self.emit_is_class_poly(*obj, ways, *epoch, lt, lf);
                        explicit_both = ways.len() != 1;
                    }
                    Op::AddRun { obj, vals, site } => {
                        self.emit_add_run(*obj, vals, *site, lt, lf);
                        explicit_both = true;
                    }
                    &Op::HasProp {
                        key,
                        obj,
                        ip,
                        inlined,
                        plan,
                    } => {
                        let fs = f.insts[c as usize].fs;
                        self.emit_has_prop(key, obj, ip, inlined, plan, fs, None, Some((lt, lf)));
                        explicit_both = true;
                    }
                    _ => unreachable!("only a compare fuses"),
                }
                if inverted_emitted {
                    // Already jumped to `lt` on true and falls straight through to `f_idx == bi + 1`.
                    continue;
                }
                if t_moves {
                    dynasm!(self.ops ; => lt);
                    self.edge_moves(bi, t_idx);
                    if f_moves || t_idx != bi + 1 {
                        dynasm!(self.ops ; jmp => block_labels[t_idx]);
                    }
                } else if !explicit_both && (f_moves || t_idx != bi + 1) {
                    dynasm!(self.ops ; jmp => block_labels[t_idx]);
                }
                if f_moves {
                    dynasm!(self.ops ; => lf);
                    self.edge_moves(bi, f_idx);
                    if f_idx != bi + 1 {
                        dynasm!(self.ops ; jmp => block_labels[f_idx]);
                    }
                }
                continue;
            }
            match &b.term {
                Term::Jump(s) => {
                    let s = *s;
                    if let Some(pos) = self.ta_hoist_preheaders.iter().position(|(pb, _)| *pb == bi) {
                        let items = self.ta_hoist_preheaders[pos].1.clone();
                        self.emit_ta_hoist_preheader(&items);
                    }
                    self.edge_moves(bi, s as usize);
                    if s as usize != bi + 1 {
                        dynasm!(self.ops ; jmp => block_labels[s as usize]);
                    }
                }
                Term::Branch { cond, t, f: fb } => {
                    let (cond, t, fb) = (*cond, *t, *fb);
                    let t_idx = t as usize;
                    let f_idx = fb as usize;
                    let t_moves = self.has_edge_moves(bi, t_idx);
                    let f_moves = self.has_edge_moves(bi, f_idx);
                    let rc = self.gpr(cond, RDX);
                    if !t_moves && !f_moves && f_idx == bi + 1 && t_idx != bi + 1 {
                        dynasm!(self.ops
                            ; test Rd(rc), Rd(rc)
                            ; jnz => block_labels[t_idx]
                        );
                    } else {
                        let lf = if f_moves {
                            self.ops.new_dynamic_label()
                        } else {
                            block_labels[f_idx]
                        };
                        dynasm!(self.ops
                            ; test Rd(rc), Rd(rc)
                            ; jz => lf
                        );
                        if t_moves {
                            self.edge_moves(bi, t_idx);
                        }
                        if f_moves || t_idx != bi + 1 {
                            dynasm!(self.ops ; jmp => block_labels[t_idx]);
                        }
                        if f_moves {
                            dynasm!(self.ops ; => lf);
                            self.edge_moves(bi, f_idx);
                            if f_idx != bi + 1 {
                                dynasm!(self.ops ; jmp => block_labels[f_idx]);
                            }
                        }
                    }
                }
                Term::Switch {
                    val,
                    min_val,
                    targets,
                    default,
                } => {
                    let (val, min_val, default) = (*val, *min_val, *default);
                    let mut tramps: Vec<(super::build::B, DynamicLabel)> = Vec::new();
                    let mut resolve_tgt = |em: &mut Em, tb: super::build::B| -> DynamicLabel {
                        if em.d3_can_ret.is_some_and(|c| !c[tb as usize]) {
                            return block_labels[tb as usize];
                        }
                        let has_phi = f.blocks[tb as usize]
                            .insts
                            .iter()
                            .any(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)));
                        if !has_phi {
                            return block_labels[tb as usize];
                        }
                        if let Some(&(_, lbl)) = tramps.iter().find(|&&(b_id, _)| b_id == tb) {
                            return lbl;
                        }
                        let lbl = em.ops.new_dynamic_label();
                        tramps.push((tb, lbl));
                        lbl
                    };
                    let def_lbl = resolve_tgt(self, default);
                    let jtab = self.ops.new_dynamic_label();
                    let slot_labels: Vec<DynamicLabel> = targets
                        .iter()
                        .map(|opt| match *opt {
                            Some(tb) => resolve_tgt(self, tb),
                            None => def_lbl,
                        })
                        .collect();
                    let span = (targets.len() - 1) as i32;
                    match self.rep(val) {
                        Rep::I32 => {
                            let rv = self.gpr(val, RDX);
                            dynasm!(self.ops
                                ; mov edx, Rd(rv)
                                ; sub edx, min_val
                                ; cmp edx, span
                                ; ja => def_lbl
                                ; lea r10, [=> jtab]
                                ; lea rax, [r10 + rdx * 8]
                                ; jmp rax
                            );
                            self.pending_jtabs.push((jtab, slot_labels));
                        }
                        Rep::Tagged => {
                            let rv = self.gpr(val, RDX);
                            let zero_lbl = if min_val <= 0 && (min_val as i64 + span as i64) >= 0 {
                                targets[(0 - min_val) as usize].map(|tb| resolve_tgt(self, tb))
                            } else {
                                None
                            };
                            let non_int = zero_lbl.map(|_| self.ops.new_dynamic_label());
                            // A positive case range is contiguous in the tagged
                            // representation. A single unsigned bounds test rejects
                            // other tags, negative values and both kinds of zero.
                            if min_val > 0 {
                                let base = Value::int(min_val).bits() as i64;
                                dynasm!(self.ops
                                    ; mov r10, QWORD base
                                    ; mov rdx, Rq(rv)
                                    ; sub rdx, r10
                                    ; cmp rdx, span
                                    ; ja => def_lbl
                                );
                            } else {
                                dynasm!(self.ops
                                    ; mov rax, Rq(rv)
                                    ; mov r10, rax
                                    ; shr r10, 48
                                    ; cmp r10d, 0x7FF9
                                    ; jne => non_int.unwrap_or(def_lbl)
                                    ; mov edx, eax
                                    ; sub edx, min_val
                                    ; cmp edx, span
                                    ; ja => def_lbl
                                );
                            }
                            dynasm!(self.ops
                                ; lea r10, [=> jtab]
                                ; lea rax, [r10 + rdx * 8]
                                ; jmp rax
                            );
                            if let (Some(ni), Some(zl)) = (non_int, zero_lbl) {
                                dynasm!(self.ops
                                    ; => ni
                                    ; mov r10, QWORD SIGN as i64
                                    ; cmp rax, r10
                                    ; je => zl
                                    ; jmp => def_lbl
                                );
                            }
                            self.pending_jtabs.push((jtab, slot_labels));
                        }
                        Rep::F64 => {
                            let xv = self.xmm(val, X1);
                            dynasm!(self.ops
                                ; cvttsd2si eax, Rx(xv)
                                ; cvtsi2sd xmm0, eax
                                ; ucomisd xmm0, Rx(xv)
                                ; jne => def_lbl
                                ; jp => def_lbl
                                ; mov edx, eax
                                ; sub edx, min_val
                                ; cmp edx, span
                                ; ja => def_lbl
                                ; lea r10, [=> jtab]
                                ; lea rax, [r10 + rdx * 8]
                                ; jmp rax
                            );
                            self.pending_jtabs.push((jtab, slot_labels));
                        }
                        Rep::Bool => {
                            dynasm!(self.ops ; jmp => def_lbl);
                        }
                        Rep::Void | Rep::Raw => unreachable!("switch scrutinee has a JS value rep"),
                    }
                    for (tb, lbl) in tramps {
                        dynasm!(self.ops ; => lbl);
                        self.edge_moves(bi, tb as usize);
                        dynasm!(self.ops ; jmp => block_labels[tb as usize]);
                    }
                }
                Term::Return(v) => {
                    let rv = self.gpr(*v, RDX);
                    if self.d3_deopt.is_some() {
                        if let Some(slot) = self.d3_partial_slot {
                            let off = crate::vm::host_api::JIT_D3_PARTIAL_STREAK_OFFSET as i32
                                + slot as i32;
                            dynasm!(self.ops ; mov BYTE [rdi + off], 0);
                        }
                        dynasm!(self.ops
                            ; mov rax, Rq(rv)
                            ; jmp => epilogue
                        );
                    } else {
                        dynasm!(self.ops ; mov rax, Rq(rv));
                        self.store_bail_imm(crate::codegen::NO_BAIL as i32);
                        dynasm!(self.ops ; jmp => epilogue);
                    }
                }
                // The block's last op has left the body.
                Term::Exit => {}
            }
        }
    }
}

/// Find a callback used only by the trailing call of `a(x) || b(x)`,
/// `a(x) && b(x)` or a conditional equivalent. A mutable cell must be loaded
/// after the first call, hence the caller's restriction to by-value captures.
fn d3_predicate_target(f: &Func, uses: &[u32], live: &[bool]) -> Option<(V, u16)> {
    let Term::Branch { cond, t, f: other } = f.blocks[0].term else { return None };
    let Op::TaggedTruthy(first) = f.insts[cond as usize].op else { return None };
    if !matches!(f.insts[first as usize].op, Op::CallOut { lane: CallLane::Plain { .. }, .. }) {
        return None;
    }
    for target in [t, other] {
        if !live[target as usize] {
            continue;
        }
        let [upval, call] = *f.blocks[target as usize].insts.as_slice() else { continue };
        let Op::UpvalGet(idx) = f.insts[upval as usize].op else { continue };
        if uses[upval as usize] == 1 && matches!(f.insts[call as usize].op,
            Op::CallOut { lane: CallLane::Plain { callee_v, d3_cached: None, .. }, .. }
                if callee_v == upval)
        {
            return Some((upval, idx));
        }
    }
    None
}

/// Exact three-block lowering of `a(x) || b(x)` or `a(x) && b(x)`. The two
/// targets must be immutable captures, and both calls must forward the same
/// unmodified argument. Verify the two incoming values of the returned phi,
/// not just the two calls: a condition returning a Boolean is different.
struct PredicateChain {
    lhs_up: V,
    rhs_up: V,
    left: i8,
    right: i8,
    and: bool,
}

fn predicate_chain(f: &Func) -> Option<PredicateChain> {
    if f.blocks.len() != 3 || f.param_count != 1 || f.upval_count != 2
        || !f.upval_vals || !f.lazy_plan.tries.is_empty()
        || !d3_predicate_chain() || !d3_compact_predicates() || !d3_early_predicate()
        || !d3_predicate_bool() || !super::opt_d3_compact_frame_enabled()
        || !super::opt_d3_val_uv_direct_enabled() || !super::opt_d3_self_tail_enabled()
        || !super::opt_d3_self_call_direct_enabled()
    {
        return None;
    }
    let entry = &f.blocks[0];
    let Term::Branch { cond, t, f: other } = entry.term else { return None };
    if t == 0 || other == 0 || t == other {
        return None;
    }
    let (rhs, join, and) = if matches!(f.blocks[t as usize].term, Term::Jump(j) if j == other) {
        (t, other, true)
    } else if matches!(f.blocks[other as usize].term, Term::Jump(j) if j == t) {
        (other, t, false)
    } else {
        return None;
    };
    let (prefix, &[lhs_up, lhs_call, test]) = entry.insts.split_last_chunk::<3>()?;
    if test != cond || !matches!(f.insts[test as usize].op, Op::TaggedTruthy(v) if v == lhs_call)
        || !prefix.iter().all(|&v| matches!(f.insts[v as usize].op, Op::Param(_) | Op::ConstTagged(_)))
    {
        return None;
    }
    let [rhs_up, rhs_call] = *f.blocks[rhs as usize].insts.as_slice() else { return None };
    let end = &f.blocks[join as usize];
    let Term::Return(result) = end.term else { return None };
    let Op::Phi(inputs) = &f.insts[result as usize].op else { return None };
    if end.insts.as_slice() != [result] || end.preds.len() != 2 || inputs.len() != 2
        || end.preds[0] == end.preds[1]
        || !end.preds.iter().zip(inputs.iter()).all(|(&pred, &v)| {
            (pred == 0 && v == lhs_call) || (pred == rhs && v == rhs_call)
        })
    {
        return None;
    }
    let layout = crate::heap::closure_layout()?;
    let capture = |up: V, call: V| {
        let Op::UpvalGet(idx) = f.insts[up as usize].op else { return None };
        let inst = &f.insts[call as usize];
        let Op::CallOut {
            ip, argc: 1,
            lane: CallLane::Plain {
                callee_v, this: None, this_v: None, args_v: [Some(arg), None, None],
                d3_cached: None, ..
            }, ..
        } = inst.op else { return None };
        if idx >= f.upval_count || callee_v != up || inst.rep != Rep::Tagged
            || f.captured.contains_key(&ip) || !matches!(f.insts[arg as usize].op, Op::Param(1))
        {
            return None;
        }
        i8::try_from(layout.vals_off + i32::from(idx) * 8).ok()
    };
    Some(PredicateChain {
        lhs_up,
        rhs_up,
        left: capture(lhs_up, lhs_call)?,
        right: capture(rhs_up, rhs_call)?,
        and,
    })
}

/// A private recursive entry may have several more copies of the same
/// combiner on its left. Retain a real VM window for each suspended call,
/// but share one native frame. The right callback uses its own (still dead)
/// bytecode register in the suspended window.
#[derive(Clone, Copy)]
struct WindowWalk {
    left: i8,
    right: i8,
    callee: i32,
    arg: i32,
    saved: i32,
    arg_reg: Option<u8>,
}

fn window_walk_plan(f: &Func, a: &Alloc) -> Option<WindowWalk> {
    if !window_walk_enabled() || f.heap.is_none() || f.ta_records != 0 || f.readonly_param.len() < 2 {
        return None;
    }
    let p = predicate_chain(f)?;
    let [this, x, lhs, call, _] = *f.blocks[0].insts.as_slice() else {
        return None;
    };
    let first = &f.insts[call as usize];
    let Op::CallOut {
        lane: CallLane::Plain { callee, arg_base, d3_probe: true, .. },
        ..
    } = first.op else {
        return None;
    };
    let saved = f.blocks.iter().find_map(|b| {
        let &[up, rhs] = b.insts.as_slice() else { return None };
        let Op::CallOut { lane: CallLane::Plain { callee, .. }, .. } =
            f.insts[rhs as usize].op else { return None };
        (up == p.rhs_up).then_some(callee)
    })?;
    let s = &f.states[first.fs? as usize];
    if !matches!(f.insts[this as usize].op, Op::Param(0))
        || !matches!(f.insts[x as usize].op, Op::Param(1))
        || !f.readonly_param[1]
        || [callee, arg_base, saved].iter().any(|&r| r < 2 || r >= f.reg_count)
        || callee == arg_base || saved == callee || saved == arg_base
        || !s.virt_cells.is_empty() || !s.virt_closures.is_empty()
        || !s.regs.iter().all(|&(r, v)| [(0, this), (1, x), (callee, lhs), (arg_base, x)].contains(&(r, v)))
        || f.states.iter().any(|state| state.ip != s.ip &&
            state.regs.iter().any(|&(_, v)| v == this || v == lhs))
    {
        return None;
    }
    let arg_reg = match a.loc[x as usize] {
        Loc::Gpr(r) => Some(r),
        Loc::Param(1) => None,
        _ => return None,
    };
    Some(WindowWalk {
        left: p.left,
        right: p.right,
        callee: 8 * i32::from(callee),
        arg: 8 * i32::from(arg_base),
        saved: 8 * i32::from(saved),
        arg_reg,
    })
}

fn emit_window_descent(ops: &mut Asm, f: &Func, p: WindowWalk, slot: i32) {
    use crate::vm::host_api::{
        JIT_CALL_DEPTH_OFFSET, JIT_D3_TAINTED_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
        JIT_OBJS_RAW_OFFSET, JIT_REGS_HW_OFFSET, JIT_REGS_LEN_OFFSET,
        JIT_SLOW_FLAGS_OFFSET, JIT_THIS_MIRROR_RAW_OFFSET,
    };
    let depth = JIT_CALL_DEPTH_OFFSET as i32;
    let len = JIT_REGS_LEN_OFFSET as i32;
    let regs = i32::from(f.reg_count);
    let done = ops.new_dynamic_label();
    // The public entry has a packed upvalue word or zero. Only private
    // entry carries a positive closure index and proves publication, the
    // slow flags and the contiguous window. Nothing below calls out.
    dynasm!(ops
        ; mov [rsp + slot + 16], rbx
        ; test r10, r10
        ; jle => done
        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
        ; jnz => done
        ; mov edx, DWORD [rdi + depth]
        ; mov r8, [rdi + len]
        ; walk:
        ; mov r11, r10
        ; shl r11, 6
        ; add r11, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov rcx, [BYTE r11 + p.left]
        ; mov rax, rcx
        ; shr rax, 48
        ; cmp eax, 0x7FFD
        ; jne > stop
        ; mov r9d, ecx
        ; movzx eax, cl
        ; cmp DWORD [rdi + rax * 4 + JIT_D3_TAINTED_OFFSET as i32], ecx
        ; jne > stop
        ; mov rax, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea rax, [rax + r9 * 8]
        ; cmp DWORD [BYTE rax + r9 * 8 + HOT_FID_DISP], f.func_id as i32
        ; jne > stop
        ; cmp edx, crate::vm::native_call_cap() as i32
        ; jae > stop
        ; lea rax, [r8 + regs]
        ; cmp rax, [rdi + JIT_REGS_HW_OFFSET as i32]
        ; ja > stop
        ; mov r8, rax
        ; mov r10d, r9d
        ; mov [rbx + p.callee], rcx
        ; mov rax, [BYTE r11 + p.right]
        ; mov [rbx + p.saved], rax
        ; mov rcx, [rbx + 8]
        ; mov [rbx + p.arg], rcx
        ; add rbx, 8 * regs
        ; mov [rbx + 8], rcx
    );
    if f.lexical_this {
        dynasm!(ops
            ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; mov r11, [r11 + r10 * 8]
        );
    } else {
        dynasm!(ops ; mov r11, QWORD Value::UNDEFINED.bits() as i64);
    }
    dynasm!(ops
        ; mov [rbx], r11
        ; inc edx
        ; jmp < walk
        ; stop:
        ; mov DWORD [rdi + depth], edx
        ; mov [rdi + len], r8
        ; => done
    );
}

/// Keep the tagged right operand and its immutable function identity.
/// RCX holds the operand. Preserve RAX (child result) and R10 (spill temp).
fn save_right_predicate(ops: &mut Asm, slot: i32) {
    use crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET;
    dynasm!(ops
        ; mov [rsp + slot], rcx
        ; mov edx, ecx
        ; shr rcx, 48
        ; mov r11d, -1
        ; cmp ecx, 0x7FFD
        ; jne BYTE > ready
        ; mov rcx, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea rcx, [rcx + rdx * 8]
        ; mov r11d, DWORD [BYTE rcx + rdx * 8 + HOT_FID_DISP]
        ; ready:
        ; mov DWORD [rsp + slot + 8], r11d
    );
}

fn emit_window_ascent(
    ops: &mut Asm, f: &Func, p: WindowWalk, slot: i32, bail_off: i32,
    join: DynamicLabel, bail: DynamicLabel,
) {
    use crate::vm::host_api::{JIT_CALL_DEPTH_OFFSET, JIT_REGS_LEN_OFFSET};
    let packed = (1 << 24) | f.func_id as i32;
    let regs = i32::from(f.reg_count);
    let finish = f.heap.as_ref().unwrap().cross3_finish;
    let outer = ops.new_dynamic_label();
    dynasm!(ops
        ; cmp rbx, [rsp + slot + 16]
        ; je => outer
        ; mov rdx, rbx
        ; sub rbx, 8 * regs
        ; mov rcx, [rsp + bail_off]
        ; mov r8d, DWORD [rcx]
        ; cmp r8d, crate::codegen::NO_BAIL as i32
        ; jne > resume
        ; dec DWORD [rdi + JIT_CALL_DEPTH_OFFSET as i32]
        ; sub QWORD [rdi + JIT_REGS_LEN_OFFSET as i32], regs
        ; jmp > next
        // Complete the child from the exact bail IP. A throw unwinds the
        // parent at its own left call, never replaying a completed child.
        ; resume:
        ; shl r8, 32
        ; or r8, packed
        ; mov r9, [rbx + p.callee]
        ; lea r11, [rbx + p.arg]
        ; mov [rsp + 32], r11
        ; mov rcx, rdi
        ; mov rax, QWORD finish as i64
        ; call rax
        ; .bytes crate::codegen::CMP_THREW
        ; je => bail
        ; next:
        ; mov rcx, [rbx + p.saved]
    );
    save_right_predicate(ops, slot);
    if let Some(r) = p.arg_reg {
        dynasm!(ops ; mov Rq(r), [rbx + 8]);
    }
    dynasm!(ops ; jmp => join ; => outer);
}

/// One D3 frame for a chain of the same pure combiner. Each pending right
/// callback costs two stack words: the tagged operand and the
/// enclosing closure index for taint propagation. No pointer into the heap
/// or code table survives a call. rbx marks the empty stack, rsi holds the
/// argument and r12d holds the original logical call depth.
fn emit_predicate_chain(ops: &mut Asm, chain: PredicateChain, fid: u32, truthy: usize) {
    use crate::vm::host_api::{
        JIT_CALL_DEPTH_OFFSET, JIT_D3_LAST_DEOPT_TAINTED_OFFSET, JIT_D3_TABLE_LEN_OFFSET,
        JIT_D3_TABLE_RAW_OFFSET, JIT_D3_TAIL_BUDGET_OFFSET, JIT_D3_TAINTED_OFFSET,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_OBJS_RAW_OFFSET,
    };
    let depth = JIT_CALL_DEPTH_OFFSET as i32;
    let taint = JIT_D3_TAINTED_OFFSET as i32;
    let last = JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32;
    let budget = JIT_D3_TAIL_BUDGET_OFFSET as i32;
    let proceed = if chain.and { Value::TRUE } else { Value::FALSE };
    let guard_failed = ops.new_dynamic_label();
    let transient = ops.new_dynamic_label();
    // Resolve the actual entry only at invocation. A pure parent can replay
    // on deopt, so it must reject commit-tail mutating children (bit 0).
    let resolve = |ops: &mut Asm| {
        dynasm!(ops
            ; cmp edx, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
            ; jae => guard_failed
            ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
            ; mov r11, [r11 + rdx * 8]
            ; test r11, r11
            ; jz => guard_failed
            ; test r11b, 1
            ; jnz => guard_failed
        );
    };
    dynasm!(ops
        ; push rbx
        ; push rsi
        ; push r12
        ; mov rbx, rsp
        ; mov rsi, r8
        ; mov r12d, DWORD [rdi + depth]
        ; mov r9d, r12d
        ; descend:
        ; mov r10, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; walk:
        ; movzx eax, cl
        ; cmp DWORD [rdi + rax * 4 + taint], ecx
        ; je => guard_failed
        ; cmp r9d, crate::vm::native_call_cap() as i32
        ; jae => transient
        ; inc r9d
        ; push rcx
        ; mov eax, ecx
        ; shl rax, 6
        ; mov r8, [BYTE r10 + rax + chain.left]
        ; mov rdx, [BYTE r10 + rax + chain.right]
        // Resolve a right operand only if the left did not short circuit.
        ; push rdx
        ; mov ecx, r8d
        ; shr r8, 48
        ; cmp r8d, 0x7FFD
        ; jne => guard_failed
        ; lea rdx, [r11 + rcx * 8]
        ; mov edx, DWORD [BYTE rdx + rcx * 8 + HOT_FID_DISP]
        ; cmp edx, fid as i32
        ; je < walk
        // No external call has seen an intermediate depth during descent.
        ; mov DWORD [rdi + depth], r9d
        ;; resolve(ops)
        ; invoke:
        ; mov rdx, QWORD Value::UNDEFINED.bits() as i64
        ; mov r8, rsi
        ; mov r9, rdx
        ; mov r10, rdx
        ; cmp rsp, rbx
        ; je > tail
        ; call r11
        ; mov rcx, QWORD proceed.bits() as i64
        ; cmp rax, rcx
        ; jne > check_result
        ; next:
        ; mov rdx, [rsp]
        ; mov ecx, edx
        ; shr rdx, 48
        ; cmp edx, 0x7FFD
        ; jne => guard_failed
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea rdx, [r11 + rcx * 8]
        ; mov edx, DWORD [BYTE rdx + rcx * 8 + HOT_FID_DISP]
        ; cmp edx, fid as i32
        ; je > self_tail
        ;; resolve(ops)
        ; sub WORD [rdi + budget], 1
        ; jbe => transient
        ; add rsp, BYTE 16
        ; dec DWORD [rdi + depth]
        ; jmp < invoke
        ; tail:
        ; pop r12
        ; pop rsi
        ; pop rbx
        ; jmp r11
        ; self_tail:
        ; sub WORD [rdi + budget], 1
        ; jbe => transient
        ; add rsp, BYTE 16
        ; mov r9d, DWORD [rdi + depth]
        ; dec r9d
        ; jmp < descend
        ; check_result:
        ; xor rcx, BYTE 1
        ; cmp rax, rcx
        ; je > done
        ; .bytes crate::codegen::CMP_DEOPT
        ; je > child_failed
        // Preserve the original operand, not just its truthiness. The
        // shared stub supplies its own shadow space on its Rust path.
        ; push rax
        ; push rax
        ; mov r10, rax
        ; shr r10, 48
        ; mov r11, QWORD truthy as i64
        ; call r11
        ; test eax, eax
        ; pop r10
        ; pop rax
    );
    if chain.and {
        dynasm!(ops ; jnz < next);
    } else {
        dynasm!(ops ; jz < next);
    }
    dynasm!(ops
        ; done:
        ; mov DWORD [rdi + depth], r12d
        ; mov rsp, rbx
        ; pop r12
        ; pop rsi
        ; pop rbx
        ; ret
        ; child_failed:
        ; cmp BYTE [rdi + last], 0
        ; je => transient
        ; => guard_failed
        ; mov BYTE [rdi + last], 1
        // Taint ancestors in the same inside-out order as recursive returns,
        // including when several indices share a direct-mapped slot.
        ; unwind:
        ; cmp rsp, rbx
        ; je > failed
        ; mov ecx, DWORD [rsp + 8]
        ; movzx eax, cl
        ; mov DWORD [rdi + rax * 4 + taint], ecx
        ; add rsp, BYTE 16
        ; jmp < unwind
        ; => transient
        ; mov BYTE [rdi + last], 0
        ; failed:
        ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
        ; jmp < done
    );
}

fn d3_captured_ok(cl: super::super::inline::CapturedLane, argc: u16) -> bool {
    use super::super::inline::CapturedLane;
    use crate::vm::captured_op as cop;
    match cl {
        CapturedLane::Direct { is_char_code_at: true, .. } => argc == 1,
        CapturedLane::Proved { op } => match op & 0xFF {
            cop::GET | cop::HAS | cop::INDEX_OF => argc == 1,
            cop::SUBSTRING | cop::SLICE => argc == 1 || argc == 2,
            cop::CALL => argc == 2,
            cop::LANE => {
                argc == 1 && {
                    let sm = ((op >> 16) & 0xFF) as u8;
                    let am = ((op >> 24) & 0xFF) as u8;
                    matches!(sm, 2 | 8 | 9 | 10 | 13 | 15) || matches!(am, 3 | 4 | 20 | 27)
                }
            }
            _ => false,
        },
        _ => false,
    }
}

fn d3_op_ok(f: &Func, op: &Op) -> bool {
    match op {
        Op::Param(r) => *r <= 4,
        Op::ConstI32(_)
        | Op::ConstF64(_)
        | Op::ConstBool(_)
        | Op::ConstTagged(_)
        | Op::Phi(_)
        | Op::I32ToF64(_)
        | Op::TaggedToF64(_)
        | Op::F64ToI32(_)
        | Op::TaggedToI32(_)
        | Op::TaggedToI32Exact(_)
        | Op::UshrI(..)
        | Op::Box(_)
        | Op::TaggedTruthy(_)
        | Op::F64Truthy(_)
        | Op::I32Truthy(_)
        | Op::AddF(..)
        | Op::SubF(..)
        | Op::AddI(..)
        | Op::SubI(..)
        | Op::AddIK(..)
        | Op::MulF(..)
        | Op::DivF(..)
        | Op::NegF(_)
        | Op::Bit(..)
        | Op::UshrF(..)
        | Op::CmpF(..)
        | Op::CmpI(..)
        | Op::InRangeI(..)
        | Op::InBitmaskI(..)
        | Op::CmpB(..)
        | Op::NotB(_)
        | Op::StrictEqT(..)
        | Op::StrictEqH(..)
        | Op::StrictEqBits(..)
        | Op::IsAtomOrPrim(_)
        | Op::StrictEqAtom { .. }
        | Op::IsIdentityVal(_)
        | Op::StrictEqId { .. }
        | Op::CmpT(..)
        | Op::BitNotI(_)
        | Op::ImulI(..)
        | Op::ModF(..)
        | Op::MathGuard { .. }
        | Op::GuardCallee { .. }
        | Op::GuardBits { .. }
        | Op::MathF1(..)
        | Op::MathCall1(..)
        | Op::MathCall2(..)
        | Op::ShapeVals { .. }
        | Op::TryShapeVals { .. }
        | Op::ReadD3EvictGen
        | Op::TryD3Target(_)
        | Op::HotVals(_)
        | Op::LoadSlot { .. }
        | Op::LoadSlotOrSlow { .. }
        | Op::GetPropShape { .. }
        | Op::GetPropPoly { .. }
        | Op::InlineMegaGetProp { .. }
        | Op::Length { .. }
        | Op::CharCodeStr(_)
        | Op::GuardCharCodeStr(_)
        | Op::CharCodeAt { .. }
        | Op::StrCase { .. }
        | Op::GetIndex { .. }
        | Op::LoadGlobal(_)
        | Op::LoadGlobalOrUndef(_)
        | Op::LoadGlobalSlow { .. }
        | Op::LoadGlobalOrUndefSlow { .. }
        | Op::GuardConstObj { .. }
        | Op::GuardFid { .. }
        | Op::IsFid { .. }
        | Op::CalleeUpvalGet { .. }
        | Op::CalleeThis { .. }
        | Op::GuardClass { .. }
        | Op::IsClassPoly { .. }
        | Op::ClassConst { .. }
        | Op::UpvalGet(_)
        | Op::LooseEq { .. }
        | Op::IsNullish { .. }
        | Op::IsArray { .. }
        | Op::TypeOfIs { .. }
        | Op::TypeOfSame { .. }
        | Op::CheckCoercible { .. }
        | Op::TailCallGuard { .. }
        | Op::CellGet { .. }
        | Op::ThisCheck { .. }
        | Op::InstanceOf { .. }
        | Op::Throw { .. }
        | Op::BailOnly { .. }
        | Op::JumpFinally { mode: JumpFinallyMode::LazyBackPoll, .. }
        | Op::HasProp { .. }
        | Op::TryArrSearch { .. }
        | Op::LenOf { .. }
        | Op::RegExpLitProbe { .. }
        | Op::ToNum { .. }
        | Op::StringFromChar { .. } => true,
        Op::GetPriv { ip, .. } => f
            .heap
            .and_then(|h| h.priv_lanes)
            .is_some_and(|p| p.lanes.contains_key(&(*ip as usize))),
        Op::RegExpMethod {
            op: crate::bytecode::RegExpMethod::Test,
            exec_mode: RegExpExecMode::Normal,
            argc: 1,
            ..
        } => true,
        #[cfg(not(feature = "safe-sandbox"))]
        Op::RegExpMethod {
            op: crate::bytecode::RegExpMethod::Replace,
            exec_mode: RegExpExecMode::Normal,
            argc: 2,
            arg0_v: Some(_),
            arg1_v: Some(_),
            ip,
            ..
        } => crate::vm::opt_d3_regexp_replace_nomatch_enabled() && !f.rx_lit_ips.contains(ip),
        Op::CallOut {
            ip,
            argc,
            lane: CallLane::Plain { .. },
            ..
        } => {
            #[cfg(not(feature = "safe-sandbox"))]
            if f.rx_lit_ips.contains(ip) {
                return false;
            }
            *argc <= 3 && f.captured.get(ip).is_none_or(|&cl| d3_captured_ok(cl, *argc))
        }
        Op::CallOut {
            argc,
            lane: CallLane::Method { intr, .. },
            ..
        } => match intr {
            None
            | Some(
                MethodIntr::Get
                | MethodIntr::Has
                | MethodIntr::IndexOf
                | MethodIntr::StrUnit(_)
                | MethodIntr::RegExpTest,
            ) => *argc <= 3,
            Some(MethodIntr::StrArrBuiltin(packed)) => {
                let sm = (*packed & 0xff) as u8;
                let am = ((*packed >> 16) & 0xff) as u8;
                (*argc == 0 && (matches!(sm, 6 | 16 | 17 | 19 | 20) || am == 2))
                    || (*argc == 1
                        && (matches!(sm, 2 | 8 | 9 | 10 | 13 | 15)
                            || matches!(am, 2 | 3 | 4 | 20 | 27)))
            }
            Some(MethodIntr::Substring(_)) => {
                matches!(*argc, 1 | 2) && super::opt_d3_substring_enabled()
            }
            Some(MethodIntr::FnCall(n)) => *n <= 4,
            _ => false,
        },
        Op::CallOut {
            lane: CallLane::Prop { .. },
            ..
        } => true,
        Op::MakeCell { fn_name, .. } => {
            super::opt_d3_make_cell_enabled()
                && !*fn_name
                && crate::heap::ready_objects_enabled()
        }
        Op::CellSet {
            cell,
            checked: false,
            ..
        } => {
            super::opt_d3_make_cell_enabled()
                && matches!(f.insts[*cell as usize].op, Op::MakeCell { .. })
        }
        Op::MakeClosure {
            ip, inlined_plan, ..
        } => d3_make_closure_ok(f, *ip, *inlined_plan),
        Op::MakeFunc { ip } => d3_make_func_ok(f, *ip),
        Op::Literal {
            plan_ptr,
            shape,
            count,
            ..
        } => d3_literal_ok(*plan_ptr, *shape, *count),
        Op::NewArrayLit { vals, .. } => d3_new_array_lit_ok(vals.len()),
        Op::NewObject { hint, .. } => d3_new_object_ok(*hint),
        Op::AddStrPure(..) => true,
        Op::AddT(a, b) => d3_add_t_ok(f, *a, *b),
        _ => false,
    }
}

fn d3_add_t_is_int(f: &Func, b: V) -> bool {
    match f.insts[b as usize].op {
        Op::Box(u) => f.insts[u as usize].rep == Rep::I32,
        Op::ConstTagged(bits) => Value::from_bits(bits).is_int(),
        _ => false,
    }
}

fn d3_add_t_ok(f: &Func, a: V, b: V) -> bool {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        if d3_add_t_is_int(f, b) {
            match f.insts[a as usize].op {
                Op::ConstTagged(bits) => Value::from_bits(bits).is_heap(),
                _ => true,
            }
        } else {
            super::opt_d3_mut_tail_enabled()
        }
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (f, a, b);
        false
    }
}

fn d3_literal_ok(plan_ptr: u64, shape: u32, count: u16) -> bool {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        if !crate::heap::ready_objects_enabled()
            || !crate::bytecode::plan_borrow_enabled()
            || shape == crate::shape::DICT
            || crate::heap::val_slab_class(count as usize).is_none()
        {
            return false;
        }
        // SAFETY: `plan_ptr` comes from `FuncProto::static_key_plans`, which outlives the VM.
        let plan = unsafe { &*(plan_ptr as *const crate::bytecode::StaticKeyPlan) };
        !plan.has_element_key()
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (plan_ptr, shape, count);
        false
    }
}

fn d3_new_array_lit_ok(len: usize) -> bool {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        crate::heap::ready_objects_enabled()
            && len <= crate::heap::READY_ARRAY_CAP
            && crate::heap::array_layout().is_some()
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = len;
        false
    }
}

fn d3_new_object_ok(hint: u16) -> bool {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        crate::heap::ready_objects_enabled()
            && crate::heap::val_slab_class((hint as usize).max(1)).is_some()
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = hint;
        false
    }
}

pub(super) fn d3_make_closure_ok(f: &Func, ip: u32, inlined_plan: Option<u32>) -> bool {
    f.plain_closure_plan(ip, inlined_plan).is_some_and(|p| {
        crate::heap::ready_objects_enabled()
            && crate::heap::closure_layout().is_some()
            && if p.is_vals {
                p.upvalues.len() <= crate::heap::INLINE_VAL_UPVALS_CAP
            } else {
                super::opt_d3_make_cell_enabled()
                    && p.upvalues.len()
                        <= if crate::heap::inline_upvals_wide_enabled() {
                            crate::heap::INLINE_UPVALS_CAP
                        } else {
                            3
                        }
            }
    })
}

fn d3_make_func_ok(f: &Func, ip: u32) -> bool {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        crate::heap::ready_objects_enabled()
            && crate::heap::func_layout().is_some()
            && f.plain_makefunc.contains_key(&ip)
    }
    #[cfg(feature = "safe-sandbox")]
    {
        let _ = (f, ip);
        false
    }
}

/// Result of resolving a method callee before invoking its D3 entry.
enum D3Resolve {
    /// Callee bits are in `rax`; tag check and `hot_mirror` FID load still needed.
    Dynamic,
    /// Dynamic path falls through with callee bits in `rax`; class-guard arm
    /// jumped to `lbl` with `(ecx = callee_idx, r10d = fid)` preloaded.
    KnownLabel(DynamicLabel),
    /// Proven class-guard arm already loaded `(ecx = callee_idx, r10d = fid)`
    /// with no dynamic fallthrough (skipping unreachable tag/`hot_mirror` code).
    KnownReady,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum D3Kind {
    None,
    /// Strictly side-effect-free D3 body: safe to invoke from both windowed
    /// callers and other pure D3 bodies (which may replay on a later deopt).
    Pure,
    /// Partial fast-path pure D3 body: pure on kept blocks, jumps to
    /// `d3_partial_deopt` on dropped cold branches and self-disarms
    /// `d3_table[func_id] = 0` after 12 consecutive cold-branch misses.
    PartialPure,
    /// Commit-tail mutating D3 body: every `Op::StoreSlot` has no deopting op
    /// (nor stress-checked frame state) reachable after it. Tagged with bit 0
    /// in `d3_table` so ONLY windowed callers (Tier O `CallOut`, `cross3_dyn`)
    /// call it and pure D3 callers reject it.
    CommitTailMut,
}

/// Conservative whitelist of Tier O ops that NEVER jump to `d3_deopt`, throw,
/// or invoke user JS inside a D3 body (provided `inst.fs.is_none()` so even
/// `ZIPP_OPT_DEOPT_EVERY` stress guards cannot fire after a committed store).
fn d3_op_never_deopts(op: &Op) -> bool {
    matches!(
        op,
        Op::ConstI32(_)
            | Op::ConstF64(_)
            | Op::ConstBool(_)
            | Op::ConstTagged(_)
            | Op::Param(_)
            | Op::Phi(_)
            | Op::I32ToF64(_)
            | Op::Box(_)
            | Op::F64Truthy(_)
            | Op::I32Truthy(_)
            | Op::TaggedTruthy(_)
            | Op::AddF(..)
            | Op::SubF(..)
            | Op::AddI(_, _, true)
            | Op::SubI(_, _, true)
            | Op::AddIK(_, _, true)
            | Op::MulF(..)
            | Op::DivF(..)
            | Op::NegF(_)
            | Op::Bit(..)
            | Op::UshrF(..)
            | Op::CmpF(..)
            | Op::CmpI(..)
            | Op::InRangeI(..)
            | Op::InBitmaskI(..)
            | Op::CmpB(..)
            | Op::NotB(_)
            | Op::StrictEqBits(..)
            | Op::IsAtomOrPrim(_)
            | Op::StrictEqAtom { .. }
            | Op::IsIdentityVal(_)
            | Op::StrictEqId { .. }
            | Op::StrictEqH(..)
            | Op::BitNotI(_)
            | Op::ImulI(..)
            | Op::ModF(..)
            | Op::MathF1(..)
            | Op::MathCall1(..)
            | Op::MathCall2(..)
            | Op::HotVals(_)
            | Op::TryShapeVals { .. }
            | Op::ReadD3EvictGen
            | Op::TryD3Target(_)
            | Op::LoadSlot { .. }
            | Op::StoreSlot { .. }
            | Op::TypeOfIs { .. }
            | Op::TypeOfSame { .. }
            | Op::IsFid { .. }
            | Op::IsClassPoly { .. }
            | Op::LenOf { .. }
            | Op::TryArrSearch { .. }
            | Op::CharCodeStr(_)
    )
}

/// Per-block backward reachability to `Term::Return(_)`. Any block with
/// `false` is a dead-end throw/bail path (e.g. `throw new Error(...)`) that
/// can never return normally, so D3 may replace the entire block with a
/// side-effect-free `jmp => d3_deopt` to the windowed body.
fn d3_can_return_blocks(f: &Func) -> Vec<bool> {
    let nb = f.blocks.len();
    let mut can_ret: Vec<bool> = f
        .blocks
        .iter()
        .map(|b| matches!(b.term, Term::Return(_)))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            if !can_ret[b]
                && f.blocks[b]
                    .term
                    .succs()
                    .any(|s| can_ret[s as usize])
            {
                can_ret[b] = true;
                changed = true;
            }
        }
    }
    can_ret
}

/// Partial fast-path D3 reachability: keep only blocks whose ops are strictly
/// replay-safe (`d3_op_ok`, no `StoreSlot`, and optionally no `CallOut`), then
/// intersect backward reachability to `Term::Return` with forward reachability
/// from block 0 (both restricted to kept blocks) so every dominator of every
/// kept block is also kept. Rejects any back-edge inside the kept fast path so
/// transient cold-branch deopts only ever replay O(1) straight-line checks.
fn d3_partial_pure_blocks(f: &Func, allow_calls: bool) -> Option<Vec<bool>> {
    // Only synthesize a partial fast-path D3 entry for small leaf-like bodies
    // (e.g. tokenizer character-state handlers, early-return guards): large
    // orchestrators (`parse()`, 100+ op functions) usually take their mutating
    // body and would pay double entry overhead on transient D3 deopts.
    let nb = f.blocks.len();
    let widened = !allow_calls
        && super::opt_d3_partial_wide_enabled()
        && (f.insts.len() > 64 || nb > 20);
    if widened {
        if f.insts.len() > 160 || nb > 56 {
            return None;
        }
        // Only widen for strictly acyclic bodies (e.g. token classifiers like
        // `getQuality` or single-char tokenizer states), never loop orchestrators.
        let has_loop = f.blocks.iter().enumerate().any(|(bi, b)| {
            b.term.succs().any(|s| s as usize <= bi)
        });
        if has_loop {
            return None;
        }
    } else if f.insts.len() > 64 || nb > 20 {
        return None;
    }
    let keep: Vec<bool> = f
        .blocks
        .iter()
        .map(|b| {
            b.insts.iter().all(|&v| {
                let op = &f.insts[v as usize].op;
                d3_op_ok(f, op)
                    && (allow_calls || !matches!(op, Op::CallOut { .. }))
            })
        })
        .collect();
    if !keep[0] {
        return None;
    }
    let mut can_ret: Vec<bool> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(bi, b)| keep[bi] && matches!(b.term, Term::Return(_)))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            if keep[b]
                && !can_ret[b]
                && f.blocks[b]
                    .term
                    .succs()
                    .any(|s| can_ret[s as usize])
            {
                can_ret[b] = true;
                changed = true;
            }
        }
    }
    if !can_ret[0] {
        return None;
    }
    let mut reach = vec![false; nb];
    reach[0] = true;
    for b in 0..nb {
        if !reach[b] {
            continue;
        }
        for s in f.blocks[b].term.succs() {
            let su = s as usize;
            if su <= b {
                // Back-edge in the live fast path: decline partial D3 so a
                // transient deopt can never replay a loop.
                return None;
            }
            if can_ret[su] {
                reach[su] = true;
            }
        }
    }
    let live: Vec<bool> = (0..nb).map(|b| can_ret[b] && reach[b]).collect();
    // Must still reach at least one `Term::Return` inside `live`.
    if !live
        .iter()
        .enumerate()
        .any(|(bi, &ok)| ok && matches!(f.blocks[bi].term, Term::Return(_)))
    {
        return None;
    }
    Some(live)
}

fn d3_is_captured_push(f: &Func, op: &Op) -> bool {
    let Op::CallOut {
        ip,
        argc: 1,
        lane:
            CallLane::Plain {
                this_v: Some(_),
                args_v: [Some(_), ..],
                ..
            },
        ..
    } = op
    else {
        return false;
    };
    let Some(heap) = f.heap.as_ref() else {
        return false;
    };
    heap.push_intrinsic_bits != 0
        && matches!(
            f.captured.get(ip),
            Some(&super::super::inline::CapturedLane::Direct { bits, helper, .. })
                if helper == heap.array_push && bits == heap.push_intrinsic_bits
        )
}

fn d3_is_mut_op(f: &Func, op: &Op) -> bool {
    matches!(
        op,
        Op::StoreSlot { .. }
            | Op::SetPropShape { .. }
            | Op::SetPropPoly { .. }
            | Op::StoreSlotOrSlow { .. }
            | Op::SetIndex { .. }
    ) || (!f.upval_vals && matches!(op, Op::UpvalSet(..)))
        || (super::opt_d3_push_pop_enabled()
            && matches!(
                op,
                Op::CallOut {
                    argc: 1,
                    lane: CallLane::Method {
                        intr: Some(MethodIntr::Push),
                        ..
                    },
                    ..
                } | Op::CallOut {
                    argc: 0,
                    lane: CallLane::Method {
                        intr: Some(MethodIntr::Pop),
                        ..
                    },
                    ..
                }
            ))
        || (super::opt_d3_captured_push_enabled() && d3_is_captured_push(f, op))
}

pub(super) fn d3_op_never_deopts_pub(op: &Op) -> bool {
    d3_op_never_deopts(op)
}

/// True when `f` has `d3_proto_ok`, `param_count <= 3`, at least one mutating
/// op in `d3_can_return_blocks(f)`, and zero unsupported D3 ops in those blocks
/// (so hoisting pre-store guards can unlock `D3Kind::CommitTailMut`).
pub(super) fn d3_ops_eligible_for_commit_tail(f: &Func) -> bool {
    if !f.d3_proto_ok || f.param_count > 3 || f.blocks.is_empty() {
        return false;
    }
    let can_ret = d3_can_return_blocks(f);
    if can_ret.is_empty() || !can_ret[0] {
        return false;
    }
    let mut has_mut = false;
    for (bi, b) in f.blocks.iter().enumerate() {
        if !can_ret[bi] {
            continue;
        }
        for &v in &b.insts {
            let op = &f.insts[v as usize].op;
            if d3_is_mut_op(f, op) {
                has_mut = true;
            } else if !d3_op_ok(f, op) {
                return false;
            }
        }
    }
    has_mut
}

fn d3_inst_may_deopt(f: &Func, v: V) -> bool {
    let inst = &f.insts[v as usize];
    inst.fs.is_some() || !d3_op_never_deopts(&inst.op)
}

fn d3_succ_deopts(term: &Term, can_deopt: &[bool]) -> bool {
    match term {
        Term::Jump(t) => can_deopt[*t as usize],
        Term::Branch { t, f, .. } => can_deopt[*t as usize] || can_deopt[*f as usize],
        Term::Switch { targets, default, .. } => {
            can_deopt[*default as usize]
                || targets.iter().flatten().any(|&t| can_deopt[t as usize])
        }
        Term::Return(_) | Term::Exit => false,
    }
}

fn d3_compute_can_deopt(f: &Func, kept: &[bool]) -> Vec<bool> {
    let nb = f.blocks.len();
    let mut can_deopt: Vec<bool> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(bi, b)| !kept[bi] || b.insts.iter().any(|&v| d3_inst_may_deopt(f, v)))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            if !can_deopt[b] && d3_succ_deopts(&f.blocks[b].term, &can_deopt) {
                can_deopt[b] = true;
                changed = true;
            }
        }
    }
    can_deopt
}

fn d3_commit_tail_ops_ok(f: &Func, kept: &[bool], can_deopt: &[bool]) -> bool {
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept[bi] {
            continue;
        }
        if let Some(pos) = b
            .insts
            .iter()
            .position(|&v| d3_is_mut_op(f, &f.insts[v as usize].op))
        {
            if b.insts[pos + 1..].iter().any(|&v| d3_inst_may_deopt(f, v))
                || d3_succ_deopts(&b.term, can_deopt)
            {
                return false;
            }
        }
    }
    true
}

fn d3_val_is_non_heap_atom(f: &Func, v: V) -> bool {
    let inst = &f.insts[v as usize];
    if matches!(inst.rep, Rep::I32 | Rep::F64 | Rep::Bool) {
        return true;
    }
    match inst.op {
        Op::ConstI32(_) | Op::ConstF64(_) | Op::ConstBool(_) => true,
        Op::ConstTagged(bits) => !Value::from_bits(bits).is_heap(),
        Op::Box(u) => matches!(f.insts[u as usize].rep, Rep::I32 | Rep::F64 | Rep::Bool),
        _ => false,
    }
}

fn d3_val_is_non_heap(f: &Func, v: V) -> bool {
    if d3_val_is_non_heap_atom(f, v) {
        return true;
    }
    if let Op::Phi(inputs) = &f.insts[v as usize].op {
        return !inputs.is_empty()
            && inputs.iter().all(|&u| u == v || d3_val_is_non_heap_atom(f, u));
    }
    false
}

fn d3_is_undoable_non_heap_store(f: &Func, op: &Op) -> Option<u32> {
    match *op {
        Op::StoreSlot { val, slot, .. }
        | Op::SetPropShape { val, slot, .. }
        | Op::StoreSlotOrSlow { val, slot, .. }
            if d3_val_is_non_heap(f, val) =>
        {
            Some(slot)
        }
        _ => None,
    }
}

fn d3_is_js_callout(op: &Op) -> bool {
    matches!(
        op,
        Op::CallOut {
            lane: CallLane::Plain { .. }
                | CallLane::Method {
                    intr: None | Some(MethodIntr::FnCall(_)),
                    ..
                },
            ..
        }
    )
}

fn d3_is_non_d3_callout(op: &Op) -> bool {
    matches!(
        op,
        Op::CallOut {
            lane: CallLane::Plain { d3_probe: false, .. }
                | CallLane::Method {
                    intr: None | Some(MethodIntr::FnCall(_)),
                    d3_probe: false,
                    ..
                },
            ..
        }
    )
}

/// Collect pre-deopt non-heap property stores `(inst_v, slot)` that can be
/// rolled back in reverse topological order on any D3 deopt. Returns
/// `Some(Vec::new())` when no rollback is needed (`d3_commit_tail_ops_ok`),
/// `Some(undo)` when `1..=4` undoable stores cover every pre-deopt mutation on
/// an acyclic kept CFG with no `d3_probe: false` or mid-body JS calls, or
/// `None` otherwise.
fn d3_collect_undo_stores(
    f: &Func,
    kept: &[bool],
    can_deopt: &[bool],
    allow_undo: bool,
) -> Option<Vec<(V, u32)>> {
    if d3_commit_tail_ops_ok(f, kept, can_deopt) {
        return Some(Vec::new());
    }
    if !allow_undo || !super::opt_d3_undo_store_enabled() {
        return None;
    }
    // Require kept CFG edges to be strictly forward (`su > bi`) so `0..nb` is
    // a topological order and each undoable store executes at most once per
    // D3 invocation.
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept[bi] {
            continue;
        }
        for s in b.term.succs() {
            let su = s as usize;
            if kept[su] && su <= bi {
                return None;
            }
        }
    }
    let mut undo: Vec<(V, u32)> = Vec::new();
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept[bi] {
            continue;
        }
        let succ_deopts = d3_succ_deopts(&b.term, can_deopt);
        for (pos, &v) in b.insts.iter().enumerate() {
            let op = &f.insts[v as usize].op;
            let deopt_after =
                succ_deopts || b.insts[pos + 1..].iter().any(|&u| d3_inst_may_deopt(f, u));
            let is_captured_builtin = super::opt_d3_partial_prune_mut_enabled()
                && ((super::opt_d3_captured_push_enabled() && d3_is_captured_push(f, op))
                    || matches!(
                        op,
                        Op::CallOut {
                            ip,
                            argc,
                            lane: CallLane::Plain { .. },
                            ..
                        } if *argc <= 3
                            && f.captured.get(ip).is_some_and(|&cl| d3_captured_ok(cl, *argc))
                    ));
            // Reject known non-D3 calls and mid-body JS calls (non-commit-tail
            // JS calls cannot call `d3-mut` callees and would frequently deopt
            // after running an undoable store, wasting rollback + taint work).
            if !is_captured_builtin
                && (d3_is_non_d3_callout(op) || (deopt_after && d3_is_js_callout(op)))
            {
                return None;
            }
            if !d3_is_mut_op(f, op) || !deopt_after {
                continue;
            }
            let slot = d3_is_undoable_non_heap_store(f, op)?;
            if undo.len() >= 4 {
                return None;
            }
            undo.push((v, slot));
        }
    }
    Some(undo)
}

fn d3_callout_calls_mut(f: &Func, op: &Op) -> bool {
    if f.d3_mut_callees.is_empty() {
        return false;
    }
    let Op::CallOut { ip, lane, .. } = op else {
        return false;
    };
    match lane {
        CallLane::Method { intr: None, .. } => {
            if f.class_read
                .get(ip)
                .is_some_and(|cl| f.d3_mut_callees.contains(&cl.fid))
            {
                return true;
            }
            if let Some(cs) = f.cross.get(ip) {
                if cs
                    .cross3m
                    .is_some_and(|m| f.d3_mut_callees.contains(&m.fid))
                    || cs
                        .cross3
                        .iter()
                        .any(|arm| f.d3_mut_callees.contains(&arm.fid))
                {
                    return true;
                }
            }
            false
        }
        CallLane::Plain { .. } => f.cross.get(ip).is_some_and(|cs| {
            cs.cross3
                .iter()
                .any(|arm| f.d3_mut_callees.contains(&arm.fid))
        }),
        _ => false,
    }
}

fn d3_has_commit_tail_mut_callee(f: &Func, kept: &[bool]) -> bool {
    if f.d3_mut_callees.is_empty() {
        return false;
    }
    let can_deopt = d3_compute_can_deopt(f, kept);
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept[bi] || d3_succ_deopts(&b.term, &can_deopt) {
            continue;
        }
        for (pos, &v) in b.insts.iter().enumerate() {
            if d3_callout_calls_mut(f, &f.insts[v as usize].op)
                && !b.insts[pos + 1..].iter().any(|&u| d3_inst_may_deopt(f, u))
            {
                return true;
            }
        }
    }
    false
}

/// Partial fast-path `CommitTailMut` D3 reachability: keep blocks whose ops
/// are `d3_op_ok || d3_is_mut_op` (excluding known-non-D3 `d3_probe: false`
/// calls and blocks that mutate before a later deopting op), intersect
/// forward/backward reachability (no back-edges), require at least one kept
/// `d3_is_mut_op`, and verify no deopting or pruned block is reachable after
/// any mutating op.
fn d3_partial_commit_tail_blocks(
    f: &Func,
    allow_undo: bool,
) -> Option<(Vec<bool>, Vec<(V, u32)>)> {
    if !super::opt_d3_mut_tail_enabled() {
        return None;
    }
    let nb = f.blocks.len();
    if f.insts.len() > 256 || nb > 64 {
        return None;
    }
    let undo_ok = allow_undo && super::opt_d3_undo_store_enabled();
    let prune_mut = super::opt_d3_partial_prune_mut_enabled();
    let mut keep: Vec<bool> = f
        .blocks
        .iter()
        .map(|b| {
            let mut saw_mut = false;
            for &v in &b.insts {
                let op = &f.insts[v as usize].op;
                let is_captured_builtin = prune_mut
                    && ((super::opt_d3_captured_push_enabled() && d3_is_captured_push(f, op))
                        || matches!(
                            op,
                            Op::CallOut {
                                ip,
                                argc,
                                lane: CallLane::Plain { .. },
                                ..
                            } if *argc <= 3
                                && f.captured.get(ip).is_some_and(|&cl| d3_captured_ok(cl, *argc))
                        ));
                if !is_captured_builtin
                    && matches!(
                        op,
                        Op::CallOut {
                            lane: CallLane::Plain { d3_probe: false, .. }
                                | CallLane::Method {
                                    intr: None | Some(MethodIntr::FnCall(_)),
                                    d3_probe: false,
                                    ..
                                },
                            ..
                        }
                    )
                {
                    return false;
                }
                if saw_mut && d3_inst_may_deopt(f, v) {
                    return false;
                }
                if d3_is_mut_op(f, op) {
                    if !(undo_ok && d3_is_undoable_non_heap_store(f, op).is_some()) {
                        saw_mut = true;
                    }
                } else if !d3_op_ok(f, op) {
                    return false;
                }
            }
            true
        })
        .collect();
    loop {
        if !keep[0] {
            return None;
        }
        let mut can_ret: Vec<bool> = f
            .blocks
            .iter()
            .enumerate()
            .map(|(bi, b)| keep[bi] && matches!(b.term, Term::Return(_)))
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..nb).rev() {
                if keep[b]
                    && !can_ret[b]
                    && f.blocks[b]
                        .term
                        .succs()
                        .any(|s| can_ret[s as usize])
                {
                    can_ret[b] = true;
                    changed = true;
                }
            }
        }
        if !can_ret[0] {
            return None;
        }
        let mut reach = vec![false; nb];
        reach[0] = true;
        for b in 0..nb {
            if !reach[b] {
                continue;
            }
            for s in f.blocks[b].term.succs() {
                let su = s as usize;
                if undo_ok {
                    if can_ret[su] {
                        if su <= b {
                            return None;
                        }
                        reach[su] = true;
                    }
                } else {
                    if su <= b {
                        return None;
                    }
                    if can_ret[su] {
                        reach[su] = true;
                    }
                }
            }
        }
        let live: Vec<bool> = (0..nb).map(|b| can_ret[b] && reach[b]).collect();
        let live_blocks = live.iter().filter(|&&ok| ok).count();
        let live_insts: usize = live
            .iter()
            .enumerate()
            .filter(|&(_, &ok)| ok)
            .map(|(bi, _)| f.blocks[bi].insts.len())
            .sum();
        let (max_blocks, max_insts) = if undo_ok { (32, 96) } else { (20, 64) };
        if live_blocks > max_blocks || live_insts > max_insts {
            return None;
        }
        if !live
            .iter()
            .enumerate()
            .any(|(bi, &ok)| ok && matches!(f.blocks[bi].term, Term::Return(_)))
        {
            return None;
        }
        let has_mut = live.iter().enumerate().any(|(bi, &ok)| {
            ok && f.blocks[bi]
                .insts
                .iter()
                .any(|&v| d3_is_mut_op(f, &f.insts[v as usize].op))
        });
        if !has_mut {
            return None;
        }
        let can_deopt = d3_compute_can_deopt(f, &live);
        if let Some(undo) = d3_collect_undo_stores(f, &live, &can_deopt, undo_ok) {
            return Some((live, undo));
        }
        if !prune_mut {
            return None;
        }
        // Drop cold non-entry mutating blocks whose successor can deopt
        // (e.g. `if (last.type === Descendant) tokens.pop();` before a
        // deopting `tokens.length` check and commit-tail `push`) and retry.
        let mut pruned = false;
        for bi in 1..nb {
            if !live[bi] || !d3_succ_deopts(&f.blocks[bi].term, &can_deopt) {
                continue;
            }
            let has_blocking_mut = f.blocks[bi].insts.iter().any(|&v| {
                let op = &f.insts[v as usize].op;
                d3_is_mut_op(f, op)
                    && !(undo_ok && d3_is_undoable_non_heap_store(f, op).is_some())
            });
            if has_blocking_mut {
                keep[bi] = false;
                pruned = true;
            }
        }
        if !pruned {
            return None;
        }
    }
}

fn d3_eligibility(f: &Func) -> (D3Kind, Vec<bool>, bool, Vec<(V, u32)>) {
    #[cfg(not(feature = "safe-sandbox"))]
    if !f.virt_obj_stacks.is_empty() {
        return (D3Kind::None, Vec::new(), false, Vec::new());
    }
    if !f.d3_proto_ok || f.param_count > 3 || f.blocks.is_empty() {
        return (D3Kind::None, Vec::new(), false, Vec::new());
    }
    let can_ret = d3_can_return_blocks(f);
    if !can_ret[0] {
        return (D3Kind::None, Vec::new(), false, Vec::new());
    }
    let is_mut_op = |op: &Op| d3_is_mut_op(f, op);
    let mut has_store_slot = false;
    let mut has_unsupported = false;
    let mut has_callout = false;
    for (bi, b) in f.blocks.iter().enumerate() {
        if !can_ret[bi] {
            continue;
        }
        for &v in &b.insts {
            let op = &f.insts[v as usize].op;
            if is_mut_op(op) {
                has_store_slot = true;
            } else if !d3_op_ok(f, op) {
                has_unsupported = true;
                break;
            } else if matches!(op, Op::CallOut { .. }) {
                has_callout = true;
            }
        }
        if has_unsupported {
            break;
        }
    }
    if !has_unsupported && !has_store_slot {
        if has_callout
            && super::opt_d3_mut_tail_enabled()
            && d3_has_commit_tail_mut_callee(f, &can_ret)
        {
            return (D3Kind::CommitTailMut, can_ret, false, Vec::new());
        }
        return (D3Kind::Pure, can_ret, false, Vec::new());
    }
    if !has_unsupported && has_store_slot {
        let can_deopt = d3_compute_can_deopt(f, &can_ret);
        if d3_commit_tail_ops_ok(f, &can_ret, &can_deopt) {
            // If a commit-tail mutating body also has cold JS calls (e.g.
            // tokenizer `stateText` calling `this.cbs.ontext` on `<`), any
            // non-D3 call would permanently taint `JIT_D3_TAINTED` on its
            // first hit. Prefer a call-free pure fast path when one exists!
            if has_callout {
                if let Some(fast) = d3_partial_pure_blocks(f, false) {
                    return (D3Kind::PartialPure, fast, true, Vec::new());
                }
            }
            return (D3Kind::CommitTailMut, can_ret, false, Vec::new());
        }
    }
    if let Some(fast) = d3_partial_pure_blocks(f, false) {
        return (D3Kind::PartialPure, fast, true, Vec::new());
    }
    if let Some((fast, undo)) = d3_partial_commit_tail_blocks(f, false) {
        return (D3Kind::CommitTailMut, fast, true, undo);
    }
    if let Some(fast) = d3_partial_pure_blocks(f, true) {
        if super::opt_d3_mut_tail_enabled() && d3_has_commit_tail_mut_callee(f, &fast) {
            return (D3Kind::CommitTailMut, fast, true, Vec::new());
        }
        return (D3Kind::PartialPure, fast, true, Vec::new());
    }
    // Strictly additive fallback: never downgrades an already-eligible Pure /
    // PartialPure / zero-undo CommitTailMut body.
    if super::opt_d3_undo_store_enabled() {
        if !has_unsupported && has_store_slot {
            let can_deopt = d3_compute_can_deopt(f, &can_ret);
            if let Some(undo) = d3_collect_undo_stores(f, &can_ret, &can_deopt, true) {
                return (D3Kind::CommitTailMut, can_ret, false, undo);
            }
        }
        if let Some((fast, undo)) = d3_partial_commit_tail_blocks(f, true) {
            return (D3Kind::CommitTailMut, fast, true, undo);
        }
    }
    (D3Kind::None, Vec::new(), false, Vec::new())
}

pub(crate) fn d3_reject_reason(f: &Func) -> String {
    if !f.d3_proto_ok {
        return "proto".to_string();
    }
    if f.param_count > 3 {
        return format!("params={}", f.param_count);
    }
    let can_ret = d3_can_return_blocks(f);
    if can_ret.is_empty() || !can_ret[0] {
        return "no-return".to_string();
    }
    let is_mut_op = |op: &Op| d3_is_mut_op(f, op);
    let mut saw_store_slot = false;
    for (bi, b) in f.blocks.iter().enumerate() {
        if !can_ret[bi] {
            continue;
        }
        for &v in &b.insts {
            let inst = &f.insts[v as usize];
            if is_mut_op(&inst.op) {
                saw_store_slot = true;
                continue;
            }
            if !d3_op_ok(f, &inst.op) {
                return match &inst.op {
                    Op::CallOut { ip, argc, lane: CallLane::Plain { .. }, .. } => {
                        if let Some(cl) = f.captured.get(ip) {
                            format!("CallCaptured({cl:?},argc={argc})")
                        } else {
                            format!("CallPlain(argc={argc})")
                        }
                    }
                    Op::CallOut { argc, lane: CallLane::Method { intr, .. }, .. } => format!("CallMethod(argc={argc},intr={intr:?})"),
                    Op::CallOut { lane: CallLane::SetProp { .. }, .. } => "CallSetProp".to_string(),
                    Op::CallOut { lane: CallLane::Computed { .. }, .. } => "CallComputed".to_string(),
                    Op::CallOut { lane: CallLane::None, .. } => "CallNone".to_string(),
                    other => {
                        let s = format!("{other:?}");
                        s.split(['(', '{', ' ']).next().unwrap_or("op").to_string()
                    }
                };
            }
        }
    }
    if saw_store_slot {
        return "StoreSlot(pre-deopt)".to_string();
    }
    "disabled".to_string()
}

fn d3_op_makes_call(f: &Func, op: &Op) -> bool {
    matches!(
        op,
        Op::CallOut { .. }
            | Op::StoreSlot { .. }
            | Op::SetPropShape { .. }
            | Op::SetPropPoly { .. }
            | Op::StoreSlotOrSlow { .. }
            | Op::SetIndex { .. }
            | Op::CellSet { .. }
            | Op::MakeClosure { .. }
            | Op::Literal { .. }
            | Op::NewArrayLit { .. }
            | Op::LoadGlobalSlow { .. }
            | Op::LoadGlobalOrUndefSlow { .. }
            | Op::RegExpMethod { .. }
            | Op::RegExpLitProbe { .. }
            | Op::ToNum { .. }
            | Op::StrictEqH(..)
            | Op::StrictEqId { .. }
            | Op::StrictEqAtom { .. }
            | Op::TaggedTruthy(_)
            | Op::LooseEq { .. }
            | Op::IsArray { .. }
            | Op::InstanceOf { .. }
            | Op::GetPropShape {
                slow: PropSlow::Top { .. } | PropSlow::InlineMega { .. },
                ..
            }
            | Op::LoadSlotOrSlow {
                slow: PropSlow::Top { .. } | PropSlow::InlineMega { .. },
                ..
            }
            | Op::GetPropPoly {
                slow: PropSlow::Top { .. } | PropSlow::InlineMega { .. },
                ..
            }
            | Op::InlineMegaGetProp { .. }
            | Op::Length { .. }
            | Op::CharCodeStr(_)
            | Op::GuardCharCodeStr(_)
            | Op::CharCodeAt { .. }
            | Op::GetIndex { .. }
            | Op::HasProp { .. }
        | Op::TryArrSearch { .. }
            | Op::LenOf { .. }
            | Op::TypeOfIs { .. }
            | Op::TypeOfSame { .. }
            | Op::ModF(..)
            | Op::MathCall1(..)
            | Op::MathCall2(..)
            | Op::CmpT(..)
    ) || matches!(op, Op::AddT(_, b) if !d3_add_t_is_int(f, *b))
      || matches!(op, Op::AddStrPure(..))
}

/// Step 51A: detect single-preheader natural loops (`preheader < header`,
/// `preheader.term == Jump(header)`, 2 predecessors) containing only pure
/// non-calling/non-GC/non-detaching ops plus `Rep::I32 | Rep::F64` integer-keyed
/// `Op::GetIndex { ta: Some(k), .. }` with loop-invariant `obj`.
fn compute_ta_hoist_plan(
    f: &Func,
    a: &Alloc,
    ta_base: i32,
    d3_can_ret: Option<&[bool]>,
) -> (Vec<(usize, Vec<(u8, V)>)>, Vec<bool>) {
    if !super::opt_ta_hoist_enabled() || f.ta_records == 0 || ta_base == 0 || f.blocks.len() < 2 {
        return (Vec::new(), Vec::new());
    }
    let nb = f.blocks.len();
    let nv = f.insts.len();
    let mut def_block = vec![usize::MAX; nv];
    for (bi, blk) in f.blocks.iter().enumerate() {
        for &v in &blk.insts {
            def_block[v as usize] = bi;
        }
    }
    let mut claimed = vec![false; nb];
    let mut preheaders: Vec<(usize, Vec<(u8, V)>)> = Vec::new();
    let mut pinned_insts: Vec<bool> = Vec::new();
    let mut body = vec![false; nb];
    let mut work: Vec<usize> = Vec::new();
    for hi in 1..nb {
        if claimed[hi] {
            continue;
        }
        let hpreds = &f.blocks[hi].preds;
        if hpreds.len() != 2 {
            continue;
        }
        let (p0, p1) = (hpreds[0] as usize, hpreds[1] as usize);
        let (pre, latch) = if p0 < hi && p1 >= hi {
            (p0, p1)
        } else if p1 < hi && p0 >= hi {
            (p1, p0)
        } else {
            continue;
        };
        if !matches!(f.blocks[pre].term, Term::Jump(t) if t as usize == hi) {
            continue;
        }
        if d3_can_ret.is_some_and(|cr| !cr[pre] || !cr[hi]) {
            continue;
        }
        if preheaders.iter().any(|&(pb, _)| pb == pre) {
            continue;
        }
        body.fill(false);
        body[hi] = true;
        work.clear();
        if !body[latch] {
            body[latch] = true;
            work.push(latch);
        }
        let mut natural = true;
        while let Some(cur) = work.pop() {
            if cur == 0 || claimed[cur] || f.blocks[cur].preds.is_empty() {
                natural = false;
                break;
            }
            for &pr in &f.blocks[cur].preds {
                let pri = pr as usize;
                if !body[pri] {
                    if pri == 0 || claimed[pri] {
                        natural = false;
                        break;
                    }
                    body[pri] = true;
                    work.push(pri);
                }
            }
            if !natural {
                break;
            }
        }
        if !natural {
            continue;
        }
        // Check every op inside reachable blocks of `body`.
        let mut items: Vec<(u8, V)> = Vec::new();
        let mut get_vs: Vec<V> = Vec::new();
        let mut safe = true;
        'scan: for bi in 0..nb {
            if !body[bi] || d3_can_ret.is_some_and(|cr| !cr[bi]) {
                continue;
            }
            for &v in &f.blocks[bi].insts {
                let inst = &f.insts[v as usize];
                match inst.op {
                    Op::ConstI32(_)
                    | Op::ConstF64(_)
                    | Op::ConstBool(_)
                    | Op::ConstTagged(_)
                    | Op::Param(_)
                    | Op::Phi(_)
                    | Op::I32ToF64(_)
                    | Op::TaggedToF64(_)
                    | Op::F64ToI32(_)
                    | Op::TaggedToI32(_)
                    | Op::TaggedToI32Exact(_)
                    | Op::UshrI(..)
                    | Op::Box(_)
                    | Op::I32Truthy(_)
                    | Op::F64Truthy(_)
                    | Op::AddF(..)
                    | Op::SubF(..)
                    | Op::MulF(..)
                    | Op::DivF(..)
                    | Op::NegF(_)
                    | Op::AddI(..)
                    | Op::SubI(..)
                    | Op::AddIK(..)
                    | Op::ImulI(..)
                    | Op::Bit(..)
                    | Op::BitNotI(_)
                    | Op::UshrF(..)
                    | Op::CmpF(..)
                    | Op::CmpI(..)
                    | Op::InRangeI(..)
                    | Op::InBitmaskI(..)
                    | Op::CmpB(..)
                    | Op::NotB(_)
                    | Op::StrictEqBits(..)
                    | Op::IsNullish { .. }
                    | Op::TypeOfIs { .. } => {}
                    Op::GetIndex {
                        obj,
                        key,
                        ta: Some(k),
                        ..
                    } if matches!(inst.rep, Rep::I32 | Rep::F64)
                        && f.insts[key as usize].rep == Rep::I32
                        && f.insts[obj as usize].rep == Rep::Tagged
                        && !matches!(a.loc[obj as usize], Loc::Slot(u32::MAX)) =>
                    {
                        let db = def_block[obj as usize];
                        if db == usize::MAX || body[db] {
                            safe = false;
                            break 'scan;
                        }
                        if let Some(&(_, prev_obj)) = items.iter().find(|&&(tk, _)| tk == k) {
                            if prev_obj != obj {
                                safe = false;
                                break 'scan;
                            }
                        } else {
                            items.push((k, obj));
                        }
                        get_vs.push(v);
                    }
                    _ => {
                        safe = false;
                        break 'scan;
                    }
                }
            }
        }
        if safe && !items.is_empty() {
            for bi in 0..nb {
                if body[bi] {
                    claimed[bi] = true;
                }
            }
            if pinned_insts.is_empty() {
                pinned_insts.resize(nv, false);
            }
            for v in get_vs {
                pinned_insts[v as usize] = true;
            }
            preheaders.push((pre, items));
        }
    }
    (preheaders, pinned_insts)
}

fn d3_makes_any_call(f: &Func, can_ret: &[bool]) -> bool {
    f.blocks
        .iter()
        .enumerate()
        .filter(|&(bi, _)| can_ret[bi])
        .any(|(_, b)| b.insts.iter().any(|&v| d3_op_makes_call(f, &f.insts[v as usize].op)))
}

/// Allocate `bytes` on `rsp` in a Tier O prologue, probing each 4 KiB page
/// downward when `bytes >= 4096` so Windows' lazy-commit stack guard page
/// (4 KiB initial commit) commits every page instead of raising
/// `STATUS_ACCESS_VIOLATION` (`0xC0000005`). `rax` is caller-saved and dead at
/// both Tier O entry prologues.
fn emit_sub_rsp(ops: &mut crate::codegen::X64Asm, bytes: i32) {
    if bytes <= 0 {
        return;
    }
    if bytes >= 4096 {
        let pages = bytes / 4096;
        let rem = bytes % 4096;
        if pages <= 4 {
            for _ in 0..pages {
                dynasm!(ops
                    ; sub rsp, 4096
                    ; test DWORD [rsp], r11d
                );
            }
        } else {
            let probe_loop = ops.new_dynamic_label();
            dynasm!(ops
                ; mov r11d, pages
                ; => probe_loop
                ; sub rsp, 4096
                ; test DWORD [rsp], r11d
                ; dec r11d
                ; jnz => probe_loop
            );
        }
        if rem > 0 {
            dynasm!(ops
                ; sub rsp, rem
                ; test DWORD [rsp], r11d
            );
        }
        return;
    }
    dynasm!(ops ; sub rsp, bytes);
}

#[cold]
pub(crate) fn emit(
    f: &Func,
    a: &Alloc,
    prop_key_ids: &[u32],
    shared: &super::super::proto_mem::SharedStubAddrs,
) -> Option<(JitFn, u64, u8, bool)> {
    let mut ops = crate::codegen::new_x64_body_asm(f.states.len());
    let block_labels: Vec<DynamicLabel> = f.blocks.iter().map(|_| ops.new_dynamic_label()).collect();
    let stubs: Vec<DynamicLabel> = f.states.iter().map(|_| ops.new_dynamic_label()).collect();
    let stub_used = vec![false; f.states.len()];
    let epilogue = ops.new_dynamic_label();
    // The callee-saved registers and volatile allocator registers the allocation used.
    let mut gpr_saves: Vec<u8> = Vec::new();
    let mut xmm_saves: Vec<u8> = Vec::new();
    let (mut uses_r8, mut uses_r9, mut uses_x4, mut uses_x5) = (false, false, false, false);
    for l in &a.loc {
        match *l {
            Loc::Gpr(8) => uses_r8 = true,
            Loc::Gpr(9) => uses_r9 = true,
            Loc::Xmm(4) => uses_x4 = true,
            Loc::Xmm(5) => uses_x5 = true,
            Loc::Gpr(r) if [5, 6, 12, 13, 14, 15].contains(&r) && !gpr_saves.contains(&r) => gpr_saves.push(r),
            Loc::Xmm(r) if r >= 6 && !xmm_saves.contains(&r) => xmm_saves.push(r),
            _ => {}
        }
    }
    let has_ic_probe = !f.ic_sites.is_empty()
        && f.insts.iter().any(|inst| {
            matches!(
                inst.op,
                Op::CallOut {
                    lane: CallLane::Prop { .. } | CallLane::SetProp { .. },
                    ..
                }
            )
        });
    let save_ic_r13 = if has_ic_probe && !gpr_saves.contains(&13) {
        gpr_saves.push(13);
        false
    } else {
        true
    };
    let save_ic_r14 = if has_ic_probe && !gpr_saves.contains(&14) {
        gpr_saves.push(14);
        false
    } else {
        true
    };
    gpr_saves.sort_unstable();
    xmm_saves.sort_unstable();
    let pushes = 2 + gpr_saves.len() as i32;
    let xmm_area = 16 * xmm_saves.len() as i32;
    let vol_save = OUT_AREA + xmm_area;
    let vol_area = if uses_r8 || uses_r9 || uses_x4 || uses_x5 {
        VOL_SAVE_AREA
    } else {
        0
    };
    let window_predicate = if super::opt_d3_enabled() && super::stress_every() == 0
        && !cfg!(feature = "safe-sandbox")
    {
        predicate_chain(f).map(|p| (p.lhs_up, p.rhs_up, p.right, vol_save + vol_area))
    } else {
        None
    };
    let window_self = (window_predicate.is_some() && f.d3_proto_ok && !f.lazy_ff
        && (f.is_strict || f.lexical_this) && f.inlined_callees.is_empty()
        && !f.cross.is_empty() && Em::can_cross3_dyn() && super::super::cross3_self_enabled()
        && super::super::cross3_act_free_enabled() && window_self_call())
        .then(|| (ops.new_dynamic_label(), ops.new_dynamic_label()));
    let walk = window_self.and_then(|_| window_walk_plan(f, a));
    let predicate_bytes = if window_predicate.is_some() { 16 } else { 0 };
    let bail_off = vol_save + vol_area + predicate_bytes + if walk.is_some() { 8 } else { 0 };
    let slot_base = bail_off + 8;
    let ta_base = slot_base + 8 * a.slots as i32;
    let c3 = ta_base + TA_RECORD * i32::from(f.ta_records);
    let has_d3_method_probe = super::opt_d3_enabled()
        && f.insts.iter().any(|inst| {
            matches!(
                inst.op,
                Op::CallOut {
                    argc,
                    lane: CallLane::Method {
                        intr: None,
                        d3_probe: true,
                        ..
                    },
                    ..
                } if argc <= 3
            )
        });
    let mut frame = c3
        + if f.cross.is_empty() && f.ic_sites.is_empty() && f.class_read.is_empty() && !has_d3_method_probe {
            0
        } else {
            C3_SCRATCH
        };
    #[cfg(not(feature = "safe-sandbox"))]
    let (virt_stack_base, flat_scratch_off) = if f.virt_obj_stacks.is_empty() {
        (0, 0)
    } else {
        let vsb = frame;
        let fso = vsb + 8 * f.virt_obj_stacks.len() as i32;
        frame = fso + 128;
        (vsb, fso)
    };
    if (8 + 8 * pushes + frame) % 16 != 0 {
        frame += 8;
    }
    if let Some((entry, direct)) = window_self {
        // emit_cross3_self_call carries the guarded index in r10d,
        // including after growing the window. The ordinary entry supplies
        // the same low word via the current activation's upvalue mirror.
        dynasm!(ops
            ; => entry
            ; mov r10, [r8 + crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32]
            ; => direct
        );
    }
    dynasm!(ops
        ; push rbx
        ; push rdi
    );
    for &r in &gpr_saves {
        dynasm!(ops ; push Rq(r));
    }
    emit_sub_rsp(&mut ops, frame);
    for (k, &x) in xmm_saves.iter().enumerate() {
        let off = OUT_AREA + 16 * k as i32;
        dynasm!(ops ; movdqu [rsp + off], Rx(x));
    }
    dynasm!(ops
        ; mov rbx, rcx
        ; mov [rsp + bail_off], rdx
        ; mov rdi, r8
    );
    if let Some((_, _, _, slot)) = window_predicate.filter(|_| window_self.is_some()) {
        if let Some(plan) = walk {
            emit_window_descent(&mut ops, f, plan, slot);
        }
        // The first capture load replaces this with the right callback's fid.
        dynasm!(ops ; mov [rsp + slot + 8], r10);
    }
    // No typed array recorded yet: no receiver's bits are 0.
    for k in 0..i32::from(f.ta_records) {
        dynasm!(ops ; mov QWORD [rsp + ta_base + TA_RECORD * k], 0);
    }
    #[cfg(not(feature = "safe-sandbox"))]
    for k in 0..f.virt_obj_stacks.len() as i32 {
        dynasm!(ops ; mov QWORD [rsp + virt_stack_base + 8 * k], 0);
    }
    let stress = super::stress_every() != 0;
    // Each value's readers, to fuse a compare into the branch that is its
    // only reader (no boolean made, then tested).
    let mut uses = vec![0u32; f.insts.len()];
    // Count candidate sites during the existing walk. A lone call is
    // smaller with movabs. Some candidates fold away during emission, so
    // reserve a label only when a call actually survives.
    let pool = opt_call_literals();
    #[cfg(windows)]
    let near = pool && opt_near_calls() && crate::codegen::code_slab_enabled();
    #[cfg(not(windows))]
    let near = false;
    let stub = |addr, sites| CallTarget { near, ..CallTarget::new(addr, pool && sites >= 2) };
    let (mut cross_sites, mut probe_sites) = (0usize, 0usize);
    for b in &f.blocks {
        for &v in &b.insts {
            let inst = &f.insts[v as usize];
            match &inst.op {
                Op::GetPropShape { slow, .. }
                | Op::LoadSlotOrSlow { slow, .. }
                | Op::GetPropPoly { slow, .. } => {
                    probe_sites += usize::from(!matches!(slow, PropSlow::Deopt));
                    cross_sites += usize::from(matches!(slow, PropSlow::Top { .. }));
                }
                Op::InlineMegaGetProp { .. } => probe_sites += 1,
                Op::CallOut { lane: CallLane::Method { .. } | CallLane::Prop { .. }, .. } => {
                    probe_sites += 1;
                    cross_sites += 1;
                }
                Op::CallOut { lane: CallLane::Plain { .. } | CallLane::Computed { .. }, .. } => {
                    cross_sites += 1;
                }
                _ => {}
            }
            inst.op.for_each_operand(|u| uses[u as usize] += 1);
            if let Op::Phi(ins) = &inst.op {
                for &u in ins {
                    uses[u as usize] += 1;
                }
            }
            if let Some(s) = inst.fs {
                for &(_, x) in &f.states[s as usize].regs {
                    uses[x as usize] += 1;
                }
            }
        }
        match b.term {
            Term::Branch { cond, .. } => uses[cond as usize] += 1,
            Term::Switch { val, .. } => uses[val as usize] += 1,
            Term::Return(v) => uses[v as usize] += 1,
            Term::Jump(_) | Term::Exit => {}
        }
    }
    let lazy_exit: Vec<DynamicLabel> = f
        .lazy_plan
        .tries
        .iter()
        .map(|_| ops.new_dynamic_label())
        .collect();
    let max_lazy_pop = f
        .lazy_plan
        .tries
        .iter()
        .map(|t| t.pop)
        .max()
        .unwrap_or(0);
    let mut lazy_at: Vec<Option<DynamicLabel>> = if max_lazy_pop == 0 {
        Vec::new()
    } else {
        vec![None; max_lazy_pop]
    };
    for (t, &exit) in f.lazy_plan.tries.iter().zip(&lazy_exit) {
        lazy_at[t.push + 1..t.pop].fill(Some(exit));
    }
    #[cfg(not(feature = "safe-sandbox"))]
    let bail_epilogue = if f.virt_obj_stacks.is_empty() {
        epilogue
    } else {
        ops.new_dynamic_label()
    };
    #[cfg(feature = "safe-sandbox")]
    let bail_epilogue = epilogue;
    let (ta_hoist_preheaders, ta_pinned_insts) =
        compute_ta_hoist_plan(f, a, ta_base, None);
    let mut em = Em {
        ops,
        f,
        a,
        prop_key_ids,
        bail_off,
        window_predicate,
        window_self,
        window_resume: None,
        slot_base,
        stubs,
        stub_used,
        stress,
        epilogue,
        bail_epilogue,
        #[cfg(not(feature = "safe-sandbox"))]
        virt_stack_base,
        #[cfg(not(feature = "safe-sandbox"))]
        flat_scratch_off,
        lazy_at,
        ta_base,
        c3,
        shared,
        cross3_dyn: stub(shared.cross3_dyn, cross_sites),
        mega_prop_probe: stub(shared.mega_prop_probe, probe_sites),
        deopt: CallTarget::new(crate::vm::jit_opt_deopt as *const () as usize, false),
        plain_bails: Vec::new(),
        raw_bails: Vec::new(),
        pending_jtabs: Vec::new(),
        deferred_cold: Vec::new(),
        save_ic_r13,
        save_ic_r14,
        window_known: Vec::new(),
        vol_save,
        uses_r8,
        uses_r9,
        uses_x4,
        uses_x5,
        d3_deopt: None,
        d3_deopt_transient: None,
        d3_child_deopt: None,
        d3_tail_epilogue: None,
        d3_tail_used: false,
        d3_self_tail_loop: None,
        d3_self_tail_used: false,
        d3_self_entry: None,
        d3_self_b0: None,
        d3_self_tainted: None,
        d3_self_tainted_used: false,
        d3_param_v: [None; 4],
        d3_reads_this: false,
        d3_has_ta: false,
        d3_needs_upvals: false,
        d3_val_uv_direct: false,
        d3_use_taint: false,
        d3_partial_deopt: None,
        d3_partial_slot: None,
        d3_prologue_depth: false,
        d3_register_calls: false,
        d3_can_ret: None,
        d3_is_mut: false,
        d3_commit_tail: None,
        d3_mut_before: None,
        d3_cur_commit_tail: false,
        d3_has_switch: false,
        d3_in_switch_arm: false,
        d3_upval_mode: D3UpvalMode::None,
        d3_undo_stores: &[],
        d3_undo_base: 0,
        poly_slow_done: None,
        keyed_edges: Vec::new(),
        ta_hoist_preheaders,
        ta_pinned_insts,
    };
    em.emit_all_blocks(&block_labels, &uses, None);
    // ── out-of-line cold paths ──
    while !em.deferred_cold.is_empty() {
        let cold_tasks = std::mem::take(&mut em.deferred_cold);
        for task in cold_tasks {
            em.emit_cold_task(task);
        }
    }
    // ── deopt stubs (emitted only for frame states jumped to by a guard) ──
    em.deopt.pool = pool && em.stub_used.iter().filter(|&&used| used).nth(1).is_some();
    for k in 0..f.states.len() {
        if !em.stub_used[k] {
            continue;
        }
        dynasm!(em.ops ; => em.stubs[k]);
        em.write_state_full(k as u32);
        em.leave_counted(k as u32);
    }
    // ── non-deopt plain bail stubs ──
    let plain_bails = std::mem::take(&mut em.plain_bails);
    for (lbl, s, ip) in plain_bails {
        let exit = em.exit_for_ip(ip);
        dynasm!(em.ops ; => lbl);
        em.write_state_full(s);
        em.store_bail_imm(ip as i32);
        dynasm!(em.ops
            ; xor eax, eax
            ; jmp => exit
        );
    }
    // ── deduplicated raw bail stubs (frame state already in window) ──
    let raw_bails = std::mem::take(&mut em.raw_bails);
    for (lbl, ip) in raw_bails {
        let exit = em.exit_for_ip(ip);
        dynasm!(em.ops ; => lbl);
        em.store_bail_imm(ip as i32);
        dynasm!(em.ops
            ; xor eax, eax
            ; jmp => exit
        );
    }
    // ── lazy `try`/`finally` exits ── push the skipped enclosing handlers
    // outermost-first (`jit_lazy_push`) before returning to the epilogue.
    for (t, &exit) in f.lazy_plan.tries.iter().zip(&lazy_exit) {
        dynasm!(em.ops
            ; => exit
            ; mov [rsp + 40], rax
        );
        for &(packed, finally) in &t.chain {
            let packed = if finally {
                packed | crate::vm::LAZY_PUSH_FINALLY
            } else {
                packed
            };
            dynasm!(em.ops
                ; mov rcx, rdi
                ; mov rdx, QWORD packed as i64
                ; mov r8, rbx
                ; mov r9d, f.func_id as i32
                ; mov rax, QWORD crate::vm::jit_lazy_push as *const () as i64
                ; call rax
            );
        }
        dynasm!(em.ops
            ; mov rax, [rsp + 40]
            ; jmp => bail_epilogue
        );
    }
    // ── switch jump tables (8-byte padded entries) ──
    let pending_jtabs = std::mem::take(&mut em.pending_jtabs);
    for (jtab, slot_labels) in pending_jtabs {
        dynasm!(em.ops ; => jtab);
        for tgt in slot_labels {
            let start = em.ops.offset().0;
            dynasm!(em.ops ; jmp => tgt);
            let used = em.ops.offset().0 - start;
            assert!(used <= 8, "Tier O switch jump-table entry exceeded 8-byte stride ({used})");
            for _ in used..8 {
                dynasm!(em.ops ; nop);
            }
        }
    }
    // ── bail epilogue: materialize live scalarized object stacks in place ──
    #[cfg(not(feature = "safe-sandbox"))]
    if !f.virt_obj_stacks.is_empty() {
        dynasm!(em.ops
            ; => bail_epilogue
            ; mov [rsp + 40], rax
        );
        for (k, vs) in f.virt_obj_stacks.iter().enumerate() {
            let skip = em.ops.new_dynamic_label();
            let soff = virt_stack_base + 8 * k as i32;
            let packed_sc = (u64::from(vs.shape) << 32) | u64::from(vs.count);
            dynasm!(em.ops
                ; mov rdx, [rsp + soff]
                ; test rdx, rdx
                ; jz => skip
                ; mov QWORD [rsp + soff], 0
                ; mov rcx, rdi
                ; mov r8, QWORD vs.plan_ptr as i64
                ; mov r9, QWORD packed_sc as i64
                ; mov rax, QWORD crate::vm::jit_opt_materialize_obj_stack as *const () as i64
                ; call rax
                ; => skip
            );
        }
        dynasm!(em.ops ; mov rax, [rsp + 40]);
    }
    // ── epilogue ──
    dynasm!(em.ops ; => epilogue);
    if let Some(plan) = walk {
        let (join, bail) = em.window_resume?;
        let (_, _, _, slot) = window_predicate?;
        emit_window_ascent(&mut em.ops, f, plan, slot, bail_off, join, bail);
    }
    for (k, &x) in xmm_saves.iter().enumerate() {
        let off = OUT_AREA + 16 * k as i32;
        dynasm!(em.ops ; movdqu Rx(x), [rsp + off]);
    }
    dynasm!(em.ops ; add rsp, frame);
    for &r in gpr_saves.iter().rev() {
        dynasm!(em.ops ; pop Rq(r));
    }
    dynasm!(em.ops
        ; pop rdi
        ; pop rbx
        ; ret
    );
    // ── D3 direct Tier-O-to-Tier-O register-call entry (`d3_fast_entry`) ──
    let mut ops = em.ops;
    let (mut cross3_dyn, mut mega_prop_probe, mut deopt) = (em.cross3_dyn, em.mega_prop_probe, em.deopt);
    let (d3_kind, d3_can_ret, d3_is_partial, d3_undo_stores) = if super::opt_d3_enabled() {
        d3_eligibility(f)
    } else {
        (D3Kind::None, Vec::new(), false, Vec::new())
    };
    let chain = if d3_kind == D3Kind::Pure && !stress && !cfg!(feature = "safe-sandbox") {
        predicate_chain(f)
    } else {
        None
    };
    let d3_offset = if let Some(chain) = chain {
        ops.align(16, 0x90);
        let entry = ops.offset();
        emit_predicate_chain(&mut ops, chain, f.func_id, shared.truthy);
        Some((entry, 1u8, false))
    } else if d3_kind != D3Kind::None {
        use crate::vm::host_api::{
            JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_CALL_DEPTH_OFFSET,
            JIT_D3_LAST_DEOPT_TAINTED_OFFSET, JIT_D3_TAINTED_OFFSET,
            JIT_GLOBAL_ROUTE_EPOCH_OFFSET, JIT_GLOBAL_THIS_BITS_OFFSET,
            JIT_HOT_MIRROR_RAW_OFFSET, JIT_ROUTE_DIRTY_OFFSET,
            JIT_THIS_MIRROR_RAW_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET,
        };
        let d3_alloc = super::alloc::allocate(f, Some(&d3_can_ret));
        // Pad to 16-byte boundary before D3 entry.
        while ops.offset().0 % 16 != 0 {
            dynasm!(ops ; nop);
        }
        let d3_off = ops.offset();
        let d3_self_entry_lbl = (d3_kind != D3Kind::CommitTailMut).then(|| {
            let l = ops.new_dynamic_label();
            dynasm!(ops ; => l);
            l
        });
        let d3_block_labels: Vec<DynamicLabel> = f.blocks.iter().map(|_| ops.new_dynamic_label()).collect();
        let d3_deopt = ops.new_dynamic_label();
        let d3_deopt_transient = ops.new_dynamic_label();
        let d3_child_deopt = ops.new_dynamic_label();
        let d3_mut_tail_jmp = d3_kind == D3Kind::CommitTailMut
            && d3_undo_stores.is_empty()
            && super::opt_d3_mut_tail_enabled()
            && crate::vm::opt_d3_mut_tail_jmp_enabled();
        let d3_tail_epilogue =
            (d3_kind == D3Kind::Pure || d3_mut_tail_jmp).then(|| ops.new_dynamic_label());
        let d3_self_tail_loop = (d3_kind == D3Kind::Pure && super::opt_d3_self_tail_enabled())
            .then(|| ops.new_dynamic_label());
        let d3_self_param_entry = ops.new_dynamic_label();
        let d3_partial_disarm = d3_is_partial
            && !stress
            && (f.func_id as u64) * 8 <= i32::MAX as u64;
        let d3_partial_deopt = d3_partial_disarm.then(|| ops.new_dynamic_label());
        let d3_partial_slot = d3_partial_disarm.then_some((f.func_id & 255) as u8);
        let d3_is_mut = d3_kind == D3Kind::CommitTailMut;
        let d3_mut_before: Vec<bool> = if d3_mut_tail_jmp {
            let nb = f.blocks.len();
            let mut in_mut = vec![false; nb];
            let mut changed = true;
            while changed {
                changed = false;
                for bi in 0..nb {
                    if !d3_can_ret[bi] {
                        continue;
                    }
                    let out_m = in_mut[bi]
                        || f.blocks[bi]
                            .insts
                            .iter()
                            .any(|&u| d3_is_mut_op(f, &f.insts[u as usize].op));
                    if out_m {
                        for s in f.blocks[bi].term.succs() {
                            let su = s as usize;
                            if su < nb && d3_can_ret[su] && !in_mut[su] {
                                in_mut[su] = true;
                                changed = true;
                            }
                        }
                    }
                }
            }
            in_mut
        } else {
            Vec::new()
        };
        let d3_commit_tail_flags: Vec<bool> = if d3_is_mut && super::opt_d3_mut_tail_enabled() {
            let can_deopt = d3_compute_can_deopt(f, &d3_can_ret);
            let mut flags = vec![false; f.insts.len()];
            for (bi, b) in f.blocks.iter().enumerate() {
                if !d3_can_ret[bi] || d3_succ_deopts(&b.term, &can_deopt) {
                    continue;
                }
                for (pos, &v) in b.insts.iter().enumerate() {
                    if matches!(f.insts[v as usize].op, Op::CallOut { .. })
                        && !b.insts[pos + 1..].iter().any(|&u| d3_inst_may_deopt(f, u))
                    {
                        flags[v as usize] = true;
                    }
                }
            }
            flags
        } else {
            Vec::new()
        };
        let d3_has_switch = f
            .blocks
            .iter()
            .enumerate()
            .any(|(bi, b)| d3_can_ret[bi] && matches!(b.term, Term::Switch { .. }));
        let d3_epilogue = ops.new_dynamic_label();
        let d3_live_any = |pred: &dyn Fn(&Op) -> bool| {
            f.blocks
                .iter()
                .enumerate()
                .filter(|&(bi, _)| d3_can_ret[bi])
                .any(|(_, b)| b.insts.iter().any(|&v| pred(&f.insts[v as usize].op)))
        };
        let d3_has_js_calls = d3_live_any(&|op| {
            matches!(
                op,
                Op::CallOut {
                    lane: CallLane::Plain { .. } | CallLane::Method { .. } | CallLane::Prop { .. },
                    ..
                } | Op::GetPropShape {
                    slow: PropSlow::Top { .. } | PropSlow::InlineMega { .. },
                    ..
                } | Op::LoadSlotOrSlow {
                    slow: PropSlow::Top { .. } | PropSlow::InlineMega { .. },
                    ..
                } | Op::GetPropPoly {
                    slow: PropSlow::Top { .. } | PropSlow::InlineMega { .. },
                    ..
                }
            )
        });
        let d3_any_call = d3_makes_any_call(f, &d3_can_ret);
        let d3_has_non_alloc_call = d3_any_call
            && d3_live_any(&|op| {
                !matches!(
                    op,
                    Op::MakeClosure { .. }
                        | Op::CellSet { .. }
                        | Op::Literal { .. }
                        | Op::NewArrayLit { .. }
                        | Op::AddT(..)
                        | Op::AddStrPure(..)
                ) && d3_op_makes_call(f, op)
            });
        let d3_has_non_cap_js = d3_live_any(&|op| {
            matches!(
                op,
                Op::CallOut { ip, lane: CallLane::Plain { .. }, .. }
                    if !f.captured.contains_key(ip)
            ) || matches!(
                op,
                Op::CallOut {
                    lane: CallLane::Method {
                        intr: None | Some(MethodIntr::FnCall(_)),
                        ..
                    },
                    ..
                }
            )
        });
        let d3_has_prop_callout = d3_live_any(&|op| {
            matches!(op, Op::CallOut { lane: CallLane::Prop { .. }, .. })
        });
        let d3_has_back_edge = f.blocks.iter().enumerate().any(|(bi, b)| {
            d3_can_ret[bi]
                && b.term
                    .succs()
                    .any(|s| d3_can_ret[s as usize] && (s as usize) <= bi)
        });
        let d3_non_tail_js_count: usize = f
            .blocks
            .iter()
            .enumerate()
            .filter(|&(bi, _)| d3_can_ret[bi])
            .map(|(bi, b)| {
                let last_v = b.insts.last().copied();
                b.insts
                    .iter()
                    .filter(|&&v| {
                        let inst = &f.insts[v as usize];
                        let (is_js, tail_argc_ok, void_method_ok) = match inst.op {
                            Op::CallOut {
                                ip,
                                argc,
                                lane: CallLane::Plain { .. },
                                ..
                            } if !f.captured.contains_key(&ip) => (true, argc <= 3, false),
                            Op::CallOut {
                                ip,
                                argc,
                                lane: CallLane::Method { intr: None, .. },
                                ..
                            } => {
                                let vok = d3_is_mut
                                    && f.class_read.get(&ip).is_some_and(|cl| {
                                        f.d3_void_callees.contains(&cl.fid)
                                            && Value::from_bits(cl.value).is_heap()
                                            && cl.fid < crate::heap::FID_MIRROR_FUNC_MAX
                                    });
                                (true, argc <= 3, vok)
                            }
                            Op::CallOut {
                                lane:
                                    CallLane::Method {
                                        intr: Some(MethodIntr::FnCall(_)),
                                        ..
                                    },
                                ..
                            } => (true, false, false),
                            _ => (false, false, false),
                        };
                        if !is_js {
                            return false;
                        }
                        if d3_tail_epilogue.is_some()
                            && tail_argc_ok
                            && last_v == Some(v)
                            && inst.rep == Rep::Tagged
                            && (!d3_is_mut
                                || (d3_commit_tail_flags.get(v as usize).copied().unwrap_or(false)
                                    && !d3_mut_before[bi]
                                    && !b.insts[..b.insts.len() - 1]
                                        .iter()
                                        .any(|&u| d3_is_mut_op(f, &f.insts[u as usize].op))))
                        {
                            let is_undef = |rv: V| {
                                matches!(
                                    f.insts[rv as usize].op,
                                    Op::ConstTagged(bits) if bits == Value::UNDEFINED.bits()
                                )
                            };
                            let is_tail_term = match b.term {
                                Term::Return(rv) => rv == v || (void_method_ok && is_undef(rv)),
                                Term::Jump(tgt) => {
                                    let tb = &f.blocks[tgt as usize];
                                    tb.insts.is_empty()
                                        && matches!(
                                            tb.term,
                                            Term::Return(rv)
                                                if rv == v || (void_method_ok && is_undef(rv))
                                        )
                                }
                                _ => false,
                            };
                            if is_tail_term {
                                return false;
                            }
                        }
                        true
                    })
                    .count()
            })
            .sum();
        let d3_prologue_depth = d3_has_js_calls
            && (d3_non_tail_js_count > 1
                || (d3_has_back_edge && d3_has_non_cap_js)
                || !super::opt_d3_lazy_depth_enabled());
        let d3_use_taint = if super::opt_d3_leaf_no_taint_enabled() {
            d3_has_non_cap_js || d3_has_prop_callout
        } else {
            d3_has_js_calls || d3_has_non_alloc_call
        };
        let d3_deopt_pre_depth = if d3_use_taint || d3_prologue_depth {
            ops.new_dynamic_label()
        } else {
            d3_deopt_transient
        };
        let d3_epilogue_no_dec = if d3_prologue_depth {
            ops.new_dynamic_label()
        } else {
            d3_epilogue
        };
        let d3_needs_upvals = d3_live_any(&|op| match op {
            Op::UpvalGet(_) | Op::UpvalSet(..) => true,
            Op::MakeClosure {
                ip, inlined_plan, ..
            } => f.plain_closure_plan(*ip, *inlined_plan).is_some_and(|p| {
                p.upvalues.iter().any(|s| {
                    matches!(
                        s,
                        crate::bytecode::UpvalSource::ParentUpvalVal(_)
                            | crate::bytecode::UpvalSource::ParentUpval(_)
                    )
                })
            }),
            _ => false,
        });
        let d3_has_globals = d3_live_any(&|op| {
            matches!(
                op,
                Op::LoadGlobal(_) | Op::LoadGlobalOrUndef(_) | Op::MathGuard { recv: None, .. }
            )
        });
        let mut d3_uses = vec![0u32; f.insts.len()];
        for (bi, b) in f.blocks.iter().enumerate() {
            if !d3_can_ret[bi] {
                continue;
            }
            for &v in &b.insts {
                let inst = &f.insts[v as usize];
                inst.op.for_each_operand(|u| d3_uses[u as usize] += 1);
                if let Op::Phi(ins) = &inst.op {
                    for (k, &u) in ins.iter().enumerate() {
                        if b.preds
                            .get(k)
                            .is_some_and(|&p| d3_can_ret[p as usize])
                        {
                            d3_uses[u as usize] += 1;
                        }
                    }
                }
            }
            match b.term {
                Term::Branch { cond, .. } => d3_uses[cond as usize] += 1,
                Term::Switch { val, .. } => d3_uses[val as usize] += 1,
                Term::Return(v) => d3_uses[v as usize] += 1,
                Term::Jump(_) | Term::Exit => {}
            }
        }
        let d3_reads_this = f.blocks[0]
            .insts
            .iter()
            .any(|&v| matches!(f.insts[v as usize].op, Op::Param(0)) && d3_uses[v as usize] > 0);
        let mut d3_arg_mask_local = 0u8;
        for (bi, b) in f.blocks.iter().enumerate() {
            if !d3_can_ret[bi] {
                continue;
            }
            for &v in &b.insts {
                if let Op::Param(k) = f.insts[v as usize].op {
                    if (1..=3).contains(&k) && d3_uses[v as usize] > 0 {
                        d3_arg_mask_local |= 1u8 << (k - 1);
                    }
                }
            }
        }
        let mut d3_gpr_saves: Vec<u8> = Vec::new();
        let mut d3_xmm_saves: Vec<u8> = Vec::new();
        let (mut d3_uses_r8, mut d3_uses_r9, mut d3_uses_x4, mut d3_uses_x5) = (false, false, false, false);
        let mut d3_slots: u32 = 0;
        for (bi, b) in f.blocks.iter().enumerate() {
            if !d3_can_ret[bi] {
                continue;
            }
            for &v in &b.insts {
                if matches!(f.insts[v as usize].op, Op::Param(_)) && d3_uses[v as usize] == 0 {
                    continue;
                }
                match d3_alloc.loc[v as usize] {
                    Loc::Gpr(8) => d3_uses_r8 = true,
                    Loc::Gpr(9) => d3_uses_r9 = true,
                    Loc::Xmm(4) => d3_uses_x4 = true,
                    Loc::Xmm(5) => d3_uses_x5 = true,
                    Loc::Gpr(r) if [5, 6, 12, 13, 14, 15].contains(&r) && !d3_gpr_saves.contains(&r) => {
                        d3_gpr_saves.push(r)
                    }
                    Loc::Xmm(r) if r >= 6 && !d3_xmm_saves.contains(&r) => d3_xmm_saves.push(r),
                    // Void instructions have no allocation (the allocator's sentinel).
                    Loc::Slot(s) if s != u32::MAX => d3_slots = d3_slots.max(s + 1),
                    _ => {}
                }
            }
        }
        d3_gpr_saves.sort_unstable();
        d3_xmm_saves.sort_unstable();
        let d3_compact = super::opt_d3_compact_frame_enabled();
        // In a chain of forwarded predicates the only nested calls are
        // register-ABI D3 entries and (rarely) the shared truthiness stub.
        // Reserve the latter's save space only on that cold edge. Restrict
        // the accepted ops so a future helper cannot silently need a frame.
        let d3_register_calls = d3_compact
            && d3_kind == D3Kind::Pure
            && d3_has_js_calls
            && !d3_uses_x4 && !d3_uses_x5 && d3_xmm_saves.is_empty()
            && d3_compact_predicates()
            && d3_live_any(&|op| matches!(op, Op::TaggedTruthy(_)))
            && !d3_live_any(&|op| match op {
                Op::Param(_) | Op::UpvalGet(_) | Op::Phi(_) | Op::TaggedTruthy(_)
                | Op::ConstTagged(_) | Op::NotB(_) => false,
                Op::CallOut { ip, lane: CallLane::Plain { this_v, args_v, .. }, .. } => {
                    // Boxed arguments need neither temporary F64 slots nor
                    // a mixed-representation r8/r9 swap slot.
                    f.captured.contains_key(ip)
                        || this_v.iter().chain(args_v.iter().flatten())
                            .any(|&u| f.insts[u as usize].rep != Rep::Tagged)
                }
                _ => true,
            });
        // The value captured by an inline Vals closure is immutable. Its
        // function id is stable, even when its compiled code is replaced.
        // Use a spare nonvolatile register only on these pure D3 paths.
        let predicate = if d3_register_calls && d3_needs_upvals && f.upval_vals
            && !stress && !d3_gpr_saves.contains(&12) && d3_early_predicate()
        {
            d3_predicate_target(f, &d3_uses, &d3_can_ret)
        } else {
            None
        };
        if predicate.is_some() {
            d3_gpr_saves.push(12);
        }
        let d3_pushes = i32::from(d3_needs_upvals) + d3_gpr_saves.len() as i32;
        let d3_needs_out = d3_any_call && !d3_register_calls
            && (!d3_compact
                || d3_live_any(&|op| {
                    if !d3_op_makes_call(f, op) {
                        return false;
                    }
                    if let Op::CallOut {
                        ip,
                        argc,
                        lane:
                            CallLane::Plain {
                                this_v, args_v, ..
                            },
                        ..
                    } = op
                    {
                        if !f.captured.contains_key(ip) {
                            let a0 = (*argc >= 1).then_some(args_v[0]).flatten();
                            let a1 = (*argc >= 2).then_some(args_v[1]).flatten();
                            let a2 = (*argc >= 3).then_some(args_v[2]).flatten();
                            let any_f64 = [*this_v, a0, a1, a2]
                                .into_iter()
                                .flatten()
                                .any(|u| f.insts[u as usize].rep == Rep::F64);
                            let mixed_swap = a0.zip(a1).is_some_and(|(u0, u1)| {
                                d3_alloc.loc[u0 as usize] == Loc::Gpr(9)
                                    && d3_alloc.loc[u1 as usize] == Loc::Gpr(8)
                                    && !(f.insts[u0 as usize].rep == Rep::Tagged
                                        && f.insts[u1 as usize].rep == Rep::Tagged)
                            });
                            if !any_f64 && !mixed_swap {
                                return false;
                            }
                        }
                    }
                    true
                }));
        let d3_out_area = if d3_needs_out { OUT_AREA } else { 0 };
        let d3_xmm_area = 16 * d3_xmm_saves.len() as i32;
        let d3_vol_save = d3_out_area + d3_xmm_area;
        let d3_vol_area = if !d3_any_call || d3_register_calls {
            0
        } else if d3_compact {
            if d3_uses_x5 {
                48
            } else if d3_uses_x4 {
                32
            } else if d3_uses_r9 {
                16
            } else if d3_uses_r8 {
                8
            } else {
                0
            }
        } else if d3_uses_r8 || d3_uses_r9 || d3_uses_x4 || d3_uses_x5 {
            VOL_SAVE_AREA
        } else {
            0
        };
        let d3_has_ta = super::opt_local_closure_sroa_enabled()
            && f.ta_records > 0
            && d3_live_any(&|op| matches!(op, Op::GetIndex { ta: Some(_), .. }));
        let d3_upval_mode = if d3_needs_upvals && f.upval_vals {
            let can_grow_objs = d3_any_call
                || d3_live_any(&|op| matches!(op, Op::StrCase { .. } | Op::ThisCheck { .. }));
            if can_grow_objs {
                D3UpvalMode::Offset
            } else {
                D3UpvalMode::DirectPtr
            }
        } else {
            D3UpvalMode::None
        };
        let d3_val_uv_direct =
            super::opt_d3_val_uv_direct_enabled() && d3_needs_upvals && f.upval_vals;
        let d3_callee_from_rbx =
            d3_use_taint && d3_val_uv_direct && d3_upval_mode == D3UpvalMode::Offset;
        let d3_callee_off = d3_vol_save + d3_vol_area;
        let d3_slot_base = d3_callee_off + if d3_use_taint && !d3_callee_from_rbx { 8 } else { 0 };
        let d3_ta_bytes = if d3_has_ta {
            TA_RECORD * i32::from(f.ta_records)
        } else {
            0
        };
        let d3_ta_base = if d3_has_ta {
            d3_slot_base + 8 * d3_slots as i32
        } else {
            0
        };
        let d3_undo_base = d3_slot_base + 8 * d3_slots as i32 + d3_ta_bytes;
        let mut d3_frame = d3_undo_base + 16 * d3_undo_stores.len() as i32;
        if (d3_frame > 0 || d3_any_call) && (8 + 8 * d3_pushes + d3_frame) % 16 != 0 {
            d3_frame += 8;
        }
        let d3_ret_tainted = d3_use_taint.then(|| ops.new_dynamic_label());
        if let Some(rt) = d3_ret_tainted {
            // Pre-frame rejection for closures that already hit a
            // dynamic D3 deopt (eliminates cascading O(D^2) unwinds and repeated
            // FFI deopts).
            dynasm!(ops
                ; movzx eax, cl
                ; cmp DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
                ; je => rt
            );
        }
        if d3_needs_upvals {
            dynasm!(ops ; push rbx);
        }
        for &r in &d3_gpr_saves {
            dynasm!(ops ; push Rq(r));
        }
        emit_sub_rsp(&mut ops, d3_frame);
        for k in 0..d3_undo_stores.len() as i32 {
            dynasm!(ops ; mov DWORD [rsp + d3_undo_base + 16 * k], -1);
        }
        if d3_use_taint && !d3_callee_from_rbx {
            dynasm!(ops ; mov DWORD [rsp + d3_callee_off], ecx);
        }
        if d3_has_ta {
            for k in 0..i32::from(f.ta_records) {
                dynasm!(ops ; mov QWORD [rsp + d3_ta_base + TA_RECORD * k], 0);
            }
        }
        for (k, &x) in d3_xmm_saves.iter().enumerate() {
            let off = d3_out_area + 16 * k as i32;
            dynasm!(ops ; movdqu [rsp + off], Rx(x));
        }
        if d3_needs_upvals {
            if d3_val_uv_direct {
                // `validate.rs` guarantees every callable whose `fid` has
                // `upvalues_are_vals()` is `HeapObj::Closure` with inline
                // `Upvals::Vals` at slot `ecx` (Step 46A).
                dynasm!(ops
                    ; mov ebx, ecx
                    ; shl rbx, 6
                );
                if d3_upval_mode == D3UpvalMode::DirectPtr {
                    dynasm!(ops
                        ; add rbx, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
                    );
                }
            } else {
                dynasm!(ops
                    ; mov rbx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                    ; mov rbx, [rbx + rcx * 8]
                    ; test rbx, rbx
                    ; jz => d3_deopt_pre_depth
                );
                match d3_upval_mode {
                    D3UpvalMode::Offset => {
                        dynasm!(ops
                            ; mov ebx, ebx
                            ; shl rbx, 6
                        );
                    }
                    D3UpvalMode::DirectPtr => {
                        dynasm!(ops
                            ; mov ebx, ebx
                            ; shl rbx, 6
                            ; add rbx, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
                        );
                    }
                    D3UpvalMode::None => {}
                }
            }
        }
        if d3_reads_this {
            if f.lexical_this {
                dynasm!(ops
                    ; mov rdx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                    ; mov rdx, [rdx + rcx * 8]
                    ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                    ; cmp rdx, rax
                    ; je => d3_deopt_pre_depth
                );
            } else if !f.is_strict {
                let this_global = ops.new_dynamic_label();
                let this_ok = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                    ; cmp rdx, rax
                    ; je => this_global
                    ; mov rax, QWORD Value::NULL.bits() as i64
                    ; cmp rdx, rax
                    ; je => this_global
                    ; mov rax, rdx
                    ; shr rax, 48
                    ; cmp eax, 0x7FFD
                    ; jne => d3_deopt_pre_depth
                    ; mov eax, edx
                    ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                    ; lea r11, [r11 + rax * 8]
                    ; cmp DWORD [r11 + rax * 8], 0
                    ; jne => this_ok
                    ; cmp QWORD [BYTE r11 + rax * 8 + HOT_VALS_DISP], 0
                    ; jne => this_ok
                    ; mov ecx, DWORD [BYTE r11 + rax * 8 + HOT_FID_DISP]
                    ; cmp ecx, crate::heap::FID_MIRROR_STR as i32
                    ; je => d3_deopt_pre_depth
                    ; cmp ecx, crate::heap::FID_MIRROR_NONE as i32
                    ; jne => this_ok
                    ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                    ; jae => d3_deopt_pre_depth
                    ; mov r11, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                    ; shl rax, 4
                    ; cmp QWORD [r11 + rax], 0
                    ; jne => this_ok
                    ; jmp => d3_deopt_pre_depth
                    ; => this_global
                    ; mov rdx, [rdi + JIT_GLOBAL_THIS_BITS_OFFSET as i32]
                    ; => this_ok
                );
            }
        }
        if d3_has_globals {
            if super::opt_d3_live_route_epoch_enabled()
                && (f.func_id as u64) * 32 + 12 <= i32::MAX as u64
            {
                let d3_route_ok = ops.new_dynamic_label();
                let off = (f.func_id as i32) * 32 + 12;
                dynasm!(ops
                    ; cmp BYTE [rdi + JIT_ROUTE_DIRTY_OFFSET as i32], 0
                    ; jne => d3_deopt_pre_depth
                    ; mov r11, [rdi + crate::vm::host_api::JIT_CROSS_TABLE_RAW_OFFSET as i32]
                    ; mov eax, DWORD [r11 + off]
                    ; test eax, crate::codegen::CROSS_DYN_NO_GLOBALS as i32
                    ; jnz => d3_route_ok
                    ; test eax, crate::codegen::CROSS_DYN_EPOCH_OK as i32
                    ; jz => d3_deopt_pre_depth
                    ; shr eax, crate::codegen::CROSS_DYN_ROUTE_SHIFT as i8
                    ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], eax
                    ; jne => d3_deopt_pre_depth
                    ; => d3_route_ok
                );
            } else {
                dynasm!(ops
                    ; cmp BYTE [rdi + JIT_ROUTE_DIRTY_OFFSET as i32], 0
                    ; jne => d3_deopt_pre_depth
                    ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], f.route_epoch as i32
                    ; jne => d3_deopt_pre_depth
                );
            }
        }
        if d3_prologue_depth {
            dynasm!(ops
                ; mov eax, DWORD [rdi + JIT_CALL_DEPTH_OFFSET as i32]
                ; cmp eax, crate::vm::native_call_cap() as i32
                ; jae => d3_deopt_pre_depth
                ; inc eax
                ; mov DWORD [rdi + JIT_CALL_DEPTH_OFFSET as i32], eax
            );
        }
        let mut d3_param_v: [Option<V>; 4] = [None; 4];
        for &v in &f.blocks[0].insts {
            if let Op::Param(r) = f.insts[v as usize].op {
                if (r as usize) < 4 && d3_uses[v as usize] > 0 {
                    d3_param_v[r as usize] = Some(v);
                }
            }
        }
        let d3_self_tainted = (d3_self_tail_loop.is_some() && d3_use_taint)
            .then(|| ops.new_dynamic_label());
        let (d3_ta_hoist_preheaders, d3_ta_pinned_insts) =
            compute_ta_hoist_plan(f, &d3_alloc, d3_ta_base, Some(&d3_can_ret));
        let mut d3_em = Em {
            ops,
            f,
            a: &d3_alloc,
            prop_key_ids,
            bail_off: 0,
            window_predicate: None,
            window_self: None,
            window_resume: None,
            slot_base: d3_slot_base,
            stubs: Vec::new(),
            stub_used: Vec::new(),
            stress,
            epilogue: d3_epilogue,
            bail_epilogue: d3_epilogue,
            #[cfg(not(feature = "safe-sandbox"))]
            virt_stack_base: 0,
            #[cfg(not(feature = "safe-sandbox"))]
            flat_scratch_off: 0,
            lazy_at: Vec::new(),
            ta_base: d3_ta_base,
            c3: 0,
            shared,
            cross3_dyn,
            mega_prop_probe,
            deopt,
            plain_bails: Vec::new(),
            raw_bails: Vec::new(),
            pending_jtabs: Vec::new(),
            deferred_cold: Vec::new(),
            save_ic_r13: false,
            save_ic_r14: false,
            window_known: Vec::new(),
            vol_save: d3_vol_save,
            uses_r8: d3_uses_r8,
            uses_r9: d3_uses_r9,
            uses_x4: d3_uses_x4,
            uses_x5: d3_uses_x5,
            d3_deopt: Some(d3_deopt),
            d3_deopt_transient: Some(d3_deopt_transient),
            d3_child_deopt: Some(d3_child_deopt),
            d3_tail_epilogue,
            d3_tail_used: false,
            d3_self_tail_loop,
            d3_self_tail_used: false,
            d3_self_entry: d3_self_entry_lbl,
            d3_self_b0: Some(d3_block_labels[0]),
            d3_self_tainted,
            d3_self_tainted_used: false,
            d3_param_v,
            d3_reads_this,
            d3_has_ta,
            d3_needs_upvals,
            d3_val_uv_direct,
            d3_use_taint,
            d3_partial_deopt,
            d3_partial_slot,
            d3_prologue_depth,
            d3_register_calls,
            d3_can_ret: Some(&d3_can_ret),
            d3_is_mut,
            d3_commit_tail: (!d3_commit_tail_flags.is_empty()).then_some(&d3_commit_tail_flags),
            d3_mut_before: (!d3_mut_before.is_empty()).then_some(&d3_mut_before),
            d3_cur_commit_tail: false,
            d3_has_switch,
            d3_in_switch_arm: false,
            d3_upval_mode,
            d3_undo_stores: &d3_undo_stores,
            d3_undo_base,
            poly_slow_done: None,
            keyed_edges: Vec::new(),
            ta_hoist_preheaders: d3_ta_hoist_preheaders,
            ta_pinned_insts: d3_ta_pinned_insts,
        };
        // Parallel move incoming register parameters `(rdx, r8, r9, r10)` into
        // their allocated locations for all live `Op::Param(0..=3)` in block 0.
        dynasm!(d3_em.ops ; => d3_self_param_entry);
        let mut param_moves: Vec<(Loc, Loc)> = Vec::new();
        for &v in &f.blocks[0].insts {
            if let Op::Param(r) = f.insts[v as usize].op {
                if d3_uses[v as usize] > 0 {
                    let src = match r {
                        0 => Loc::Gpr(RDX),
                        1 => Loc::Gpr(8),
                        2 => Loc::Gpr(9),
                        3 => Loc::Gpr(R10),
                        _ => unreachable!("D3 param_count <= 3"),
                    };
                    let dst = d3_alloc.loc[v as usize];
                    debug_assert!(
                        !param_moves.iter().any(|&(_, d)| d == dst),
                        "live D3 params must have distinct locations"
                    );
                    if src != dst {
                        param_moves.push((src, dst));
                    }
                }
            }
        }
        while !param_moves.is_empty() {
            if let Some(i) = param_moves
                .iter()
                .position(|&(_, d)| !param_moves.iter().any(|&(s, _)| s == d))
            {
                let (s, d) = param_moves.remove(i);
                d3_em.mov(s, d);
            } else {
                let (s, _) = param_moves[0];
                let temp = Loc::Gpr(R11);
                d3_em.mov(s, temp);
                for m in param_moves.iter_mut() {
                    if m.0 == s {
                        m.0 = temp;
                    }
                }
            }
        }
        d3_em.emit_all_blocks(&d3_block_labels, &d3_uses, predicate);
        while !d3_em.deferred_cold.is_empty() {
            let d3_cold = std::mem::take(&mut d3_em.deferred_cold);
            for task in d3_cold {
                d3_em.emit_cold_task(task);
            }
        }
        let d3_jtabs = std::mem::take(&mut d3_em.pending_jtabs);
        for (jtab, slot_labels) in d3_jtabs {
            dynasm!(d3_em.ops ; => jtab);
            for tgt in slot_labels {
                let start = d3_em.ops.offset().0;
                dynasm!(d3_em.ops ; jmp => tgt);
                let used = d3_em.ops.offset().0 - start;
                assert!(used <= 8, "Tier O D3 switch jump-table entry exceeded 8-byte stride ({used})");
                for _ in used..8 {
                    dynasm!(d3_em.ops ; nop);
                }
            }
        }
        if d3_use_taint || d3_prologue_depth {
            dynasm!(d3_em.ops
                ; => d3_deopt_pre_depth
                ; mov BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
                ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
                ; jmp => d3_epilogue_no_dec
            );
        }
        if let (Some(pdeopt), Some(slot)) = (d3_partial_deopt, d3_partial_slot) {
            let streak_off =
                crate::vm::host_api::JIT_D3_PARTIAL_STREAK_OFFSET as i32 + slot as i32;
            let tbl_raw_off = crate::vm::host_api::JIT_D3_TABLE_RAW_OFFSET as i32;
            let entry_off = (f.func_id as i32) * 8;
            let store_streak = d3_em.ops.new_dynamic_label();
            let disarm_streak: i32 = if d3_is_mut && super::opt_d3_mut_tail_enabled() {
                128
            } else {
                12
            };
            dynasm!(d3_em.ops
                ; => pdeopt
                ; movzx eax, BYTE [rdi + streak_off]
                ; inc eax
                ; cmp eax, disarm_streak
                ; jb => store_streak
                ; xor eax, eax
                ; mov r10, [rdi + tbl_raw_off]
                ; mov QWORD [r10 + entry_off], 0
                ; inc DWORD [rdi + crate::vm::host_api::JIT_D3_EVICT_GEN_OFFSET as i32]
                ; => store_streak
                ; mov BYTE [rdi + streak_off], al
                ; jmp => d3_deopt_transient
            );
        }
        let d3_deopt_done = d3_em.ops.new_dynamic_label();
        let taint_flag: i8 = if stress { 0 } else { 1 };
        dynasm!(d3_em.ops
            ; => d3_child_deopt
            ; cmp BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
            ; je => d3_deopt_transient
            ; => d3_deopt
            ; mov BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], taint_flag
        );
        if d3_use_taint && !stress {
            if d3_callee_from_rbx {
                dynasm!(d3_em.ops
                    ; mov rcx, rbx
                    ; shr rcx, 6
                );
            } else {
                dynasm!(d3_em.ops
                    ; mov ecx, DWORD [rsp + d3_callee_off]
                );
            }
            dynasm!(d3_em.ops
                ; mov eax, ecx
                ; and eax, 255
                ; mov DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
            );
        }
        dynasm!(d3_em.ops
            ; jmp => d3_deopt_done
            ; => d3_deopt_transient
            ; mov BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
            ; => d3_deopt_done
        );
        if !d3_undo_stores.is_empty() {
            let hot_off = JIT_HOT_MIRROR_RAW_OFFSET as i32;
            for (uk, &(_, slot)) in d3_undo_stores.iter().enumerate().rev() {
                let uoff = d3_undo_base + 16 * uk as i32;
                let skip = d3_em.ops.new_dynamic_label();
                dynasm!(d3_em.ops
                    ; mov ecx, DWORD [rsp + uoff]
                    ; cmp ecx, -1
                    ; je => skip
                    ; mov r10, [rdi + hot_off]
                    ; lea r10, [r10 + rcx * 8]
                    ; mov r10, [BYTE r10 + rcx * 8 + HOT_VALS_DISP]
                    ; mov rax, [rsp + uoff + 8]
                    ; mov [r10 + (slot as i32) * 8], rax
                    ; => skip
                );
            }
        }
        if stress {
            let at = &super::STRESS_COUNTDOWN as *const _ as i64;
            let every = super::stress_every() as i32;
            dynasm!(d3_em.ops
                ; mov rax, QWORD at
                ; mov DWORD [rax], every
            );
        }
        dynasm!(d3_em.ops
            ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
            ; => d3_epilogue
        );
        if d3_prologue_depth {
            dynasm!(d3_em.ops ; dec DWORD [rdi + JIT_CALL_DEPTH_OFFSET as i32]);
            dynasm!(d3_em.ops ; => d3_epilogue_no_dec);
        }
        for (k, &x) in d3_xmm_saves.iter().enumerate() {
            let off = d3_out_area + 16 * k as i32;
            dynasm!(d3_em.ops ; movdqu Rx(x), [rsp + off]);
        }
        if d3_frame > 0 {
            dynasm!(d3_em.ops ; add rsp, d3_frame);
        }
        for &r in d3_gpr_saves.iter().rev() {
            dynasm!(d3_em.ops ; pop Rq(r));
        }
        if d3_needs_upvals {
            dynasm!(d3_em.ops ; pop rbx);
        }
        dynasm!(d3_em.ops ; ret);
        if let Some(te) = d3_tail_epilogue.filter(|_| d3_em.d3_tail_used) {
            dynasm!(d3_em.ops ; => te);
            if d3_prologue_depth {
                dynasm!(d3_em.ops ; dec DWORD [rdi + JIT_CALL_DEPTH_OFFSET as i32]);
            }
            for (k, &x) in d3_xmm_saves.iter().enumerate() {
                let off = d3_out_area + 16 * k as i32;
                dynasm!(d3_em.ops ; movdqu Rx(x), [rsp + off]);
            }
            if d3_frame > 0 {
                dynasm!(d3_em.ops ; add rsp, d3_frame);
            }
            for &r in d3_gpr_saves.iter().rev() {
                dynasm!(d3_em.ops ; pop Rq(r));
            }
            if d3_needs_upvals {
                dynasm!(d3_em.ops ; pop rbx);
            }
            dynasm!(d3_em.ops ; jmp r11);
        }
        if let Some(st) = d3_self_tail_loop.filter(|_| d3_em.d3_self_tail_used) {
            dynasm!(d3_em.ops ; => st);
            if let Some(st_taint) = d3_self_tainted {
                d3_em.d3_self_tainted_used = true;
                dynasm!(d3_em.ops
                    ; mov eax, ecx
                    ; and eax, 255
                    ; cmp DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], ecx
                    ; je => st_taint
                );
                if !d3_callee_from_rbx {
                    dynasm!(d3_em.ops ; mov DWORD [rsp + d3_callee_off], ecx);
                }
            }
            if d3_has_ta {
                for k in 0..i32::from(f.ta_records) {
                    dynasm!(d3_em.ops ; mov QWORD [rsp + d3_ta_base + TA_RECORD * k], 0);
                }
            }
            if d3_needs_upvals {
                if d3_val_uv_direct {
                    dynasm!(d3_em.ops
                        ; mov ebx, ecx
                        ; shl rbx, 6
                    );
                    if d3_upval_mode == D3UpvalMode::DirectPtr {
                        dynasm!(d3_em.ops
                            ; add rbx, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
                        );
                    }
                } else {
                    dynasm!(d3_em.ops
                        ; mov rbx, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                        ; mov rbx, [rbx + rcx * 8]
                        ; test rbx, rbx
                        ; jz => d3_deopt_transient
                    );
                    match d3_upval_mode {
                        D3UpvalMode::Offset => {
                            dynasm!(d3_em.ops
                                ; mov ebx, ebx
                                ; shl rbx, 6
                            );
                        }
                        D3UpvalMode::DirectPtr => {
                            dynasm!(d3_em.ops
                                ; mov ebx, ebx
                                ; shl rbx, 6
                                ; add rbx, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
                            );
                        }
                        D3UpvalMode::None => {}
                    }
                }
            }
            if d3_reads_this {
                if f.lexical_this {
                    dynasm!(d3_em.ops
                        ; mov rdx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                        ; mov rdx, [rdx + rcx * 8]
                        ; mov rax, QWORD Value::UNINITIALIZED.bits() as i64
                        ; cmp rdx, rax
                        ; je => d3_deopt_transient
                    );
                } else if !f.is_strict {
                    let this_global = d3_em.ops.new_dynamic_label();
                    let this_ok = d3_em.ops.new_dynamic_label();
                    dynasm!(d3_em.ops
                        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                        ; cmp rdx, rax
                        ; je => this_global
                        ; mov rax, QWORD Value::NULL.bits() as i64
                        ; cmp rdx, rax
                        ; je => this_global
                        ; mov rax, rdx
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne => d3_deopt_transient
                        ; mov eax, edx
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; lea r11, [r11 + rax * 8]
                        ; cmp DWORD [r11 + rax * 8], 0
                        ; jne => this_ok
                        ; cmp QWORD [BYTE r11 + rax * 8 + HOT_VALS_DISP], 0
                        ; jne => this_ok
                        ; mov ecx, DWORD [BYTE r11 + rax * 8 + HOT_FID_DISP]
                        ; cmp ecx, crate::heap::FID_MIRROR_STR as i32
                        ; je => d3_deopt_transient
                        ; cmp ecx, crate::heap::FID_MIRROR_NONE as i32
                        ; jne => this_ok
                        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
                        ; jae => d3_deopt_transient
                        ; mov r11, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
                        ; shl rax, 4
                        ; cmp QWORD [r11 + rax], 0
                        ; jne => this_ok
                        ; jmp => d3_deopt_transient
                        ; => this_global
                        ; mov rdx, [rdi + JIT_GLOBAL_THIS_BITS_OFFSET as i32]
                        ; => this_ok
                    );
                }
            }
            dynasm!(d3_em.ops ; jmp => d3_self_param_entry);
        }
        if let Some(st_taint) = d3_self_tainted.filter(|_| d3_em.d3_self_tainted_used) {
            dynasm!(d3_em.ops
                ; => st_taint
                ; mov BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], taint_flag
                ; jmp => d3_deopt_done
            );
        }
        if let Some(rt) = d3_ret_tainted {
            dynasm!(d3_em.ops
                ; => rt
                ; mov BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], taint_flag
                ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
                ; ret
            );
        }
        let d3_switch_tail = d3_has_switch && d3_mut_tail_jmp && d3_em.d3_tail_used;
        ops = d3_em.ops;
        (cross3_dyn, mega_prop_probe, deopt) = (d3_em.cross3_dyn, d3_em.mega_prop_probe, d3_em.deopt);
        Some((d3_off, d3_arg_mask_local, d3_switch_tail))
    } else {
        None
    };
    // Both entries end in a return or jump. Keep data past every exit.
    let buf = if near {
        deopt.finish(&mut ops);
        let end = ops.offset().0;
        cross3_dyn.finish(&mut ops);
        mega_prop_probe.finish(&mut ops);
        crate::codegen::finalize_linked_code(ops, &|bytes, base| {
            if cross3_dyn.link(bytes, base) && mega_prop_probe.link(bytes, base) {
                end
            } else {
                bytes.len()
            }
        })?
    } else {
        cross3_dyn.finish(&mut ops);
        mega_prop_probe.finish(&mut ops);
        deopt.finish(&mut ops);
        crate::codegen::finalize_code(ops)?
    };
    let entry = buf.ptr(dynasmrt::AssemblyOffset(0));
    let (d3_entry, d3_arg_mask, d3_switch_tail) = match d3_offset {
        Some((off, mask, sw_tail)) => {
            let addr = buf.ptr(off) as u64;
            let tagged = if d3_kind == D3Kind::CommitTailMut {
                addr | 1
            } else {
                addr
            };
            (tagged, mask, sw_tail)
        }
        None => (0, 0b111, false),
    };
    // `ZIPP_OPT_DUMP=<dir>`: the body's bytes, for a disassembler.
    if let Some(dir) = crate::env_var_os("ZIPP_OPT_DUMP") {
        let path = std::path::Path::new(&dir).join(format!("opt_fn{}.bin", f.func_id));
        let _ = std::fs::write(path, &buf[..]);
    }
    Some((
        JitFn {
            _buf: buf,
            entry,
            self_binding: None,
            int_tier: false,
            osr_heads: Box::new([]),
        },
        d3_entry,
        d3_arg_mask,
        d3_switch_tail,
    ))
}

#[test]
fn tier_o_call_literals_share_aligned_targets() {
    let mut ops = Asm::new(0);
    let mut first = CallTarget::new(0x1122_3344_5566_7788, true);
    let mut second = CallTarget::new(0x8877_6655_4433_2211, true);
    let mut single = CallTarget::new(7, false);
    first.call(&mut ops, R10);
    second.call(&mut ops, RAX);
    first.call(&mut ops, R10);
    single.call(&mut ops, RAX);
    dynasm!(ops ; ret);
    first.finish(&mut ops);
    second.finish(&mut ops);
    single.finish(&mut ops);
    let bytes = ops.finalize().unwrap();
    // Three six-byte calls, one movabs/call, return, padding, two pointers.
    assert_eq!(bytes.len(), 48);
    for (site, target) in [(0, 32), (6, 40), (12, 32)] {
        assert_eq!(&bytes[site..site + 2], &[0xff, 0x15]);
        let disp = i32::from_le_bytes(bytes[site + 2..site + 6].try_into().unwrap());
        assert_eq!(site as i32 + 6 + disp, target);
    }
    assert_eq!(&bytes[18..20], &[0x48, 0xb8]);
    assert_eq!(&bytes[28..31], &[0xff, 0xd0, 0xc3]);
    assert_eq!(&bytes[32..40], &0x1122_3344_5566_7788u64.to_le_bytes());
    assert_eq!(&bytes[40..48], &0x8877_6655_4433_2211u64.to_le_bytes());
}

#[test]
fn tier_o_stub_calls_link_at_final_rx_address() {
    let mut ops = Asm::new(0);
    let mut target = CallTarget { near: true, ..CallTarget::new(0x2000, false) };
    target.call(&mut ops, R10);
    target.call(&mut ops, R10);
    dynasm!(ops ; ret);
    target.finish(&mut ops);
    let mut bytes = ops.finalize().unwrap();
    assert_eq!(&bytes[11..13], &[0x49, 0xba]);
    assert_eq!(&bytes[21..], &[0x41, 0xff, 0xe2]);
    for (base, addr) in [(0x1_0000_0000usize, 0x1_0000_000bu64), (0x1000, 0x2000), (0x3000, 0x2000)] {
        assert_eq!(target.link(&mut bytes, base), base < 0x1_0000_0000);
        for site in [0, 5] {
            let disp = i32::from_le_bytes(bytes[site + 1..site + 5].try_into().unwrap());
            assert_eq!((base + site + 5) as i64 + i64::from(disp), addr as i64);
        }
    }
}
