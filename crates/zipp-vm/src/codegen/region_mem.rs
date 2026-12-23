// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

env_off_switch!(
    /// B244: skip redundant dense-Array snapshot helper calls after a native
    /// cross-call when the heap's coarse Array mutation epoch is unchanged.
    /// Off restores the unconditional post-call snapshot derivation.
    fn cross_array_snapshot_epoch_enabled() = "ZIPP_NO_CROSS_ARRAY_SNAPSHOT_EPOCH"
);

env_off_switch!(
    /// Inline a pinned flat-ASCII string's immutable UTF-16 unit length in a
    /// MEM region. The existing B190 quick-length helper remains the guarded
    /// fallback; disabling this switch isolates only the direct snapshot load.
    fn pinned_str_len_enabled() = "ZIPP_NO_PINNED_STR_LEN"
);

/// Emit one half of a pin-plan refresh without renumbering its stack slots.
/// The split lets cross-call completions always refresh TypedArrays/DataViews/
/// strings while guarding only dense Arrays with the B244 mutation epoch.
fn emit_refetch_ta_partition(
    ops: &mut crate::codegen::X64Asm,
    snapshot_helper: usize,
    plan: &TaPinPlan,
    arrays: bool,
) {
    for (j, pin) in plan.pins.iter().enumerate() {
        if is_arr_pin(pin.kind) != arrays {
            continue;
        }
        crate::codegen::emit::emit_ta_pin_snapshot_one(ops, pin, ta_slot_off(j), snapshot_helper);
    }
}

/// Re-derive only snapshots that license a direct builtin-method lane.
///
/// A call-free `SetProp` can overwrite one of those live prototype slots
/// without reallocating the heap or changing the holder's layout/version.  In
/// that case r13/r14 remain valid, and element/length-only snapshots remain
/// valid, but a STR/Array/DataView method snapshot must repeat its intrinsic
/// proof before another direct access.  Keep each pin's original stack index:
/// `TaPinPlan::access` addresses these slots by plan position.
fn emit_refetch_ta_methods(
    ops: &mut crate::codegen::X64Asm,
    snapshot_helper: usize,
    plan: &TaPinPlan,
) {
    for (j, pin) in plan.pins.iter().enumerate() {
        if pin.method_mask == 0 {
            continue;
        }
        crate::codegen::emit::emit_ta_pin_src_rdx(ops, pin.src);
        dynasm!(ops
            ; mov rcx, rdi
            ; mov r8d, pin.snapshot_tag() as i32
            ; lea r9, [rsp + ta_slot_off(j)]
            ; mov rax, QWORD snapshot_helper as i64
            ; call rax
        );
    }
}

#[inline]
fn cross_array_epoch_cache_off(c3_off: i32, plan: &TaPinPlan) -> Option<i32> {
    (cross_array_snapshot_epoch_enabled() && plan.pins.iter().any(|p| is_arr_pin(p.kind)))
        // B243 occupies the former tail with the live entry pointer. B244
        // reloads that pointer immediately before `call`, freeing this qword
        // as the one region-lifetime epoch cache without growing the frame.
        .then_some(c3_off + 56)
}

/// Post-user-code pin repair for a native cross-call. Non-Array pins always
/// rederive because detach/resize/reassignment has no relation to the Array
/// epoch. Array raw bases/lengths are reused only on a non-saturated equality
/// AND exact equality between every pin's live source Value and its cached
/// `obj_bits`. The identity half is required for `globalA = preexistingB`,
/// which changes no Heap payload and therefore cannot advance the epoch.
/// Any mismatch refreshes every Array pin and advances the stack cache.
/// The general `obj.name(args…)` route of a region's CallMethod: the
/// interpreter-IC call helper (`emit_region_call_ic`), which also emits the
/// op's bail block. A name-chosen builtin lane whose helper declined (a user
/// method of the same name) continues here.
#[allow(clippy::too_many_arguments)]
fn emit_region_general_method(
    ops: &mut crate::codegen::X64Asm,
    ip: usize,
    bail: dynasmrt::DynamicLabel,
    epilogue: dynasmrt::DynamicLabel,
    heap: &HeapHelpers,
    name: u32,
    obj: u16,
    arg_base: u16,
    argc: u16,
    dst: u16,
    refetch_pinned: bool,
    ta_refetch: Option<(usize, &TaPinPlan, Option<i32>)>,
) {
    let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
    let packed_args = ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64;
    emit_region_call_ic(
        ops,
        ip,
        bail,
        epilogue,
        heap.call_method_ic,
        packed_fip,
        packed_args,
        argc,
        dst,
        refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
        ta_refetch,
    );
}

/// RegExp construction and literal tests in a Tier C body or a MEM loop.
/// A probe miss replays just the probe. An object conversion can call user
/// code, so the IC route must refresh any region pins as well as the IC bases.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_regexp_op(
    ops: &mut crate::codegen::X64Asm,
    instr: &Instr,
    func_id: u32,
    ip: usize,
    bail: dynasmrt::DynamicLabel,
    epilogue: dynasmrt::DynamicLabel,
    refetch: Option<(usize, usize)>,
    ta_refetch: Option<(usize, &TaPinPlan, Option<i32>)>,
) {
    match *instr {
        Instr::NewRegExp {
            dst,
            pattern,
            flags,
            is_construct,
        } => {
            let packed_fip = ((func_id as u64) << 32) | ip as u64;
            emit_region_call_ic(
                ops,
                ip,
                bail,
                epilogue,
                crate::vm::jit_new_regexp_ic as *const () as usize,
                packed_fip,
                pattern as u64 | (flags as u64) << 16 | (is_construct as u64) << 32,
                0,
                dst,
                refetch,
                ta_refetch,
            );
        }
        Instr::RegExpLitProbe {
            dst,
            pattern,
            flags,
        } => {
            // `/re/.test(x)`'s probe: a pure read, no call protocol. A
            // literal whose core is not built yet replays the probe in
            // the interpreter, which builds it.
            dynasm!(ops
                ; mov rcx, rdi
                ; mov edx, func_id as i32
                ; mov r8d, pattern as i32
                ; mov r9d, flags as i32
                ; mov rax, QWORD crate::vm::jit_regexp_lit_probe as *const () as i64
                ; call rax
                ; .bytes crate::codegen::CMP_DEOPT
                ; je => bail
                ; mov [rbx + dreg(dst)], rax
            );
            emit_region_bail(ops, ip, bail, epilogue);
        }
        Instr::RegExpLitTest {
            dst,
            arg,
            pattern,
            flags,
        } => {
            // The direct lane first, as `RegExpMethod`'s: a decline has
            // done nothing and takes the interpreter's arm with the call
            // protocol; a committed throw bails.
            let slow = ops.new_dynamic_label();
            let direct_bail = ops.new_dynamic_label();
            let done = ops.new_dynamic_label();
            let consts = pattern as u64 | (flags as u64) << 32;
            dynasm!(ops
                ; mov rcx, rdi
                ; mov edx, func_id as i32
                ; mov r8, QWORD consts as i64
                ; mov r9, [rbx + dreg(arg)]
                ; mov rax, QWORD crate::vm::jit_regexp_lit_test as *const () as i64
                ; call rax
                ;; crate::codegen::emit_call_exits(ops, slow, direct_bail)
                ; mov [rbx + dreg(dst)], rax
            );
            if let Some((vb, icb)) = refetch {
                emit_refetch_pinned(ops, vb, Some(icb));
            }
            if let Some((snap, plan, cache)) = ta_refetch {
                emit_cross_refetch_ta(ops, snap, plan, cache);
            }
            emit_region_bail(ops, ip, direct_bail, epilogue);
            dynasm!(ops
                ; jmp => done
                ; => slow
            );
            let packed_fip = ((func_id as u64) << 32) | ip as u64;
            emit_region_call_ic(
                ops,
                ip,
                bail,
                epilogue,
                crate::vm::jit_regexp_lit_test_ic as *const () as usize,
                packed_fip,
                arg as u64 | (pattern as u64) << 16 | (flags as u64) << 40,
                0,
                dst,
                refetch,
                ta_refetch,
            );
            dynasm!(ops ; => done);
        }
        _ => unreachable!("not a RegExp construction or literal test"),
    }
}

pub(crate) fn emit_cross_refetch_ta(
    ops: &mut crate::codegen::X64Asm,
    snapshot_helper: usize,
    plan: &TaPinPlan,
    epoch_cache_off: Option<i32>,
) {
    let Some(cache) = epoch_cache_off else {
        emit_refetch_ta(ops, snapshot_helper, plan);
        return;
    };
    use crate::vm::host_api::JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET;
    emit_refetch_ta_partition(ops, snapshot_helper, plan, false);
    let refresh_arrays = ops.new_dynamic_label();
    let done = ops.new_dynamic_label();
    dynasm!(ops
        ; mov rax, [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
        ; cmp rax, [rsp + cache]
        ; jne => refresh_arrays
        // Saturation is permanently dirty: equality at MAX never licenses a
        // raw-pointer reuse, avoiding a theoretical wrap/ABA state.
        ; cmp rax, -1
        ; je => refresh_arrays
    );
    // Heap cleanliness says each cached occupant stayed put; source equality
    // separately says the binding still names that occupant. Check all Array
    // pins before licensing any raw read (one mismatch refreshes the group).
    for (j, pin) in plan.pins.iter().enumerate() {
        if !is_arr_pin(pin.kind) {
            continue;
        }
        crate::codegen::emit::emit_ta_pin_src_rax(ops, pin.src);
        dynasm!(ops
            ; cmp rax, [rsp + ta_slot_off(j)]
            ; jne => refresh_arrays
        );
    }
    dynasm!(ops
        ; jmp => done
        ; => refresh_arrays
    );
    emit_refetch_ta_partition(ops, snapshot_helper, plan, true);
    dynasm!(ops
        ; mov rax, [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
        ; mov [rsp + cache], rax
        ; => done
    );
}

env_off_switch! {
    /// Same-binary A/B switch for the guarded `hasOwnProperty.call` intrinsic.
    /// Read while compiling a region, never on the generated hot path.
    #[inline]
    fn has_own_call_intrinsic_enabled() = "ZIPP_NO_HASOWN_CALL_INTRINSIC"
}

/// Same-binary escape hatch for the guarded cyclic existing-field store
/// reducer. The switch is sampled while compiling a region, so the ordinary
/// loop pays no branch when the prefix is enabled.
#[inline]
fn field_write_stream_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_FIELD_WRITE_STREAM").is_none())
}

#[inline]
fn field_mixed_stream_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_FIELD_MIXED_STREAM").is_none())
}

/// The helper's own bytecode screen (`vm::field_stream`), as an admission
/// filter only: the FFI helper repeats every structural and runtime guard
/// before committing a write, and a miss falls through to the unchanged MEM
/// region.
fn field_write_stream_shape(proto: &FuncProto, start: usize, end: usize) -> bool {
    crate::vm::field_cyclic_write_shape(proto, start, end)
}

/// Cheap admission copy for the exact global cyclic read/write reducer.  The
/// FFI helper repeats the complete register/global/name relationship proof, so
/// this screen only prevents unrelated regions from paying a prefix call.
fn field_mixed_stream_shape(proto: &FuncProto, start: usize, end: usize) -> bool {
    use crate::bytecode::BitwiseOp;
    if end.checked_sub(start) != Some(26) || end + 1 >= proto.code.len() {
        return false;
    }
    let c = &proto.code;
    matches!(&c[start], Instr::LoadGlobal { .. })
        && matches!(&c[start + 1], Instr::LoadGlobal { .. })
        && matches!(&c[start + 2], Instr::JumpIfNotLt { target, .. }
            if *target as usize == end + 1)
        && matches!(&c[start + 3], Instr::LoadGlobal { .. })
        && matches!(
            &c[start + 6],
            Instr::Bitwise {
                op: BitwiseOp::And,
                ..
            }
        )
        && matches!(&c[start + 7], Instr::GetIndex { .. })
        && matches!(&c[start + 8], Instr::StoreGlobal { .. })
        && matches!(
            &c[start + 12],
            Instr::Bitwise {
                op: BitwiseOp::And,
                ..
            }
        )
        && matches!(&c[start + 15], Instr::SetProp { strict: false, .. })
        && matches!(&c[start + 18], Instr::GetProp { .. })
        && matches!(
            &c[start + 21],
            Instr::Bitwise {
                op: BitwiseOp::Or,
                ..
            }
        )
        && matches!(&c[start + 26], Instr::Jump { target } if *target as usize == start)
}

/// Whether a MEM region carries a `field-read-stream`, `field-write-stream`,
/// or `field-mixed-stream` prefix reducer (`jit_field_read_loop` /
/// `jit_field_write_loop`). Tier O skips promoting functions with an active
/// stream-reduced MEM region so it never overwrites the cyclic prefix reducer
/// with a scalar loop.
pub(crate) fn region_has_field_stream(proto: &FuncProto, start: u32, end: u32) -> bool {
    let (s, e) = (start as usize, end as usize);
    (field_read_stream_enabled() && field_read_stream_shape(proto, s, e))
        || (field_write_stream_enabled() && field_write_stream_shape(proto, s, e))
        || (field_mixed_stream_enabled() && field_mixed_stream_shape(proto, s, e))
}

/// Memory-based region codegen: every op loads operands from the register file
/// (with a type guard) and stores results back, globals via the pinned base
/// pointer. Correct and simple; ~4x faster than the interpreter but leaves
/// per-iteration memory traffic on the table (the register-promoting path above
/// removes it). Kept as the fallback for regions the allocator declines.
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn compile_region_mem(
    proto: &FuncProto,
    start: u32,
    end: u32,
    globals_base_helper: usize,
    heap: HeapHelpers,
    shared: &mut Option<proto_mem::SharedStubs>,
    const_strs: &FxHashMap<u32, u64>,
    ta_plan: &TaPinPlan,
    leaf_plan: &FxHashMap<usize, LeafInlinePlan>,
    method_plan: &FxHashMap<usize, MethodInlinePlan>,
    // Tier-C cross-call plan (B83): `Call` ips that get the native→native
    // cross-call attempt (fallback: the unchanged `call_ic` helper).
    cross_plan: &CrossCallPlan,
    // Per-site accessor-arm emission flags (the SITE GATE — indexed by the
    // local site number, `ic_site - heap.ic_base_idx`); built by
    // `Jit::register_ic_sites` from the ops that have actually filled an
    // accessor way. `ZIPP_ACC_ALWAYS_EMIT=1` sets every flag (wave-2's shape).
    ic_emit: &[IcSiteEmit],
    class_read: &ClassReadPlan,
    prop_key_ids: &[u32],
    enum_switches: &FxHashMap<usize, crate::codegen::EnumSwitchPlan>,
    meter: Option<crate::codegen::meter::Meter>,
    // An extended Python region (see `codegen::py::py_region_members`): the
    // loop plus the out-of-line blocks it reaches, `[start, end]` spanning
    // them all, with a membership flag per ip. A non-member ip, or a member
    // op the region tiers do not admit, compiles to an exit that resumes the
    // interpreter there.
    py_members: Option<&[bool]>,
) -> Option<JitFn> {
    let py_ext = py_members.is_some();
    if !py_ext && !region_can_compile(proto, start, end, Some(const_strs)) {
        return None;
    }
    let scalar_matchall = (!py_ext).then(|| rx_scalar_matchall_plan(proto, start, end)).flatten();
    let scalar_exec = (!py_ext).then(|| rx_scalar_exec_plan(proto, start, end, ta_plan)).flatten();
    // Scalarization elides source bytecodes and therefore their individual
    // meter charges. Metered execution retains the byte-for-byte ordinary
    // region/interpreter path rather than under-counting steps.
    if (scalar_matchall.is_some() || scalar_exec.is_some()) && meter.is_some() {
        return None;
    }
    let mut ops = crate::codegen::new_x64_asm();
    let (s, e) = (start as usize, end as usize);
    // A Python loop (see `codegen::py`).
    let py = py_ext || has_py_ops(&proto.code[s..=e]);
    // The ips an extended Python region compiles (every ip otherwise).
    let emitted = |ip: usize| -> bool {
        match py_members {
            None => true,
            Some(m) => {
                m.get(ip - s).copied().unwrap_or(false)
                    && (py_op_edges(&proto.code[ip]).is_some()
                        || py_body_op(&proto.code[ip])
                        || matches!(proto.code[ip], Instr::LoadConst { .. })
                        || region_op_admitted(
                            proto,
                            ip,
                            &proto.code[ip],
                            start,
                            end,
                            Some(const_strs),
                            None,
                            false,
                        ))
            }
        }
    };

    let jitdump = {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::env_var_os("ZIPP_JITDUMP").is_some())
    };
    if jitdump {
        for ip in s..=e {
            eprintln!("[dump] {ip}: {:?}", proto.code[ip]);
        }
    }

    // Does the region use the r13/r14 inline-cache pointers at all? GetProp/
    // SetProp use both. The call-free ForInLive version guard below also reads
    // r13, but only when its engine-private snapshot Array already has a dense-
    // Array pin (normally supplied by the adjacent GetIndex of the key).
    let has_prop = proto.code[s..=e]
        .iter()
        .any(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }));
    let forin_snapshot_pin = |obj: u16| {
        ta_plan
            .pins
            .iter()
            .position(|p| p.src == TaPinSrc::Reg(obj) && is_arr_pin(p.kind))
    };
    let has_forin_version_inline = forin_version_fast_enabled()
        && proto.code[s..=e].iter().any(|instr| match *instr {
            Instr::ForInLive { obj, .. } => forin_snapshot_pin(obj).is_some(),
            _ => false,
        });
    // ── Q4 leaf-call inlining ── the highest scratch slot any inlined callee
    // uses above the caller window (`reg_window + callee_reg_count`). Checked
    // ONCE at entry by `jit_regs_fits`; the result gates each inlined Call (a
    // tight-headroom run falls back to the per-call helper for every site).
    let do_leaf = !leaf_plan.is_empty();
    let do_method = !method_plan.is_empty();
    let has_direct_math_guard = heap.math_imul_guard.is_some()
        && proto.code[s..=e].iter().any(|i| {
            matches!(
                i,
                Instr::MathOp {
                    op: MathFn::Imul,
                    ..
                }
            )
        });
    // The Q4 leaf-inline identity guard re-checks the callee slot's live version
    // (read from r13, the pinned heap version-array base) to defeat GC slot-reuse
    // ABA. r13 is pinned at the prologue, but any intervening ALLOCATING / user-
    // code helper (jit_concat, a fallback call, …) can reallocate the versions
    // Vec and leave r13 STALE. So whenever the region inlines a call, the version
    // base must be re-derived after such helpers too — exactly where a GetProp/
    // SetProp region re-derives it. Fold `do_leaf` into the refetch gate.
    let refetch_pinned =
        has_prop || do_leaf || do_method || has_forin_version_inline || has_direct_math_guard;
    let max_scratch_top: u64 = leaf_plan
        .values()
        .map(|p| p.reg_window as u64 + p.callee_reg_count as u64)
        .chain(method_plan.values().map(|p| p.win_top as u64))
        .max()
        .unwrap_or(0);
    // Pinned-TypedArray snapshot slots: 32 bytes each, above the 32B shadow +
    // 8B 5th-arg slot. 32*n keeps the frame's 16-alignment. The leaf-inline
    // headroom flag adds one more 16B slot at the top of the frame.
    let n_ta = ta_plan.pins.len();
    // B189b/B243: 64 bytes of emitted-call scratch (prior activation 24B,
    // window base|flag 8B, result 8B, bail slot 8B, callee bits 8B, and an 8B
    // entry-or-B244-Array-epoch tail) between the TA pins and leaf flag.
    // `c3_off` is its base.
    let do_cross3 = cross_plan
        .values()
        .any(|site| !site.cross3.is_empty() || site.cross3m.is_some());
    let can_cross3_dyn = meter.is_none()
        && crate::codegen::cross3_enabled()
        && crate::codegen::cross3_dyn_enabled()
        && crate::codegen::cross3_inline_enabled()
        && crate::codegen::cross3_grow_enabled()
        && crate::codegen::cross3_sloppy_enabled();
    let mut cross3_dyn_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut spread_dyn_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut keyed_get_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut keyed_set_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut mega_prop_stubs: Option<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)> = None;
    let mut mega_set_stubs: Option<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)> = None;
    let mut deferred_prop_cold: Vec<RegionDeferredPropCold> = Vec::new();
    let int_case_chains = if !py && meter.is_none() {
        super::proto_mem::int_case_chains(proto, &[])
    } else {
        FxHashMap::default()
    };
    let mut pending_jtabs: Vec<(dynasmrt::DynamicLabel, Vec<dynasmrt::DynamicLabel>)> = Vec::new();
    let use_mega_prop = meter.is_none() && !crate::vm::icstats_enabled() && !py;
    let c3_off = 40 + 32 * n_ta as i32;
    // A region without that scratch keeps its Array-epoch cache in a 16-byte
    // slot of its own at the same base. The cache used to come only with the
    // scratch, so a loop such as `arr[j] = Promise.resolve(j)`, whose helper
    // call is followed by a pin refresh, called the snapshot helper on every
    // iteration: a tenth of the loop.
    let own_epoch_slot = !do_cross3 && cross_array_epoch_cache_off(c3_off, ta_plan).is_some();
    // The exec scalar helper computes four capture numbers at the call site,
    // but their bytecode destinations can be recycled as live accumulator
    // registers before each corresponding ToNum executes.  Keep those values
    // in native-frame scratch and publish them to the register file only at
    // their original ToNum positions.
    let scalar_exec_scratch_off =
        c3_off + if do_cross3 { 64 } else { 0 } + if own_epoch_slot { 16 } else { 0 };
    let frame = 40
        + 32 * n_ta as i32
        + if do_cross3 { 64 } else { 0 }
        + if own_epoch_slot { 16 } else { 0 }
        + if scalar_exec.is_some() { 32 } else { 0 }
        + if do_leaf || do_method { 16 } else { 0 };
    // Byte offset (from post-prologue rsp) of the headroom flag slot (1 = the
    // scratch window fits → inline; 0 = fall back to the per-call helper).
    let leaf_flag_off = frame - 8;
    // Re-derive the pins after any helper that can run user code.
    // B244/B256: the region-lifetime Array-epoch cache rides in the refetch
    // tuple so EVERY post-helper pin refresh (not only the cross-call one)
    // can skip the snapshot helper while the epoch and the pin's live source
    // identity both still match.
    let array_epoch_cache = if do_cross3 {
        cross_array_epoch_cache_off(c3_off, ta_plan)
    } else {
        own_epoch_slot.then_some(c3_off)
    };
    let ta_refetch = (n_ta > 0).then_some((heap.ta_snapshot, ta_plan, array_epoch_cache));
    // A SetProp data-way hit runs no user code, but it can still replace a
    // prototype method whose live identity licensed a raw method lane.  Only
    // plans carrying such a licence need the post-store repair; ordinary
    // element/length pins keep the pre-change SetProp byte stream.
    let ta_method_refetch =
        ta_refetch.filter(|(_, plan, _)| plan.pins.iter().any(|pin| pin.method_mask != 0));
    // B244 reuses the last qword of the 64-byte CROSS3 scratch as one coarse
    // Array-epoch cache for every dense-Array pin in the region. It exists only
    // when CROSS3 allocated that scratch; all other helper paths retain their
    // unconditional snapshot refresh.
    // Registers fed by a DOUBLE constant (`x * 1.5`, `i * 2654435761`): their
    // arithmetic skips the Int+Int fast path (it would fail every iteration).
    // Pure perf heuristic — a multiply-defined reg merely keeps the check.
    let mut const_dbl_regs: FxHashSet<u16> = FxHashSet::default();
    for instr in &proto.code[s..=e] {
        if let Instr::LoadConst { dst, idx } = *instr {
            if proto
                .constants
                .get(idx as usize)
                .is_some_and(|c| c.is_double())
            {
                const_dbl_regs.insert(dst);
            }
        }
    }
    let int_hint = |a: u16, b: u16| !const_dbl_regs.contains(&a) && !const_dbl_regs.contains(&b);
    // Truncation-only `Add`/`Sub`/`AddInt` results wrap in i32 (the Tier-C
    // rule; the proof runs over the WHOLE function because an exit hands the
    // frame's registers to the interpreter). `ZIPP_NO_INT32_TRUNC_ADD=1`
    // restores the overflow branch.
    let trunc_arith = trunc_only_arith_ips(proto);
    if crate::jitlog_enabled() {
        let sites = (s..=e).filter(|&ip| trunc_arith[ip]).count();
        if sites != 0 {
            eprintln!(
                "[jit] MEM region fn{} [{start},{end}] int32-trunc arith sites={sites}",
                heap.func_id
            );
        }
    }

    // Its long loops may move to bodies Tier O makes for them.
    let osr_polls = meter.is_none()
        && !py
        && scalar_matchall.is_none()
        && scalar_exec.is_none()
        && crate::codegen::opt_loop_ok(proto, heap.func_id);
    let mut osr_cold: Vec<(u32, dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)> = Vec::new();

    // One label per in-region ip (offset by `start`). Out-of-region jump targets
    // resolve to lazily-created exit stubs.
    let in_region: Vec<_> = (s..=e).map(|_| ops.new_dynamic_label()).collect();
    let mut exit_stubs: FxHashMap<u32, dynasmrt::DynamicLabel> = FxHashMap::default();
    let epilogue = ops.new_dynamic_label();
    // Every bail block after the code (`DeferredBails`).
    let deferred_bails = super::emit_misc::DeferredBails::begin();
    // Resume in the interpreter at the loop header if the hoisted `.length`
    // compute deopts at entry (`g` isn't a string/array).
    let entry_len_bail = ops.new_dynamic_label();
    let lbl = |ip: u32, in_region: &[dynasmrt::DynamicLabel]| in_region[(ip - start) as usize];
    // Step metering (a metered VM only) — see codegen::meter.
    let blocks = match py_members {
        None => crate::codegen::meter::block_map(meter, &proto.code, s, e),
        Some(_) => {
            let heads: Vec<bool> = (s..=e).map(|ip| !emitted(ip)).collect();
            crate::codegen::meter::block_map_split(meter, &proto.code, s, e, &heads)
        }
    };

    // ── prologue ── save callee-saved, stash inputs, fetch globals base, jump to
    // the loop header (OSR entry).
    dynasm!(ops
        ; push rbx
        ; push rsi
        ; push rdi
        ; push r12
        ; push r13
        ; push r14
        ; sub rsp, frame                  // 32B shadow + 8B 5th-arg slot + 32B/TA pin ⇒ rsp 16-aligned
        ; mov rbx, rcx                    // regs base
        ; mov rsi, rdx                    // resume_ip out-pointer
        ; mov rdi, r8                     // vm
        ; mov rcx, rdi                    // arg0 = vm
        ; mov rax, QWORD globals_base_helper as i64
        ; call rax
        ; mov r12, rax                    // pinned globals base pointer
        ; mov rcx, rdi
        ; mov rax, QWORD heap.versions_base as i64
        ; call rax
        ; mov r13, rax                    // pinned heap version-array base (IC)
        ; mov rcx, rdi
        ; mov rax, QWORD heap.ic_base as i64
        ; call rax
        ; mov r14, rax                    // pinned inline-cache table base
    );
    // A field-read prefix may reach the MEM tier either because its header needs
    // a MEM-only op (for example `UpvalGet`) or because DOUBLE register planning
    // declined later in the region. Host every recognized shape here as the
    // sound fallback; DOUBLE still wins whenever it compiles successfully.
    // The helper repeats the complete recognition and receiver/effect preflight;
    // a miss has changed no JS state and falls through below.
    let field_read_prefix = (meter.is_none() && !py)
        .then(|| pack_field_stream_region(heap.func_id, s, e))
        .flatten()
        .filter(|_| field_read_stream_enabled() && field_read_stream_shape(proto, s, e));
    if let Some(packed) = field_read_prefix {
        if crate::jitlog_enabled() {
            eprintln!(
                "[jit] MEM region fn{} [{start},{end}] field-read-stream prefix",
                heap.func_id
            );
        }
        let fallback = ops.new_dynamic_label();
        dynasm!(ops
            ; mov rcx, rdi
            ; mov rdx, rbx
            ; mov r8, QWORD packed as i64
            ; mov rax, QWORD crate::vm::jit_field_read_loop as *const () as usize as i64
            ; call rax
            ; test rax, rax
            ; je => fallback
            ; mov DWORD [rsi], (e + 1) as i32
            ; jmp => epilogue
            ; => fallback
        );
    }

    // The property-shape write phase is an exact cyclic loop whose only
    // observable effects are existing own-data-slot stores.  A guarded helper
    // preflights every receiver, then commits only the final value of each
    // touched slot and publishes the loop-carried locals.  It runs before any
    // TA pin or region-local state is materialized, so a guard miss has changed
    // nothing and simply enters the byte-identical ordinary region below.
    let field_write_prefix = (meter.is_none() && !py)
        .then(|| pack_field_stream_region(heap.func_id, s, e))
        .flatten()
        .filter(|_| {
            (field_write_stream_enabled() && field_write_stream_shape(proto, s, e))
                || (field_mixed_stream_enabled() && field_mixed_stream_shape(proto, s, e))
        });
    if let Some(packed) = field_write_prefix {
        if crate::jitlog_enabled() {
            eprintln!(
                "[jit] MEM region fn{} [{start},{end}] field-write-stream prefix",
                heap.func_id
            );
        }
        let fallback = ops.new_dynamic_label();
        dynasm!(ops
            ; mov rcx, rdi
            ; mov rdx, rbx
            ; mov r8, QWORD packed as i64
            ; mov rax, QWORD crate::vm::jit_field_write_loop as *const () as usize as i64
            ; call rax
            ; test rax, rax
            ; je => fallback
            ; mov DWORD [rsi], (e + 1) as i32
            ; jmp => epilogue
            ; => fallback
        );
    }
    // Pin each TypedArray's `{obj_bits, base, len}` snapshot (entry derivation).
    if let Some((snap, plan, _)) = ta_refetch {
        emit_refetch_ta(&mut ops, snap, plan);
    }
    if let Some(cache) = array_epoch_cache {
        use crate::vm::host_api::JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET;
        dynasm!(ops
            ; mov rax, [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
            ; mov [rsp + cache], rax
        );
    }
    // ── Q4 leaf-inline headroom check (once per entry) ── `jit_regs_fits(vm,
    // rbx, max_scratch_top)` → 1 if the carved scratch windows lie inside the
    // pinned register file (the common case). Stash the 0/1 in the flag slot;
    // each inlined Call site reads it and falls back to the helper on 0. rbx is
    // callee-saved (survives the call); rcx/rdx/r8 are volatile scratch here.
    if do_leaf || do_method {
        emit_regs_fits_check(&mut ops, max_scratch_top, leaf_flag_off, heap.regs_fits);
    }

    // ── loop-invariant `g.length` hoist ── compute it ONCE here (reusing the
    // GetProp miss helper, which returns string/array `.length` directly) instead
    // of a helper call every iteration. The body skips the hoisted GetProp, so its
    // dst keeps this value. If `g` isn't a string/array at entry the helper deopts
    // → resume the loop in the interpreter (it recomputes `.length` correctly).
    let hoisted_len = if py_ext { None } else { hoistable_length(proto, start, end) };
    if let Some((_get_ip, dst, g, name_idx)) = hoisted_len {
        let packed = ((heap.func_id as u64) << 32) | name_idx as u64;
        dynasm!(ops
            ; mov rdx, [r12 + (g as i32) * 8]     // obj bits = globals[g]
            ; mov rcx, rdi                         // vm
            // Pseudo-site: u32::MAX makes any fill a no-op (`set_ic` ignores
            // it). A real site id here could cross-pollute another site's ways
            // with a DIFFERENT KEY's slot (same receiver identity → wrong slot).
            ; mov r8d, -1                          // site_idx = u32::MAX

            ; mov r9, QWORD packed as i64
            ; mov rax, QWORD heap.get_prop_miss as i64
            ; call rax
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => entry_len_bail
            ; mov r10, QWORD PROP_VIA_IC as i64       // accessor `length` etc.
            ; cmp rax, r10
            ; je => entry_len_bail
            ; mov [rbx + dreg(dst)], rax
        );
    }
    dynasm!(ops ; jmp => lbl(start, &in_region));

    // B118 fused compare→branch: `cmp {dst} ; JumpIfTrue/False{cond: dst}` at
    // the very next ip fuses (see `emit_fused_cmp_branch_head`). Detection
    // only — the JumpIf stays emitted (it is a jump target of chained `||`/`&&`
    // arms). Declined under step metering: the fused branch would skip the
    // JumpIf block's charge.
    let cmp_branch_pair = |ip: usize, dst: u16| -> Option<(bool, u32)> {
        if !mem_cmp_fuse_enabled() || blocks.is_some() || ip + 2 > e || py_ext {
            return None;
        }
        match proto.code[ip + 1] {
            Instr::JumpIfFalse { cond, target } if cond == dst => Some((true, target)),
            Instr::JumpIfTrue { cond, target } if cond == dst => Some((false, target)),
            _ => None,
        }
    };
    // As Tier C's (`proto_mem`): a fused compare whose other operand the
    // previous instruction, inside the region and reached only from it, set
    // to an Int constant. The region is entered at its head alone.
    let mut jump_target = vec![false; proto.code.len()];
    for i in &proto.code {
        if let Some(t) = crate::codegen::fn_int::bytecode_control_target(i) {
            if let Some(slot) = jump_target.get_mut(t as usize) {
                *slot = true;
            }
        }
    }
    let prev_load_int = |ip: usize, reg: u16| -> Option<i32> {
        if ip <= s || jump_target[ip] || !crate::codegen::emit_misc::const_cmp_enabled() {
            return None;
        }
        match proto.code[ip - 1] {
            Instr::LoadInt { dst, val } if dst == reg => Some(val),
            _ => None,
        }
    };
    let cmp_const_operand = |ip: usize, a, b, cmp| {
        if ip > s && !jump_target[ip] {
            fused_cmp_imm(proto, ip, a, b, cmp)
        } else {
            None
        }
    };
    // The k-th GetProp/SetProp in the region uses inline-cache site `ic_site`.
    let mut ic_site = heap.ic_base_idx;
    let loop_align = crate::codegen::emit_misc::jit_loop_align();
    let loop_heads = crate::codegen::emit_misc::loop_heads(&proto.code, s, e);
    for ip in s..=e {
        if loop_align != 0 && loop_heads[ip - s] {
            crate::codegen::emit_misc::align_loop_head(&mut ops, loop_align);
        }
        // Skip the hoisted `.length` GetProp — its dst already holds the value
        // (computed once in the prologue). The label is still emitted so jumps
        // into this ip resolve; the op itself is elided.
        if let Some((get_ip, ..)) = hoisted_len {
            if ip == get_ip {
                dynasm!(ops ; => lbl(ip as u32, &in_region));
                continue;
            }
        }
        let ipl = lbl(ip as u32, &in_region);
        dynasm!(ops ; => ipl);
        if !emitted(ip) {
            // An extended Python region's exit: the interpreter resumes here.
            // A skipped property op still owns its inline-cache site number.
            if matches!(proto.code[ip], Instr::GetProp { .. } | Instr::SetProp { .. }) {
                ic_site += 1;
            }
            dynasm!(ops
                ; mov DWORD [rsi], ip as i32
                ; jmp => epilogue
            );
            continue;
        }
        crate::codegen::meter::charge_block(&mut ops, &blocks, ip, &mut exit_stubs);
        if let Some(plan) = scalar_exec.filter(|p| p.result_reload_ip == ip) {
            // The call helper left its true/null control value in
            // call_result_reg. Mirror the skipped LoadGlobal into its original
            // destination (the allocator need not reuse the call register).
            dynasm!(ops
                ; mov rax, [rbx + dreg(plan.call_result_reg)]
                ; mov [rbx + dreg(plan.result_test_reg)], rax
            );
            continue;
        }
        if let Some(plan) = scalar_exec {
            if let Some(g) = plan.capture_tonum_ips.iter().position(|&p| p == ip) {
                let dst = plan.tonum_dsts[g];
                let off = scalar_exec_scratch_off + 8 * g as i32;
                dynasm!(ops
                    ; mov rax, [rsp + off]
                    ; mov [rbx + dreg(dst)], rax
                );
                continue;
            }
            if plan.elides_capture_ip(ip) {
                // The helper staged the four numeric captures in native-frame
                // scratch; the publication/capture-only bytecodes have no
                // remaining source effect.
                continue;
            }
        }
        let bail = ops.new_dynamic_label();
        match proto.code[ip] {
            // An extended Python region's string load the dispatcher did not
            // intern (its out-of-line code): resolved at run time.
            Instr::LoadConst { dst, idx }
                if py_ext
                    && single_char_const_bits(proto, proto.constants[idx as usize]).is_none()
                    && !const_strs.contains_key(&idx)
                    && !proto.constants[idx as usize].is_number() =>
            {
                let (vb, icb) = (heap.versions_base, heap.ic_base);
                emit_py_load_const(&mut ops, heap.func_id, dst, idx, &mut |ops| {
                    if refetch_pinned {
                        emit_refetch_pinned(ops, vb, Some(icb));
                    }
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(ops, snap, plan, cache);
                    }
                });
            }
            // A Python loop's counters are Python ints (BigInts): see
            // `codegen::py`. Ahead of the JavaScript arms below.
            Instr::AddInt { dst, a, imm, upd } if py => {
                let (vb, icb) = (heap.versions_base, heap.ic_base);
                emit_py_add_int(&mut ops, dst, a, imm, upd, bail, &mut |ops| {
                    if refetch_pinned {
                        emit_refetch_pinned(ops, vb, Some(icb));
                    }
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(ops, snap, plan, cache);
                    }
                });
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::JumpIfNotLt { a, b, target } | Instr::JumpIfNotLe { a, b, target } if py => {
                let le = matches!(proto.code[ip], Instr::JumpIfNotLe { .. });
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                emit_py_jump_if_not(&mut ops, a, b, le, t, bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::LoadInt { dst, val } => {
                if let Some(plan) = int_case_chains.get(&ip).filter(|p| ip + 3 * p.n_cases <= e) {
                    let after = region_target(
                        (ip + 3 * plan.n_cases) as u32,
                        start,
                        end,
                        &in_region,
                        &mut exit_stubs,
                        &mut ops,
                    );
                    super::proto_mem::emit_int_case_jtab(
                        &mut ops,
                        plan,
                        |ops, t| region_target(t, start, end, &in_region, &mut exit_stubs, ops),
                        after,
                        &mut pending_jtabs,
                    );
                }
                let boxed = INT_TAG | (val as u32 as u64);
                dynasm!(ops
                    ; mov rax, QWORD boxed as i64
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::LoadConst { dst, idx } => {
                // A single-ASCII-char string constant materialises as its
                // INTERNED slot (the same boxed Value `s[i]` yields), so a later
                // `=== "x"` is a bits compare; a multi-char string constant uses
                // the bits interned at REGION-COMPILE time (rooted for the VM's
                // life in `jit_const_strings`); numeric consts use raw bits.
                let c = proto.constants[idx as usize];
                let bits = single_char_const_bits(proto, c)
                    .or_else(|| const_strs.get(&idx).copied())
                    .unwrap_or_else(|| c.bits());
                dynasm!(ops
                    ; mov rax, QWORD bits as i64
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::Move { dst, src } => {
                dynasm!(ops
                    ; mov rax, [rbx + dreg(src)]
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::LoadGlobal { dst, idx } => {
                if !py && meter.is_none() {
                    if let Some(plan) = enum_switches
                        .get(&ip)
                        .filter(|p| p.upval_idx.is_none() && ip + 4 * p.n_cases <= e)
                    {
                        let route_miss = ops.new_dynamic_label();
                        let after = region_target(
                            (ip + 4 * plan.n_cases) as u32,
                            start,
                            end,
                            &in_region,
                            &mut exit_stubs,
                            &mut ops,
                        );
                        emit_route_guard(&mut ops, route_miss);
                        super::proto_mem::emit_enum_case_jtab(
                            &mut ops,
                            plan,
                            proto.upvalues.len(),
                            proto.upvalues_are_vals(),
                            |ops, t| region_target(t, start, end, &in_region, &mut exit_stubs, ops),
                            after,
                            &mut pending_jtabs,
                        );
                        dynasm!(ops ; => route_miss);
                    }
                }
                emit_route_guard(&mut ops, bail);
                dynasm!(ops
                    ; mov rax, [r12 + (idx as i32) * 8]
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::StoreGlobal { idx, src }
            | Instr::StoreGlobalStrict { idx, src }
            | Instr::StoreGlobalResolved { idx, src } => {
                if let Some(plan) = scalar_exec.filter(|p| p.result_store_ip == ip) {
                    let done = ops.new_dynamic_label();
                    // Success is represented by TRUE while the real Array is
                    // pending; a semantic miss is NULL and must publish now.
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(src)]
                        ; mov r10, QWORD Value::TRUE.bits() as i64
                        ; cmp rax, r10
                        ; je => done
                        ; mov [r12 + (plan.result_global as i32) * 8], rax
                        ; => done
                    );
                    continue;
                }
                if scalar_matchall.is_some_and(|p| p.result_store_ip == ip) {
                    // The match range is pending in RegexpIterRec. It becomes
                    // observable in this global only at the final flush (or
                    // before any exit/re-entry); the exact capture consumer
                    // below reads the range directly.
                    continue;
                }
                emit_route_guard(&mut ops, bail);
                dynasm!(ops
                    ; mov rax, [rbx + dreg(src)]
                    ; mov [r12 + (idx as i32) * 8], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Add { dst, a, b } => {
                // Int+Int fast path (32-bit add + overflow check, Int result —
                // the interpreter's `checked_add`; a truncation-only result
                // wraps instead, see `trunc_arith`), then the numeric f64 path;
                // non-number operands (strings, objects) fall back to
                // `jit_concat` — the SAME `add_values` the interpreter's Add
                // runs (concat / numeric / coercion). The helper may allocate
                // or run user coercion code, so the pinned pointers are
                // re-derived when the region reads them.
                let slow = ops.new_dynamic_label();
                let f64_path = ops.new_dynamic_label();
                let done_a = ops.new_dynamic_label();
                if int_hint(a, b) {
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(a)]
                        ; mov rcx, [rbx + dreg(b)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => f64_path
                        ; mov r10, rcx
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => f64_path
                        ; add eax, ecx
                    );
                    if !trunc_arith[ip] {
                        dynasm!(ops ; jo => f64_path); // overflow → f64 (reloads operands)
                    }
                    box_eax(&mut ops, dst);
                    dynasm!(ops ; jmp => done_a);
                }
                dynasm!(ops ; => f64_path);
                load_num_xmm(&mut ops, a, 0, slow);
                load_num_xmm(&mut ops, b, 1, slow);
                dynasm!(ops ; addsd xmm0, xmm1);
                store_xmm(&mut ops, dst);
                dynasm!(ops
                    ; jmp => done_a
                    ; => slow
                );
                if let Some(plan) = scalar_matchall.filter(|p| p.add_ip == ip) {
                    // A non-number would enter the ordinary Add helper, which
                    // can invoke valueOf/toString. Publish the pending km first,
                    // then exit and let the interpreter execute this Add once.
                    // No native re-entry means global-route and pin invariants
                    // cannot be invalidated behind the scalar plan.
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(plan.iter_reg)]
                        ; mov r8d, plan.result_global as i32
                        ; mov r9d, 1                         // slow/re-entry census
                        ; mov rax, QWORD heap.regexp_scalar_flush as i64
                        ; call rax
                        ; mov DWORD [rsi], ip as i32
                        ; jmp => epilogue
                    );
                } else if let Some(plan) = scalar_exec.filter(|p| p.add_ips.contains(&ip)) {
                    // Any non-number would enter observable ToPrimitive.  The
                    // exact result must exist in its global before replaying
                    // this Add in the interpreter.
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov edx, plan.result_global as i32
                        ; mov r8d, 1                         // slow/re-entry
                        ; mov rax, QWORD heap.regexp_scalar_exec_flush as i64
                        ; call rax
                        ; mov DWORD [rsi], ip as i32
                        ; jmp => epilogue
                    );
                } else {
                    emit_concat_memo_fast(&mut ops, dst, a, b, done_a);
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(a)]
                        ; mov r8, [rbx + dreg(b)]
                        ; mov rax, QWORD heap.concat as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail                          // IC-style redo (nothing ran)
                        ; .bytes crate::codegen::CMP_THREW
                        ; je => bail                          // threw (pending_throw set) → unwind, NOT redo
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    // `add_values` can run user coercion code (valueOf) —
                    // re-derive the pinned TypedArray snapshots.
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                    }
                }
                dynasm!(ops ; => done_a);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Sub { dst, a, b } => dbinop(
                &mut ops,
                ip,
                bail,
                epilogue,
                dst,
                a,
                b,
                DOp::Sub,
                int_hint(a, b),
                trunc_arith[ip],
                ArithFb::None,
            ),
            Instr::Mul { dst, a, b } => dbinop(
                &mut ops,
                ip,
                bail,
                epilogue,
                dst,
                a,
                b,
                DOp::Mul,
                int_hint(a, b),
                false,
                ArithFb::None,
            ),
            Instr::Div { dst, a, b } => dbinop(
                &mut ops,
                ip,
                bail,
                epilogue,
                dst,
                a,
                b,
                DOp::Div,
                false,
                false,
                ArithFb::None,
            ),
            Instr::Mod { dst, a, b } => {
                // `a % b` for INTEGER-valued operands via i64 idiv (exact, and the
                // remainder takes the dividend's sign — JS `%` for integers).
                // Non-integer operands or `% 0` bail to the interpreter (true fmod
                // / NaN). xmm2/rax/rcx/rdx are scratch in this memory path.
                let as_dbl = ops.new_dynamic_label();
                let mod_done = ops.new_dynamic_label();
                let rem_signed = ops.new_dynamic_label();
                if crate::codegen::int_mod_enabled() {
                    let dbl_mod = ops.new_dynamic_label();
                    if let Some(d) = prev_load_int(ip, b).filter(|&d| d > 0 && a != b) {
                        emit_int_mod_imm(&mut ops, dst, a, d, dbl_mod, mod_done);
                    } else {
                        emit_int_mod_fast(&mut ops, dst, a, b, dbl_mod, mod_done);
                    }
                    dynasm!(ops ; => dbl_mod);
                }
                load_num_xmm(&mut ops, a, 0, bail); // xmm0 = a
                load_num_xmm(&mut ops, b, 1, bail); // xmm1 = b
                dynasm!(ops
                    ; cvttsd2si rax, xmm0            // a → i64 (trunc toward 0)
                    ; cvttsd2si rcx, xmm1            // b → i64
                    ; test rcx, rcx
                    ; jz => bail                     // % 0 → NaN (interp)
                    // idiv #DE guard: i64::MIN % -1 overflows the quotient and
                    // faults the process (reachable: a == -(2^63) round-trips the
                    // integer guard exactly). `a % -1` is ±0 and rare — interp.
                    ; cmp rcx, -1
                    ; je => bail
                    ; cvtsi2sd xmm2, rax
                    ; ucomisd xmm2, xmm0
                    // NaN compares UNORDERED (ZF=PF=CF=1), so `jne` does not
                    // take — the guard fell through and ran `idiv` on the
                    // integer-indefinite i64::MIN that `cvttsd2si` produced.
                    // `NaN % 1` returned 0, and `NaN % -1` raised #DE and killed
                    // the process (i64::MIN / -1 overflows the quotient). The
                    // rest of the codegen pairs `jne` with `jp` — these three
                    // copies of this block did not.
                    ; jp => bail                     // a is NaN → fmod (interp)
                    ; jne => bail                    // a not integer-valued → fmod
                    ; cvtsi2sd xmm2, rcx
                    ; ucomisd xmm2, xmm1
                    ; jp => bail                     // b is NaN → fmod (interp)
                    ; jne => bail                    // b not integer-valued → fmod
                    ; cqo                            // sign-extend rax into rdx:rax
                    ; idiv rcx                       // rdx = a % b (i64 remainder)
                    // Zero remainder from a NEGATIVE dividend (including -0.0,
                    // which passes the integer-valued guard because 0.0 == -0.0)
                    // is -0 in JS. Boxing it as Int(0) loses that. xmm0 still
                    // holds the original dividend; rax is dead after the idiv.
                    ; test rdx, rdx
                    ; jnz => rem_signed
                    ; movq rax, xmm0
                    ; test rax, rax
                    ; js => bail
                    ; => rem_signed
                    // Box the remainder as an Int Value when it fits i32 (it does
                    // for any |b| ≤ 2^31). Keeping it Int — not a double — means a
                    // downstream `s += (i%k)` concat hits the interned-digit fast
                    // path instead of allocating a string per element.
                    ; movsxd r8, edx
                    ; cmp r8, rdx
                    ; jne => as_dbl
                    ; mov r8, QWORD INT_TAG as i64
                    ; mov eax, edx                   // zero-extend i32 payload
                    ; or rax, r8
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => mod_done
                    ; => as_dbl
                    ; cvtsi2sd xmm0, rdx             // large remainder → double Value
                    ; movq rax, xmm0
                    ; mov [rbx + dreg(dst)], rax
                    ; => mod_done
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::AddInt { dst, a, imm, upd } => {
                // Int fast path (the interpreter's `checked_add` — keeps loop
                // counters Int so element-access keys stay on their cheap
                // path), f64 fallback otherwise / on overflow. A truncation-
                // only result wraps (see the `Add` arm).
                let f64_path = ops.new_dynamic_label();
                let done_ai = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(a)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, INT_TAG_HI as i32
                    ; jne => f64_path
                    ; add eax, imm
                );
                if !trunc_arith[ip] {
                    dynasm!(ops ; jo => f64_path);
                }
                box_eax(&mut ops, dst);
                dynasm!(ops ; jmp => done_ai ; => f64_path);
                load_num_xmm(&mut ops, a, 0, bail);
                emit_add_int_f64(&mut ops, imm, upd);
                store_xmm(&mut ops, dst);
                dynasm!(ops ; => done_ai);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Neg { dst, a } => {
                // FLIP THE SIGN BIT. `0.0 - a` looks equivalent but is not: under
                // round-to-nearest `0.0 - 0.0` is `+0.0`, so `-(+0)` produced `+0`
                // and `1 / -0` gave `Infinity`. JS negation is defined on the sign
                // bit, and the literal `-0` lowers to `LoadInt 0; Neg`.
                load_num_xmm(&mut ops, a, 1, bail);
                dynasm!(ops
                    ; mov rax, QWORD (1u64 << 63) as i64
                    ; movq xmm0, rax
                    ; xorpd xmm0, xmm1
                );
                store_xmm(&mut ops, dst);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Bitwise { dst, a, b, op } => {
                // ToInt32 both operands (Int payloads or exactly-integral
                // i32-range doubles — see `load_toint32`; everything else
                // bails), then the 32-bit op. x86 32-bit shifts mask the count
                // to 5 bits — exactly JS's `& 31`. Results always fit i32
                // (boxed Int) except `>>>`, whose u32 result may exceed
                // i32::MAX and is then boxed as an (exact) double.
                use crate::bytecode::BitwiseOp as B;
                // An operand the previous `LoadInt` set is its constant, with
                // no load or conversion (`x | 0`, `i & 15`, `h >>> 0`).
                match (prev_load_int(ip, a).filter(|_| a != b), prev_load_int(ip, b).filter(|_| a != b)) {
                    (_, Some(cb)) => {
                        load_toint32(&mut ops, a, bail);
                        dynasm!(ops ; mov ecx, cb); // eax = a, ecx = b
                    }
                    (Some(ca), None) => {
                        load_toint32(&mut ops, b, bail);
                        dynasm!(ops ; mov ecx, eax ; mov eax, ca); // eax = a, ecx = b
                    }
                    (None, None) => {
                        load_toint32(&mut ops, a, bail);
                        dynasm!(ops ; mov r8d, eax); // stash a
                        load_toint32(&mut ops, b, bail);
                        dynasm!(ops ; mov ecx, eax ; mov eax, r8d); // eax = a, ecx = b
                    }
                }
                match op {
                    B::And => {
                        dynasm!(ops ; and eax, ecx);
                        box_eax(&mut ops, dst);
                    }
                    B::Or => {
                        dynasm!(ops ; or eax, ecx);
                        box_eax(&mut ops, dst);
                    }
                    B::Xor => {
                        dynasm!(ops ; xor eax, ecx);
                        box_eax(&mut ops, dst);
                    }
                    B::Shl => {
                        dynasm!(ops ; shl eax, cl);
                        box_eax(&mut ops, dst);
                    }
                    B::Shr => {
                        dynasm!(ops ; sar eax, cl);
                        box_eax(&mut ops, dst);
                    }
                    B::Ushr => {
                        let as_dbl = ops.new_dynamic_label();
                        let done_u = ops.new_dynamic_label();
                        dynasm!(ops
                            ; shr eax, cl
                            ; test eax, eax
                            ; js => as_dbl                // u32 > i32::MAX → double
                        );
                        box_eax(&mut ops, dst);
                        dynasm!(ops
                            ; jmp => done_u
                            ; => as_dbl
                            ; mov eax, eax                // zero-extend u32 into rax
                            ; cvtsi2sd xmm0, rax          // exact (< 2^32)
                            ; movq rax, xmm0
                            ; mov [rbx + dreg(dst)], rax
                            ; => done_u
                        );
                    }
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Not { dst, a } => {
                // `!x`: a Bool flips its payload bit in place (the tag survives
                // the xor); anything else asks the read-only `jit_truthy`
                // helper (handles Int/double/heap incl. empty strings and
                // [[IsHTMLDDA]]) and flips its 0/1.
                let slow = ops.new_dynamic_label();
                let done_n = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(a)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, (INT_TAG_HI + 1) as i32   // Bool tag 0x7FFA
                    ; jne => slow
                    ; xor rax, 1                          // flip the payload bit
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => done_n
                    ; => slow
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, rax                        // value bits
                    ; mov rax, QWORD heap.truthy as i64
                    ; call rax
                    ; xor rax, 1                          // !truthy
                    ; mov r8, QWORD BOOL_TAG as i64
                    ; or rax, r8
                    ; mov [rbx + dreg(dst)], rax
                    ; => done_n
                );
            }
            Instr::LoadBool { dst, val } => {
                // Materialise the boolean Value bits (BOOL_TAG | 0/1) inline.
                let bits = BOOL_TAG | (val as u64);
                dynasm!(ops
                    ; mov rax, QWORD bits as i64
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::LoadUndefined { dst } => {
                dynasm!(ops
                    ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::TypeOfIs { dst, a, code, neg } => {
                // Fused typeof compare (jit_typeof_is): PURE, total — no bail,
                // no refetch. Non-heap tags answer inline; heap values call
                // the helper (`emit_typeof_is`).
                emit_typeof_is(&mut ops, dst, a, code, neg, heap.typeof_is);
            }
            Instr::TypeOfSame { dst, a, b, neg } => {
                emit_typeof_same(&mut ops, dst, a, b, neg, heap.typeof_same);
            }
            Instr::TypeOf { dst, a } => {
                // `typeof v` → its canonical result string (`jit_typeof`):
                // total, no user code; refetched after, as Tier C's arm does.
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(a)]
                    ; mov rax, QWORD heap.typeof_str as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
            }
            Instr::LoadNull { dst } => {
                dynasm!(ops
                    ; mov rax, QWORD Value::NULL.bits() as i64
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::CheckCoercible { src } => {
                // RequireObjectCoercible: a null/undefined operand bails to the
                // interpreter (which throws the TypeError exactly); every other
                // value is a no-op. Pure, call-free, no alloc.
                dynasm!(ops
                    ; mov rax, [rbx + dreg(src)]
                    ; mov r10, QWORD Value::NULL.bits() as i64
                    ; cmp rax, r10
                    ; je => bail
                    ; mov r10, QWORD Value::UNDEFINED.bits() as i64
                    ; cmp rax, r10
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::MathOp {
                dst,
                op,
                callee,
                this_v,
                arg_base,
                argc,
            } => emit_math_op(
                &mut ops,
                ip,
                bail,
                epilogue,
                dst,
                op,
                callee,
                this_v,
                arg_base,
                argc,
                heap.math_unary,
                heap.math_two,
                heap.math_imul_guard,
            ),
            Instr::CellGet { dst, cell } => {
                // Per-op captured-cell read (jit_cell_get). NEVER hoisted: a
                // Call/CallMethod earlier in the region may have run an inner
                // closure that mutated the cell, so the live value is re-read
                // here every execution. A TDZ cell returns SELF_CALL_DEOPT → bail
                // (the interpreter then throws the ReferenceError at this ip).
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(cell)]        // cell Value bits
                    ; mov rax, QWORD heap.cell_get as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // TDZ → interpreter throws
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::GetIndexConcat {
                dst,
                obj,
                name,
                key,
            } => {
                // `obj["name" + i]`. The helper answers only the own-DATA hit on
                // a plain object with an Int key — no allocation (the key goes
                // into a reused scratch buffer) and no user code — and deopts on
                // a miss so the interpreter runs the real computed read
                // (prototype chain, accessors, arrays). `packed` keeps the call
                // to four register args.
                let packed: u64 = ((heap.func_id as u64) << 32) | (name as u64);
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(obj)]         // receiver bits
                    ; mov r8, QWORD packed as i64        // (func_id << 32) | name
                    ; mov r9, [rbx + dreg(key)]          // key bits
                    ; mov rax, QWORD heap.get_index_concat as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // miss / exotic → interpreter
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ToConcatKey { dst, src } => {
                // The fused write's evaluation-order shim: identity for
                // primitives and heap strings (pure helper), deopt for a heap
                // value whose ToPrimitive protocol is user code. No refetch.
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(src)]         // value bits
                    ; mov rax, QWORD heap.to_concat_key as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // object key → interpreter
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::DeleteIndex { dst, obj, key, .. } => {
                // Narrow ordinary computed delete. The helper accepts only an
                // exact descriptor-free, non-arguments Array and a non-negative
                // tagged Int. That served case always returns true, so `strict`
                // is immaterial; every shape that could return false, throw, run
                // coercion/user code, or need arguments unmapping deopts before
                // mutation and re-executes this ip in the interpreter.
                //
                // Success overwrites at most one existing element with HOLE and
                // bumps the live version word. It cannot allocate/re-enter or
                // reallocate the Vec, so r13/r14 and every pin's identity/base/len
                // remain valid and no post-call refetch is owed.
                if crate::jitlog_enabled() {
                    eprintln!("[jit] MEM array DeleteIndex helper emitted at ip {ip}");
                }
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(obj)]         // receiver bits
                    ; mov r8, [rbx + dreg(key)]          // key bits
                    ; mov rax, QWORD heap.delete_index as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // untouched → interpreter
                    ; mov [rbx + dreg(dst)], rax         // Value::TRUE
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::DeleteIndexConcat {
                dst,
                obj,
                name,
                key,
                strict,
            } => {
                // `delete obj["name" + i]` (W19 M3). This is the op that kept
                // the whole delete loop off the JIT: there was no Delete arm at
                // all here, so `[145,155]` DECLINED and was blacklisted.
                //
                // The helper is a thin wrapper over `Vm::delete_index_concat`,
                // the exact function the interpreter arm calls, so there is no
                // guard chain to get wrong and NO deopt sentinel — a Proxy, a
                // global, a frozen object, a non-Int key all go through the
                // same shared waterfall they already did. The one non-Value
                // return is CALL_THREW (strict-mode `delete` of a
                // non-configurable property, a throwing Proxy trap, a throwing
                // key coercion): the delete attempt and any trap side effects
                // ALREADY happened, so the region unwinds and must never
                // re-execute the op.
                //
                // `strict` rides the stack as arg 5 (the SetIndexConcat shape).
                // `dst` is written BEFORE the refetch calls, which clobber the
                // caller-saved registers (the StrConcat ordering).
                //
                // The refetch is MANDATORY and for a stronger reason than the
                // key-add case: a successful delete `Vec::remove`s the slot,
                // shifting every later key down, and calls `bump_version`, so
                // the heap version array, the IC table and any pinned
                // TypedArray snapshot may all have moved or gone stale.
                let packed: u64 = ((heap.func_id as u64) << 32) | (name as u64);
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(obj)]         // receiver bits
                    ; mov r8, QWORD packed as i64        // (func_id << 32) | name
                    ; mov r9, [rbx + dreg(key)]          // key bits
                    ; mov rax, QWORD strict as i64
                    ; mov [rsp + 32], rax                // 5th arg: strict flag
                    ; mov rax, QWORD heap.delete_index_concat as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                         // threw: unwind, do NOT re-execute
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::SetIndexConcat {
                obj,
                name,
                key,
                val,
            } => {
                // `obj["name" + i] = v`. The selected pure helper returns a
                // distinct sentinel for an own writable-data HIT or a
                // proven-clean new append. Those two arms share the
                // interpreter's prebuilt-key proof and cannot allocate a VM
                // heap object, collect, or run user code, so r13/r14 and raw
                // element/length snapshots remain valid. A pure writable hit
                // can nevertheless replace a method-licensing slot on an
                // ordinary prototype (`"getUint" + 32` on DataView.prototype),
                // so method-bearing plans take the same narrow repair join as
                // SetProp. Every slow case keeps the
                // B86 delegation to `Vm::set_index_concat` and returns generic
                // success / throw / deopt, which retains the historical full
                // refetch. `ZIPP_NO_CONCAT_PURE_APPEND=1` selects the historical
                // helper and emits this arm without a pure-sentinel branch.
                // `val` rides the stack as arg 5 (the set_prop_miss shape).
                let packed: u64 = ((heap.func_id as u64) << 32) | (name as u64);
                let pure_done = heap.concat_pure_append.then(|| ops.new_dynamic_label());
                let pure_method_write = (heap.concat_pure_append && ta_method_refetch.is_some())
                    .then(|| ops.new_dynamic_label());
                let pure_target = pure_method_write.or(pure_done);
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(obj)]         // receiver bits
                    ; mov r8, QWORD packed as i64        // (func_id << 32) | name
                    ; mov r9, [rbx + dreg(key)]          // key bits
                    ; mov rax, [rbx + dreg(val)]
                    ; mov [rsp + 32], rax                // 5th arg: value bits
                    ; mov rax, QWORD heap.set_index_concat as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // exotic/non-Int key → interpreter
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                         // threw: unwind, do NOT re-execute
                );
                if let Some(target) = pure_target {
                    dynasm!(ops
                        ; mov r10, QWORD CONCAT_SET_PURE as i64
                        ; cmp rax, r10
                        ; je => target                   // pure hit/add: repair methods if needed
                    );
                }
                // Generic success may have allocated or frame-called an
                // inherited setter, so every pinned address/snapshot is stale.
                emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                if let (Some(method_write), Some(done), Some((snap, plan, _))) =
                    (pure_method_write, pure_done, ta_method_refetch)
                {
                    // Generic success already performed the full repair.
                    // Only the call-free pure sentinel enters the method-only
                    // block before converging on the historical done label.
                    dynasm!(ops
                        ; jmp => done
                        ; => method_write
                    );
                    emit_refetch_ta_methods(&mut ops, snap, plan);
                }
                if let Some(done) = pure_done {
                    dynasm!(ops ; => done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ToNum { dst, a } => {
                if scalar_matchall.is_some_and(|p| p.capture_tonum_ip == ip) {
                    // The exact preceding scalar capture helper wrote this
                    // instruction's destination directly.
                    continue;
                }
                // `+x`. A number passes through UNCHANGED — note the raw `mov`
                // rather than a round trip through xmm, which would re-tag an
                // Int as a double and diverge from the interpreter. A non-number
                // routes through `jit_to_num`, which serves a primitive STRING
                // (the pure StringToNumber grammar — the `+km[2]` capture-sum
                // idiom that used to bail the whole region per iteration) and
                // deopts everything else (bool/null/undefined as before, and an
                // object's ToNumber can run a user `valueOf`). Read-only + pure
                // ⇒ no refetch, and re-execution on deopt is always sound.
                // `ZIPP_NO_TONUM_STR=1` restores the plain bail (the pre-change
                // shape) so the string arm can be A/B'd on ONE binary.
                let tonum_str = {
                    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_TONUM_STR").is_none())
                };
                let is_num = ops.new_dynamic_label();
                let tn_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(a)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, INT_TAG_HI as i32
                    ; je => is_num                       // Int payload
                    ; sub r10d, (INT_TAG_HI + 1) as i32  // 0x7FFA (bool tag)
                    ; cmp r10d, 3                        // high16 in [0x7FFA,0x7FFD] ⇒ not a number
                    ; ja => is_num                       // double
                );
                if tonum_str {
                    dynasm!(ops
                        ; mov rcx, rdi                       // vm
                        ; mov rdx, rax                       // value bits
                        ; mov rax, QWORD heap.to_num as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail                         // non-string → interp ToNumber
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => tn_done
                    );
                } else {
                    dynasm!(ops ; jmp => bail);
                }
                dynasm!(ops
                    ; => is_num
                    ; mov [rbx + dreg(dst)], rax
                    ; => tn_done
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::CellSet { cell, src } => {
                // Per-op captured-cell write (jit_cell_set). Unconditional — a
                // cell is one heap slot and the store cannot fail, so unlike the
                // reads there is no TDZ sentinel to test. No alloc / no user
                // code, so no r13/r14/TA refetch.
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(cell)]        // cell Value bits
                    ; mov r8, [rbx + dreg(src)]          // value bits
                    ; mov rax, QWORD heap.cell_set as i64
                    ; call rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::UpvalSet { idx, src } => {
                // Per-op upvalue write; resolves the running closure from the TOP
                // frame exactly as UpvalGet does. A malformed closure, captured
                // const / named-function binding, or TDZ cell bails BEFORE the
                // store so the interpreter replays the op with full PutValue
                // semantics.
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov edx, idx as i32                // upvalue index
                    ; mov r8, [rbx + dreg(src)]          // value bits
                    ; mov rax, QWORD heap.upval_set as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // malformed closure → interp
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::UpvalGet { dst, idx } => {
                if !py && meter.is_none() {
                    if let Some(plan) = enum_switches
                        .get(&ip)
                        .filter(|p| p.upval_idx.is_some() && ip + 4 * p.n_cases <= e)
                    {
                        let after = region_target(
                            (ip + 4 * plan.n_cases) as u32,
                            start,
                            end,
                            &in_region,
                            &mut exit_stubs,
                            &mut ops,
                        );
                        super::proto_mem::emit_enum_case_jtab(
                            &mut ops,
                            plan,
                            proto.upvalues.len(),
                            proto.upvalues_are_vals(),
                            |ops, t| region_target(t, start, end, &in_region, &mut exit_stubs, ops),
                            after,
                            &mut pending_jtabs,
                        );
                    }
                }
                // Inline captured read via `jit_tierc_activation.upvals_raw`
                // (populated by `try_run_osr` and `try_run_jit`).
                let act_off = crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32;
                dynasm!(ops
                    ; mov rax, [rdi + act_off]
                    ; test rax, rax
                    ; jz => bail
                );
                if proto.upvalues_are_vals() {
                    super::emit_misc::emit_load_upval_val(&mut ops, 0, idx, 0);
                    dynasm!(ops
                        ; mov [rbx + dreg(dst)], rax
                    );
                } else {
                    let mirror_off = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
                    let uninit = Value::UNINITIALIZED.bits();
                    super::emit_misc::emit_load_upval_cell(
                        &mut ops,
                        0,
                        proto.upvalues.len(),
                        idx,
                        0,
                    );
                    dynasm!(ops
                        ; mov r10, [rdi + mirror_off]
                        ; mov rax, [r10 + rax * 8]
                        ; mov r10, QWORD uninit as i64
                        ; cmp rax, r10
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ForInLive { dst, obj, key } => {
                // Default-chain Array snapshots carry three (heap index,
                // expected version) pairs in their private prefix. GetIndex has
                // already pinned this immutable snapshot's Vec for the region,
                // so compare those u32 versions directly through r13 and answer
                // TRUE call-free. Identity/eligibility/version misses retain the
                // exact jit_forin_live path, which observes a key deleted between
                // snapshot and visit. ZIPP_NO_FORIN_VERSION_FAST omits this
                // entire prefix probe at compile time for a same-binary A/B.
                let inline_pin = if forin_version_fast_enabled() {
                    forin_snapshot_pin(obj)
                } else {
                    None
                };
                let slow = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                if let Some(slot) = inline_pin {
                    let off = ta_slot_off(slot);
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(obj)]      // snapshot Value bits
                        ; cmp rax, [rsp + off]            // pin still names it?
                        ; jne => slow
                        ; mov r9, [rsp + off + 8]         // snapshot items base
                        ; test r9, r9                     // declined pin
                        ; jz => slow
                        ; mov r10, [r9 + 8]               // receiver expected-version Value
                        ; mov r11, QWORD 0x7FFC_0000_0000_0000u64 as i64
                        ; cmp r10, r11                    // Undefined = ineligible
                        ; je => slow
                        ; mov ecx, [r9]                   // receiver heap index
                        ; mov edx, [r13 + rcx * 4]        // current receiver version
                        ; cmp edx, [r9 + 8]               // expected payload u32
                        ; jne => slow
                        ; mov ecx, [r9 + 16]              // %Array.prototype% index
                        ; mov edx, [r13 + rcx * 4]
                        ; cmp edx, [r9 + 24]
                        ; jne => slow
                        ; mov ecx, [r9 + 32]              // %Object.prototype% index
                        ; mov edx, [r13 + rcx * 4]
                        ; cmp edx, [r9 + 40]
                        ; jne => slow
                        ; mov r10, QWORD BOOL_TRUE_BITS as i64
                        ; mov [rbx + dreg(dst)], r10
                        ; jmp => done
                        ; => slow
                    );
                }
                // Slow/mismatch path: stores the Bool Value bits returned by
                // the shared interpreter implementation. It does no user code;
                // refetching is conservative against a future heap allocation.
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(obj)]         // snapshot bits
                    ; mov r8, [rbx + dreg(key)]          // key bits
                    ; mov rax, QWORD heap.forin_live as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax         // Bool Value bits
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if inline_pin.is_some() {
                    dynasm!(ops ; => done);
                }
            }
            Instr::HasProp {
                dst,
                key,
                obj,
                brand: _,
            } => {
                // `key in obj` (region_can_compile admitted only brand=false).
                // ── pinned dense-Array fast path ── when the OSR plan pinned
                // this receiver (ARR_PIN_KIND): identity-guard, then an INTEGER
                // key in `[0, len)` whose element is NOT a HOLE answers `true`
                // call-free (an in-range present element is unconditionally an
                // own property — the prototype chain is irrelevant). A snapshot
                // carrying `TA_SNAP_INDEX_ABSENT` also proves that a HOLE or a
                // positive OOB Int is `false`: the receiver still uses the
                // intrinsic chain and the sticky indexed-prototype protector was
                // clear at this entry/refetch. Every unproved case routes to the
                // generic helper, so the inline never invents an absent answer.
                // This is the 80%-present hot path of the hole-iter `if (i in
                // packed)` loop; the read-only inline neither allocates nor moves
                // the Vec, so no refetch.
                let pinned = ta_plan
                    .access
                    .get(&ip)
                    .map(|&j| (j as usize, ta_plan.pins[j as usize].kind))
                    .filter(|&(_, kind)| is_arr_pin(kind));
                let hp_slow = ops.new_dynamic_label();
                let hp_done = ops.new_dynamic_label();
                if let Some((slot, _)) = pinned {
                    let off = ta_slot_off(slot);
                    let absent_fast = hasprop_pin_absent_enabled();
                    let hp_oob = ops.new_dynamic_label();
                    let hp_absent = ops.new_dynamic_label();
                    let absent_counter = (absent_fast
                        && crate::vm::haspropabsentstats::stats_enabled())
                    .then(crate::vm::haspropabsentstats::counter_addr);
                    let fused = if hasprop_jumpfuse_enabled() {
                        cmp_branch_pair(ip, dst)
                    } else {
                        None
                    };
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(obj)]      // receiver bits
                        ; cmp rax, [rsp + off]            // identity vs snapshot
                        ; jne => hp_slow                  // miss/declined → helper
                        // Int-tag key only (a double / heap / other key → helper,
                        // which runs the full coercion / chain walk).
                        ; mov rcx, [rbx + dreg(key)]
                        ; mov r10, rcx
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => hp_slow                  // non-Int key → helper
                        ; movsxd rcx, ecx                 // Int payload (may be < 0)
                        ; cmp rcx, [rsp + off + 16]       // unsigned: i < len?
                    );
                    if absent_fast {
                        dynasm!(ops ; jae => hp_oob);
                    } else {
                        dynasm!(ops ; jae => hp_slow);
                    }
                    dynasm!(ops
                        ; mov rdx, [rsp + off + 8]        // pinned items base
                        ; mov rax, [rdx + rcx * 8]        // items[i] (Value bits)
                        ; mov r10, QWORD ARR_HOLE_BITS as i64
                        ; cmp rax, r10
                    );
                    if absent_fast {
                        dynasm!(ops ; je => hp_absent);
                    } else {
                        dynasm!(ops ; je => hp_slow);
                    }
                    dynasm!(ops
                        ; mov r10, QWORD BOOL_TRUE_BITS as i64
                        ; mov [rbx + dreg(dst)], r10      // in-range present → true
                    );
                    // W19 (M5): FUSED HasProp → JumpIf, B118's idiom extended.
                    // The inline above has already PROVEN the answer is `true`,
                    // and the very next ip is a `JumpIfTrue/False` on this exact
                    // `dst` — which would reload the bool it just stored, tag-
                    // dispatch it (Int? Bool? else call `jit_truthy`) and test it,
                    // ~8 instructions to re-derive a constant. Branch straight to
                    // the resolved destination instead: taken for `JumpIfTrue`,
                    // the ip after the pair for `JumpIfFalse`.
                    //
                    // B118's two constraints carry over VERBATIM and neither is
                    // relaxed: (1) the store to `dst` STAYS — `cmp_branch_pair`
                    // does not prove `dst` dead after the JumpIf, a chained
                    // `||`/`&&` arm can jump straight to the JumpIf ip, and the
                    // deopt contract wants the register file exact at every ip
                    // boundary; (2) the JumpIf is STILL EMITTED at ip+1 and stays
                    // reachable — this only skips it on the one path that already
                    // knows the answer. The helper path (`hp_slow`) is untouched
                    // and still falls into it, including its SELF_CALL_DEOPT bail.
                    // `cmp_branch_pair` itself declines under step metering, so
                    // the elided block cannot go uncharged.
                    match fused {
                        Some((true, tgt)) => {
                            // JumpIfFalse on a `true` condition: not taken.
                            let _ = tgt;
                            let ft = lbl((ip + 2) as u32, &in_region);
                            dynasm!(ops ; jmp => ft);
                        }
                        Some((false, tgt)) => {
                            // JumpIfTrue on a `true` condition: taken.
                            let t = region_target(
                                tgt,
                                start,
                                end,
                                &in_region,
                                &mut exit_stubs,
                                &mut ops,
                            );
                            dynasm!(ops ; jmp => t);
                        }
                        None => dynasm!(ops ; jmp => hp_done),
                    }
                    if absent_fast {
                        dynasm!(ops
                            // Unsigned OOB includes negative Ints. Negative keys
                            // are ordinary named properties ("-1"), not protected
                            // array indices, and must retain the full chain walk.
                            ; => hp_oob
                            ; test rcx, rcx
                            ; js => hp_slow
                            ; => hp_absent
                            ; test QWORD [rsp + off + 24],
                                crate::vm::TA_SNAP_INDEX_ABSENT as i32
                            ; jz => hp_slow
                            ; mov r10, QWORD BOOL_FALSE_BITS as i64
                            ; mov [rbx + dreg(dst)], r10
                        );
                        if let Some(addr) = absent_counter {
                            dynasm!(ops
                                ; mov rax, QWORD addr as i64
                                ; lock inc QWORD [rax]
                            );
                        }
                        match fused {
                            Some((true, tgt)) => {
                                // JumpIfFalse on a proven false condition: taken.
                                let t = region_target(
                                    tgt,
                                    start,
                                    end,
                                    &in_region,
                                    &mut exit_stubs,
                                    &mut ops,
                                );
                                dynasm!(ops ; jmp => t);
                            }
                            Some((false, _)) => {
                                // JumpIfTrue on false: fall through past the pair.
                                let ft = lbl((ip + 2) as u32, &in_region);
                                dynasm!(ops ; jmp => ft);
                            }
                            None => dynasm!(ops ; jmp => hp_done),
                        }
                        if crate::jitlog_enabled() {
                            eprintln!("[jit] MEM pinned HasProp absent lane emitted at ip {ip}");
                        }
                    }
                    dynasm!(ops ; => hp_slow);
                }
                // The read-only `jit_has_property` helper returns the BOOL Value
                // bits, or SELF_CALL_DEOPT → bail (the interpreter re-executes the
                // op: throws on a non-object RHS, runs an object-key ToString, or
                // dispatches a Proxy `has` trap). PURE — no alloc, no user code,
                // so no r13/r14/TA refetch.
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(key)]         // key bits (arg1)
                    ; mov r8, [rbx + dreg(obj)]          // obj bits (arg2)
                    ; mov rax, QWORD heap.has_property as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                         // proxy / coercion / throw → interp
                    ; mov [rbx + dreg(dst)], rax         // Bool Value bits
                );
                if pinned.is_some() {
                    dynasm!(ops ; => hp_done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Lt { dst, a, b }
            | Instr::Le { dst, a, b }
            | Instr::Gt { dst, a, b }
            | Instr::Ge { dst, a, b }
            | Instr::Eq { dst, a, b }
            | Instr::Ne { dst, a, b } => {
                let cmp = match proto.code[ip] {
                    Instr::Lt { .. } => Cmp::Lt,
                    Instr::Le { .. } => Cmp::Le,
                    Instr::Gt { .. } => Cmp::Gt,
                    Instr::Ge { .. } => Cmp::Ge,
                    Instr::Eq { .. } => Cmp::Eq,
                    _ => Cmp::Ne,
                };
                // B118: Int+Int compare feeding the NEXT ip's JumpIf branches on
                // flags (bool still stored); non-Int falls through to the
                // unchanged generic sequence below.
                if let Some((iff, tgt)) = cmp_branch_pair(ip, dst) {
                    let t = region_target(tgt, start, end, &in_region, &mut exit_stubs, &mut ops);
                    let ft = lbl((ip + 2) as u32, &in_region);
                    match cmp_const_operand(ip, a, b, cmp) {
                        Some((reg, imm, c)) => crate::codegen::emit_misc::emit_fused_cmp_imm_branch_head(
                            &mut ops, dst, reg, imm, c, iff, t, ft,
                        ),
                        None => emit_fused_cmp_branch_head(&mut ops, dst, a, b, cmp, iff, t, ft),
                    }
                }
                match cmp {
                    // `===` / `!==` are polymorphic: numeric operands compare as
                    // f64, interned single-char strings / Int / Bool / Null /
                    // Undefined compare by bits, non-interned heap operands bail
                    // to the interpreter.
                    Cmp::Eq => region_poly_eq(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        dst,
                        a,
                        b,
                        false,
                        heap.strict_eq,
                    ),
                    Cmp::Ne => region_poly_eq(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        dst,
                        a,
                        b,
                        true,
                        heap.strict_eq,
                    ),
                    _ => dcmp(&mut ops, ip, bail, epilogue, dst, a, b, cmp, true),
                }
            }
            Instr::Jump { target } => {
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                if osr_polls && (target as usize) <= ip && target >= start {
                    // Whether the loop is to run as a body of its own.
                    let poll = ops.new_dynamic_label();
                    let on = ops.new_dynamic_label();
                    let count = if target == start {
                        crate::vm::host_api::JIT_OSR_POLL_OUTER_OFFSET
                    } else {
                        crate::vm::host_api::JIT_OSR_POLL_INNER_OFFSET
                    };
                    dynasm!(ops
                        ; sub DWORD [rdi + count as i32], 1
                        ; js => poll
                        ; => on
                    );
                    osr_cold.push((target, poll, on));
                }
                // A back-edge is the interpreter's GC safe point; here it is
                // one when a collection is requested (`jit_loop_gc_poll`).
                // The pins are re-derived after it as after any helper that
                // can collect.
                if (target as usize) <= ip
                    && crate::codegen::loop_gc_poll_enabled()
                    && crate::codegen::loop_needs_gc_poll(&proto.code, target as usize, ip)
                {
                    use crate::vm::host_api::JIT_LOOP_POLL_OFFSET;
                    let poll = ops.new_dynamic_label();
                    dynasm!(ops
                        ; cmp DWORD [rdi + JIT_LOOP_POLL_OFFSET as i32], 0
                        ; jne => poll
                        ; jmp => t
                        ; => poll
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_loop_gc_poll as *const () as i64
                        ; call rax
                    );
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    if let Some((snap, pin_plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, pin_plan, cache);
                    }
                }
                dynasm!(ops ; jmp => t);
            }
            Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
                // An Int/Bool condition tests its payload directly; anything
                // else (double/heap/undefined/null) asks the read-only
                // `jit_truthy` helper — `while (obj)` / `if (!s)` loop shapes
                // stay native instead of deopting every iteration.
                let if_false = matches!(proto.code[ip], Instr::JumpIfFalse { .. });
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                let testit = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(cond)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, INT_TAG_HI as i32          // Int
                    ; je => testit
                    ; cmp r10d, (INT_TAG_HI + 1) as i32    // Bool
                    ; je => testit
                    ; mov rcx, rdi                         // vm
                    ; mov rdx, rax                         // value bits
                    ; mov rax, QWORD heap.truthy as i64
                    ; call rax                             // rax = 0/1
                    ; => testit
                    ; test eax, eax
                );
                if if_false {
                    dynasm!(ops ; jz => t);
                } else {
                    dynasm!(ops ; jnz => t);
                }
            }
            Instr::JumpIfNotLt { a, b, target } => {
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                djump_if_not_cmp(&mut ops, ip, bail, epilogue, a, b, Cmp::Lt, t, true);
            }
            Instr::JumpIfNotLe { a, b, target } => {
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                djump_if_not_cmp(&mut ops, ip, bail, epilogue, a, b, Cmp::Le, t, true);
            }
            Instr::GetProp { dst, obj, name } => {
                // ── 8-way inline cache (CALL-FREE on hit) ── see `emit_ic_probe`
                // for the probe, its register contract and its safety argument.
                // All ways miss ⇒ fall through to the helper, which re-fills one.
                //
                // (The layout note that used to sit here described a superseded
                // entry: stride 40, hops at +24/+32, a `u32::MAX = none`
                // sentinel. The stride is 64, there are five hop pairs spanning
                // +24..+64, and the count lives in `slot_nhops >> 24`.)
                let off = (ic_site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
                let packed = ((heap.func_id as u64) << 32) | name as u64;
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                // The probe owns its own internal labels (`probe`/`next`/`hit`/`hop`);
                // only the two shared with the miss path survive here. `miss` went
                // with them -- it was reached solely by a `jmp` to the instruction
                // after it.
                let via_ic = ops.new_dynamic_label();
                let cont = ops.new_dynamic_label();
                // B114: the ACCESSOR way. `Some` gives the probe a dispatch
                // target for a tagged way hit (the helper call emitted after
                // the via_ic block); `None` emits the prior stream
                // byte-identically. SITE-GATED (the B115 follow-up): only a
                // site whose op has actually filled an accessor way pays the
                // arms — `acc_emit` carries the per-site decision, and the
                // fill helper (`Jit::acc_way_fill_ok`) refuses to tag a way
                // under an arm-less probe (it evicts for a recompile instead).
                let site_emit = ic_emit
                    .get((ic_site - heap.ic_base_idx) as usize)
                    .copied()
                    .unwrap_or_default();
                let acc = site_emit.acc.then(|| ops.new_dynamic_label());
                // Adjacent zero-arg captured method call: for a receiver/data
                // arm whose complete body is already planned, the same pure
                // structural guards can materialize this GetProp's exact Value
                // and execute the call now. Success skips the paired
                // CallWithThis; any miss falls through to this original GetProp
                // and then its exact-call path. Accessors/proxies/exotics never
                // produce a method arm, so their observable Get still runs.
                if let Some((mp, call_dst, call_arg_base)) =
                    proto.code.get(ip + 1).and_then(|next| match *next {
                        Instr::CallWithThis {
                            dst: call_dst,
                            callee,
                            this_v,
                            arg_base,
                            argc: 0,
                            ..
                        } if callee == dst && this_v == obj => method_plan
                            .get(&(ip + 1))
                            .map(|mp| (mp, call_dst, arg_base)),
                        _ => None,
                    })
                {
                    debug_assert_eq!(mp.captured_callee, Some(dst));
                    debug_assert!(ip + 2 <= e);
                    let prefix_fallback = ops.new_dynamic_label();
                    let call_ip = ip + 1;
                    let packed_fip = ((heap.func_id as u64) << 32) | call_ip as u64;
                    let packed_args =
                        ((obj as u64) << 32) | ((dst as u64) << 16) | call_arg_base as u64;
                    emit_inline_method_call(
                        &mut ops,
                        ip,
                        epilogue,
                        leaf_flag_off,
                        mp,
                        obj,
                        call_arg_base,
                        0,
                        call_dst,
                        crate::vm::jit_call_with_this_ic as *const () as usize,
                        packed_fip,
                        packed_args,
                        refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                        ta_refetch,
                        Some((prefix_fallback, lbl((ip + 2) as u32, &in_region))),
                    );
                    dynasm!(ops ; => prefix_fallback);
                }
                // Stage 5: inline a trivial class GETTER for this `o.v` site as a
                // per-receiver guard tree (a pure prefix). A hit writes `dst` and
                // jumps to `cont`; all-miss falls through to the IC probe below
                // (which routes a real accessor via PROP_VIA_IC → helper).
                if let Some(gp) = method_plan.get(&ip) {
                    emit_inline_accessor(
                        &mut ops,
                        ip,
                        epilogue,
                        leaf_flag_off,
                        gp,
                        obj,
                        dst,
                        false,
                        cont,
                    );
                }
                // A class getter on any receiver (the inline arms above take
                // only the receivers they baked): looked up by
                // `jit_getter_callee` and called natively by the arm that
                // names its fid, as Tier C's GetProp does. Metered regions
                // keep the helper route.
                if let Some(site) = cross_plan.get(&ip).copied().filter(|site| {
                    do_cross3 && blocks.is_none() && site.class_getter && !site.cross3.is_empty()
                }) {
                    let lookup_miss = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                        ; mov r8, QWORD packed_fip as i64     // (func_id<<32)|ip
                        ; mov rax, QWORD crate::vm::jit_getter_callee as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => lookup_miss
                        ; mov [rsp + c3_off + 48], rax        // the arms' callee
                    );
                    for c3plan in site.cross3.iter() {
                        emit_cross3_call(
                            &mut ops,
                            c3plan,
                            Cross3Callee::Stash,
                            Some(obj),
                            obj,
                            dst,
                            proto.reg_count.max(1),
                            c3_off,
                            &heap,
                            bail,
                            cont,
                            refetch_pinned,
                            ta_refetch,
                        );
                    }
                    dynasm!(ops ; => lookup_miss);
                }
                // An accessor the site's cache keys by the receiver's shape
                // (`AccLane`): its guards inline, the getter through its helper.
                let acc_lane = heap
                    .acc_lanes
                    .and_then(|p| p.get(&ip))
                    .filter(|l| meter.is_none() && !py && l.name == name);
                let acc_lane_join = acc_lane.map(|_| ops.new_dynamic_label());
                if let (Some(lane), Some(join)) = (acc_lane, acc_lane_join) {
                    emit_acc_lane(
                        &mut ops,
                        lane,
                        obj,
                        Some(dst),
                        None,
                        packed_fip,
                        ((name as u64) << 32) | obj as u64,
                        crate::vm::jit_acc_lane_get as *const () as usize,
                        bail,
                        join,
                    );
                }
                let quick_length = quick_len_enabled()
                    && proto
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|s| s == "length");
                // A STR pin already stores `{obj_bits, bytes, units}` for
                // direct string operations. Put this prefix BEFORE the IC:
                // primitive-string lengths are deliberately uncachable, so a
                // hit can bypass both the eight-way probe and B190's helper.
                // Snapshot failure is represented by all zeroes. Since a JIT
                // f64 home may carry raw +0 with the same bits, reject zero
                // after the identity match and bypass the zero-filled IC ways;
                // otherwise `(+0).length` could dereference an empty IC entry.
                let str_len_pin = (quick_length && pinned_str_len_enabled())
                    .then(|| ta_plan.access.get(&ip))
                    .flatten()
                    .filter(|&&j| ta_plan.pins[j as usize].kind == STR_PIN_KIND)
                    .map(|&j| j as usize);
                let ql_no_probe = str_len_pin.map(|_| ops.new_dynamic_label());
                if let Some(slot) = str_len_pin {
                    let off = ta_slot_off(slot);
                    let ql_generic = ops.new_dynamic_label();
                    let ql_no_probe = ql_no_probe.expect("string pin bypass label");
                    if crate::jitlog_enabled() {
                        eprintln!(
                            "[jit] MEM region fn{} [{start},{end}] pinned-str-length ip={ip} slot={slot}",
                            heap.func_id
                        );
                    }
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(obj)]          // live receiver bits
                        ; cmp rax, [rsp + off]                // identity vs snapshot
                        ; jne => ql_generic                   // stale/reassigned → ordinary path
                        ; test rax, rax                       // raw +0 also matches declined {0,0,0}
                        ; je => ql_no_probe                   // skip zero-filled IC ways as well
                        ; mov eax, [rsp + off + 16]           // UTF-16 units (<= 2^28)
                    );
                    box_eax(&mut ops, dst);
                    dynasm!(ops
                        ; jmp => cont
                        ; => ql_generic
                    );
                }
                // A dense Array's length through its array mirror, ahead of the
                // eight-way probe it always misses and the helper after it.
                if quick_length && crate::codegen::arr_len_mirror_enabled() {
                    emit_arr_mirror_len(&mut ops, obj, dst, cont);
                } else if !quick_length && meter.is_none() {
                    if let Some(prop_name) = proto.string_constants.get(name as usize) {
                        if prop_name == "charCodeAt" {
                            super::emit_misc::emit_inline_str_prop_char_code_at(
                                &mut ops, obj, dst, cont,
                            );
                        } else if heap.str_proto_ver != u32::MAX {
                            if let Some(k) = super::emit_misc::str_proto_fast_index(prop_name) {
                                let slot_ptr = heap.str_proto_slot_ptrs[k];
                                if slot_ptr != 0 {
                                    super::emit_misc::emit_inline_str_proto_prop(
                                        &mut ops,
                                        obj,
                                        dst,
                                        heap.str_proto_ver,
                                        slot_ptr,
                                        cont,
                                    );
                                }
                            }
                        }
                        // An Array receiver's method, as a string's above.
                        if heap.arr_proto_ver != u32::MAX {
                            if let Some(k) = super::emit_misc::arr_proto_fast_index(prop_name) {
                                let slot_ptr = heap.arr_proto_slot_ptrs[k];
                                if slot_ptr != 0 {
                                    super::emit_misc::emit_inline_arr_proto_prop(
                                        &mut ops,
                                        obj,
                                        dst,
                                        heap.arr_proto_ver,
                                        slot_ptr,
                                        cont,
                                    );
                                }
                            }
                        }
                        if let Some(k) = super::emit_misc::kind_proto_fast_index(prop_name) {
                            if super::emit_misc::kind_proto_has_arms(
                                k,
                                &heap.kind_proto_vers,
                                &heap.kind_proto_slot_ptrs,
                            ) {
                                super::emit_misc::emit_inline_kind_proto_prop(
                                    &mut ops,
                                    obj,
                                    dst,
                                    k,
                                    &heap.kind_proto_vers,
                                    &heap.kind_proto_slot_ptrs,
                                    cont,
                                );
                            }
                        }
                    }
                }
                emit_ic_probe(
                    &mut ops,
                    IcProbe::Get { dst: Some(dst) },
                    obj,
                    off,
                    cont,
                    IcTables::Pinned(acc),
                    site_emit.direct_miss,
                );
                let miss_lbl = ops.new_dynamic_label();
                dynasm!(ops
                    ; jmp => miss_lbl
                    ; => cont
                );
                let key_id = prop_key_ids.get(name as usize).copied().unwrap_or(0);
                let mega_target = (use_mega_prop && key_id != 0).then(|| {
                    let (full_lbl, dict_lbl) = *mega_prop_stubs
                        .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()));
                    if site_emit.direct_miss {
                        full_lbl
                    } else {
                        dict_lbl
                    }
                });
                let dyn_getter = if can_cross3_dyn && mega_target.is_some() {
                    Some(*cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label()))
                } else {
                    None
                };
                let _ = via_ic;
                deferred_prop_cold.push(RegionDeferredPropCold::Get {
                    miss_lbl,
                    cont,
                    bail,
                    acc,
                    acc_lane_join,
                    quick_len: quick_length,
                    ql_no_probe,
                    mega_target,
                    dyn_getter,
                    key_id,
                    dst,
                    obj,
                    name,
                    ic_site,
                    packed,
                    packed_fip,
                });
                emit_region_bail(&mut ops, ip, bail, epilogue);
                ic_site += 1;
            }
            Instr::SetProp {
                obj,
                name,
                val,
                strict: _,
            } => {
                // ── 8-way inline cache (CALL-FREE write on hit) ── like
                // GetProp, but the helper only ever fills OWN ways here
                // (identity + receiver version fully guard an own writable
                // data slot: any redefinition/freeze/delete/proto change bumps
                // the version), so the probe skips the hop checks.
                let off = (ic_site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
                let packed = ((heap.func_id as u64) << 32) | name as u64;
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let cont = ops.new_dynamic_label();
                // Successful call-free stores used to jump straight to
                // `cont`, bypassing the method-intrinsic proof embedded in a
                // STR/Array/DataView snapshot.  Give only method-licensed
                // regions a repair join.  A normal SetProp region aliases it
                // to `cont` and emits exactly the old control flow.
                let method_write_cont = ta_method_refetch
                    .map(|_| ops.new_dynamic_label())
                    .unwrap_or(cont);
                // B114: as in the GetProp arm — `Some` adds the accessor-way
                // dispatch target, `None` keeps the prior byte stream.
                // SITE-GATED as in the GetProp arm above.
                let site_emit = ic_emit
                    .get((ic_site - heap.ic_base_idx) as usize)
                    .copied()
                    .unwrap_or_default();
                let acc = site_emit.acc.then(|| ops.new_dynamic_label());
                // Stage 5: inline a trivial class SETTER for this `o.v = x` site as
                // a per-receiver guard tree (a pure prefix). A hit does the baked
                // store and jumps to `cont`; all-miss falls through to the IC probe
                // (a real setter → PROP_VIA_IC → helper).
                if let Some(sp) = method_plan.get(&ip) {
                    emit_inline_accessor(
                        &mut ops,
                        ip,
                        epilogue,
                        leaf_flag_off,
                        sp,
                        obj,
                        val,
                        true,
                        method_write_cont,
                    );
                }
                // A setter the site's cache keys by the receiver's shape
                // (`AccLane`), as the GetProp arm's getter lane. It joins the
                // full repair below (the setter ran user code).
                let acc_lane = heap
                    .acc_lanes
                    .and_then(|p| p.get(&ip))
                    .filter(|l| meter.is_none() && !py && l.name == name);
                let acc_lane_join = acc_lane.map(|_| ops.new_dynamic_label());
                if let (Some(lane), Some(join)) = (acc_lane, acc_lane_join) {
                    emit_acc_lane(
                        &mut ops,
                        lane,
                        obj,
                        None,
                        Some(val),
                        packed_fip,
                        ((name as u64) << 32) | ((obj as u64) << 16) | val as u64,
                        crate::vm::jit_acc_lane_set as *const () as usize,
                        bail,
                        join,
                    );
                }
                emit_ic_probe(
                    &mut ops,
                    IcProbe::Set {
                        val,
                        gen_lane: heap.inline_store_lane_ok,
                    },
                    obj,
                    off,
                    method_write_cont,
                    IcTables::Pinned(acc),
                    site_emit.direct_miss,
                );
                let miss_lbl = ops.new_dynamic_label();
                dynasm!(ops ; jmp => miss_lbl);
                if let Some((snap, plan, _)) = ta_method_refetch {
                    dynasm!(ops ; => method_write_cont);
                    emit_refetch_ta_methods(&mut ops, snap, plan);
                }
                dynasm!(ops ; => cont);
                let key_id = prop_key_ids.get(name as usize).copied().unwrap_or(0);
                let mega_target = (use_mega_prop && key_id != 0).then(|| {
                    let (full_lbl, dict_lbl) = *mega_set_stubs
                        .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()));
                    if site_emit.direct_miss {
                        full_lbl
                    } else {
                        dict_lbl
                    }
                });
                deferred_prop_cold.push(RegionDeferredPropCold::Set {
                    is_length: proto.string_constants.get(name as usize).is_some_and(|k| k == "length"),
                    miss_lbl,
                    method_write_cont,
                    cont,
                    bail,
                    acc,
                    acc_lane_join,
                    mega_target,
                    key_id,
                    obj,
                    val,
                    name,
                    ic_site,
                    packed,
                    packed_fip,
                });
                emit_region_bail(&mut ops, ip, bail, epilogue);
                ic_site += 1;
            }
            Instr::ToPropKey { dst, obj, src } => {
                // `dst = ToPropertyKey(src)` for `o[k] op= v` / `o[k]++`: all
                // non-heap primitives and flat strings (`FID_MIRROR_STR`)
                // coerce to themselves once the base is known non-nullish. A
                // nullish base or any other heap key bails to the interpreter.
                let tpk_ok = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(obj)]
                    ; shr rax, 48
                    ; cmp eax, (INT_TAG_HI + 2) as i32     // 0x7FFB Null / SmallBigInt
                    ; je => bail
                    ; cmp eax, (INT_TAG_HI + 3) as i32     // 0x7FFC Undefined
                    ; je => bail
                    ; mov rax, [rbx + dreg(src)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, (INT_TAG_HI + 4) as i32    // 0x7FFD Heap
                    ; jne => tpk_ok
                );
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    use crate::vm::host_api::{
                        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_LEN_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                    };
                    dynasm!(ops
                        ; mov r10d, eax
                        ; cmp r10d, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => bail
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; shl r10, 4
                        ; cmp DWORD [r11 + r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_STR as i32
                        ; jne => bail
                    );
                }
                #[cfg(feature = "safe-sandbox")]
                dynasm!(ops ; jmp => bail);
                dynasm!(ops
                    ; => tpk_ok
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::GetIndex { dst, obj, key } => {
                if let Some(plan) = scalar_exec.filter(|p| p.input_get_ip == ip) {
                    let decline = ops.new_dynamic_label();
                    let done = ops.new_dynamic_label();
                    let off = ta_slot_off(plan.input_pin_slot);
                    // Unlike the ordinary pinned-Array lane, every miss exits:
                    // falling through to jit_get_index could invoke a prototype
                    // getter while the previous logical `m` is still pending.
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(obj)]
                        ; cmp rax, [rsp + off]
                        ; jne => decline
                    );
                    emit_ta_key(&mut ops, key, decline);
                    dynasm!(ops
                        ; cmp rcx, [rsp + off + 16]
                        ; jae => decline
                        ; mov rdx, [rsp + off + 8]
                        ; mov rax, [rdx + rcx * 8]
                        ; mov r10, QWORD ARR_HOLE_BITS as i64
                        ; cmp rax, r10
                        ; je => decline
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        ; => decline
                        ; mov rcx, rdi
                        ; mov edx, plan.result_global as i32
                        ; mov r8d, 2                         // input-pin decline
                        ; mov rax, QWORD heap.regexp_scalar_exec_flush as i64
                        ; call rax
                        ; mov DWORD [rsi], ip as i32
                        ; jmp => epilogue
                        ; => done
                    );
                    continue;
                }
                if let Some(plan) = scalar_matchall.filter(|p| p.capture_get_ip == ip) {
                    let scalar_decline = ops.new_dynamic_label();
                    let scalar_done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(plan.iter_reg)]
                        ; mov r8d, plan.capture as i32
                        ; mov rax, QWORD heap.regexp_scalar_capture_num as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => scalar_decline
                        // The helper already performed the exact unary-plus
                        // grammar, so write the following ToNum's destination.
                        ; mov [rbx + dreg(plan.tonum_dst)], rax
                        ; jmp => scalar_done
                        ; => scalar_decline
                        // Materialization allocates and updates result_global;
                        // resume at its LoadGlobal (393 in regex-log-scan), not
                        // this GetIndex, whose pre-flush object register is stale.
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(plan.iter_reg)]
                        ; mov r8d, plan.result_global as i32
                        ; xor r9d, r9d
                        ; mov rax, QWORD heap.regexp_scalar_flush as i64
                        ; call rax
                        ; mov DWORD [rsi], plan.result_load_ip as i32
                        ; jmp => epilogue
                        ; => scalar_done
                    );
                    continue;
                }
                // ── pinned-TypedArray fast path ── when the OSR-time plan tied
                // this access to a pin: identity-guard the receiver against the
                // pin's snapshot, bounds-check against the snapshot len, then a
                // DIRECT machine load + dtype conversion (no call). Guard miss →
                // the generic helper below; OOB / non-integer key / invalidated
                // snapshot → DEOPT (the interpreter re-executes this op with
                // full semantics — OOB reads are rare in real code).
                let pinned = ta_plan
                    .access
                    .get(&ip)
                    .map(|&j| (j as usize, ta_plan.pins[j as usize].kind));
                let (ta_slow, ta_done) = (ops.new_dynamic_label(), ops.new_dynamic_label());
                if let Some((slot, kind)) = pinned {
                    let off = ta_slot_off(slot);
                    if is_arr_pin(kind) {
                        // ── pinned dense-Array fast path ── identity guard, int
                        // key, bounds check against the snapshot len (==
                        // items.len()), then a DIRECT `Value` load (8 bytes — the
                        // element is already a NaN-boxed Value, so its bits store
                        // straight into the dst with no re-encoding / forgery
                        // risk). A HOLE element (an absent index) routes to the
                        // generic helper, EXACTLY mirroring `jit_get_index` (which
                        // deopts on a hole so the interpreter walks the prototype
                        // chain); OOB / non-int key likewise. A guard miss (the
                        // array variable was reassigned, or the snapshot DECLINED
                        // for an arr_props/arguments array → all-zero slot →
                        // rax never equals 0 for a real heap Value) → generic
                        // helper. Direct Vec-growth ops rederive the base; after
                        // native cross calls B244 may retain it only under both
                        // the Array-mutation epoch and live-source identity
                        // guards, so a realloc cannot survive as a stale read.
                        let hole = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rax, [rbx + dreg(obj)]      // receiver bits
                            ; cmp rax, [rsp + off]            // identity vs snapshot
                            ; jne => ta_slow                  // miss/declined → helper
                        );
                        emit_ta_key(&mut ops, key, ta_slow); // rcx = i64 index; non-int (e.g. string key) → helper
                        dynasm!(ops
                            ; cmp rcx, [rsp + off + 16]       // unsigned: i < len?
                            ; jae => ta_slow                  // OOB/negative → helper
                            ; mov rdx, [rsp + off + 8]        // pinned items base
                            ; mov rax, [rdx + rcx * 8]        // items[i] (Value bits)
                            ; mov r10, QWORD ARR_HOLE_BITS as i64
                            ; cmp rax, r10
                            ; je => hole                      // HOLE → helper (proto walk)
                            ; mov [rbx + dreg(dst)], rax
                            ; jmp => ta_done
                            ; => hole                         // HOLE lands here, then
                            ; => ta_slow                      // guard-miss/OOB join → generic helper
                        );
                        // Fall through to the generic helper (hole/miss/OOB).
                    } else {
                        dynasm!(ops
                            ; mov rax, [rbx + dreg(obj)]      // receiver bits
                            ; cmp rax, [rsp + off]            // identity vs snapshot
                            ; jne => ta_slow
                        );
                        emit_ta_key(&mut ops, key, bail); // rcx = i64 index
                        dynasm!(ops
                            ; cmp rcx, [rsp + off + 16]       // unsigned: i < len?
                            ; jae => bail                     // OOB/negative → deopt
                            ; mov rdx, [rsp + off + 8]        // pinned data base
                        );
                        match kind {
                            0 => {
                                dynasm!(ops ; movsx eax, BYTE [rdx + rcx]);
                                box_eax(&mut ops, dst);
                            }
                            1 | 2 => {
                                dynasm!(ops ; movzx eax, BYTE [rdx + rcx]);
                                box_eax(&mut ops, dst);
                            }
                            3 => {
                                dynasm!(ops ; movsx eax, WORD [rdx + rcx * 2]);
                                box_eax(&mut ops, dst);
                            }
                            4 => {
                                dynasm!(ops ; movzx eax, WORD [rdx + rcx * 2]);
                                box_eax(&mut ops, dst);
                            }
                            5 => {
                                dynasm!(ops ; mov eax, [rdx + rcx * 4]);
                                box_eax(&mut ops, dst);
                            }
                            6 => {
                                // u32: Int when it fits i32 (mirrors Value::num),
                                // else the exact double (same as the `>>>` boxing).
                                dynasm!(ops ; mov eax, [rdx + rcx * 4]);
                                emit_box_u32(&mut ops, dst);
                            }
                            _ => {
                                // 7/8 (f32/f64): box the double, NaN-canonicalised.
                                if kind == 7 {
                                    dynasm!(ops
                                        ; movss xmm0, [rdx + rcx * 4]
                                        ; cvtss2sd xmm0, xmm0
                                    );
                                } else {
                                    dynasm!(ops ; movsd xmm0, [rdx + rcx * 8]);
                                }
                                emit_box_f64_canon(&mut ops, dst);
                            }
                        }
                        dynasm!(ops ; jmp => ta_done ; => ta_slow);
                    } // end TA-kind branch
                }
                // An unpinned receiver: a present dense element through the
                // array mirror, then `keyed_slot_memo` inline in x86-64 for
                // Symbol/String keys on shaped/DICT JS objects before
                // tail-jumping to `jit_get_index`.
                let mirror_done = ops.new_dynamic_label();
                // Reuse the immutable flat-ASCII snapshot already taken
                // for this global's loop-invariant length. A declined pin
                // has zero length, so even +0 cannot pass both guards.
                if let Some((get_ip, _, g, _)) = hoisted_len {
                    if ip > s && matches!(proto.code[ip - 1], Instr::LoadGlobal { idx, dst } if idx == g && dst == obj) {
                        if let Some(&j) = ta_plan.access.get(&get_ip)
                            .filter(|&&j| ta_plan.pins[j as usize].kind == STR_PIN_KIND)
                        {
                            let off = ta_slot_off(j as usize);
                            let miss = ops.new_dynamic_label();
                            // The unsigned range check also rejects non-Int
                            // keys and negative i32 payloads.
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; cmp rax, [rsp + off]
                                ; jne => miss
                                ; mov rcx, [rbx + dreg(key)]
                                ; mov r10, QWORD INT_TAG as i64
                                ; sub rcx, r10
                                ; cmp rcx, [rsp + off + 16]
                                ; jae => miss
                                ; mov rdx, [rsp + off + 8]
                                ; movzx eax, BYTE [rdx + rcx]
                                ; mov r10, QWORD HEAP_TAG as i64
                                ; or rax, r10
                                ; mov [rbx + dreg(dst)], rax
                                ; jmp => mirror_done
                                ; => miss
                            );
                        }
                    }
                }
                emit_arr_mirror_get(&mut ops, dst, obj, key, mirror_done);
                if meter.is_none() && !py {
                    let stub = *keyed_get_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(obj)]          // array/object bits
                        ; mov r8, [rbx + dreg(key)]           // index/key bits
                        ; call => stub
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                        ; => mirror_done
                    );
                } else {
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // array bits
                        ; mov r8, [rbx + dreg(key)]           // index bits
                        ; mov rax, QWORD heap.get_index as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                        ; => mirror_done
                    );
                }
                if pinned.is_some() {
                    dynasm!(ops ; => ta_done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::SetIndex { obj, key, val } => {
                // ── pinned-TypedArray fast path ── mirror of GetIndex: identity
                // guard, integer key, bounds check, then a direct dtype-encoded
                // store. The VALUE must already be a number (Int or double) —
                // anything else deopts, because ToNumber coercion is observable
                // user code the interpreter must run. OOB stores deopt (the
                // interpreter performs the spec'd coerce-then-silent-no-op).
                //
                // A dense-Array pin (`ARR_PIN_KIND`) has NO inline store path: a
                // store can append/grow (reallocating the Vec) and a hole-fill /
                // length-extend has bespoke semantics — so a SetIndex on a pinned
                // Array takes the generic `jit_set_index` helper (which then
                // re-derives the snapshot). Filter the ARR kind out of `pinned`
                // here so the TA store-encoding match below NEVER sees it (kind
                // 253 would otherwise fall into the int-dtype arm and write a
                // 4-byte int over an 8-byte Value — heap corruption).
                let pinned = ta_plan
                    .access
                    .get(&ip)
                    .map(|&j| (j as usize, ta_plan.pins[j as usize].kind))
                    .filter(|&(_, kind)| !is_arr_pin(kind));
                // B264: the dense-Array pin DOES get an inline store lane for
                // the one case that is a plain memory write: identity guard,
                // integer key, `i < len` (never an append), a YOUNG holder (a
                // young holder needs no barrier in either barrier mode -- see
                // `write_barrier_val`), and either a present element or a
                // hole whose fill the snapshot flags license (default chain,
                // no indexed prototype, writable length -- exactly the helper's
                // `creates_new_index` deopt conditions). Everything else takes
                // the generic helper below, byte-for-byte as before. An
                // in-range store leaves base and length untouched, so no
                // snapshot refetch follows the lane (the B256 `array_store_in_
                // place` rule); the deopt for a non-number key mirrors the
                // helper's `!key.is_number()` sentinel.
                let arr_pinned = ta_plan
                    .access
                    .get(&ip)
                    .map(|&j| (j as usize, ta_plan.pins[j as usize].kind))
                    .filter(|&(_, kind)| {
                        is_arr_pin(kind) && heap.inline_store_lane_ok && inline_dense_store_enabled()
                    });
                let (ta_slow, ta_done) = (ops.new_dynamic_label(), ops.new_dynamic_label());
                if let Some((slot, _)) = arr_pinned {
                    use crate::vm::host_api::JIT_GEN_RAW_OFFSET;
                    if crate::jitlog_enabled() {
                        eprintln!("[jit] MEM region [{s},{e}] inline dense store at ip {ip}");
                    }
                    let off = ta_slot_off(slot);
                    let store = ops.new_dynamic_label();
                    let barrier_free = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(obj)]      // receiver bits
                        ; cmp rax, [rsp + off]            // identity vs snapshot
                        ; jne => ta_slow                  // miss/declined → helper
                    );
                    emit_ta_key(&mut ops, key, ta_slow); // rcx = i64 index; non-int (e.g. string key) → helper
                    dynasm!(ops
                        ; cmp rcx, [rsp + off + 16]       // unsigned: i < len?
                        ; jae => ta_slow                  // append/sparse/negative → helper
                        // ── barrier fast path: a YOUNG holder, or a value
                        // that is no heap value ── a number stored into an
                        // array that has survived a collection needs no
                        // barrier either (`write_barrier_val` does nothing
                        // for it in both modes), and sending it to the helper
                        // made every fill of a long-lived array three times
                        // the cost of a fresh one's.
                        ; mov r10d, eax                   // holder heap index (low 32 bits)
                        ; mov r11, [rdi + JIT_GEN_RAW_OFFSET as i32]
                        ; test r11, r11
                        ; jz => barrier_free
                        ; test BYTE [r11 + r10], crate::heap::JIT_GEN_STATE_MASK as i8
                        ; jz => barrier_free
                        ; mov r10, [rbx + dreg(val)]      // OLD/DIRTY holder:
                        ; shr r10, 48
                        ; cmp r10d, TAG_HEAP_HI as i32
                        ; je => ta_slow                   // a heap value → helper barrier
                        ; => barrier_free
                        // ── present element, or a licensed hole-fill ──
                        ; mov rdx, [rsp + off + 8]        // pinned items base
                        ; mov r11, [rdx + rcx * 8]        // items[i]
                        ; mov r10, QWORD ARR_HOLE_BITS as i64
                        ; cmp r11, r10
                        ; jne => store
                        ; test QWORD [rsp + off + 24], crate::vm::TA_SNAP_INDEX_ABSENT as i32
                        ; jz => ta_slow
                        ; test QWORD [rsp + off + 24], crate::vm::TA_SNAP_LEN_WRITABLE as i32
                        ; jz => ta_slow
                        ; => store
                        ; mov rax, [rbx + dreg(val)]      // value bits
                        ; mov [rdx + rcx * 8], rax        // the element store
                        ; jmp => ta_done
                        ; => ta_slow
                    );
                }
                if let Some((slot, kind)) = pinned {
                    let off = ta_slot_off(slot);
                    let val_int = ops.new_dynamic_label();
                    let sdone = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(obj)]      // receiver bits
                        ; cmp rax, [rsp + off]            // identity vs snapshot
                        ; jne => ta_slow
                    );
                    emit_ta_key(&mut ops, key, bail); // rcx = i64 index
                    dynasm!(ops
                        ; cmp rcx, [rsp + off + 16]       // unsigned: i < len?
                        ; jae => bail                     // OOB store → deopt
                        ; mov rdx, [rsp + off + 8]        // pinned data base
                        ; mov rax, [rbx + dreg(val)]      // value bits
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; je => val_int
                        ; sub r10d, (INT_TAG_HI + 1) as i32
                        ; cmp r10d, 3                     // tagged non-number →
                        ; jbe => bail                     // observable coercion
                    );
                    // ── double value (raw f64 bits in rax) ──
                    match kind {
                        8 => dynasm!(ops ; mov [rdx + rcx * 8], rax),
                        7 => dynasm!(ops
                            ; movq xmm0, rax
                            ; cvtsd2ss xmm0, xmm0
                            ; movss [rdx + rcx * 4], xmm0
                        ),
                        2 => {
                            // Uint8Clamped: round-half-even clamp via the pure
                            // helper (stores the byte itself; clobbers only
                            // volatile regs, and the store is the op's end).
                            dynasm!(ops
                                ; lea rcx, [rdx + rcx]        // element address
                                ; mov rdx, rax                // f64 bits
                                ; mov rax, QWORD heap.ta_clamp_store as i64
                                ; call rax
                            );
                        }
                        _ => {
                            // Int dtypes: JS modular wrap = the low bits of the
                            // i64 truncation. NaN/±Inf/|x|≥2^63 hit the 0x8000…
                            // sentinel → deopt (interpreter wraps/zeroes).
                            dynasm!(ops
                                ; movq xmm0, rax
                                ; cvttsd2si r10, xmm0
                                ; mov r11, QWORD i64::MIN
                                ; cmp r10, r11
                                ; je => bail
                            );
                            match kind {
                                0 | 1 => dynasm!(ops ; mov [rdx + rcx], r10b),
                                3 | 4 => dynasm!(ops ; mov [rdx + rcx * 2], r10w),
                                _ => dynasm!(ops ; mov [rdx + rcx * 4], r10d),
                            }
                        }
                    }
                    dynasm!(ops ; jmp => sdone ; => val_int);
                    // ── Int value (i32 payload in eax) ──
                    match kind {
                        8 => dynasm!(ops
                            ; cvtsi2sd xmm0, eax
                            ; movsd [rdx + rcx * 8], xmm0
                        ),
                        7 => dynasm!(ops
                            ; cvtsi2ss xmm0, eax
                            ; movss [rdx + rcx * 4], xmm0
                        ),
                        2 => dynasm!(ops
                            // Integer clamp to [0,255] (no rounding needed).
                            ; xor r10d, r10d
                            ; test eax, eax
                            ; cmovs eax, r10d
                            ; mov r10d, 255
                            ; cmp eax, r10d
                            ; cmova eax, r10d
                            ; mov [rdx + rcx], al
                        ),
                        0 | 1 => dynasm!(ops ; mov [rdx + rcx], al),
                        3 | 4 => dynasm!(ops ; mov [rdx + rcx * 2], ax),
                        _ => dynasm!(ops ; mov [rdx + rcx * 4], eax),
                    }
                    dynasm!(ops ; => sdone ; jmp => ta_done ; => ta_slow);
                }
                // A present element of an unpinned dense Array overwritten
                // through its array mirror: no helper, and no snapshot refresh
                // (nothing moves).
                let set_done = ops.new_dynamic_label();
                if crate::codegen::arr_set_mirror_enabled() {
                    emit_arr_mirror_set(&mut ops, obj, key, val, heap.inline_store_lane_ok, set_done);
                }
                // Generic element write: probe `keyed_slot_memo` inline in
                // x86-64 for existing writable own data slots (Symbol/String
                // keys on shaped/DICT JS objects) before tail-jumping to
                // `jit_set_index`. Fast hit returns `1` (no alloc / no TA
                // snapshot refetch); slow `jit_set_index` returns `0` or deopt.
                if meter.is_none() && !py && heap.inline_store_lane_ok {
                    let stub = *keyed_set_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(obj)]          // array/object bits
                        ; mov r8, [rbx + dreg(key)]           // index/key bits
                        ; mov r9, [rbx + dreg(val)]           // value bits
                        ; call => stub
                        ; cmp rax, 1
                        ; je => set_done
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                    );
                } else {
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // array bits
                        ; mov r8, [rbx + dreg(key)]           // index bits
                        ; mov r9, [rbx + dreg(val)]           // value bits
                        ; mov rax, QWORD heap.set_index as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                    );
                }
                // The generic `jit_set_index` can GROW a dense Array's `Vec`
                // (an in-bounds store never moves it, but an append at `i==len`
                // does, reallocating the storage) — invalidating any pinned
                // Array base in this region. Re-derive every snapshot, exactly
                // as for a detach/resize. (Cheap when there are no array pins;
                // `ta_refetch` is None then.)
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                if pinned.is_some() || arr_pinned.is_some() {
                    dynasm!(ops ; => ta_done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => set_done);
            }
            Instr::CallMethodComputed {
                dst,
                obj,
                key,
                arg_base,
                argc,
            } => {
                // Narrow, semantics-first `array[index](args...)` support. The
                // helper re-reads every live operand, accepts only a present own
                // dense slot containing a plain Func/Closure, and frame-calls it
                // with the receiver as `this`. A miss is a PURE prefix, so the
                // interpreter can replay the complete computed lookup (getters,
                // prototypes, proxies, natives, non-callables) unchanged.
                if crate::jitlog_enabled() {
                    eprintln!("[jit] MEM dense CallMethodComputed helper emitted at ip {ip}");
                }
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let packed_args = ((obj as u64) << 32) | ((key as u64) << 16) | arg_base as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    heap.call_method_computed_dense,
                    packed_fip,
                    packed_args,
                    argc,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::CallMethod {
                dst,
                obj,
                name,
                arg_base,
                argc,
            } => {
                let key = proto.string_constants[name as usize].as_str();
                // Exact `Object.prototype.hasOwnProperty.call(array, numericKey)`
                // intrinsic. The helper proves both the `hasOwnProperty`
                // callable and its inherited `%Function.prototype%.call` slot,
                // then answers the existing allocation-free array-index probe.
                // A guard miss is a PURE prefix: fall through to the unchanged
                // generic CallMethod path rather than bailing/evicting the region.
                if argc == 2 && key == "call" && has_own_call_intrinsic_enabled() {
                    let hasown_slow = ops.new_dynamic_label();
                    let hasown_done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(obj)]
                        ; mov r8, [rbx + dreg(arg_base)]
                        ; mov r9, [rbx + dreg(arg_base + 1)]
                        ; mov rax, QWORD heap.has_own_call as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => hasown_slow
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => hasown_done
                        ; => hasown_slow
                    );

                    let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                    let packed_args =
                        ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64;
                    if let Some(mp) = method_plan.get(&ip) {
                        emit_inline_method_call(
                            &mut ops,
                            ip,
                            epilogue,
                            leaf_flag_off,
                            mp,
                            obj,
                            arg_base,
                            argc,
                            dst,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                            ta_refetch,
                            None,
                        );
                    } else {
                        emit_region_call_ic(
                            &mut ops,
                            ip,
                            bail,
                            epilogue,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            argc,
                            dst,
                            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                            ta_refetch,
                        );
                    }
                    dynasm!(ops ; => hasown_done);
                    continue;
                }
                // Where a name-chosen lane below ends when its helper answered.
                // A helper declines what it does not serve (`arr.slice`, a
                // class's own `get`, a non-ASCII string), which then takes the
                // general route at the end of this arm, cross lanes included.
                // It used to bail, and 64 of those evicted the loop.
                let mut lane_done = None;
                // ── `s.indexOf(t)` intrinsic ──
                // A direct call to the search, skipping the whole builtin call
                // chain (jit_call_method_ic -> jit_region_call_impl ->
                // try_builtin_method -> dispatch_builtin_method -> string_method)
                // that costs ~47ns to reach ~5ns of work. This is the shape that
                // already puts `charCodeAt` and `.length` at node parity. The
                // helper declines anything but ASCII/ASCII: the full method
                // (fromIndex forms, non-ASCII, coercible arguments, a non-string
                // receiver) takes the general route.
                // `s.substring(a[,b])` / `s.slice(a[,b])` intrinsic — same
                // shape as indexOf below. Args are read from the contiguous
                // window; mode bit 1 tells the helper not to read an absent end.
                let substring_arity_ok = argc == 2 || (argc == 1 && substring1_intrinsic_enabled());
                if substring_arity_ok && (key == "substring" || key == "slice") {
                    let general = ops.new_dynamic_label();
                    let mode = (key == "slice") as i32 | (((argc == 1) as i32) << 1);
                    dynasm!(ops
                        ; mov rcx, rdi                          // vm
                        ; mov rdx, [rbx + dreg(obj)]            // receiver bits
                        ; lea r8, [rbx + dreg(arg_base)]        // &args[0..argc]
                        ; mov r9d, mode
                        ; mov rax, QWORD heap.str_substring as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // A non-empty result allocates a Heap slot, whose parallel
                    // versions Vec may move. No user code or nested compilation
                    // runs here, so r14 and TypedArray snapshots stay valid.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, None);
                    }
                    let done = ops.new_dynamic_label();
                    dynasm!(ops ; jmp => done ; => general);
                    lane_done = Some(done);
                }
                // `m.set(k, v)` / `m.clear()` intrinsic (B183): the region
                // twin of the Tier-C arm — same helper, same live proof (now
                // memoized), no refetch (a Map mutation allocates no heap
                // slot, so the versions table cannot move).
                if crate::codegen::proto_mem::tierc_coll_mutate_enabled()
                    && matches!(
                        (key, argc),
                        ("set", 2) | ("clear", 0) | ("add", 1) | ("delete", 1)
                    )
                {
                    let general = ops.new_dynamic_label();
                    // 0 = Map.set, 1 = Map.clear, 2 = Set.add, 3 = Map.delete,
                    // 4 = Set.delete. `add` is Set-only; `delete` tries Map
                    // first and the helper's kind proof rejects the mismatch,
                    // so the emitter retries with the Set op before deopting.
                    let op: i32 = match key {
                        "set" => 0,
                        "clear" => 1,
                        "add" => 2,
                        _ => 3,
                    };
                    if argc == 2 {
                        dynasm!(ops
                            ; mov r8, [rbx + dreg(arg_base)]
                            ; mov r9, [rbx + dreg(arg_base + 1)]
                        );
                    } else if argc == 1 {
                        dynasm!(ops
                            ; mov r8, [rbx + dreg(arg_base)]
                            ; xor r9d, r9d
                        );
                    } else {
                        dynasm!(ops
                            ; xor r8d, r8d
                            ; xor r9d, r9d
                        );
                    }
                    let mutate_done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov QWORD [rsp + 32], op
                        ; mov rcx, rdi                          // vm
                        ; mov rdx, [rbx + dreg(obj)]            // receiver bits
                        ; mov rax, QWORD heap.coll_mutate as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => mutate_done
                    );
                    if op == 3 {
                        // `delete` on a Set: retry with the Set op (the args
                        // registers are unchanged — r8 still holds the key,
                        // r9 the zeroed val — but the CALL clobbered them,
                        // so reload before the retry).
                        dynasm!(ops
                            ; mov r8, [rbx + dreg(arg_base)]
                            ; xor r9d, r9d
                            ; mov QWORD [rsp + 32], 4
                            ; mov rcx, rdi
                            ; mov rdx, [rbx + dreg(obj)]
                            ; mov rax, QWORD heap.coll_mutate as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                        );
                    } else {
                        dynasm!(ops ; jmp => general);
                    }
                    let done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; => mutate_done
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        ; => general
                    );
                    lane_done = Some(done);
                }
                // `m.get(k)` / `m.has(k)` / `s.has(v)` intrinsic. The receiver
                // kind is checked in the helper, so a same-named method on any
                // other object takes the general route.
                if argc == 1 && matches!(key, "get" | "has") {
                    let general = ops.new_dynamic_label();
                    // 0 = Map/WeakMap.get, 3 = unified Map/WeakMap/Set/WeakSet.has.
                    let opsel: i32 = if key == "get" { 0 } else { 3 };
                    dynasm!(ops
                        ; mov rcx, rdi                          // vm
                        ; mov rdx, [rbx + dreg(obj)]            // receiver bits
                        ; mov r8, [rbx + dreg(arg_base)]        // key bits
                        ; mov r9d, opsel
                        ; mov rax, QWORD heap.coll_lookup as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                    );
                    let done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        ; => general
                    );
                    lane_done = Some(done);
                }
                if argc == 1 && key == "indexOf" {
                    let general = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi                          // vm
                        ; mov rdx, [rbx + dreg(obj)]            // receiver bits
                        ; mov r8, [rbx + dreg(arg_base)]        // needle bits
                        ; mov rax, QWORD heap.str_index_of as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    let done = ops.new_dynamic_label();
                    dynasm!(ops ; jmp => done ; => general);
                    lane_done = Some(done);
                }
                // A String or Array method of `jit_str_method`'s sets: called
                // directly, past the whole builtin call chain, as the decline of
                // any dedicated helper above (an array's `slice`, `indexOf`) and
                // ahead of the general route. Metered regions keep the helper
                // route (interpreter-parity charging).
                // (`at`/`charAt` try their String helper first, below, and
                // this lane as its decline.)
                if let Some(packed) = crate::vm::builtin_lane_packed(key, argc)
                    .filter(|_| blocks.is_none() && crate::vm::str_unit_helper(key).is_none())
                {
                    let general = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi                          // vm
                        ; mov rdx, [rbx + dreg(obj)]            // receiver bits
                        ; lea r8, [rbx + dreg(arg_base)]        // &args[0..argc]
                        ; mov r9d, packed as i32
                        ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // A result allocates a Heap slot, whose parallel versions
                    // Vec may move; no user code runs.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, None);
                    }
                    let done = lane_done.unwrap_or_else(|| ops.new_dynamic_label());
                    dynasm!(ops ; jmp => done ; => general);
                    lane_done = Some(done);
                }
                if (argc == 1 || argc == 2) && dv_get_kind(key).is_some() {
                    // Whitelisted DataView `get*(pos[, littleEndian])`.
                    // ── pinned-DataView fast path ── when the OSR plan pinned
                    // this receiver: identity guard, integral number pos,
                    // signed bounds check vs the pinned byteLength, then a
                    // direct (optionally byte-swapped) load. A double/heap
                    // littleEndian falls to the helper (full ToBoolean).
                    let kindid = dv_get_kind(key).unwrap();
                    let pinned = ta_plan
                        .access
                        .get(&ip)
                        .filter(|&&j| ta_plan.pins[j as usize].kind == DV_PIN_KIND)
                        .map(|&j| j as usize);
                    let (dv_slow, dv_done) = (ops.new_dynamic_label(), ops.new_dynamic_label());
                    if let Some(slot) = pinned {
                        let off = ta_slot_off(slot);
                        let size = [1i32, 1, 1, 2, 2, 4, 4, 4, 8][kindid as usize];
                        dynasm!(ops
                            ; mov rax, [rbx + dreg(obj)]      // receiver bits
                            ; cmp rax, [rsp + off]            // identity vs snapshot
                            ; jne => dv_slow
                        );
                        emit_ta_key(&mut ops, arg_base, bail); // rcx = i64 pos
                        dynasm!(ops
                            ; test rcx, rcx
                            ; js => bail                      // negative → RangeError
                            ; mov r10, [rsp + off + 16]       // byteLength
                            ; sub r10, size
                            ; cmp rcx, r10                    // signed: pos > len-size
                            ; jg => bail                      //  (incl. len < size)
                            ; mov rdx, [rsp + off + 8]        // pinned data base
                        );
                        // littleEndian: only multi-byte kinds look at it. The
                        // inline path accepts Int/Bool/Null/Undefined (payload
                        // ≠ 0 ⇔ true — exactly ToBoolean for those tags);
                        // a double/heap flag falls to the helper.
                        let le_big = ops.new_dynamic_label();
                        let loaded = ops.new_dynamic_label();
                        if size > 1 {
                            if argc == 2 {
                                dynasm!(ops
                                    ; mov rax, [rbx + dreg(arg_base + 1)]
                                    ; mov r10, rax
                                    ; shr r10, 48
                                    ; sub r10d, INT_TAG_HI as i32
                                    ; cmp r10d, 3             // Int/Bool/Null/Undef
                                    ; ja => dv_slow           // double/heap → helper
                                    ; test eax, eax           // payload ≠ 0 ⇔ true
                                    ; jz => le_big            // falsy → big-endian
                                );
                            } else {
                                // Absent flag = undefined = big-endian.
                                dynasm!(ops ; jmp => le_big);
                            }
                        }
                        // ── little-endian load ──
                        match kindid {
                            0 => dynasm!(ops ; movsx eax, BYTE [rdx + rcx]),
                            1 => dynasm!(ops ; movzx eax, BYTE [rdx + rcx]),
                            3 => dynasm!(ops ; movsx eax, WORD [rdx + rcx]),
                            4 => dynasm!(ops ; movzx eax, WORD [rdx + rcx]),
                            5 | 6 => dynasm!(ops ; mov eax, [rdx + rcx]),
                            7 => dynasm!(ops ; movss xmm0, [rdx + rcx] ; cvtss2sd xmm0, xmm0),
                            _ => dynasm!(ops ; movsd xmm0, [rdx + rcx]),
                        }
                        if size > 1 {
                            dynasm!(ops ; jmp => loaded ; => le_big);
                            // ── big-endian load (byte-swapped) ──
                            match kindid {
                                3 => dynasm!(ops
                                    ; movzx eax, WORD [rdx + rcx]
                                    ; rol ax, 8
                                    ; movsx eax, ax
                                ),
                                4 => dynasm!(ops
                                    ; movzx eax, WORD [rdx + rcx]
                                    ; rol ax, 8
                                ),
                                5 | 6 => dynasm!(ops
                                    ; mov eax, [rdx + rcx]
                                    ; bswap eax
                                ),
                                7 => dynasm!(ops
                                    ; mov eax, [rdx + rcx]
                                    ; bswap eax
                                    ; movd xmm0, eax
                                    ; cvtss2sd xmm0, xmm0
                                ),
                                _ => dynasm!(ops
                                    ; mov rax, [rdx + rcx]
                                    ; bswap rax
                                    ; movq xmm0, rax
                                ),
                            }
                            dynasm!(ops ; => loaded);
                        }
                        match kindid {
                            6 => emit_box_u32(&mut ops, dst),
                            7 | 8 => emit_box_f64_canon(&mut ops, dst),
                            _ => box_eax(&mut ops, dst),
                        }
                        dynasm!(ops ; jmp => dv_done ; => dv_slow);
                    }
                    // Generic path: the dedicated win64 helper (receiver + pos
                    // + le bits in, element kind via the 5th-arg slot; result
                    // bits out, deopt sentinel → the general route). It repeats
                    // the live method-identity proof, so a snapshot zeroed by a
                    // prototype replacement resumes at ordinary Get+Call.
                    // No alloc/user code on success — no re-fetch.
                    let general = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                        ; mov r8, [rbx + dreg(arg_base)]      // pos bits
                    );
                    if argc == 2 {
                        dynasm!(ops ; mov r9, [rbx + dreg(arg_base + 1)]);
                    } else {
                        dynasm!(ops ; mov r9, QWORD Value::UNDEFINED.bits() as i64);
                    }
                    dynasm!(ops
                        ; mov QWORD [rsp + 32], kindid as i32 // 5th arg: kind
                        ; mov rax, QWORD heap.dv_get as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if pinned.is_some() {
                        dynasm!(ops ; => dv_done);
                    }
                    let lane_end = ops.new_dynamic_label();
                    dynasm!(ops ; jmp => lane_end ; => general);
                    emit_region_general_method(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        &heap,
                        name,
                        obj,
                        arg_base,
                        argc,
                        dst,
                        refetch_pinned,
                        ta_refetch,
                    );
                    dynasm!(ops ; => lane_end);
                } else if argc == 0 && key == "pop" {
                    // `arr.pop()`: `jit_array_pop` serves a plain dense Array
                    // in place and declines anything else before any effect,
                    // when the call takes the general route (a queue's own
                    // `pop` is the same name). The array's storage shrinks,
                    // so pinned snapshots are re-derived as after a push.
                    let general = ops.new_dynamic_label();
                    let pop_done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                        ; mov rax, QWORD crate::vm::jit_array_pop as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                    }
                    dynasm!(ops ; jmp => pop_done ; => general);
                    emit_region_general_method(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        &heap,
                        name,
                        obj,
                        arg_base,
                        argc,
                        dst,
                        refetch_pinned,
                        ta_refetch,
                    );
                    dynasm!(ops ; => pop_done);
                } else if argc == 1
                    && (matches!(key, "push" | "charCodeAt")
                        || crate::vm::str_unit_helper(key).is_some())
                {
                    // The whitelisted 1-arg builtins keep their dedicated win64
                    // helpers: receiver + arg0 bits in, result bits out, deopt
                    // sentinel → bail. Neither allocates a heap OBJECT (push
                    // grows the array's own Vec; the versions array is
                    // untouched; `at`/`charAt` answer only interned slots), so
                    // no pinned-pointer re-fetch is needed.
                    let helper = match key {
                        "push" => heap.array_push,
                        "charCodeAt" => heap.char_code_at,
                        _ => crate::vm::str_unit_helper(key).expect("matched above"),
                    };
                    // ── pinned-string charCodeAt fast path ── when the OSR plan
                    // pinned this receiver as a flat ASCII string (snapshot
                    // {obj_bits, bytes_ptr, units}): identity-guard the receiver,
                    // materialise the index, then a DIRECT byte load (byte i ==
                    // UTF-16 unit i for ASCII). Out of range → NaN (charCodeAt
                    // OOB semantics, == the helper's `unit_at None → NaN`). A
                    // guard miss / non-integral index / a re-snapshot that found
                    // the string non-ASCII (slot {0,0,0} → identity miss) falls
                    // through to the UNCHANGED generic helper below.
                    let str_pin = (key == "charCodeAt")
                        .then(|| ta_plan.access.get(&ip))
                        .flatten()
                        .filter(|&&j| ta_plan.pins[j as usize].kind == STR_PIN_KIND)
                        .map(|&j| j as usize);
                    let cc_done = ops.new_dynamic_label();
                    if let Some(slot) = str_pin {
                        let off = ta_slot_off(slot);
                        let cc_slow = ops.new_dynamic_label();
                        let cc_oob = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rax, [rbx + dreg(obj)]      // receiver bits
                            ; cmp rax, [rsp + off]            // identity vs snapshot
                            ; jne => cc_slow                  // miss → generic helper
                        );
                        // Index → rcx (signed i64). Non-int/fractional/NaN bails to
                        // the interpreter — exactly the helper's deopt for those.
                        emit_ta_key(&mut ops, arg_base, bail);
                        dynasm!(ops
                            ; test rcx, rcx
                            ; js => cc_slow                   // negative → helper (array_index None → deopt)
                            ; mov r10, [rsp + off + 16]       // units (== ASCII byte len)
                            ; cmp rcx, r10
                            ; jae => cc_oob                   // i >= len → NaN
                            ; mov rdx, [rsp + off + 8]        // pinned bytes base
                            ; movzx eax, BYTE [rdx + rcx]     // ASCII code unit
                        );
                        box_eax(&mut ops, dst);
                        dynasm!(ops
                            ; jmp => cc_done
                            ; => cc_oob
                            ; mov rax, QWORD QNAN_BITS as i64 // charCodeAt OOB → NaN
                            ; mov [rbx + dreg(dst)], rax
                            ; jmp => cc_done
                            ; => cc_slow
                        );
                    } else if key == "charCodeAt" && blocks.is_none() {
                        emit_inline_ascii_char_code_at(&mut ops, dst, obj, arg_base, cc_done);
                    }
                    let general = ops.new_dynamic_label();
                    // An array's `at`, which the String helper declines, tries
                    // `jit_str_method`'s Array half before the general route.
                    let arr_retry = crate::vm::str_unit_helper(key)
                        .and(crate::vm::builtin_lane_packed(key, argc))
                        .filter(|p| (p >> 16) & 0xff != 0xff && blocks.is_none());
                    let decline = if arr_retry.is_some() { ops.new_dynamic_label() } else { general };
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                        ; mov r8, [rbx + dreg(arg_base)]      // arg0 bits
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => decline                       // not the builtin: a user method
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // `arr.push(x)` GROWS the array's `Vec` (reallocating its
                    // storage) — invalidating any pinned dense-Array base in this
                    // region. Re-derive the snapshots (charCodeAt never grows an
                    // array, so the refetch is push-only). The str-pin fast path
                    // above jumps to `cc_done` before this call, so it correctly
                    // skips the refetch.
                    if key == "push" {
                        if let Some((snap, plan, cache)) = ta_refetch {
                            emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                        }
                    }
                    let emitted_cc_fast =
                        str_pin.is_some() || (key == "charCodeAt" && blocks.is_none());
                    if emitted_cc_fast {
                        dynasm!(ops ; => cc_done);
                    }
                    let lane_done = ops.new_dynamic_label();
                    dynasm!(ops ; jmp => lane_done);
                    if let Some(packed) = arr_retry {
                        dynasm!(ops
                            ; => decline
                            ; mov rcx, rdi                          // vm
                            ; mov rdx, [rbx + dreg(obj)]            // receiver bits
                            ; lea r8, [rbx + dreg(arg_base)]        // &args[0..argc]
                            ; mov r9d, packed as i32
                            ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                            ; mov [rbx + dreg(dst)], rax
                            // An array's `at` reads an element: nothing is
                            // allocated, so no pinned pointer moves.
                            ; jmp => lane_done
                        );
                    }
                    dynasm!(ops ; => general);
                    emit_region_general_method(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        &heap,
                        name,
                        obj,
                        arg_base,
                        argc,
                        dst,
                        refetch_pinned,
                        ta_refetch,
                    );
                    dynasm!(ops ; => lane_done);
                } else if key == "match" && argc == 1 && blocks.is_none() {
                    let general = ops.new_dynamic_label();
                    let lane_done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(obj)]
                        ; mov r8, [rbx + dreg(arg_base)]
                        ; mov rax, QWORD crate::vm::jit_str_match_regex as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, None);
                    }
                    dynasm!(ops
                        ; jmp => lane_done
                        ; => general
                    );
                    emit_region_general_method(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        &heap,
                        name,
                        obj,
                        arg_base,
                        argc,
                        dst,
                        refetch_pinned,
                        ta_refetch,
                    );
                    dynasm!(ops ; => lane_done);
                } else {
                    // B193: the emitted CallMethod cross lane first — every
                    // guard miss falls through to the unchanged helper block
                    // below (a pure prefix). Metered regions keep the helper
                    // route so interpreter-parity charging stays exact.
                    let mc_done = ops.new_dynamic_label();
                    let c3m = cross_plan
                        .get(&ip)
                        .and_then(|site| site.cross3m)
                        .filter(|_| blocks.is_none());
                    // Generic `obj.m(args…)`: the interpreter-IC call helper
                    // (see `emit_region_call_ic`). Packing: r9 = (name<<32) |
                    // (obj<<16) | arg_base; argc via the stack.
                    let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                    let packed_args =
                        ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64;
                    let mi = method_plan.get(&ip);
                    // A leaf class method inlined behind its class-method lane's
                    // guards (`LeafInlinePlan::class_guard`), ahead of every
                    // route below, which serve a receiver the guards reject.
                    // A Q7 plan (`mi`) for the site keeps its own inline, whose
                    // per-receiver arms can run the body register-resident:
                    // `o.m(s)` on one receiver ran 1.67x the instructions when
                    // the boxed leaf body went first.
                    if let Some(lp) = leaf_plan.get(&ip).filter(|lp| {
                        (lp.class_guard.is_some() || lp.own_method_guard.is_some())
                            && blocks.is_none()
                            && mi.is_none()
                    }) {
                        let leaf_miss = ops.new_dynamic_label();
                        let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                            mega_prop_stubs
                                .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                                .0
                        });
                        let leaf_kget = (blocks.is_none()
                            && !py
                            && lp.body.iter().any(|i| matches!(i, Instr::GetIndex { .. })))
                            .then(|| *keyed_get_stub.get_or_insert_with(|| ops.new_dynamic_label()));
                        emit_inline_leaf_call(
                            &mut ops,
                            ip,
                            epilogue,
                            leaf_flag_off,
                            lp,
                            obj,
                            arg_base,
                            argc,
                            dst,
                            heap.math_unary,
                            heap.math_two,
                            heap.math_imul_guard,
                            heap.get_index,
                            heap.char_code_at,
                            heap.strict_eq,
                            heap.truthy,
                            heap.typeof_is,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            None,
                            None,
                            None,
                            Some((leaf_miss, mc_done)),
                            leaf_mega,
                            leaf_kget,
                            None,
                        );
                        dynasm!(ops ; => leaf_miss);
                    }
                    // The inlined body (Q7, below) makes no call; the cross lane
                    // makes a native one. With both at a site the inline's
                    // per-receiver arms go first, as a prefix whose miss tries
                    // the cross lane and then the helper, as the Call arm
                    // prefers a leaf inline to its cross lane. The cross lane
                    // first served `o.m(...)` with a call whenever its shape
                    // mirror happened to be settled, 70% more instructions than
                    // the inline (call_method under Node's globals). A
                    // captured-callee plan is the fused GetProp form, whose
                    // prefix mode writes the callee rather than checking it: it
                    // keeps the cross lane first.
                    let mi_first = c3m.is_some() && mi.is_some_and(|mp| mp.captured_callee.is_none());
                    if mi_first {
                        let mi_miss = ops.new_dynamic_label();
                        emit_inline_method_call(
                            &mut ops,
                            ip,
                            epilogue,
                            leaf_flag_off,
                            mi.expect("checked above"),
                            obj,
                            arg_base,
                            argc,
                            dst,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                            ta_refetch,
                            Some((mi_miss, mc_done)),
                        );
                        dynasm!(ops ; => mi_miss);
                    }
                    if let Some(mp) = c3m {
                        // The lane owns its bail stub: the arm-level
                        // `bail` label is only DEFINED by the generic
                        // helper's `emit_region_bail`, which an mi-plan
                        // site never emits (its fallback uses a private
                        // label) — referencing it from here dangled.
                        let mc_bail = ops.new_dynamic_label();
                        emit_cross3_method_call(
                            &mut ops,
                            mp,
                            obj,
                            arg_base,
                            dst,
                            proto.reg_count.max(1),
                            c3_off,
                            &heap,
                            mc_bail,
                            mc_done,
                            refetch_pinned,
                            ta_refetch,
                        );
                        emit_region_bail(&mut ops, ip, mc_bail, epilogue);
                    }
                    // A class-method or megamorphic object-method site (Tier C
                    // parity): monomorphic `class_read` / `proto_read` guard
                    // first, then inline x86-64 `mega_prop_full(r8d = -1)`
                    // across `shape_prop_memo`, `class_prop_memo`,
                    // `es5_proto_memo`, and `dict_prop_memo`, dispatching via
                    // static cross3 (monomorphic <= 1 arm) or `cross3_dyn_stub`
                    // with ZERO Rust FFI.
                    let mega_method_key_id = if use_mega_prop
                        && can_cross3_dyn
                        && blocks.is_none()
                        && mi.is_none()
                        && argc <= 255
                        && !matches!(
                            key,
                            "call"
                                | "apply"
                                | "bind"
                                | "hasOwnProperty"
                                | "propertyIsEnumerable"
                                | "isPrototypeOf"
                        )
                        && !crate::vm::is_private_key(key)
                    {
                        prop_key_ids.get(name as usize).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    let class_lane = cross_plan.get(&ip).copied().filter(|site| {
                        blocks.is_none()
                            && mi.is_none()
                            && !py
                            && site.class_method
                            && crate::codegen::region_cross3_class_enabled()
                            && ((do_cross3 && !site.cross3.is_empty())
                                || (can_cross3_dyn
                                    && argc <= 255
                                    && (class_read.contains_key(&ip)
                                        || site.proto_read.is_some())))
                    });
                    if class_lane.is_some() || mega_method_key_id != 0 {
                        let lookup_miss = ops.new_dynamic_label();
                        let have_callee = ops.new_dynamic_label();
                        let cl_bail = ops.new_dynamic_label();
                        let static_arms = do_cross3
                            && class_lane.is_some_and(|s| {
                                !s.cross3.is_empty()
                                    && (!(can_cross3_dyn && argc <= 255) || s.cross3.len() <= 1)
                            });
                        let dyn_only = !static_arms;
                        let have_mega = mega_method_key_id != 0;
                        if let Some(lane) = class_lane.and_then(|_| class_read.get(&ip)) {
                            let guard_miss = if dyn_only && !have_mega {
                                lookup_miss
                            } else {
                                ops.new_dynamic_label()
                            };
                            super::proto_mem::emit_class_read_guard(&mut ops, obj, lane, guard_miss);
                            dynasm!(ops
                                ; mov rax, QWORD lane.value as i64
                                ; jmp => have_callee
                            );
                            if !dyn_only || have_mega {
                                dynasm!(ops ; => guard_miss);
                            }
                        } else if let Some(plane) = class_lane.and_then(|s| s.proto_read) {
                            let guard_miss = if dyn_only && !have_mega {
                                lookup_miss
                            } else {
                                ops.new_dynamic_label()
                            };
                            super::proto_mem::emit_proto_read_guard(&mut ops, obj, &plane, guard_miss);
                            dynasm!(ops ; jmp => have_callee);
                            if !dyn_only || have_mega {
                                dynasm!(ops ; => guard_miss);
                            }
                        }
                        if have_mega {
                            let (full_lbl, _) = *mega_prop_stubs.get_or_insert_with(|| {
                                (ops.new_dynamic_label(), ops.new_dynamic_label())
                            });
                            dynasm!(ops
                                ; mov rdx, [rbx + dreg(obj)]
                                ; mov ecx, mega_method_key_id as i32
                                ; mov r8d, -1
                                ; call => full_lbl
                                ; .bytes crate::codegen::CMP_DEOPT
                            );
                            if dyn_only {
                                dynasm!(ops ; je => lookup_miss);
                            } else {
                                dynasm!(ops ; jne => have_callee);
                            }
                        }
                        if !dyn_only {
                            dynasm!(ops
                                ; mov rcx, rdi                        // vm
                                ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                                ; mov r8, QWORD packed_fip as i64     // (func_id<<32)|ip
                                ; mov rax, QWORD crate::vm::jit_method_callee as *const () as i64
                                ; call rax
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; je => lookup_miss
                                ; => have_callee
                                ; mov [rsp + c3_off + 48], rax        // the arms' callee
                            );
                            if let Some(site) = class_lane {
                                for c3plan in site.cross3.iter() {
                                    emit_cross3_call(
                                        &mut ops,
                                        c3plan,
                                        Cross3Callee::Stash,
                                        Some(obj),
                                        arg_base,
                                        dst,
                                        proto.reg_count.max(1),
                                        c3_off,
                                        &heap,
                                        cl_bail,
                                        mc_done,
                                        refetch_pinned,
                                        ta_refetch,
                                    );
                                }
                            }
                        } else {
                            dynasm!(ops ; => have_callee);
                        }
                        if can_cross3_dyn && argc <= 255 {
                            let dyn_lbl = *cross3_dyn_stub
                                .get_or_insert_with(|| ops.new_dynamic_label());
                            let dyn_fb = ops.new_dynamic_label();
                            if !dyn_only {
                                dynasm!(ops ; mov rax, [rsp + c3_off + 48]);
                            }
                            dynasm!(ops
                                ; mov rdx, [rbx + dreg(obj)]
                                ; lea r8, [rbx + dreg(arg_base)]
                                ; mov ecx, (0x100 | argc as i32)
                                ; call => dyn_lbl
                                ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, cl_bail)
                                ; mov [rbx + dreg(dst)], rax
                            );
                            if let Some((snap, plan, _)) = ta_refetch {
                                emit_cross_refetch_ta(&mut ops, snap, plan, array_epoch_cache);
                            }
                            dynasm!(ops
                                ; jmp => mc_done
                                ; => dyn_fb
                            );
                        }
                        emit_region_bail(&mut ops, ip, cl_bail, epilogue);
                        dynasm!(ops ; => lookup_miss);
                    }
                    // Q7 method inlining: a trivial class method on a known
                    // receiver shape at this site is inlined behind a per-receiver
                    // identity+version guard; a guard miss / tight headroom falls
                    // through to the SAME helper below (a pure prefix).
                    if let Some(mp) = mi.filter(|_| !mi_first) {
                        emit_inline_method_call(
                            &mut ops,
                            ip,
                            epilogue,
                            leaf_flag_off,
                            mp,
                            obj,
                            arg_base,
                            argc,
                            dst,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                            ta_refetch,
                            None,
                        );
                    } else {
                        emit_region_call_ic(
                            &mut ops,
                            ip,
                            bail,
                            epilogue,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            argc,
                            dst,
                            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                            ta_refetch,
                        );
                    }
                    dynasm!(ops ; => mc_done);
                }
                if let Some(done) = lane_done {
                    dynasm!(ops ; => done);
                }
            }
            Instr::Call {
                dst,
                callee,
                arg_base,
                argc,
            } => {
                // Generic `f(args…)` with `this = undefined`: the interpreter-IC
                // call helper. Packing: r9 = (callee<<16) | arg_base.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let packed_args = ((callee as u64) << 16) | arg_base as u64;
                // ── B83 cross-call fast path ── as in Tier C's Call arm
                // (proto_mem.rs): a Tier-C-compiled plain callee is dispatched
                // native→native; anything else falls through to the unchanged
                // helper. The region runs over the WHOLE function's frame, so
                // the caller window size is `proto.reg_count` — the same
                // contiguity invariant `setup_call` maintains.
                let cross_site = cross_plan.get(&ip).copied();
                let cross = cross_site.is_some() && leaf_plan.get(&ip).is_none();
                let dyn_call = can_cross3_dyn && argc <= 255 && leaf_plan.get(&ip).is_none();
                let cross_done = ops.new_dynamic_label();
                if cross {
                    let site = cross_site.expect("cross site disappeared during emission");
                    // B189b: the fully-emitted lane first; every guard miss
                    // falls through to the unchanged helper block below (a
                    // pure prefix). Metered regions keep the helper route so
                    // the interpreter-parity charging stays exact.
                    if blocks.is_none() && (!dyn_call || site.cross3.len() <= 1) {
                        for c3plan in site.cross3.iter() {
                            emit_cross3_call(
                                &mut ops,
                                c3plan,
                                Cross3Callee::Reg(callee),
                                None,
                                arg_base,
                                dst,
                                proto.reg_count.max(1),
                                c3_off,
                                &heap,
                                bail,
                                cross_done,
                                refetch_pinned,
                                ta_refetch,
                            );
                        }
                    }
                    if dyn_call {
                        let dyn_lbl =
                            *cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        let dyn_fb = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rax, [rbx + dreg(callee)]
                            ; lea r8, [rbx + dreg(arg_base)]
                            ; mov ecx, argc as i32
                            ; call => dyn_lbl
                            ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                            ; mov [rbx + dreg(dst)], rax
                        );
                        if let Some((snap, plan, _)) = ta_refetch {
                            emit_cross_refetch_ta(&mut ops, snap, plan, array_epoch_cache);
                        }
                        dynasm!(ops
                            ; jmp => cross_done
                            ; => dyn_fb
                        );
                    }
                    let same_proto2 = site.same_proto2;
                    let packed_cross: u64 = match same_proto2 {
                        Some(plan) => {
                            ((plan.fid as u64) << 32)
                                | ((proto.reg_count.max(1) as u64) << 16)
                                | u64::from(plan.callee_regs)
                        }
                        None => (argc as u64) | ((proto.reg_count.max(1) as u64) << 16),
                    };
                    let cross_helper = if same_proto2.is_some() {
                        heap.cross_call_same_proto2
                    } else {
                        heap.cross_call
                    };
                    let cross_fallback = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, rbx                        // caller window base
                        ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
                        ; mov r9, QWORD packed_cross as i64   // (caller_regs<<16)|argc
                        ; mov rax, [rbx + dreg(callee)]
                        ; mov [rsp + 32], rax                 // 5th arg: callee bits
                        ; mov rax, QWORD cross_helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => cross_fallback                // not eligible → call_ic
                        ; .bytes crate::codegen::CMP_THREW
                        ; je => bail                          // threw → exit; unwind
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // The callee ran user code: re-derive the pinned r13/r14 and
                    // the TypedArray snapshots, exactly as after call_ic.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    if let Some((snap, plan, _)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, array_epoch_cache);
                    }
                    dynasm!(ops
                        ; jmp => cross_done
                        ; => cross_fallback
                    );
                } else if dyn_call {
                    let dyn_lbl =
                        *cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    let dyn_fb = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(callee)]
                        ; lea r8, [rbx + dreg(arg_base)]
                        ; mov ecx, argc as i32
                        ; call => dyn_lbl
                        ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((snap, plan, _)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, array_epoch_cache);
                    }
                    dynasm!(ops
                        ; jmp => cross_done
                        ; => dyn_fb
                    );
                }
                // Q4 leaf-call inlining: a monomorphic plain-leaf callee at this
                // site is inlined with an identity guard; a guard miss / tight
                // headroom falls through to the SAME helper below (a pure prefix).
                if let Some(lp) = leaf_plan.get(&ip) {
                    // Pair fusion elides six caller ops.  Keep metered regions
                    // on the ordinary path so every bytecode remains charged.
                    let span_pair_resume = if blocks.is_none() {
                        lp.span_code_unit_pred
                            .and_then(|p| p.pair)
                            .map(|p| lbl(p.resume_ip, &in_region))
                    } else {
                        None
                    };
                    let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                        mega_prop_stubs
                            .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                            .0
                    });
                    let leaf_kget = (blocks.is_none()
                        && !py
                        && lp.body.iter().any(|i| matches!(i, Instr::GetIndex { .. })))
                        .then(|| *keyed_get_stub.get_or_insert_with(|| ops.new_dynamic_label()));
                    emit_inline_leaf_call(
                        &mut ops,
                        ip,
                        epilogue,
                        leaf_flag_off,
                        lp,
                        callee,
                        arg_base,
                        argc,
                        dst,
                        heap.math_unary,
                        heap.math_two,
                        heap.math_imul_guard,
                        // v2 body-op helpers (order matches the signature).
                        heap.get_index,
                        heap.char_code_at,
                        heap.strict_eq,
                        heap.truthy,
                        heap.typeof_is,
                        crate::vm::jit_call_ic_cross as *const () as usize,
                        packed_fip,
                        packed_args,
                        refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                        ta_refetch,
                        span_pair_resume,
                        None,
                        leaf_mega,
                        leaf_kget,
                        None,
                    );
                } else {
                    emit_region_call_ic(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        heap.call_ic,
                        packed_fip,
                        packed_args,
                        argc,
                        dst,
                        refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                        ta_refetch,
                    );
                }
                if cross || dyn_call {
                    dynasm!(ops ; => cross_done);
                }
            }
            Instr::New {
                dst,
                callee,
                arg_base,
                argc,
            } => {
                // `new F(args…)`: the interpreter's construction through
                // `jit_new_ic`, with the call protocol (a throw bails, the
                // constructor ran user code so everything is refetched).
                // Without it a loop that constructed was not compiled at all.
                let lane_done = cross_plan
                    .get(&ip)
                    .and_then(|site| site.new_lane)
                    .map(|lane| emit_new_lane(&mut ops, lane, callee, arg_base, dst));
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let packed_args = ((callee as u64) << 16) | arg_base as u64;
                let refetch = refetch_pinned.then_some((heap.versions_base, heap.ic_base));
                match leaf_plan.get(&ip) {
                    Some(lp) => {
                        let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                            mega_prop_stubs
                                .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                                .0
                        });
                        let leaf_kget = (blocks.is_none()
                            && !py
                            && lp.body.iter().any(|i| matches!(i, Instr::GetIndex { .. })))
                            .then(|| *keyed_get_stub.get_or_insert_with(|| ops.new_dynamic_label()));
                        emit_inline_leaf_call(
                            &mut ops,
                            ip,
                            epilogue,
                            leaf_flag_off,
                            lp,
                            callee,
                            arg_base,
                            argc,
                            dst,
                            heap.math_unary,
                            heap.math_two,
                            heap.math_imul_guard,
                            heap.get_index,
                            heap.char_code_at,
                            heap.strict_eq,
                            heap.truthy,
                            heap.typeof_is,
                            crate::vm::jit_new_ic as *const () as usize,
                            packed_fip,
                            packed_args,
                            refetch,
                            ta_refetch,
                            None,
                            None,
                            leaf_mega,
                            leaf_kget,
                            None,
                        )
                    }
                    None => emit_region_call_ic(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        crate::vm::jit_new_ic as *const () as usize,
                        packed_fip,
                        packed_args,
                        argc,
                        dst,
                        refetch,
                        ta_refetch,
                    ),
                }
                if let Some(done) = lane_done {
                    dynasm!(ops ; =>done);
                }
            }
            // Literal building, as Tier C emits it (`compile_proto_mem`):
            // one helper call each, with the region's refetch after an
            // allocation. A loop that built an array or object literal
            // was declined whole and ran on the interpreter.
            Instr::NewArray {
                dst,
                arg_base,
                argc,
            } if !py => {
                // Fixed-block literal only.  The helper validates that this
                // entire window lies inside vm.regs, collects before copying
                // the rooted Values, allocates, and applies current-realm
                // Array provenance.
                let helper = crate::vm::jit_new_array as *const () as usize;
                let packed =
                    ((proto.reg_count as u64) << 32) | ((arg_base as u64) << 16) | argc as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, tplan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, tplan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::NewObject { dst, hint } if !py => {
                // Allocation is a GC safe point.  The native frame's Values
                // live in vm.regs, and the helper reproduces realm_born before
                // returning the new object's bits.  A defensive decline is
                // still a pure prefix: the unreachable fresh allocation has
                // not escaped and the interpreter may replay NewObject.
                let helper = crate::vm::jit_new_object as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov edx, hint as i32
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                // Heap::alloc can reallocate the version vector.  Functions
                // with property ICs or leaf guards pin r13/r14 and must refresh
                // them before the next emitted op.
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, tplan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, tplan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::NewPlannedObject { dst, plan } if !py => {
                // The helper validates the unified FuncProto id and plan index
                // before its GC/allocation commit point. Packing uses the same
                // immutable-id convention as AppendDataProp.
                let helper = crate::vm::jit_new_planned_object as *const () as usize;
                let packed = ((heap.func_id as u64) << 32) | plan as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, tplan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, tplan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::AppendDataProp { obj, name, val } if !py => {
                // Pack the immutable unified function id with its static
                // name slot. The helper verifies exact Object kind before
                // its barrier and interpreter-equivalent push_data.
                let helper = crate::vm::jit_append_data_prop as *const () as usize;
                let packed_name = ((heap.func_id as u64) << 32) | name as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(obj)]
                    ; mov r8, QWORD packed_name as i64
                    ; mov r9, [rbx + dreg(val)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::FinalizeObject {
                dst,
                plan,
                val_base,
                count,
            } if !py => {
                // One helper call allocates AND fully populates the literal
                // from the staged register block — the values are live window
                // slots, so the helper's pre-allocation safe point sees them
                // as ordinary GC roots. Validation is a pure prefix; the
                // committed object is complete before the helper returns, so
                // no bail can ever observe partial initialization.
                // B182: bake the plan address and the shape fold when the
                // compile can resolve them — the fold over the plan's keys
                // with data bits is exactly what `finalize_shape` memoizes
                // (same fold, same thread-local transition tree), so the two
                // forms are observably identical; the baked helper keeps only
                // the checks a compile cannot freeze (window bounds, GC poll).
                let mut ready_done = None;
                let baked = if super::finalize_baked_enabled() {
                    proto
                        .static_key_plans
                        .get(plan as usize)
                        .filter(|pl| {
                            pl.runtime_valid()
                                && pl.len() == count as usize
                                && !pl.has_element_key()
                                && (count as usize) < crate::heap::PROP_INDEX_THRESHOLD
                        })
                        .map(|pl| {
                            let data = crate::shape::attr_bits(true, true, true, false);
                            let mut shape = crate::shape::EMPTY;
                            for key in pl.keys() {
                                shape = crate::shape::add(shape, key, data);
                            }
                            (pl as *const crate::bytecode::StaticKeyPlan as u64, shape)
                        })
                } else {
                    None
                };
                if let Some((plan_ptr, shape)) = baked {
                    let packed = ((shape as u64) << 32) | ((val_base as u64) << 16) | count as u64;
                    // B257: the thin helper validates only the slots it
                    // reads, so the window-bound the baked helper checks per
                    // call is proved here instead and the 5th (stack)
                    // argument is gone; the values go window -> slab in one
                    // copy. `ZIPP_NO_THIN_ALLOC` keeps the baked form.
                    let thin = crate::heap::thin_alloc_enabled()
                        && (val_base as usize + count as usize) <= proto.reg_count as usize;
                    if thin {
                        ready_done = emit_ready_literal(&mut ops, proto, plan, shape, val_base, count, dst);
                        let helper = crate::vm::jit_finalize_object_thin as *const () as usize;
                        dynasm!(ops
                            ; mov rcx, rdi
                            ; mov rdx, rbx
                            ; mov r8, QWORD plan_ptr as i64
                            ; mov r9, QWORD packed as i64
                            ; mov rax, QWORD helper as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => bail
                            ; mov [rbx + dreg(dst)], rax
                        );
                    } else {
                        let helper = crate::vm::jit_finalize_object_baked as *const () as usize;
                        dynasm!(ops
                            ; mov rcx, rdi
                            ; mov rdx, rbx
                            ; mov r8, QWORD plan_ptr as i64
                            ; mov r9, QWORD packed as i64
                            ; mov DWORD [rsp + 32], proto.reg_count as i32
                            ; mov rax, QWORD helper as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => bail
                            ; mov [rbx + dreg(dst)], rax
                        );
                    }
                } else {
                    let helper = crate::vm::jit_finalize_object as *const () as usize;
                    let packed_plan = ((heap.func_id as u64) << 32) | plan as u64;
                    let packed_window =
                        ((proto.reg_count as u64) << 32) | ((val_base as u64) << 16) | count as u64;
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD packed_plan as i64
                        ; mov r9, QWORD packed_window as i64
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, tplan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, tplan, cache);
                }
                if let Some(done) = ready_done {
                    dynasm!(ops ; =>done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::MakeFunc { dst, .. }
            | Instr::MakeClosure { dst, .. }
            | Instr::MakeArrow { dst, .. }
                if !py =>
            {
                // `jit_region_make_fn` runs the interpreter's code in this
                // frame and returns the callable's bits; a decline precedes
                // every effect and resumes the interpreter at this op.
                let helper = crate::vm::jit_region_make_fn as *const () as usize;
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let window = proto.reg_count.max(1) as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed_fip as i64
                    ; mov r9, QWORD window as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, tplan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, tplan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            op @ (Instr::MakeCell { reg }
            | Instr::MakeCellTdz { reg }
            | Instr::MakeCellFnName { reg }
            | Instr::MarkCellConst { reg })
                if !py =>
            {
                let ready_done = match op {
                    Instr::MakeCell { .. } => emit_ready_make_cell(&mut ops, reg, false),
                    Instr::MakeCellTdz { .. } => emit_ready_make_cell(&mut ops, reg, true),
                    _ => None,
                };
                // The same helper writes the fresh cell into the window.
                let helper = crate::vm::jit_region_make_fn as *const () as usize;
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let window = proto.reg_count.max(1) as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed_fip as i64
                    ; mov r9, QWORD window as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, tplan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, tplan, cache);
                }
                if let Some(done) = ready_done {
                    dynasm!(ops ; => done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::IterToArray { dst, count, .. }
                if !py && count & !0x7FFF == crate::bytecode::ITER_PROBE =>
            {
                // `[a, b] = [b, a]`'s probe: a pure read, no call protocol.
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD crate::vm::jit_iter_probe as *const () as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::IterToArray { dst, src, count } if !py => {
                // A plain Array first: itself, with no call protocol.
                let plain = crate::vm::iter_to_array_plain_helper(count);
                let general = ops.new_dynamic_label();
                let plain_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(src)]
                    ; mov rax, QWORD plain
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => general
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => plain_done
                    ; => general
                );
                // `[a, b] = v`: `jit_iter_to_array_ic`, with the call protocol.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_iter_to_array_ic as *const () as usize,
                    packed_fip,
                    src as u64 | (count as u64) << 16,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
                dynasm!(ops ; => plain_done);
            }
            Instr::ArrayAppend { arr, val, spread: false } if !py => {
                // `[...v, x]`'s `x`: a plain push (`jit_array_append_plain`).
                // The literal's storage grows, so pinned snapshots are
                // re-derived as after a push.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(arr)]          // array bits
                    ; mov r8, [rbx + dreg(val)]           // value bits
                    ; mov rax, QWORD crate::vm::jit_array_append_plain as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ArrayAppend { arr, val, spread } if !py => {
                // `[...v]`: fast plain Array/Array-subclass/Set extend first,
                // falling back to `jit_array_append_ic` with the call protocol.
                let plain_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(arr)]
                    ; mov r8, [rbx + dreg(val)]
                    ; mov rax, QWORD crate::vm::jit_array_append_spread_plain as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; jne => plain_done
                );
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_array_append_ic as *const () as usize,
                    packed_fip,
                    arr as u64 | (val as u64) << 16 | (spread as u64) << 32,
                    0,
                    arr,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
                dynasm!(ops ; => plain_done);
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
            }
            Instr::CallSpread { dst, callee, args } if !py => {
                // `f(...v)`: `jit_call_spread_ic`, with the call protocol.
                let done = (can_cross3_dyn && crate::codegen::spread_dyn_enabled()).then(|| {
                    let stub = *spread_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    let _ = cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    proto_mem::emit_spread_dyn_lane(&mut ops, stub, callee, None, args, dst, bail, |ops| {
                        if let Some((snap, plan, _)) = ta_refetch {
                            emit_cross_refetch_ta(ops, snap, plan, array_epoch_cache);
                        }
                    })
                });
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_call_spread_ic as *const () as usize,
                    packed_fip,
                    callee as u64 | (args as u64) << 16,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
                if let Some(done) = done {
                    dynasm!(ops ; => done);
                }
            }
            Instr::ObjectKeys { dst, obj, callee, this_v }
            | Instr::ObjectValues { dst, obj, callee, this_v }
            | Instr::ObjectEntries { dst, obj, callee, this_v }
                if !py =>
            {
                // `Object.keys(o)` and friends: `jit_obj_enum_ic`, with the
                // call protocol.
                let op: u64 = match proto.code[ip] {
                    Instr::ObjectKeys { .. } => 0,
                    Instr::ObjectValues { .. } => 1,
                    _ => 2,
                };
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_obj_enum_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | (callee as u64) << 16 | (this_v as u64) << 32 | op << 56,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::ForInKeys { dst, obj } | Instr::LenOf { dst, obj } if !py => {
                // A for-in's key snapshot (op 3) and its length (op 4).
                let op: u64 = if matches!(proto.code[ip], Instr::ForInKeys { .. }) {
                    3
                } else {
                    4
                };
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_obj_enum_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | op << 56,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::ObjectSpread { target, src } if !py => {
                // `{ ...src }`: `jit_obj_init_ic` op 0, with the call protocol;
                // the literal's own bits come back into its register.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_obj_init_ic as *const () as usize,
                    packed_fip,
                    target as u64 | (src as u64) << 16,
                    0,
                    target,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::InitDataProp { obj, name, val } if !py => {
                // A literal's named data property (`jit_obj_init_ic` op 1).
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_obj_init_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | (val as u64) << 16 | (name as u64) << 32 | 1u64 << 56,
                    0,
                    obj,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::LoadClassValue { dst, class_id } if !py => {
                // `jit_load_class_value_ic`: the class binding, or its TDZ
                // ReferenceError through the call protocol.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_load_class_value_ic as *const () as usize,
                    packed_fip,
                    class_id as u64,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::ToStr { dst, a } if !py => {
                // `${a}`: `jit_to_str_ic`, with the call protocol.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_to_str_ic as *const () as usize,
                    packed_fip,
                    a as u64,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::InstanceOfDyn { dst, val, ctor } => {
                // `v instanceof c` through `jit_instanceof_ic`, with the call
                // protocol: it can run user code and throw.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let packed_args = ((ctor as u64) << 16) | val as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_instanceof_ic as *const () as usize,
                    packed_fip,
                    packed_args,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::NewRegExp { .. } | Instr::RegExpLitProbe { .. } | Instr::RegExpLitTest { .. }
                if !py =>
            {
                emit_regexp_op(
                    &mut ops,
                    &proto.code[ip],
                    heap.func_id,
                    ip,
                    bail,
                    epilogue,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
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

                if let Some(plan) = scalar_exec.filter(|p| p.call_ip == ip) {
                    debug_assert_eq!(op, R::Exec);
                    debug_assert_eq!(argc, 1);
                    debug_assert_eq!(callee, plan.callee_reg);
                    debug_assert_eq!(this_v, plan.re_reg);
                    debug_assert_eq!(arg_base, plan.input_reg);
                    debug_assert_eq!(dst, plan.call_result_reg);
                    let packed_inputs =
                        ((callee as u64) << 32) | ((this_v as u64) << 16) | arg_base as u64;
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD packed_inputs as i64
                        ; lea r9, [rsp + scalar_exec_scratch_off]
                        ; mov rax, QWORD heap.regexp_scalar_exec as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail                        // pure prefix; replay RegExpMethod
                        ; mov [rbx + dreg(dst)], rax        // TRUE success / NULL miss
                    );
                    // The helper runs the loop safe point and may alter every
                    // heap/pin side vector. Re-derive all snapshots before the
                    // next iteration's direct Array load.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    if let Some((snap, pin_plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, pin_plan, cache);
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                    continue;
                }

                let direct_on = match op {
                    R::Test | R::Exec => crate::vm::regexp_call_direct_enabled(),
                    R::MatchAll | R::Match if argc >= 1 => crate::vm::string_regexp_call_direct_enabled(),
                    R::Replace if argc >= 2 => crate::vm::string_regexp_call_direct_enabled(),
                    _ => false,
                };
                let done = ops.new_dynamic_label();
                if direct_on {
                    let slow = ops.new_dynamic_label();
                    let direct_bail = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(this_v)]
                    );
                    match op {
                        R::Test | R::Exec => {
                            if argc == 0 {
                                dynasm!(ops ; mov r8, QWORD Value::UNDEFINED.bits() as i64);
                            } else {
                                dynasm!(ops ; mov r8, [rbx + dreg(arg_base)]);
                            }
                            dynasm!(ops
                                ; mov r9d, (op == R::Test) as i32
                                ; mov rax, QWORD heap.regexp_call_direct as i64
                            );
                        }
                        R::MatchAll | R::Replace | R::Match => {
                            let op_code = match op {
                                R::Replace => 1,
                                R::Match => 2,
                                _ => 0,
                            };
                            dynasm!(ops
                                ; lea r8, [rbx + dreg(arg_base)]
                                ; mov r9d, op_code
                                ; mov rax, QWORD heap.string_regexp_call_direct as i64
                            );
                        }
                    }
                    dynasm!(ops
                        ; mov r10, [rbx + dreg(callee)]
                        ; mov [rsp + 32], r10               // captured callee (5th arg)
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => slow                        // pure exact-guard miss
                        ; .bytes crate::codegen::CMP_THREW
                        ; je => direct_bail                 // committed throw
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                    }
                    emit_region_bail(&mut ops, ip, direct_bail, epilogue);
                    dynasm!(ops
                        ; jmp => done
                        ; => slow
                    );
                }

                // Direct decline and disabled modes ordinary-call the exact
                // captured pair, never a spelling-based member lookup.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let packed_args =
                    ((this_v as u64) << 32) | ((callee as u64) << 16) | arg_base as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_call_with_this_ic as *const () as usize,
                    packed_fip,
                    packed_args,
                    argc,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
                dynasm!(ops ; => done);
            }
            Instr::CallWithThis {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                ..
            } => {
                // The callee and receiver were captured by the preceding
                // reference evaluation. A method plan may inline its exact
                // target, but guards `callee` in addition to the receiver and
                // member structure. Every miss falls through to the exact
                // CallWithThis helper; it must never re-resolve by name.
                //
                // Split builtin call (`arr.push(x)` / `s.charCodeAt(i)`): the
                // captured-intrinsic lane first — a bits-guarded direct
                // helper call; every miss is a pure prefix of the generic
                // path below.
                let lane_done =
                    captured_builtin_lane(proto, ip, callee, argc, &heap).map(|lane| match lane {
                        CapturedLane::Direct { bits, helper, grows, is_char_code_at } => emit_captured_builtin_lane(
                            &mut ops,
                            callee,
                            this_v,
                            arg_base,
                            dst,
                            bits,
                            helper,
                            is_char_code_at && meter.is_none(),
                            if grows { ta_refetch } else { None },
                        ),
                        CapturedLane::Proved { op } => emit_captured_method_lane(
                            &mut ops,
                            callee,
                            this_v,
                            arg_base,
                            argc,
                            dst,
                            op,
                            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                            &heap,
                        ),
                    });
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let packed_args =
                    ((this_v as u64) << 32) | ((callee as u64) << 16) | arg_base as u64;
                // The emitted cross call of the site's one user callee, with
                // the receiver as `this` (Tier C's twin); not ahead of a
                // method inline, whose fallback is its own helper block.
                // Metered regions keep the helper route.
                // A builtin name can also denote a user method. On an intrinsic miss,
                // try the guarded plan with the original captured callee and receiver.
                let cwt_cross = (blocks.is_none() && !method_plan.contains_key(&ip))
                    .then(|| cross_plan.get(&ip).copied())
                    .flatten()
                    .filter(|site| !site.cross3.is_empty());
                let dyn_cwt = can_cross3_dyn
                    && argc <= 255
                    && lane_done.is_none()
                    && !method_plan.contains_key(&ip);
                let cross_done = ops.new_dynamic_label();
                if let Some(site) = cwt_cross.filter(|s| !dyn_cwt || s.cross3.len() <= 1) {
                    for c3plan in site.cross3.iter() {
                        emit_cross3_call(
                            &mut ops,
                            c3plan,
                            Cross3Callee::Reg(callee),
                            Some(this_v),
                            arg_base,
                            dst,
                            proto.reg_count.max(1),
                            c3_off,
                            &heap,
                            bail,
                            cross_done,
                            refetch_pinned,
                            ta_refetch,
                        );
                    }
                }
                if dyn_cwt {
                    let dyn_lbl =
                        *cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    let dyn_fb = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(callee)]
                        ; mov rdx, [rbx + dreg(this_v)]
                        ; lea r8, [rbx + dreg(arg_base)]
                        ; mov ecx, (0x100 | argc as i32)
                        ; call => dyn_lbl
                        ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((snap, plan, _)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, array_epoch_cache);
                    }
                    dynasm!(ops
                        ; jmp => cross_done
                        ; => dyn_fb
                    );
                }
                // The general route tries the native cross call first only
                // where the site has called a user function (an inlined
                // method or emitted arms planned); `p.then(f)`'s native
                // callee keeps the IC helper, which the cross call would only
                // have declined.
                let general = if method_plan.contains_key(&ip)
                    || cross_plan.get(&ip).is_some_and(|site| !site.cross3.is_empty())
                {
                    crate::vm::jit_call_with_this_cross as *const () as usize
                } else {
                    crate::vm::jit_call_with_this_ic as *const () as usize
                };
                if let Some(mp) = method_plan.get(&ip) {
                    debug_assert_eq!(mp.captured_callee, Some(callee));
                    emit_inline_method_call(
                        &mut ops,
                        ip,
                        epilogue,
                        leaf_flag_off,
                        mp,
                        this_v,
                        arg_base,
                        argc,
                        dst,
                        general,
                        packed_fip,
                        packed_args,
                        refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                        ta_refetch,
                        None,
                    );
                } else {
                    emit_region_call_ic(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        general,
                        packed_fip,
                        packed_args,
                        argc,
                        dst,
                        refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                        ta_refetch,
                    );
                }
                if let Some(done) = lane_done {
                    dynasm!(ops ; => done);
                }
                if cwt_cross.is_some() || dyn_cwt {
                    dynasm!(ops ; => cross_done);
                }
            }
            Instr::StrConcat { dst, a, b } => {
                // `dst = a + b` via the win64 `jit_concat` helper (rope concat or
                // numeric add). Same ABI as the method helpers: vm + two operand
                // bits in, result bits out, deopt sentinel → bail. The helper
                // ALLOCATES (a rope node grows the heap's parallel version
                // array, which may reallocate) — so when the region also has
                // GetProp/SetProp (the r13 users), re-derive r13 after the
                // call. It never runs user code, so the IC table (r14) is safe.
                let done_sc = ops.new_dynamic_label();
                emit_concat_memo_fast(&mut ops, dst, a, b, done_sc);
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]            // a bits
                    ; mov r8, [rbx + dreg(b)]             // b bits
                    ; mov rax, QWORD heap.concat as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)                          // threw (pending_throw set) → unwind, NOT redo
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => done_sc);
            }
            Instr::AddRightPair {
                dst,
                a,
                b,
                c,
                in_place,
            } => {
                // Exact `a + (b + c)` through the shared interpreter helper.
                // Its primitive ASCII arm allocates one flat result; the
                // fallback can run user coercion code while performing the two
                // ordinary Adds.  Consequently every served call gets the full
                // pinned/TA refetch discipline, and a committed throw exits as
                // CALL_THREW (never redo).
                let pair_helper = if in_place {
                    crate::vm::jit_append_right_pair as *const () as usize
                } else {
                    crate::vm::jit_add_right_pair as *const () as usize
                };
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]            // outer left bits
                    ; mov r8, [rbx + dreg(b)]             // inner left bits
                    ; mov r9, [rbx + dreg(c)]             // inner right bits
                );
                if in_place {
                    let site = crate::vm::append_site(heap.func_id, dst, a) as i64;
                    dynasm!(ops
                        ; mov rax, QWORD site
                        ; mov [rsp + 32], rax             // 5th arg: whose buffer
                    );
                }
                dynasm!(ops
                    ; mov rax, QWORD pair_helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // helper never returns redo; defensive
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                          // pending_throw set: unwind
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Pad2Concat { dst, src, zero } => {
                // Tagged-Int/range hits construct the pinned heap Value bits
                // call-free. A miss has performed no observable operation and
                // enters the shared exact helper; only that path needs the full
                // refetch/CALL_THREW protocol. Under ICSTATS route all cases to
                // the helper so its mechanism counters remain exact.
                let slow = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                if !crate::vm::pad2_concat_stats_enabled() {
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(src)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => slow
                        ; mov r10d, eax                    // signed i32 payload, upper bits clear
                    );
                    if zero {
                        // Unsigned `ja` rejects negative payloads as well as >9.
                        dynasm!(ops ; cmp r10d, 9 ; ja => slow);
                    } else {
                        dynasm!(ops
                            ; cmp r10d, 10
                            ; jb => slow
                            ; cmp r10d, 99
                            ; ja => slow
                        );
                    }
                    dynasm!(ops
                        ; add r10d, crate::heap::INTERN_PAD2_START as i32
                        ; mov rax, QWORD HEAP_TAG as i64
                        ; or rax, r10
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                    );
                }
                dynasm!(ops
                    ; => slow
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(src)]          // RHS bits
                    ; mov r8d, zero as i32                // literal prefix selector
                    ; mov rax, QWORD crate::vm::jit_pad2_concat as *const () as usize as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // defensive; helper never redoes
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                          // pending_throw set: unwind
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => done);
            }
            Instr::Pad2Conditional { dst, src } => {
                // The whole conditional maps every tagged Int 0..99 directly
                // to the same-numbered canonical slot. A miss is pristine and
                // calls the exact relational-then-Add helper. ICSTATS routes
                // hits through that helper so its counters remain exact.
                let slow = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                if !crate::vm::pad2_concat_stats_enabled() {
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(src)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => slow
                        ; mov r10d, eax
                        // Unsigned `ja` rejects negative payloads and >99.
                        ; cmp r10d, 99
                        ; ja => slow
                        ; add r10d, crate::heap::INTERN_PAD2_START as i32
                        ; mov rax, QWORD HEAP_TAG as i64
                        ; or rax, r10
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                    );
                }
                dynasm!(ops
                    ; => slow
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(src)]
                    ; mov rax, QWORD crate::vm::jit_pad2_conditional as *const () as usize as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => done);
            }
            Instr::StrConcatChain { dst, a, b } => {
                if crate::codegen::chain_fast_enabled() {
                    // Fused chain link via the single-dispatch fast sibling
                    // `jit_concat_chain_fast` (value-identical to
                    // `Vm::add_values_chain`, the interpreter arm's entry).
                    // r9d carries the first-link capacity hint (0 = none).
                    // The helper CAN allocate and run user code on its
                    // generic tail, but its in-place arms do neither and are
                    // the ONLY arms that return the accumulator's own bits
                    // for a heap accumulator — so `result == old acc bits &&
                    // old acc is heap-tagged` licenses skipping the
                    // r13/r14/TA refetch (dynamic evidence, not a guard
                    // removal). The heap-tag test is load-bearing: a numeric
                    // accumulator can get its own bits back from the generic
                    // tail AFTER user coercion code ran (e.g. int acc + an
                    // object leaf whose valueOf returns 0). A throw comes
                    // back as CALL_THREW (pending_throw set) → bail = UNWIND,
                    // never a redo; SELF_CALL_DEOPT is never returned, the
                    // check is kept for uniformity with the siblings.
                    let hint = chain_capacity_hint(&proto.code, ip, a, e);
                    let next_leaf = if crate::heap::concat_suffix_memo_enabled() {
                        chain_next_leaf(&proto.code, ip, a)
                    } else {
                        None
                    };
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(a)]            // acc bits
                        ; mov r8, [rbx + dreg(b)]             // leaf bits
                        ; mov r9d, hint as i32                // capacity hint
                    );
                    if let Some(next_b) = next_leaf {
                        let helper_ready = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rax, QWORD crate::vm::jit_concat_chain_fast as *const () as usize as i64
                            ; mov r10, [rbx + dreg(next_b)]
                            ; shr r10, 48
                            ; cmp r10d, INT_TAG_HI as i32
                            ; jne => helper_ready
                            ; mov rax, QWORD crate::vm::jit_concat_chain_suffix_fast as *const () as usize as i64
                            ; => helper_ready
                        );
                    } else {
                        dynasm!(ops
                            ; mov rax, QWORD crate::vm::jit_concat_chain_fast as *const () as usize as i64
                        );
                    }
                    dynasm!(ops
                        ; call rax
                        ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)                          // threw (pending_throw set) → unwind, NOT redo
                        ; mov r10, [rbx + dreg(a)]            // pre-call acc bits (dst not yet stored)
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if refetch_pinned || ta_refetch.is_some() {
                        let refetch = ops.new_dynamic_label();
                        let skip = ops.new_dynamic_label();
                        dynasm!(ops
                            ; cmp rax, r10
                            ; jne => refetch
                            ; shr r10, 48
                            ; cmp r10d, TAG_HEAP_HI as i32
                            ; je => skip                      // in-place arm: no alloc, no user code
                            ; => refetch
                        );
                        if refetch_pinned {
                            emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                        }
                        if let Some((snap, plan, cache)) = ta_refetch {
                            emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                        }
                        dynasm!(ops ; => skip);
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    // W11 (B124) fused chain link: `dst = a + b` via the win64
                    // `jit_concat_chain` helper (in-place growth of the chain's
                    // fresh flat-Str accumulator, full pairwise `+` otherwise —
                    // the same `Vm::add_values_chain` the interpreter arm calls).
                    // The helper ALLOCATES and, unlike `jit_concat`'s expected
                    // targets, CAN run user code (an object RHS's ToPrimitive via
                    // the `add_values` fallback) — so refetch r13 AND r14 (and
                    // the TA snapshots) after the call. A throw comes back as
                    // CALL_THREW (pending_throw set) → bail = UNWIND, never a
                    // redo (the user side effects must not run twice); the
                    // helper never returns SELF_CALL_DEOPT, the check is kept
                    // for uniformity with its siblings.
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(a)]            // acc bits
                        ; mov r8, [rbx + dreg(b)]             // leaf bits
                        ; mov rax, QWORD crate::vm::jit_concat_chain as *const () as usize as i64
                        ; call rax
                        ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)                          // threw (pending_throw set) → unwind, NOT redo
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::GlobalFn {
                dst,
                op,
                callee,
                arg_base,
                argc,
            } => {
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_global_fn_ic as *const () as usize,
                    packed_fip,
                    callee as u64
                        | (arg_base as u64) << 16
                        | (argc as u64) << 32
                        | (op as u8 as u64) << 48,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::StaticFn { dst, op, argc, .. }
                if !crate::codegen::static_fn_region_inline(op, argc) =>
            {
                // The general static: `jit_static_fn_ic` reads the
                // instruction from the bytecode.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_static_fn_ic as *const () as usize,
                    packed_fip,
                    0,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::StaticFn {
                dst,
                op,
                callee,
                this_v,
                arg_base,
                argc: _,
            } => {
                // Bounded set (admission gated argc == 1). PromiseResolve
                // ALLOCATES ⇒ the StrConcat discipline: re-derive r13 (and the
                // TA snapshots) after the call; no user code ⇒ r14 safe. The
                // helper first validates the pre-argument callee+receiver
                // snapshots. An identity miss or a heap Promise.resolve argument
                // returns the deopt sentinel; the interpreter re-enters at this
                // op using those already-captured values (it never repeats the
                // property Get or argument side effects).
                use crate::bytecode::StaticFn as S;
                let code: u32 = match op {
                    S::PromiseResolve => 0,
                    S::NumberIsInteger => 1,
                    S::NumberIsNaN => 2,
                    S::NumberIsFinite => 3,
                    S::NumberIsSafeInteger => 4,
                    _ => unreachable!("StaticFn op not admitted by region_can_compile"),
                };
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov edx, code as i32                // op code (helper's own map)
                    ; mov r8, [rbx + dreg(callee)]        // captured callee bits
                    ; mov r9, [rbx + dreg(this_v)]        // captured receiver bits
                    ; mov rax, [rbx + dreg(arg_base)]     // a0 bits (fifth Win64 arg)
                    ; mov [rsp + 32], rax
                    ; mov rax, QWORD heap.static_fn as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // heap arg → interp protocol
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::StrAppendInPlace { dst, a, b } => {
                // In-place `dst = a + b` via `jit_str_append` (mutates a's buffer
                // when uniquely owned — the emitter proved linearity). DEOPTS
                // when the appended value needs real ToPrimitive (user hooks /
                // a Symbol's TypeError): the helper's purity gate runs BEFORE
                // any mutation, so the interpreter re-executes the op cleanly
                // with full semantics. Allocates/grows the heap on the pure
                // path, so (like StrConcat) re-derive r13 when the region
                // reads it.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]            // a (accumulator) bits
                    ; mov r8, [rbx + dreg(b)]             // b (appended) bits
                    ; mov r9, QWORD crate::vm::append_site(heap.func_id, dst, a) as i64
                    ; mov rax, QWORD heap.str_append as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // needs ToPrimitive → interp
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::StrAppendIndex {
                dst, a, obj, key, ..
            } => {
                // The fused ASCII prefix, allocating only at the first append,
                // which starts the buffer. A miss has not mutated the
                // accumulator, so bailing at this ip lets the interpreter
                // execute the exact GetIndex + append fallback once.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]            // accumulator bits
                    ; mov r8, [rbx + dreg(obj)]            // indexed receiver bits
                    ; mov r9, [rbx + dreg(key)]            // key bits
                    ; mov rax, QWORD heap.str_append_index as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // pristine miss
                    ; mov [rbx + dreg(dst)], rax
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::GetIterator { dst, src }
                if !py && !scalar_matchall.is_some_and(|p| p.get_iterator_ip == ip) =>
            {
                // The general protocol: `jit_iter_op_ic` op 0.
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_iter_op_ic as *const () as usize,
                    packed_fip,
                    src as u64,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::IterPrime { dst, iter }
                if !py && !scalar_matchall.is_some_and(|p| p.iter_prime_ip == ip) =>
            {
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_iter_op_ic as *const () as usize,
                    packed_fip,
                    iter as u64 | 1u64 << 56,
                    0,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::IterClose { iter } | Instr::IterCloseQuiet { iter } if !py => {
                let op: u64 = if matches!(proto.code[ip], Instr::IterClose { .. }) { 2 } else { 3 };
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_iter_op_ic as *const () as usize,
                    packed_fip,
                    iter as u64 | op << 56,
                    0,
                    iter,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::IterCloseFinally { iter, kind_reg }
                if !py && !scalar_matchall.is_some_and(|p| p.close_ip == ip) =>
            {
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_iter_op_ic as *const () as usize,
                    packed_fip,
                    iter as u64 | (kind_reg as u64) << 16 | 4u64 << 56,
                    0,
                    iter,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::ArrayCtor { dst, callee, arg_base, argc, is_construct } if !py => {
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let callee = callee.unwrap_or(0xFFFF);
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_array_ctor_ic as *const () as usize,
                    packed_fip,
                    callee as u64 | (arg_base as u64) << 16 | (is_construct as u64) << 32,
                    argc,
                    dst,
                    refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
                    ta_refetch,
                );
            }
            Instr::GetIterator { dst, src } => {
                let Some(_plan) = scalar_matchall.filter(|p| p.get_iterator_ip == ip) else {
                    return None;
                };
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(src)]
                    ; mov rax, QWORD heap.regexp_scalar_get_iterator as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // pure guard miss → original GetIterator
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::IterPrime { dst, iter } => {
                let Some(_plan) = scalar_matchall.filter(|p| p.iter_prime_ip == ip) else {
                    return None;
                };
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(iter)]
                    ; mov rax, QWORD heap.regexp_scalar_iter_prime as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // pure guard miss → original observable Get
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::IterNext {
                value_dst,
                done_dst,
                iter,
                idx,
                next,
            } => {
                if let Some(plan) = scalar_matchall.filter(|p| p.iter_next_ip == ip) {
                    // Three admission-proved register indices plus eight u16
                    // operands in the fourth/fifth Win64 arguments. Reading
                    // the iterator, primed next method, and exact captured
                    // matchAll callee from the frame after the helper's GC safe
                    // point keeps every input traced without another stack slot.
                    let iter_next_callee =
                        ((iter as u64) << 32) | ((next as u64) << 16) | plan.callee_reg as u64;
                    let result_capture_count_sum = ((plan.result_global as u64) << 48)
                        | ((plan.capture as u64) << 32)
                        | ((plan.count_global as u64) << 16)
                        | plan.sum_global as u64;
                    let i_n_lines_re = ((plan.i_global as u64) << 48)
                        | ((plan.n_global as u64) << 32)
                        | ((plan.lines_global as u64) << 16)
                        | plan.re_global as u64;
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD iter_next_callee as i64
                        ; mov r9, QWORD result_capture_count_sum as i64
                        ; mov rax, QWORD i_n_lines_re as i64
                        ; mov [rsp + 32], rax
                        ; mov rax, QWORD heap.regexp_scalar_step as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail                      // no visible step committed
                        // Success returns false. Exhaustion returns true while
                        // retaining the range-only km across the unobservable
                        // outer-loop tail; the region epilogue flushes it.
                        ; mov [rbx + dreg(done_dst)], rax
                    );
                    // The step's safe point and Annex-B string publication can
                    // move every pinned side vector. Exhaustion additionally
                    // materializes the final observable result.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                    }
                    if let Some((snap, pin_plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(&mut ops, snap, pin_plan, cache);
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                    continue;
                }
                // The for-of step via `jit_iter_next`, whatever the iterator
                // (see the helper). The helper writes value/
                // done straight into the frame window (two outputs), so only
                // the status comes back in rax. `idx` (r9) is the dense-Array
                // positional cursor, advanced by the helper's plain-Array walk
                // and untouched on the intrinsic-iterator paths — exactly the
                // interpreter arm's behaviour.
                //
                // A match step ALLOCATES (result array + capture slices), a
                // user `next` runs anything, and the helper runs `maybe_gc`
                // (the loop's safe point), so re-derive the pinned r13/r14 and
                // TypedArray snapshots afterward: the StrConcat discipline.
                let packed = ((iter as u64) << 48)
                    | ((next as u64) << 32)
                    | ((value_dst as u64) << 16)
                    | done_dst as u64;
                // A dense Array's step through its mirror first, with no call
                // (nothing allocates, so nothing pinned moves).
                let step_done = ops.new_dynamic_label();
                let native_step = crate::codegen::iter_mirror_step_enabled();
                if native_step {
                    emit_arr_mirror_iter_step(&mut ops, value_dst, done_dst, iter, idx, step_done);
                }
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, rbx                        // frame register window
                    ; mov r8, QWORD packed as i64         // iter/next/value/done regs
                    ; mov r9d, (idx as u32 | (proto.reg_count.max(1) as u32) << 16) as i32 // cursor reg | window size << 16
                    ; mov rax, QWORD heap.iter_next as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // non-intrinsic → redo in interp
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                          // threw (pending_throw set) → unwind, NOT redo
                );
                if refetch_pinned {
                    emit_refetch_pinned(&mut ops, heap.versions_base, Some(heap.ic_base));
                }
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(&mut ops, snap, plan, cache);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                if native_step {
                    dynasm!(ops ; => step_done);
                }
            }
            Instr::PushFinally {
                target,
                kind_reg,
                val_reg,
            } => {
                // Handler-stack push mirroring the interpreter arm, so the
                // unwind state stays identical whichever engine runs the loop
                // body. Total: no deopt, no alloc, no user code, no refetch.
                let packed = ((target as u64) << 32) | ((kind_reg as u64) << 16) | val_reg as u64;
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, QWORD packed as i64        // target/kind_reg/val_reg
                    ; mov rax, QWORD heap.push_finally as i64
                    ; call rax
                );
            }
            Instr::PopFinally => {
                // The pop half — same contract as PushFinally above.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rax, QWORD heap.pop_finally as i64
                    ; call rax
                );
            }
            Instr::IterCloseFinally { .. } => {
                if !scalar_matchall.is_some_and(|p| p.close_ip == ip) {
                    return None;
                }
                // Handler bodies remain interpreter-owned. No normal native
                // predecessor reaches this label, but fail closed if that CFG
                // invariant ever changes.
                dynasm!(ops
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => epilogue
                );
            }
            Instr::EndFinally { kind_reg, .. }
                if py || !scalar_matchall.is_some_and(|p| p.end_finally_ip == ip) =>
            {
                // A `finally` (a Python `try`/`finally` or `except` clause, a
                // JavaScript `finally`, a for-of's or a destructuring's close
                // handler) completing normally falls through; any abrupt
                // completion leaves the region at the instruction for the
                // interpreter's routing (Tier C's arm, `proto_mem`).
                let helper = crate::vm::jit_end_finally as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(kind_reg)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::EndFinally { .. } => {
                if !scalar_matchall.is_some_and(|p| p.end_finally_ip == ip) {
                    return None;
                }
                dynasm!(ops
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => epilogue
                );
            }
            Instr::Return { .. } | Instr::ReturnUndefined => {
                // Resume interpreting at this ip so the interpreter performs the
                // return (popping frames is its job, not the region's).
                dynasm!(ops
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => epilogue
                );
            }
            // ── Python loops (see `codegen::py`) ── admitted only in a body
            // holding fused Python instructions.
            ref instr if py_op_edges(instr).is_some() => {
                let Some((slow, target)) = py_op_edges(instr) else {
                    return None;
                };
                let slow = region_target(slow, start, end, &in_region, &mut exit_stubs, &mut ops);
                let target =
                    target.map(|t| region_target(t, start, end, &in_region, &mut exit_stubs, &mut ops));
                let labels = PyLabels { slow, target, bail };
                let (vb, icb) = (heap.versions_base, heap.ic_base);
                let mut did_fused_new = false;
                #[cfg(feature = "python")]
                if meter.is_none() && !crate::vm::prof_py::on() {
                    if matches!(instr, Instr::PyMethod { .. }) {
                        if let Some((after, regs)) = py_list_append_plan(proto, ip) {
                            if after <= e && emitted(after) {
                                emit_py_list_append(&mut ops, ip, instr, regs, in_region[after - s]);
                            }
                        }
                    }
                    if matches!(instr, Instr::PyDictLookup { .. } | Instr::PyGetItem { .. }) {
                        if let Some((after, regs, imm)) = py_dict_add_plan(proto, ip) {
                            if after <= e && emitted(after) {
                                emit_py_dict_add(&mut ops, regs, imm, in_region[after - s]);
                            }
                        }
                    }
                    if let Instr::PyNew { dst, entry, this_f, cls, rt, n, .. } = *instr {
                        if n > 0 && ip + 2 <= e && emitted(ip + 1) && emitted(ip + 2) {
                            if let Some(&Instr::PyCall {
                                dst: init_dst,
                                f: call_f,
                                arg_base,
                                argc,
                                ..
                            }) = proto.code.get(ip + 1)
                            {
                                if call_f == this_f && arg_base == dst && argc == n + 1 {
                                    // `jit_py_new_init` sets `init_dst = None` on fused hit, so
                                    // also skip the immediate `init_dst == None` guard when
                                    // `ip + 2..=ip + 4` is `LoadNull; Eq; JumpIfTrue`.
                                    let mut after_ip = ip + 2;
                                    if ip + 4 <= e {
                                        if let (
                                            Some(&Instr::LoadNull { dst: none_r }),
                                            Some(&Instr::Eq { dst: is_none, a, b }),
                                            Some(&Instr::JumpIfTrue { cond, target }),
                                        ) = (
                                            proto.code.get(ip + 2),
                                            proto.code.get(ip + 3),
                                            proto.code.get(ip + 4),
                                        ) {
                                            let t = target as usize;
                                            if cond == is_none
                                                && ((a == init_dst && b == none_r) || (b == init_dst && a == none_r))
                                                && t >= s
                                                && t <= e
                                                && emitted(t)
                                            {
                                                after_ip = t;
                                            }
                                        }
                                    }
                                    let after_init = in_region[after_ip - s];
                                    emit_py_new_init(
                                        &mut ops,
                                        heap.func_id,
                                        ip,
                                        dst,
                                        entry,
                                        this_f,
                                        init_dst,
                                        cls,
                                        rt,
                                        n,
                                        after_init,
                                        &labels,
                                        &mut |ops| {
                                            if refetch_pinned {
                                                emit_refetch_pinned(ops, vb, Some(icb));
                                            }
                                            if let Some((snap, plan, cache)) = ta_refetch {
                                                emit_cross_refetch_ta(ops, snap, plan, cache);
                                            }
                                        },
                                    );
                                    did_fused_new = true;
                                }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "python"))]
                let _ = &mut did_fused_new;
                if !did_fused_new {
                    emit_py_op(&mut ops, heap.func_id, ip, instr, &labels, &mut |ops| {
                        if refetch_pinned {
                            emit_refetch_pinned(ops, vb, Some(icb));
                        }
                        if let Some((snap, plan, cache)) = ta_refetch {
                            emit_cross_refetch_ta(ops, snap, plan, cache);
                        }
                    });
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::LoadBigInt { dst, value } => {
                let value = value.get();
                if let Some(bits) = small_bigint_bits(value) {
                    dynasm!(ops
                        ; mov rax, QWORD bits as i64
                        ; mov [rbx + dreg(dst)], rax
                    );
                } else {
                    let (vb, icb) = (heap.versions_base, heap.ic_base);
                    emit_py_load_bigint(&mut ops, heap.func_id, ip, dst, bail, &mut |ops| {
                        if refetch_pinned {
                            emit_refetch_pinned(ops, vb, Some(icb));
                        }
                        if let Some((snap, plan, cache)) = ta_refetch {
                            emit_cross_refetch_ta(ops, snap, plan, cache);
                        }
                    });
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::NewArray { dst, arg_base, argc } if py => {
                let (vb, icb) = (heap.versions_base, heap.ic_base);
                #[cfg(feature = "python")]
                if meter.is_none()
                    && !crate::vm::prof_py::on()
                    && argc <= 8
                    && ip + 2 <= e
                    && emitted(ip + 1)
                    && emitted(ip + 2)
                {
                    if let Some(&Instr::PySeq {
                        dst: seq_dst,
                        items,
                        rt,
                        tuple,
                        ..
                    }) = proto.code.get(ip + 1)
                    {
                        if items == dst {
                            let after_seq = in_region[ip + 2 - s];
                            emit_py_new_seq(
                                &mut ops,
                                dst,
                                seq_dst,
                                arg_base,
                                argc,
                                rt,
                                tuple,
                                after_seq,
                                &mut |ops| {
                                    if refetch_pinned {
                                        emit_refetch_pinned(ops, vb, Some(icb));
                                    }
                                    if let Some((snap, plan, cache)) = ta_refetch {
                                        emit_cross_refetch_ta(ops, snap, plan, cache);
                                    }
                                },
                            );
                        }
                    }
                }
                emit_py_new_array(&mut ops, proto.reg_count, dst, arg_base, argc, bail, &mut |ops| {
                    if refetch_pinned {
                        emit_refetch_pinned(ops, vb, Some(icb));
                    }
                    if let Some((snap, plan, cache)) = ta_refetch {
                        emit_cross_refetch_ta(ops, snap, plan, cache);
                    }
                });
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ArrayAppend {
                arr,
                val,
                spread: false,
            } if py => {
                emit_py_array_append(&mut ops, arr, val, bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::PushHandler {
                catch_target,
                catch_reg,
            } => {
                // The interpreter arm verbatim, on the region's own frame.
                emit_py_push_handler(&mut ops, catch_target, catch_reg);
            }
            Instr::PopHandler => {
                // `handlers.pop()`, exactly `PopFinally`'s helper.
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.pop_finally as i64
                    ; call rax
                );
            }
            Instr::Throw { .. } => {
                // The interpreter raises.
                dynasm!(ops
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => epilogue
                );
            }
            _ => return None, // region_can_compile already filtered; defensive
        }
    }
    // An extended Python region may end in an op that falls through: its
    // successor is outside the region.
    if py_ext {
        let t = region_target(end + 1, start, end, &in_region, &mut exit_stubs, &mut ops);
        dynasm!(ops ; jmp => t);
    }

    // Hoisted-`.length` deopt landing: resume the loop in the interpreter.
    if hoisted_len.is_some() {
        dynasm!(ops
            ; => entry_len_bail
            ; mov DWORD [rsi], start as i32
            ; jmp => epilogue
        );
    }

    // The looks whose count ran out: leave at the loop's head, or go on.
    for (at, poll, on) in osr_cold {
        dynasm!(ops
            ; => poll
            ; mov rcx, rdi
            ; mov edx, heap.func_id as i32
            ; mov r8d, start as i32
            ; mov r9d, at as i32
            ; mov rax, QWORD crate::vm::jit_osr_poll as *const () as i64
            ; call rax
            ; test eax, eax
            ; jz => on
            ; mov DWORD [rsi], at as i32
            ; jmp => epilogue
        );
    }

    // ── exit stubs ── one per distinct out-of-region jump target: record the
    // resume ip and jump to the shared epilogue.
    for (target, label) in &exit_stubs {
        dynasm!(ops
            ; => *label
            ; mov DWORD [rsi], *target as i32
            ; jmp => epilogue
        );
    }

    // ── epilogue ── every native exit first publishes any pending scalar
    // result. This single closure covers guard deopts, committed throws,
    // eviction exits, out-of-region branches, and the defensive handler stubs.
    dynasm!(ops ; => epilogue);
    if let Some(plan) = scalar_matchall {
        dynasm!(ops
            ; mov rcx, rdi
            ; mov rdx, [rbx + dreg(plan.iter_reg)]
            ; mov r8d, plan.result_global as i32
            ; xor r9d, r9d
            ; mov rax, QWORD heap.regexp_scalar_flush as i64
            ; call rax
        );
    }
    if let Some(plan) = scalar_exec {
        dynasm!(ops
            ; mov rcx, rdi
            ; mov edx, plan.result_global as i32
            ; xor r8d, r8d
            ; mov rax, QWORD heap.regexp_scalar_exec_flush as i64
            ; call rax
        );
    }
    // Restore and return; [rsi] already holds the resume ip.
    dynasm!(ops
        ; add rsp, frame
        ; pop r14
        ; pop r13
        ; pop r12
        ; pop rdi
        ; pop rsi
        ; pop rbx
        ; ret
    );
    let mut shared = proto_mem::StubSource::Slot(shared);
    proto_mem::emit_mem_property_stubs(
        &mut ops, &mut shared, &heap, keyed_get_stub, keyed_set_stub, mega_prop_stubs, mega_set_stubs,
        proto_mem::shared_mem_stubs_enabled(),
    )?;
    if let Some(lbl) = spread_dyn_stub {
        let dyn_target = cross3_dyn_stub.expect("spread_dyn_stub requires cross3_dyn_stub");
        proto_mem::emit_spread_dyn_stub(&mut ops, lbl, dyn_target, false);
    }
    if let Some(lbl) = cross3_dyn_stub {
        proto_mem::emit_mem_cross3_dyn(
            &mut ops, lbl, &mut shared, &heap, proto,
            refetch_pinned.then_some((heap.versions_base, heap.ic_base)),
        )?;
    }
    for cold in deferred_prop_cold {
        emit_region_deferred_prop_cold(&mut ops, cold, &heap, ta_refetch);
    }
    for (jtab, slot_labels) in pending_jtabs {
        dynasm!(ops ; => jtab);
        for tgt in slot_labels {
            let start_off = ops.offset().0;
            dynasm!(ops ; jmp => tgt);
            let used = ops.offset().0 - start_off;
            assert!(used <= 8, "region switch jump-table entry exceeded 8-byte stride ({used})");
            for _ in used..8 {
                dynasm!(ops ; nop);
            }
        }
    }

    // Where each op's code begins (`ZIPP_PERF_MAP=ops`, `ZIPP_PROF_PC_CODE`),
    // as Tier C writes it.
    let op_offsets: Vec<(usize, usize)> = if super::proto_mem::perf_map_ops() {
        (s..=e)
            .filter_map(|ip| ops.labels().resolve_dynamic(in_region[ip - s]).ok().map(|o| (ip, o.0)))
            .collect()
    } else {
        Vec::new()
    };
    deferred_bails.flush(&mut ops);
    let buf = crate::codegen::finalize_code(ops)?;
    let entry_ptr = buf.ptr(dynasmrt::AssemblyOffset(0));
    if !op_offsets.is_empty() {
        super::proto_mem::write_op_offsets(heap.func_id, entry_ptr as u64, &proto.code, &op_offsets);
    }
    Some(JitFn {
        _buf: buf,
        entry: entry_ptr,
        self_binding: None,
        int_tier: false,
        osr_heads: Box::default(),
    })
}

enum RegionDeferredPropCold {
    Get {
        miss_lbl: dynasmrt::DynamicLabel,
        cont: dynasmrt::DynamicLabel,
        bail: dynasmrt::DynamicLabel,
        acc: Option<dynasmrt::DynamicLabel>,
        acc_lane_join: Option<dynasmrt::DynamicLabel>,
        quick_len: bool,
        ql_no_probe: Option<dynasmrt::DynamicLabel>,
        mega_target: Option<dynasmrt::DynamicLabel>,
        dyn_getter: Option<dynasmrt::DynamicLabel>,
        key_id: u32,
        dst: u16,
        obj: u16,
        name: u32,
        ic_site: u32,
        packed: u64,
        packed_fip: u64,
    },
    Set {
        /// The write may cut a pinned array short.
        is_length: bool,
        miss_lbl: dynasmrt::DynamicLabel,
        method_write_cont: dynasmrt::DynamicLabel,
        cont: dynasmrt::DynamicLabel,
        bail: dynasmrt::DynamicLabel,
        acc: Option<dynasmrt::DynamicLabel>,
        acc_lane_join: Option<dynasmrt::DynamicLabel>,
        mega_target: Option<dynasmrt::DynamicLabel>,
        key_id: u32,
        obj: u16,
        val: u16,
        name: u32,
        ic_site: u32,
        packed: u64,
        packed_fip: u64,
    },
}

fn emit_region_deferred_prop_cold(
    ops: &mut crate::codegen::X64Asm,
    cold: RegionDeferredPropCold,
    heap: &HeapHelpers,
    ta_refetch: Option<(usize, &TaPinPlan, Option<i32>)>,
) {
    match cold {
        RegionDeferredPropCold::Get {
            miss_lbl,
            cont,
            bail,
            acc,
            acc_lane_join,
            quick_len,
            ql_no_probe,
            mega_target,
            dyn_getter,
            key_id,
            dst,
            obj,
            name,
            ic_site,
            packed,
            packed_fip,
        } => {
            let via_ic = ops.new_dynamic_label();
            dynasm!(ops ; => miss_lbl);
            if quick_len {
                if let Some(ql) = ql_no_probe {
                    dynasm!(ops ; => ql);
                }
                let ql_miss = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov rax, QWORD heap.quick_len as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => ql_miss
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => cont
                    ; => ql_miss
                    ; mov rax, [rbx + dreg(obj)]
                );
            }
            if let Some(stub) = mega_target {
                dynasm!(ops
                    ; mov rdx, rax
                    ; mov r8d, ic_site as i32
                    ; mov r9, QWORD packed as i64
                    ; mov ecx, key_id as i32
                    ; call => stub
                );
            } else {
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8d, ic_site as i32
                    ; mov r9, QWORD packed as i64
                    ; mov rax, QWORD heap.get_prop_miss as i64
                    ; call rax
                );
            }
            if let Some(dyn_lbl) = dyn_getter {
                let not_class_getter = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov r10, QWORD PROP_CLASS_GETTER as i64
                    ; cmp rax, r10
                    ; jne => not_class_getter
                    ; mov rax, r11
                    ; mov rdx, [rbx + dreg(obj)]
                    ; lea r8, [rbx + dreg(obj)]
                    ; mov ecx, 0x100
                    ; call => dyn_lbl
                    ;; crate::codegen::emit_call_exits(ops, via_ic, bail)
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((snap, plan, cache)) = ta_refetch {
                    emit_cross_refetch_ta(ops, snap, plan, cache);
                }
                dynasm!(ops
                    ; jmp => cont
                    ; => not_class_getter
                );
            } else if mega_target.is_some() {
                dynasm!(ops
                    ; mov r10, QWORD PROP_CLASS_GETTER as i64
                    ; cmp rax, r10
                    ; je => via_ic
                );
            }
            dynasm!(ops
                ; .bytes crate::codegen::CMP_DEOPT
                ; je => bail
                ; mov r10, QWORD PROP_VIA_IC as i64
                ; cmp rax, r10
                ; je => via_ic
                ; mov [rbx + dreg(dst)], rax
                ; jmp => cont
                ; => via_ic
                ; mov rcx, rdi
                ; mov rdx, rbx
                ; mov r8, QWORD packed_fip as i64
                ; mov r9, QWORD (((name as u64) << 32) | obj as u64) as i64
                ; mov rax, QWORD heap.get_prop_slow as i64
                ; call rax
                ;; crate::codegen::emit_call_exits(ops, bail, bail)
                ; mov [rbx + dreg(dst)], rax
            );
            if let Some(acc) = acc {
                let join = ops.new_dynamic_label();
                dynasm!(ops
                    ; jmp => join
                    ; => acc
                    ; mov [rsp + 32], r9
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed_fip as i64
                    ; mov r9, QWORD (((name as u64) << 32) | obj as u64) as i64
                    ; mov rax, QWORD heap.get_prop_acc as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(ops, bail, bail)
                    ; mov [rbx + dreg(dst)], rax
                    ; => join
                );
            }
            if let Some(join) = acc_lane_join {
                dynasm!(ops ; => join);
            }
            emit_refetch_pinned(ops, heap.versions_base, Some(heap.ic_base));
            if let Some((snap, plan, cache)) = ta_refetch {
                emit_cross_refetch_ta(ops, snap, plan, cache);
            }
            dynasm!(ops ; jmp => cont);
        }
        RegionDeferredPropCold::Set {
            is_length,
            miss_lbl,
            method_write_cont,
            cont,
            bail,
            acc,
            acc_lane_join,
            mega_target,
            key_id,
            obj,
            val,
            name,
            ic_site,
            packed,
            packed_fip,
        } => {
            // The miss helper stores a plain array's `length` itself
            // (`truncate_plain_array`): the pins read it again.
            let refetch = ops.new_dynamic_label();
            let written = if is_length && ta_refetch.is_some() { refetch } else { method_write_cont };
            dynasm!(ops ; => miss_lbl);
            if let Some(stub) = mega_target {
                dynasm!(ops
                    ; mov rdx, rax
                    ; mov r8, [rbx + dreg(val)]
                    ; mov r9, QWORD packed as i64
                    ; mov QWORD [rsp + 32], ic_site as i32
                    ; mov ecx, key_id as i32
                    ; call => stub
                );
            } else {
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rax
                    ; mov r8, [rbx + dreg(val)]
                    ; mov r9, QWORD packed as i64
                    ; mov QWORD [rsp + 32], ic_site as i32
                    ; mov rax, QWORD heap.set_prop_miss as i64
                    ; call rax
                );
            }
            dynasm!(ops
                ; .bytes crate::codegen::CMP_DEOPT
                ; je => bail
                ; mov r10, QWORD PROP_VIA_IC as i64
                ; cmp rax, r10
                ; jne => written
                ; mov rcx, rdi
                ; mov rdx, rbx
                ; mov r8, QWORD packed_fip as i64
                ; mov r9, QWORD (((name as u64) << 32) | ((obj as u64) << 16) | val as u64) as i64
                ; mov rax, QWORD heap.set_prop_slow as i64
                ; call rax
                ;; crate::codegen::emit_call_exits(ops, bail, bail)
            );
            if let Some(acc) = acc {
                let join = ops.new_dynamic_label();
                dynasm!(ops
                    ; jmp => join
                    ; => acc
                    ; mov [rsp + 32], r9
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed_fip as i64
                    ; mov r9, QWORD (((name as u64) << 32) | ((obj as u64) << 16) | val as u64) as i64
                    ; mov rax, QWORD heap.set_prop_acc as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(ops, bail, bail)
                    ; => join
                );
            }
            if let Some(join) = acc_lane_join {
                dynasm!(ops ; => join);
            }
            dynasm!(ops ; => refetch);
            emit_refetch_pinned(ops, heap.versions_base, Some(heap.ic_base));
            if let Some((snap, plan, cache)) = ta_refetch {
                emit_cross_refetch_ta(ops, snap, plan, cache);
            }
            dynasm!(ops ; jmp => cont);
        }
    }
}

// ════════════════════════════════════════════════════════════════════════════
// Tier C — whole-FUNCTION memory-path JIT (`compile_proto_mem`)
//
// The whole-function JIT (`compile_proto`, Tier A) admits only int-arithmetic +
// SELF-recursive calls (fib-shaped). The OSR region JIT (Tier B,
// `compile_region_mem`) admits the full call-heavy op set (globals via the r12
// pin, GetIndex, charCodeAt, GENERAL calls via `emit_region_call_ic`) but ONLY
// fires on a canonical while-loop back-edge. Recursive-descent functions
// (`parse`'s tokIs/pFactor/pTerm/pExpr) have no hot LOOP and aren't self-only —
// neither tier reaches them, so they run entirely in the interpreter.
//
// Tier C closes that gap: it LIFTS Tier B's proven op emitters into Tier A's
// WHOLE-FUNCTION structure (a label per ip, a dedicated per-op bail recording
// that ip, a whole-fn prologue/epilogue). Each function is compiled
// independently; mutual recursion "just works" because a general call goes
// `emit_region_call_ic` → `jit_call_ic` → `setup_call` + `run_loop` the callee,
// which re-enters native at ITS own ip==0 gate. No direct Tier-C→Tier-C native
// calls — every cross-function call routes through the depth-capped
// (`JIT_REGION_CALL_MAX`) interpreter helper, so deep/mutual recursion deopts to
// flat interpreter frames (→ catchable RangeError) instead of overflowing the
// native stack.
//
// FRAME / ABI: identical to `compile_region_mem` — the win64 `JitFn` ABI
// (rcx=regs base, rdx=bail_ip out-ptr, r8=vm), a 6-push prologue (rbx/rsi/rdi
// pinned + r12=globals, r13/r14 saved-but-unused in v1), a 40-byte frame (32B
// shadow + 8B 5th-arg slot, 16-aligned), and a SHARED epilogue every Return/bail
// jumps to. This lets the region emitters (`dbinop`/`dcmp`/`region_poly_eq`/
// `emit_region_call_ic`/`emit_region_bail`) be reused VERBATIM. The ONE
// divergence from Tier B: `Return` produces a function RESULT (rax + NO_BAIL),
// not a resume-ip, because Tier C is entered at function entry (try_run_jit at
// ip==0) and its clean return pops the frame — not at a loop back-edge.
//
// v1 OP SET (exactly what the parse quartet needs): LoadInt/LoadBool/Move,
// general LoadGlobal/StoreGlobal[Strict], GetIndex (generic helper), AddInt/Sub,
// int/poly Eq/Ne + Lt/Le/Gt/Ge, Jump/JumpIf*, general Call, one charCodeAt
// CallMethod, Return/ReturnUndefined. Anything else declines (the function stays
// interpreted). Gated behind `ZIPP_FNJIT_MEM` until validated (see `Jit::compile`).

/// Set in `chain_capacity_hint`'s result at a chain's LAST link — the request
/// to hand back whatever the first link's estimate over-reserved. Kept clear
/// of the capacity's value range (a capacity is <= 256) and below bit 31, so
/// `hint as i32` stays positive and r9d zero-extends cleanly.
pub(crate) const CHAIN_HINT_LAST: u32 = 1 << 30;

/// B253: the chain's FINAL link immediately after this one consumes a tagged
/// Int at runtime. The emitter derives this from the exact
/// `StrConcatChain`/`Move` tail and a tag check before calling the helper. This
/// licenses the suffix memo only when its frozen result feeds B212's terminal
/// `string + int` memo; otherwise a shared suffix could turn a later in-place
/// string link into an extra allocation.
/// Return the adjacent next link's leaf register only when it continues the
/// same accumulator and is followed by the lowering's exact trailing Move.
/// Any intervening instruction or later chain link declines the hint; the
/// emitted runtime Int-tag check remains the authoritative type proof.
#[inline]
pub(crate) fn chain_next_leaf(code: &[Instr], ip: usize, acc: u16) -> Option<u16> {
    match (code.get(ip), code.get(ip + 1), code.get(ip + 2)) {
        (
            Some(Instr::StrConcatChain { dst, a, .. }),
            Some(Instr::StrConcatChain {
                dst: next_dst,
                a: next_a,
                b,
            }),
            Some(Instr::Move { src, .. }),
        ) if *dst == acc && *a == acc && *next_dst == acc && *next_a == acc && *src == acc => {
            Some(*b)
        }
        _ => None,
    }
}

#[cfg(test)]
mod concat_suffix_hint_tests {
    use super::*;

    fn link(b: u16) -> Instr {
        Instr::StrConcatChain { dst: 0, a: 0, b }
    }

    #[test]
    fn suffix_hint_requires_the_adjacent_final_chain_link() {
        let exact_tail = [link(1), link(2), Instr::Move { dst: 3, src: 0 }];
        assert_eq!(chain_next_leaf(&exact_tail, 0, 0), Some(2));

        let longer = [link(1), link(2), link(3), Instr::Move { dst: 4, src: 0 }];
        assert_eq!(chain_next_leaf(&longer, 0, 0), None);
        assert_eq!(chain_next_leaf(&longer, 1, 0), Some(3));

        let wrong_move = [link(1), link(2), Instr::Move { dst: 3, src: 9 }];
        assert_eq!(chain_next_leaf(&wrong_move, 0, 0), None);

        let wrong_current_dst = [
            Instr::StrConcatChain { dst: 9, a: 0, b: 1 },
            link(2),
            Instr::Move { dst: 3, src: 0 },
        ];
        assert_eq!(chain_next_leaf(&wrong_current_dst, 0, 0), None);

        let wrong_current_src = [
            Instr::StrConcatChain { dst: 0, a: 9, b: 1 },
            link(2),
            Instr::Move { dst: 3, src: 0 },
        ];
        assert_eq!(chain_next_leaf(&wrong_current_src, 0, 0), None);

        let wrong_next_dst = [
            link(1),
            Instr::StrConcatChain { dst: 9, a: 0, b: 2 },
            Instr::Move { dst: 3, src: 0 },
        ];
        assert_eq!(chain_next_leaf(&wrong_next_dst, 0, 0), None);

        let wrong_next_src = [
            link(1),
            Instr::StrConcatChain { dst: 0, a: 9, b: 2 },
            Instr::Move { dst: 3, src: 0 },
        ];
        assert_eq!(chain_next_leaf(&wrong_next_src, 0, 0), None);
    }
}

/// Byte-capacity hint for `jit_concat_chain_fast` (r9d at each fused link).
/// A chain's statically-recognised FIRST link — the one whose accumulator's
/// nearest preceding writer in the instruction stream is the link-1 `Add` —
/// carries the estimate for the FINISHED chain (12 bytes per link, capped at
/// 256, the small-flat threshold) so the helper pre-sizes the builder once
/// instead of climbing the realloc ladder. The chain's LAST link — the one
/// after which `acc` is `Move`d out rather than concatenated again — carries
/// the SAME estimate plus `CHAIN_HINT_LAST`, which asks the helper to trim
/// the slack once the string is finished. Without the trim the estimate's
/// over-reservation is retained for the whole lifetime of every chain-built
/// string (nothing else ever shrinks a `JsStr`'s buffer): a 26-leaf chain of
/// one-char leaves holds a 256-byte buffer for 25 bytes of content, measured
/// at +194 MB of steady-state RSS over 1.2M retained strings. Every other
/// link carries 0. The forward count ends at the chain's trailing
/// `Move{src: acc}` (the lowering always emits one). Purely advisory in BOTH
/// directions: a misclassified link changes a buffer's capacity, never
/// content — so the linear scans may ignore control flow.
pub(crate) fn chain_capacity_hint(code: &[Instr], ip: usize, acc: u16, end: usize) -> u32 {
    debug_assert!(matches!(code[ip], Instr::StrConcatChain { .. }));
    debug_assert!(ip <= end && end < code.len());
    // Backward: walk to the chain's head (the link-1 `Add` that seeded `acc`),
    // stepping over this chain's own earlier links and counting them. `before
    // == 0` is exactly the old first-link test ("the nearest writer of `acc`
    // is an `Add`"), since a link that accumulates in place writes `acc`.
    let mut head = false;
    let mut before = 0u32;
    for j in (0..ip).rev() {
        match code[j] {
            Instr::Add { dst, .. } if dst == acc => {
                head = true;
                break;
            }
            Instr::StrConcatChain { a, .. } if a == acc => before += 1,
            ref i if crate::codegen::fn_int::writes_reg(i) == Some(acc) => break,
            _ => {}
        }
    }
    if !head {
        return 0;
    }
    // Forward: count this chain's remaining links up to the trailing Move.
    let mut after = 0u32;
    for j in ip + 1..=end.min(code.len() - 1) {
        match code[j] {
            Instr::StrConcatChain { a, .. } if a == acc => after += 1,
            Instr::Move { src, .. } if src == acc => break,
            ref i if crate::codegen::fn_int::writes_reg(i) == Some(acc) => break,
            _ => {}
        }
    }
    // the link-1 Add + this link + the links on either side of it
    let cap = ((before + after + 2) * 12).min(256);
    match (before, after) {
        // First link (a single-link chain included: it pre-sizes exactly as
        // before, and has no slack worth a second buffer move).
        (0, _) => cap,
        // Last link of a chain whose first link pre-sized the builder.
        (_, 0) => CHAIN_HINT_LAST | cap,
        _ => 0,
    }
}

/// How the emitted cross lane binds `this` (see the two guard-prefix fns).
#[derive(Clone, Copy)]
pub(crate) enum Cross3This {
    /// Arrow callee: captured `this` via the heap's this-mirror (indexed by
    /// the CALLEE heap slot, in `r10` at invoke time).
    ArrowMirror,
    /// Strict plain function at a plain `Call` site: canonical undefined.
    Undefined,
    /// Sloppy plain function at a plain `Call` site: the global object's
    /// bits (`SameProtoCross3Plan::sloppy_this`).
    Bits(u64),
    /// Method call: the receiver register's bits (reloaded — no user code has
    /// run since the guards read it).
    Receiver(u16),
}

/// Where an emitted cross call's callee bits come from.
#[derive(Clone, Copy)]
pub(crate) enum Cross3Callee {
    /// The call's callee register (`Call`, `CallWithThis`).
    Reg(u16),
    /// The same rooted register on a Tier O direct-call miss. The caller
    /// already tried D3 and wants the windowed entry on this edge.
    RegAfterD3(u16),
    /// Same root and entry as RegAfterD3. RAX still holds the value just
    /// stored there, with its heap tag and plan.fid proved on every path.
    GuardedRegAfterD3(u16),
    /// The scratch's callee-bits word (`c3 + 48`), where the class-method
    /// lane leaves the method its lookup helper resolved; the invoke stores
    /// the same bits there again.
    Stash,
    /// Like `Stash`, plus a direct entry label immediately after the callee
    /// tag/fid guard for `emit_class_read_guard` hits whose constant closure
    /// already matches `plan.fid` (caller sets `rax`, `[rsp + c3 + 48]`, `r10d`).
    StashWithKnown(dynasmrt::DynamicLabel),
}

/// B189b: the fully-emitted same-proto cross call at a plain `Call` site.
/// Every baked datum (`plan.entry`/`uninit_mask` via `epoch`, the callee by
/// `fid_mirror`, the call environment by the three nonempty bytes,
/// GC/depth/route by their scalars) is revalidated by a cheap guard whose
/// miss falls through to the UNCHANGED helper block emitted right after --
/// a pure prefix. See `emit_cross3_invoke` for the stack-scratch layout and
/// the completion contract.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_cross3_call(
    ops: &mut crate::codegen::X64Asm,
    plan: crate::codegen::SameProtoCross3Plan,
    callee: Cross3Callee,
    // A method call's receiver register (the strict callee's `this`);
    // `None` at a plain `Call`.
    this_reg: Option<u16>,
    arg_base: u16,
    dst: u16,
    caller_regs: u16,
    c3: i32,
    heap: &crate::codegen::HeapHelpers,
    bail: dynasmrt::DynamicLabel,
    cross_done: dynasmrt::DynamicLabel,
    refetch_pinned: bool,
    ta_refetch: Option<(usize, &crate::codegen::TaPinPlan, Option<i32>)>,
) {
    use crate::vm::host_api::{JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET};
    let fb = ops.new_dynamic_label();
    match callee {
        Cross3Callee::GuardedRegAfterD3(_) => {}
        Cross3Callee::Reg(r) | Cross3Callee::RegAfterD3(r) => {
            dynasm!(ops ; mov rax, [rbx + dreg(r)]);
        }
        Cross3Callee::Stash | Cross3Callee::StashWithKnown(_) => {
            dynasm!(ops ; mov rax, [rsp + c3 + 48]);
        }
    }
    // -- callee guard: tag + identity-free fid match; leaves callee idx in
    // r10d and the callee BITS in rax (the invoke stashes them). B195: the
    // fid lives in the hot record — one lea doubles the scale-8 index so
    // [r11 + r10*8 + 4] addresses base + idx*16 + fid. --
    if matches!(callee, Cross3Callee::GuardedRegAfterD3(_)) {
        dynasm!(ops ; mov r10d, eax);
    } else {
        dynasm!(ops
            ; mov r10, rax
            ; shr r10, 48
            ; cmp r10d, TAG_HEAP_HI as i32
            ; jne => fb
            ; mov r10d, eax
            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r11, [r11 + r10 * 8]
            ; cmp DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32], plan.fid as i32
            ; jne => fb
        );
    }
    if let Cross3Callee::StashWithKnown(known_lbl) = callee {
        dynasm!(ops ; => known_lbl);
    }
    // If this is a sloppy method call (`CallWithThis` / `CallMethod` / getter),
    // prove the receiver is a shaped `HeapObj::Object` (`mir.shape != DICT`) so
    // `this` passes verbatim without `ToObject` boxing (uses r11/rcx only,
    // preserving rax = callee bits and r10d = callee heap index).
    if plan.sloppy_obj_this {
        if let Some(r) = this_reg {
            dynasm!(ops
                ; mov r11, [rbx + dreg(r)]
                ; mov rcx, r11
                ; shr rcx, 48
                ; cmp ecx, TAG_HEAP_HI as i32
                ; jne => fb
                ; mov ecx, r11d
                ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                ; lea r11, [r11 + rcx * 8]
                ; cmp DWORD [r11 + rcx * 8], 0
                ; je => fb
            );
        }
    }
    let this_src = if plan.arrow_this {
        Cross3This::ArrowMirror
    } else if let Some(r) = this_reg {
        Cross3This::Receiver(r)
    } else if let Some(bits) = plan.sloppy_this {
        Cross3This::Bits(bits)
    } else {
        Cross3This::Undefined
    };
    emit_cross3_invoke(
        ops,
        Cross3Invoke {
            fid: plan.fid,
            callee_regs: plan.callee_regs,
            argc: plan.argc,
            param_count: plan.param_count,
            mask_gen: plan.mask_gen,
            uninit_mask: plan.uninit_mask,
            this_src,
            arg_base,
            dst,
            caller_regs,
            c3,
            // Only a callee read from a register of the caller's own window
            // (below `caller_regs`, inside the live register prefix the
            // collector scans): the suspended caller keeps that value rooted
            // while the callee runs without an activation naming it. A
            // stashed callee, or one in a scratch window above the caller's,
            // has no such root.
            act_free: plan.act_free && matches!(callee,
                Cross3Callee::Reg(r) | Cross3Callee::RegAfterD3(r)
                | Cross3Callee::GuardedRegAfterD3(r) if r < caller_regs),
            skip_d3: matches!(callee, Cross3Callee::RegAfterD3(_) | Cross3Callee::GuardedRegAfterD3(_)),
            direct_target: None,
            no_globals: false,
        },
        heap,
        bail,
        cross_done,
        fb,
        refetch_pinned,
        ta_refetch,
    );
}

/// B193: the emitted cross call at a `CallMethod` site over ROTATING
/// same-shape receivers (survival's `node.apply(...)`: a fresh receiver per
/// call, one method fid). The method value is loaded natively through the
/// B178 mirrors — `shape_mirror[obj] == baked shape` proves the receiver
/// settled with the baked layout since its last version bump (any bump pins
/// the mirror to DICT until the miss path re-settles it, and an accessor
/// flip or method redefinition bumps), so `vals_ptr_mirror[obj] + slot*8`
/// is the live own DATA slot the plan resolved; the loaded value then takes
/// the same fid guard as a plain callee. Any miss falls through to the
/// unchanged method-IC helper block as a pure prefix.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_cross3_method_call(
    ops: &mut crate::codegen::X64Asm,
    plan: crate::codegen::Cross3MethodPlan,
    obj: u16,
    arg_base: u16,
    dst: u16,
    caller_regs: u16,
    c3: i32,
    heap: &crate::codegen::HeapHelpers,
    bail: dynasmrt::DynamicLabel,
    cross_done: dynasmrt::DynamicLabel,
    refetch_pinned: bool,
    ta_refetch: Option<(usize, &crate::codegen::TaPinPlan, Option<i32>)>,
) {
    use crate::vm::host_api::{JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF};
    let fb = ops.new_dynamic_label();
    dynasm!(ops
        // -- receiver: tag + settled-shape guard (B195 hot record: one lea
        // doubles the scale-8 index; shape @ +0, vals @ +8 on the SAME
        // line, so the method slot load costs no second mirror line) --
        ; mov rax, [rbx + dreg(obj)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => fb
        ; mov r10d, eax
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + r10 * 8]
        ; cmp DWORD [r11 + r10 * 8], plan.shape as i32
        ; jne => fb
        // -- method: live own-slot load via the hot record's vals half --
        ; mov r11, [r11 + r10 * 8 + JIT_HOT_VALS_OFF as i32]
        ; mov rax, [r11 + (plan.slot as i32) * 8]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => fb
        ; mov r10d, eax
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + r10 * 8]
        ; cmp DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32], plan.fid as i32
        ; jne => fb
    );
    let this_src = if plan.arrow_this {
        Cross3This::ArrowMirror
    } else {
        Cross3This::Receiver(obj)
    };
    emit_cross3_invoke(
        ops,
        Cross3Invoke {
            fid: plan.fid,
            callee_regs: plan.callee_regs,
            argc: plan.argc,
            param_count: plan.argc,
            mask_gen: plan.mask_gen,
            uninit_mask: plan.uninit_mask,
            this_src,
            arg_base,
            dst,
            caller_regs,
            c3,
            act_free: false,
            skip_d3: false,
            direct_target: None,
            no_globals: false,
        },
        heap,
        bail,
        cross_done,
        fb,
        refetch_pinned,
        ta_refetch,
    );
}

/// The baked half every cross3 site shares.
pub(crate) struct Cross3Invoke {
    pub fid: u32,
    pub callee_regs: u16,
    pub argc: u16,
    pub param_count: u16,
    pub uninit_mask: [u64; 2],
    pub mask_gen: u32,
    pub this_src: Cross3This,
    pub arg_base: u16,
    pub dst: u16,
    pub caller_regs: u16,
    pub c3: i32,
    /// The inline entry leaves the caller's activation installed (no install,
    /// no root-stack duplicate): the callee never reads it and its value is
    /// rooted by the caller's window. See `SameProtoCross3Plan::act_free`.
    pub act_free: bool,
    /// Skip the optional D3 probe on a direct-call miss, as the dynamic stub does.
    pub skip_d3: bool,
    /// When `Some(label)`, call `label` directly via PC-relative `call rel32`
    /// (self-recursive Tier-C call) instead of loading through `cross_table`.
    pub direct_target: Option<dynasmrt::DynamicLabel>,
    /// True when `direct_target`'s body touches no globals (skips route-epoch check).
    pub no_globals: bool,
}

/// Direct PC-relative self-recursive Tier-C cross3 call: guards `callee` is a
/// heap object whose `hot_mirror.fid == func_id` and invokes `self_entry_lbl`
/// directly via `call rel32` without `cross_table`, `mask_gen`, or `cross3_dyn_stub`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_cross3_self_call(
    ops: &mut crate::codegen::X64Asm,
    func_id: u32,
    self_entry_lbl: dynasmrt::DynamicLabel,
    callee: u16,
    arg_base: u16,
    argc: u16,
    dst: u16,
    caller_regs: u16,
    uninit_mask: u64,
    arrow_this: bool,
    act_free: bool,
    no_globals: bool,
    c3: i32,
    heap: &crate::codegen::HeapHelpers,
    bail: dynasmrt::DynamicLabel,
    cross_done: dynasmrt::DynamicLabel,
    refetch_pinned: bool,
) {
    use crate::vm::host_api::{JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET};
    let fb = ops.new_dynamic_label();
    dynasm!(ops
        ; mov rax, [rbx + dreg(callee)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => fb
        ; mov r10d, eax
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + r10 * 8]
        ; cmp DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32], func_id as i32
        ; jne => fb
    );
    let this_src = if arrow_this {
        Cross3This::ArrowMirror
    } else {
        Cross3This::Undefined
    };
    emit_cross3_invoke(
        ops,
        Cross3Invoke {
            fid: func_id,
            callee_regs: caller_regs,
            argc,
            param_count: argc,
            mask_gen: 0,
            uninit_mask: [uninit_mask, 0],
            this_src,
            arg_base,
            dst,
            caller_regs,
            c3,
            act_free: act_free && callee < caller_regs,
            skip_d3: false,
            direct_target: Some(self_entry_lbl),
            no_globals,
        },
        heap,
        bail,
        cross_done,
        fb,
        refetch_pinned,
        None,
    );
}

/// The shared cross3 INVOKE tail. ENTRY CONTRACT: the callee's heap index is
/// in `r10d` and its Value bits in `rax`; the caller's guard prefix has
/// already proven the fid. The 64-byte stack scratch at `c3` holds: prior
/// activation (24B) @ +0, window base|flags @ +24, result @ +32, bail slot
/// @ +40, callee bits @ +48, and either the checked native entry (incumbent)
/// or B244's region-lifetime dense-Array snapshot epoch @ +56.
///
/// The B243 fast path opens/closes an already-initialised window and installs
/// the callee activation inline. It falls back before mutation when the window
/// is not contiguous, reaches new high-water ground, or the root stack is full.
/// The old
/// `jit_cross3_enter`/`jit_cross3_unroot`/`jit_window_close` helpers remain the
/// exact kill-switch and fallback path. On a mid-body bail, `cross3_finish`
/// COMPLETES the call (B184: effects have happened; interpreter resume over
/// the same window, never a replay); `CALL_THREW` unwinds via the region bail
/// label exactly like the helper route.
#[allow(clippy::too_many_arguments)]
fn emit_cross3_invoke(
    ops: &mut crate::codegen::X64Asm,
    iv: Cross3Invoke,
    heap: &crate::codegen::HeapHelpers,
    bail: dynasmrt::DynamicLabel,
    cross_done: dynasmrt::DynamicLabel,
    fb: dynasmrt::DynamicLabel,
    refetch_pinned: bool,
    ta_refetch: Option<(usize, &crate::codegen::TaPinPlan, Option<i32>)>,
) {
    use crate::vm::host_api::{
        JIT_ACTIVATION_OFFSET, JIT_CALL_DEPTH_OFFSET, JIT_CROSS_TABLE_RAW_OFFSET,
        JIT_GLOBAL_ROUTE_EPOCH_OFFSET, JIT_REGS_HW_OFFSET, JIT_REGS_LEN_OFFSET,
        JIT_REGS_PTR_OFFSET, JIT_ROOT_DEPTH_OFFSET, JIT_ROOT_SLOTS_OFFSET, JIT_SLOW_FLAGS_OFFSET,
        JIT_THIS_MIRROR_RAW_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET,
    };
    let inline_regs = crate::codegen::cross3_inline_enabled();
    let fill_counter = inline_regs
        .then(|| crate::vm::crossstats::stats_enabled())
        .filter(|enabled| *enabled)
        .map(|_| crate::vm::crossstats::fill_fast_counter_addr());
    let root_counter = inline_regs
        .then(|| crate::vm::activationrootstats::stats_enabled())
        .filter(|enabled| *enabled)
        .map(|_| crate::vm::activationrootstats::nested_counter_addr());
    let array_epoch_cache =
        ta_refetch.and_then(|(_, plan, _)| cross_array_epoch_cache_off(iv.c3, plan));
    let noroot = ops.new_dynamic_label();
    let inline_noroot = ops.new_dynamic_label();
    let inline_entered = ops.new_dynamic_label();
    let slow = ops.new_dynamic_label();
    // New high-water ground: the inline entry opens the window through
    // `jit_cross3_enter` (out of line, below) instead of leaving the lane.
    // The lane's own fallback used to be the only way to grow the register
    // file, and a call site's helper grows it, so its next call ran inline;
    // a getter's fallback (a framed getter call) never did, and its lane
    // missed on every read. `ZIPP_NO_CROSS3_GROW=1` leaves the lane again.
    let grow = (inline_regs && crate::codegen::cross3_grow_enabled()).then(|| ops.new_dynamic_label());
    let entered = ops.new_dynamic_label();
    let entered_fast = ops.new_dynamic_label();
    let hw_miss = grow.unwrap_or(fb);
    let skip_act_inline = iv.act_free && inline_regs;
    let act = JIT_ACTIVATION_OFFSET as i32;
    let depth = JIT_CALL_DEPTH_OFFSET as i32;
    let c3 = iv.c3;
    let d3_ret_done = ops.new_dynamic_label();
    dynasm!(ops
        // Stash the callee bits (the finish helper needs them; r10/rax die at
        // the enter call). Combine all five rare slow-path flag bytes into a
        // single branch before mutating any state.
        ; mov [rsp + c3 + 48], rax
        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
        ; jnz => fb
        ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
        ; jae => fb
    );
    if crate::codegen::opt::opt_d3_enabled()
        && !iv.skip_d3
        && iv.direct_target.is_none()
        && iv.argc <= 3
        && !matches!(iv.this_src, Cross3This::ArrowMirror)
    {
        use crate::vm::host_api::{
            JIT_D3_LAST_DEOPT_TAINTED_OFFSET, JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET,
            JIT_D3_TAIL_BUDGET_OFFSET, JIT_D3_TAINTED_OFFSET,
        };
        let d3_skip = ops.new_dynamic_label();
        let d3_missed = ops.new_dynamic_label();
        let d3_no_taint = ops.new_dynamic_label();
        // Fast D3 probe BEFORE loading `cross_table[fid]` or opening a windowed
        // register frame. Preserves `r10d` (and `[rsp + c3 + 48]`) across both
        // `d3_skip` and `d3_missed`.
        dynasm!(ops
            ; cmp DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32], iv.fid as i32
            ; jbe => d3_skip
            ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
            ; mov r11, [r11 + (iv.fid as i32) * 8]
            ; test r11, r11
            ; jz => d3_skip
            ; cmp BYTE [rdi + crate::vm::host_api::JIT_D3_TAINTED_ANY_OFFSET as i32], 0
            ; je BYTE > d3_reg_untainted
            ; mov ecx, r10d
            ; and ecx, 255
            ; cmp DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rcx * 4], r10d
            ; je => d3_skip
            ; d3_reg_untainted:
            ; and r11, -2
            ; mov ecx, r10d
        );
        match iv.this_src {
            Cross3This::Receiver(obj_reg) => {
                dynasm!(ops ; mov rdx, [rbx + dreg(obj_reg)]);
            }
            Cross3This::Undefined | Cross3This::Bits(_) => {
                dynasm!(ops ; mov rdx, QWORD Value::UNDEFINED.bits() as i64);
            }
            Cross3This::ArrowMirror => unreachable!(),
        }
        if iv.argc >= 1 {
            dynasm!(ops ; mov r8, [rbx + dreg(iv.arg_base)]);
        } else {
            dynasm!(ops ; mov r8, QWORD Value::UNDEFINED.bits() as i64);
        }
        if iv.argc >= 2 {
            dynasm!(ops ; mov r9, [rbx + dreg(iv.arg_base + 1)]);
        } else {
            dynasm!(ops ; mov r9, QWORD Value::UNDEFINED.bits() as i64);
        }
        if iv.argc >= 3 {
            dynasm!(ops ; mov r10, [rbx + dreg(iv.arg_base + 2)]);
        } else {
            dynasm!(ops ; mov r10, QWORD Value::UNDEFINED.bits() as i64);
        }
        dynasm!(ops
            ; mov WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], crate::vm::host_api::D3_TAIL_HOPS as i16
            ; call r11
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => d3_missed
            ; mov [rbx + dreg(iv.dst)], rax
            ; jmp => d3_ret_done
            ; => d3_missed
            ; mov rax, [rsp + c3 + 48]
            ; mov r10d, eax
            ; cmp BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
            ; je => d3_no_taint
            ; mov ecx, r10d
            ; and ecx, 255
            ; mov DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rcx * 4], r10d
            ; mov BYTE [rdi + crate::vm::host_api::JIT_D3_TAINTED_ANY_OFFSET as i32], 1
            ; => d3_no_taint
            ; => d3_skip
        );
    }
    if iv.direct_target.is_some() {
        if !iv.no_globals {
            dynasm!(ops
                ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], 0
                ; jne => fb
            );
        }
    } else {
        dynasm!(ops
            // B199: the live entry table replaces the baked-entry/global-epoch
            // pair — a null entry routes to the helper (and RESUMES if a
            // same-mask recompile re-sets it); the mask generation proves the
            // baked zeroing mask still matches the live callee.
            ; mov r11, [rdi + JIT_CROSS_TABLE_RAW_OFFSET as i32]
            ; lea rcx, [r11 + (iv.fid as i32) * 32]
            ; mov r11, [rcx]
            ; test r11, r11
            ; jz => fb
        );
        if array_epoch_cache.is_none() {
            dynasm!(ops
                // The incumbent B243 spelling keeps the checked entry in the
                // scratch tail. B244 uses that word for its epoch cache instead.
                ; mov [rsp + iv.c3 + 56], r11
            );
        } else if inline_regs {
            dynasm!(ops
                // On the inline_regs lane `+32` (the helper-path result spill) is
                // unused, so cache the verified entry pointer there instead of
                // reloading `[JIT_CROSS_TABLE_RAW_OFFSET] + fid*32` before `call`.
                ; mov [rsp + iv.c3 + 32], r11
            );
        }
        let route_ok = ops.new_dynamic_label();
        dynasm!(ops
            ; cmp DWORD [rcx + 8], iv.mask_gen as i32
            ; jne => fb
            ; mov r11d, DWORD [rcx + 12]
            ; test r11d, crate::codegen::CROSS_DYN_NO_GLOBALS as i32
            ; jnz => route_ok
            ; test r11d, crate::codegen::CROSS_DYN_EPOCH_OK as i32
            ; jz => fb
            ; shr r11d, crate::codegen::CROSS_DYN_ROUTE_SHIFT as i8
            ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], r11d
            ; jne => fb
            ; => route_ok
        );
    }
    if !skip_act_inline {
        dynasm!(ops
            // Save the prior activation (three qwords). The inline and helper
            // entry paths share the same restore record.
            ; mov r11, [rdi + act]
            ; mov [rsp + c3], r11
            ; mov r11, [rdi + act + 8]
            ; mov [rsp + c3 + 8], r11
            ; mov r11, [rdi + act + 16]
            ; mov [rsp + c3 + 16], r11
        );
    }
    if inline_regs {
        let regs_ptr = JIT_REGS_PTR_OFFSET as i32;
        let regs_len = JIT_REGS_LEN_OFFSET as i32;
        dynasm!(ops
            // Prove the caller occupies the top of the live register prefix. Nothing has
            // been mutated yet, so every decline can replay through `fb`.
            ; mov r11, [rdi + regs_ptr]
            ; mov r8, [rdi + regs_len]
            ; lea rdx, [r11 + r8 * 8]
            ; lea rcx, [rbx + dreg(iv.caller_regs)]
            ; cmp rdx, rcx
            ; jne => fb
            // Inline only the steady-state set_len arm. New high-water ground
            // retains the helper's full resize/zero-fill implementation.
            ; add r8, iv.callee_regs as i32
            ; cmp r8, [rdi + JIT_REGS_HW_OFFSET as i32]
            ; ja => hw_miss
            ; mov r9, rdx
        );
        if iv.act_free {
            // The callee never reads the activation (`activation_free`), so
            // the caller's stays installed: no save, no install, no restore,
            // and no root-stack duplicate of a frame-free prior. The `grow`
            // cold stub saves/installs/sets bit 0 so exit restores it there.
            dynasm!(ops
                ; mov [rsp + c3 + 24], rdx
                ; mov [rdi + regs_len], r8
            );
        } else {
        dynasm!(ops
            // A frame-free prior needs a visible duplicate while the callee
            // runs. High-water and root capacity are checked before mutation.
            // The flag joins the base in the register, so the word is ONE
            // 8-byte store: a byte `or` into the stored word made every later
            // 8-byte load of it a failed store-forward (most of a recursive
            // call's cycles).
            ; cmp WORD [rdi + act], 0x0101
            ; jne => inline_noroot
            ; cmp DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32],
                crate::vm::native_call_cap() as i32 - 2
            ; jae => fb
            ; or rdx, 2
            ; => inline_noroot
            ; mov [rsp + c3 + 24], rdx
            // Expose the already-initialised window.
            ; mov [rdi + regs_len], r8
            ; test dl, 2
            ; jz => inline_entered
            // slots[depth] = [closure, callee] (word 1 of prior, 8 bytes/slot).
            ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
            ; mov r11, [rsp + c3 + 8]
            ; mov [rdi + rax * 8 + JIT_ROOT_SLOTS_OFFSET as i32], r11
            ; inc DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        );
        if let Some(addr) = root_counter {
            dynasm!(ops
                ; mov rax, QWORD addr as i64
                ; lock inc QWORD [rax]
            );
        }
        dynasm!(ops
            ; => inline_entered
            // active=1, frame_free=1; [closure=r10d, callee=r10d]; then the
            // live closure's fixed upvalue-list base from its dense mirror.
            ; mov QWORD [rdi + act], 0x0101
            ; mov r11d, r10d
            ; mov rax, r11
            ; shl rax, 32
            ; or r11, rax
            ; mov [rdi + act + 8], r11
            ; mov r11, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
            ; mov r11, [r11 + r10 * 8]
            ; mov [rdi + act + 16], r11
        );
        }
        if let Some(addr) = fill_counter {
            dynasm!(ops
                ; mov rax, QWORD addr as i64
                ; lock inc QWORD [rax]
            );
        }
        dynasm!(ops
            // Inline path: `r9` holds the aligned window base, `r10d` still
            // holds callee idx, and bit 0 (fresh-zeroed) is known to be 0.
            ; xor eax, eax
            ; jmp => entered_fast
        );
    } else {
        dynasm!(ops
            // Pre-B243 helper entry: window open plus root-stack-aware
            // activation install. Kept byte-for-byte as the kill switch.
            ; mov rcx, rdi
            ; lea rdx, [rbx + dreg(iv.caller_regs)]
            ; mov r8d, iv.callee_regs as i32
            ; mov r9d, r10d
            ; mov rax, QWORD heap.cross3_enter as i64
            ; call rax
            ; test rax, rax
            ; jz => fb
            ; mov [rsp + c3 + 24], rax
        );
    }
    dynasm!(ops
        ; => entered
        // Re-derive the callee idx and window base after helper/grow entry.
        // Bit 0 of `rax` carries the fresh-zeroed flag into `entered_fast`.
        ; mov r10d, DWORD [rsp + c3 + 48]
        ; mov rax, [rsp + c3 + 24]
        ; mov r9, rax
        ; and r9, -4
        ; => entered_fast
    );
    match iv.this_src {
        Cross3This::ArrowMirror => {
            dynasm!(ops
                ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                ; mov r11, [r11 + r10 * 8]
                ; mov [r9], r11
            );
        }
        Cross3This::Undefined => {
            dynasm!(ops
                ; mov r11, QWORD Value::UNDEFINED.bits() as i64
                ; mov [r9], r11
            );
        }
        Cross3This::Bits(bits) => {
            dynasm!(ops
                ; mov r11, QWORD bits as i64
                ; mov [r9], r11
            );
        }
        Cross3This::Receiver(obj) => {
            // No user code has run since the guards read the receiver reg.
            dynasm!(ops
                ; mov r11, [rbx + dreg(obj)]
                ; mov [r9], r11
            );
        }
    }
    let copy_n = iv.argc.min(iv.param_count);
    for i in 0..copy_n as i32 {
        dynasm!(ops
            ; mov r11, [rbx + dreg(iv.arg_base) + i * 8]
            ; mov [r9 + (1 + i) * 8], r11
        );
    }
    {
        // Registers [0 ..= copy_n] were just written; missing formal params
        // `(copy_n .. param_count)` MUST be filled with `undefined` (since
        // `cross_uninit_mask` assumes all formals are supplied), plus the
        // remaining may-read-before-write set (up to 128 regs, baked;
        // `mask_gen` guards staleness). Skip completely when no slots need
        // zeroing.
        let arg_mask = if copy_n + 1 >= 64 {
            u64::MAX
        } else {
            (1u64 << (copy_n + 1)) - 1
        };
        let mut missing_params_mask = 0u64;
        for p in copy_n..iv.param_count {
            if 1 + p < 64 {
                missing_params_mask |= 1u64 << (1 + p);
            }
        }
        let mask0 = (iv.uninit_mask[0] & !arg_mask) | missing_params_mask;
        let mask1 = iv.uninit_mask[1];
        if mask0 != 0 || mask1 != 0 {
            let zeroed = ops.new_dynamic_label();
            dynasm!(ops
                ; test al, 1
                ; jnz => zeroed
                ; mov r11, QWORD Value::UNDEFINED.bits() as i64
            );
            for (word_idx, mut m) in [mask0, mask1].into_iter().enumerate() {
                let base_reg = (word_idx as i32) * 64;
                while m != 0 {
                    let r = base_reg + m.trailing_zeros() as i32;
                    m &= m - 1;
                    dynasm!(ops ; mov [r9 + r * 8], r11);
                }
            }
            dynasm!(ops ; => zeroed);
        }
    }
    dynasm!(ops
        // -- depth++, direct native call --
        ; inc DWORD [rdi + depth]
        ; mov DWORD [rsp + c3 + 40], crate::codegen::NO_BAIL as i32
        ; mov rcx, r9
        ; lea rdx, [rsp + c3 + 40]
        ; mov r8, rdi
    );
    if let Some(target_lbl) = iv.direct_target {
        dynasm!(ops
            ; call => target_lbl
        );
    } else {
        if array_epoch_cache.is_some() {
            if inline_regs {
                dynasm!(ops
                    ; mov rax, [rsp + iv.c3 + 32]
                );
            } else {
                dynasm!(ops
                    // The VM is single-mutator and no routing mutation occurs between
                    // the entry/mask guard above and this reload. The optional legacy
                    // enter helper changes only window/activation state. Re-reading the
                    // live table frees the scratch tail for B244's epoch cache.
                    ; mov rax, [rdi + JIT_CROSS_TABLE_RAW_OFFSET as i32]
                    ; mov rax, [rax + (iv.fid as i32) * 32]
                );
            }
        } else {
            dynasm!(ops
                ; mov rax, [rsp + iv.c3 + 56]
            );
        }
        dynasm!(ops
            ;; crate::codegen::mark_body(ops)
            ; call rax
        );
    }
    dynasm!(ops
        // Single 8-byte load of base|flags (avoids narrow-load store-forward
        // stalls and the second reload of `[rsp + c3 + 24]`). `rax` stays live
        // across the inline clean return path without spilling to stack.
        ; mov rdx, [rsp + c3 + 24]
        ; mov r10d, [rsp + c3 + 40]
        ; cmp r10d, crate::codegen::NO_BAIL as i32
        ; jne => slow
    );
    if skip_act_inline {
        // Inline `act_free` never modified `act` and left bits 0..=1 clear;
        // only the rare `grow` stub sets bit 0 (and possibly bit 1).
        dynasm!(ops
            ; test dl, 3
            ; jz => noroot
        );
    }
    dynasm!(ops
        // -- restore the caller activation inline; pop the root-stack
        // duplicate when enter reported one --
        ; mov r11, [rsp + c3]
        ; mov [rdi + act], r11
        ; mov r11, [rsp + c3 + 8]
        ; mov [rdi + act + 8], r11
        ; mov r11, [rsp + c3 + 16]
        ; mov [rdi + act + 16], r11
        ; test dl, 2
        ; jz => noroot
    );
    if inline_regs {
        dynasm!(ops
            ; dec DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        );
    } else {
        dynasm!(ops
            ; mov [rsp + c3 + 32], rax
            ; mov rcx, rdi
            ; mov rax, QWORD heap.cross3_unroot as i64
            ; call rax
            ; mov rax, [rsp + c3 + 32]
            ; mov rdx, [rsp + c3 + 24]
        );
    }
    dynasm!(ops
        ; => noroot
        // -- clean native return --
        ; dec DWORD [rdi + depth]
    );
    if inline_regs {
        let regs_len = JIT_REGS_LEN_OFFSET as i32;
        dynasm!(ops
            // Logical truncate: the entry (inline or grow) advanced `regs_len`
            // by exactly `iv.callee_regs`, and a clean return leaves nested
            // windows balanced, so subtracting `callee_regs` restores `regs_len`
            // without reloading `regs_ptr`.
            ; sub QWORD [rdi + regs_len], iv.callee_regs as i32
            ; mov [rbx + dreg(iv.dst)], rax
        );
    } else {
        dynasm!(ops
            ; and rdx, -4
            ; mov [rsp + c3 + 32], rax
            ; mov rcx, rdi
            ; mov rax, QWORD heap.window_close as i64
            ; call rax
            ; mov rax, [rsp + c3 + 32]
            ; mov [rbx + dreg(iv.dst)], rax
        );
    }
    dynasm!(ops ; => d3_ret_done);
    if refetch_pinned {
        emit_refetch_pinned(ops, heap.versions_base, Some(heap.ic_base));
    }
    if let Some((snap, plan_ta, _)) = ta_refetch {
        emit_cross_refetch_ta(ops, snap, plan_ta, array_epoch_cache);
    }
    let slow_act_done = ops.new_dynamic_label();
    dynasm!(ops
        ; jmp => cross_done
        // -- mid-body bail: read live callee (may differ after a self-tail
        // call), restore caller activation, then complete via cross3_finish --
        ; => slow
    );
    if skip_act_inline {
        dynasm!(ops
            ; test dl, 3
            ; jz => slow_act_done
        );
    }
    dynasm!(ops
        ; mov eax, DWORD [rdi + act + 12]
        ; mov r11, QWORD (0x7FFDu64 << 48) as i64
        ; or rax, r11
        ; mov [rsp + c3 + 48], rax
        ; mov r11, [rsp + c3]
        ; mov [rdi + act], r11
        ; mov r11, [rsp + c3 + 8]
        ; mov [rdi + act + 8], r11
        ; mov r11, [rsp + c3 + 16]
        ; mov [rdi + act + 16], r11
        ; test dl, 2
        ; jz => slow_act_done
    );
    if inline_regs {
        dynasm!(ops
            ; dec DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        );
    } else {
        dynasm!(ops
            ; mov rcx, rdi
            ; mov rax, QWORD heap.cross3_unroot as i64
            ; call rax
            ; mov r10d, [rsp + c3 + 40]
        );
    }
    dynasm!(ops
        ; => slow_act_done
        ; mov rcx, rdi
        ; mov rdx, [rsp + c3 + 24]
        ; and rdx, -4
        ; mov r8, r10
        ; shl r8, 32
        ; mov r11, QWORD (((iv.argc as u64) << 24) | iv.fid as u64) as i64
        ; or r8, r11
        ; mov r9, [rsp + c3 + 48]
        ; lea r11, [rbx + dreg(iv.arg_base)]
        ; mov [rsp + 32], r11
        ; mov rax, QWORD heap.cross3_finish as i64
        ; call rax
        ; .bytes crate::codegen::CMP_THREW
        ; je => bail
        ; mov [rbx + dreg(iv.dst)], rax
    );
    if refetch_pinned {
        emit_refetch_pinned(ops, heap.versions_base, Some(heap.ic_base));
    }
    if let Some((snap, plan_ta, _)) = ta_refetch {
        emit_cross_refetch_ta(ops, snap, plan_ta, array_epoch_cache);
    }
    dynasm!(ops ; jmp => cross_done);
    if let Some(grow) = grow {
        // The window opened as the helper-entry lane opens it (r10d is still
        // the callee idx; nothing has been mutated yet). Its result word has
        // the inline entry's encoding, so the inline exit above closes it:
        // the length restored from the base, and a root-stack duplicate the
        // helper pushed popped by the same depth word.
        dynasm!(ops ; => grow);
        if skip_act_inline {
            dynasm!(ops
                ; mov r11, [rdi + act]
                ; mov [rsp + c3], r11
                ; mov r11, [rdi + act + 8]
                ; mov [rsp + c3 + 8], r11
                ; mov r11, [rdi + act + 16]
                ; mov [rsp + c3 + 16], r11
            );
        }
        dynasm!(ops
            ; mov rcx, rdi
            ; lea rdx, [rbx + dreg(iv.caller_regs)]
            ; mov r8d, iv.callee_regs as i32
            ; mov r9d, r10d
            ; mov rax, QWORD heap.cross3_enter as i64
            ; call rax
            ; test rax, rax
            ; jz => fb
            ; mov [rsp + c3 + 24], rax
            ; jmp => entered
        );
    }
    dynasm!(ops ; => fb);
}
