// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

/// Same-binary escape hatch for the guarded pure cyclic field-read reducer.
/// Read only while compiling a hot loop; there is no per-iteration switch cost.
pub(crate) fn field_read_stream_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_FIELD_READ_STREAM").is_none())
}

fn field_sum_stream_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_FIELD_SUM_STREAM").is_none())
}

/// The helper's own bytecode screen (`vm::field_stream`), as an admission
/// filter: returning false merely omits the prefix, and the helper repeats the
/// full recognition before it can commit. One recognizer, so the loop with or
/// without its discarded copies is the same loop on both sides.
pub(crate) fn field_cyclic_read_stream_shape(proto: &FuncProto, start: usize, end: usize) -> bool {
    crate::vm::field_cyclic_read_shape(proto, start, end)
}

/// Script-body sibling: `sum = (sum + objects[i & mask].field) | 0` with a
/// power-of-two mask and all loop-carried state in globals. Runtime object,
/// descriptor and pure-accessor checks remain in the helper.
fn field_mask_read_stream_shape(proto: &FuncProto, start: usize, end: usize) -> bool {
    use crate::bytecode::BitwiseOp;
    if end.checked_sub(start) != Some(17) || end + 1 >= proto.code.len() {
        return false;
    }
    let c = &proto.code;
    let (i_head, i_global) = match &c[start] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    let (limit, limit_global) = match &c[start + 1] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    if !matches!(&c[start + 2], Instr::JumpIfNotLt { a, b, target }
            if *a == i_head && *b == limit && *target as usize == end + 1)
    {
        return false;
    }
    let (sum, sum_global) = match &c[start + 3] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    let (array, array_global) = match &c[start + 4] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    let i_index = match &c[start + 5] {
        Instr::LoadGlobal { dst, idx } if *idx == i_global => *dst,
        _ => return false,
    };
    let (mask_reg, mask) = match &c[start + 6] {
        Instr::LoadInt { dst, val }
            if *val >= 0 && ((*val as u32).wrapping_add(1)).is_power_of_two() =>
        {
            (*dst, *val)
        }
        _ => return false,
    };
    let index = match &c[start + 7] {
        Instr::Bitwise {
            dst,
            a,
            b,
            op: BitwiseOp::And,
        } if *a == i_index && *b == mask_reg => *dst,
        _ => return false,
    };
    let receiver = match &c[start + 8] {
        Instr::GetIndex { dst, obj, key } if *obj == array && *key == index => *dst,
        _ => return false,
    };
    let field = match &c[start + 9] {
        Instr::GetProp { dst, obj, .. } if *obj == receiver => *dst,
        _ => return false,
    };
    let add = match &c[start + 10] {
        Instr::Add { dst, a, b } if *a == sum && *b == field => *dst,
        _ => return false,
    };
    let zero = match &c[start + 11] {
        Instr::LoadInt { dst, val: 0 } => *dst,
        _ => return false,
    };
    let reduced = match &c[start + 12] {
        Instr::Bitwise {
            dst,
            a,
            b,
            op: BitwiseOp::Or,
        } if *a == add && *b == zero => *dst,
        _ => return false,
    };
    if !matches!(&c[start + 13],
        Instr::StoreGlobalStrict { idx, src } | Instr::StoreGlobal { idx, src }
            if *idx == sum_global && *src == reduced)
    {
        return false;
    }
    let i_tail = match &c[start + 14] {
        Instr::LoadGlobal { dst, idx } if *idx == i_global => *dst,
        _ => return false,
    };
    matches!(&c[start + 15], Instr::AddInt { dst, a, imm: 1, upd: true }
            if *dst == i_tail && *a == i_tail)
        && matches!(&c[start + 16], Instr::StoreGlobalResolved { idx, src }
            if *idx == i_global && *src == i_tail)
        && matches!(&c[start + 17], Instr::Jump { target } if *target as usize == start)
        && array_global != sum_global
        && array_global != i_global
        && array_global != limit_global
        && sum_global != i_global
        && sum_global != limit_global
        && i_global != limit_global
        && mask >= 0
}

fn global_field_sum_stream_shape(proto: &FuncProto, start: usize, end: usize) -> bool {
    use crate::bytecode::BitwiseOp;
    if end.checked_sub(start).is_none_or(|n| n < 13) || end + 1 >= proto.code.len() {
        return false;
    }
    let c = &proto.code;
    let (i_head, i_global) = match &c[start] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    let (limit, limit_global) = match &c[start + 1] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    if !matches!(&c[start + 2], Instr::JumpIfNotLt { a, b, target }
            if *a == i_head && *b == limit && *target as usize == end + 1)
    {
        return false;
    }
    let (mut acc, sum_global) = match &c[start + 3] {
        Instr::LoadGlobal { dst, idx } => (*dst, *idx),
        _ => return false,
    };
    if sum_global == i_global || sum_global == limit_global || i_global == limit_global {
        return false;
    }
    let mut cursor = start + 4;
    let mut terms = 0usize;
    while cursor + 6 < end && terms < 8 {
        let receiver = match &c[cursor] {
            Instr::LoadGlobal { dst, .. } => *dst,
            _ => break,
        };
        let field = match &c[cursor + 1] {
            Instr::GetProp { dst, obj, .. } if *obj == receiver => *dst,
            _ => break,
        };
        let next_acc = match &c[cursor + 2] {
            Instr::Add { dst, a, b } if *a == acc && *b == field => *dst,
            _ => break,
        };
        acc = next_acc;
        terms += 1;
        cursor += 3;
    }
    if terms == 0 || cursor + 6 != end {
        return false;
    }
    let zero = match &c[cursor] {
        Instr::LoadInt { dst, val: 0 } => *dst,
        _ => return false,
    };
    let reduced = match &c[cursor + 1] {
        Instr::Bitwise {
            dst,
            a,
            b,
            op: BitwiseOp::Or,
        } if *a == acc && *b == zero => *dst,
        _ => return false,
    };
    if !matches!(&c[cursor + 2],
        Instr::StoreGlobalStrict { idx, src } | Instr::StoreGlobal { idx, src }
            if *idx == sum_global && *src == reduced)
    {
        return false;
    }
    let i_tail = match &c[cursor + 3] {
        Instr::LoadGlobal { dst, idx } if *idx == i_global => *dst,
        _ => return false,
    };
    matches!(&c[cursor + 4], Instr::AddInt { dst, a, imm: 1, upd: true }
            if *dst == i_tail && *a == i_tail)
        && matches!(&c[cursor + 5], Instr::StoreGlobalResolved { idx, src }
            if *idx == i_global && *src == i_tail)
        && matches!(&c[cursor + 6], Instr::Jump { target } if *target as usize == start)
}

pub(crate) fn field_read_stream_shape(proto: &FuncProto, start: usize, end: usize) -> bool {
    field_cyclic_read_stream_shape(proto, start, end)
        || field_mask_read_stream_shape(proto, start, end)
        || (field_sum_stream_enabled() && global_field_sum_stream_shape(proto, start, end))
}

/// Pack a field-stream region for the Win64 helper ABI. Both instruction
/// offsets occupy exactly 16 bits; decline instead of truncating a large
/// function's bytecode IP to an unrelated earlier region.
pub(crate) const fn pack_field_stream_region(
    func_id: u32,
    start: usize,
    end: usize,
) -> Option<u64> {
    if start > u16::MAX as usize || end > u16::MAX as usize {
        return None;
    }
    Some(((func_id as u64) << 32) | ((start as u64) << 16) | end as u64)
}

#[cfg(test)]
mod field_stream_pack_tests {
    use super::pack_field_stream_region;

    #[test]
    fn instruction_offsets_fail_closed_at_the_packed_boundary() {
        assert_eq!(
            pack_field_stream_region(7, u16::MAX as usize, u16::MAX as usize),
            Some((7u64 << 32) | (u16::MAX as u64) << 16 | u16::MAX as u64)
        );
        assert_eq!(pack_field_stream_region(7, u16::MAX as usize + 1, 9), None);
        assert_eq!(pack_field_stream_region(7, 9, u16::MAX as usize + 1), None);
    }
}

/// ── W20 ── the REGISTER tier's inline-cache probe for `GetProp`.
///
/// This is not `emit_ic_probe`, and the reason is the whole difficulty of the
/// mechanism. That probe clobbers `r8d/r9/r10/r11d` — which on this tier are
/// [`BOOL_GPRS`], the planner's register file for `Bool` homes, live across the
/// backedge and reloaded by nothing. Using it here would silently corrupt a JS
/// boolean for the rest of the region: the exact W14/W16 defect class the
/// register contract on `BOOL_GPRS` was written for, three times a silent wrong
/// answer.
///
/// So this one is written to a tighter contract:
///   * **reads** `rbx` (frame window), `r13` (heap version array), `r14` (IC
///     table base) — all pinned for the run;
///   * **clobbers** `rax`, `rcx`, `rdx` and 16 bytes of frame scratch at
///     `probe_off`, and NOTHING else. No `BOOL_GPRS`, no xmm home;
///   * on a hit, leaves the property's `Value` bits in `rax` and falls through;
///   * on any miss it calls `jit_get_prop_miss` (spilling the volatile homes
///     around the call, see below) and falls through with the answer in `rax`,
///     or jumps to `deopt`.
///
/// The 16 bytes of scratch buy the fourth and fifth registers a hop-walking
/// 8-way probe needs. `[probe_off]` holds the receiver bits (re-loaded per way
/// so `rax` is free inside the hop walk) and `[probe_off + 8]` holds the way
/// counter, re-used as the hop counter once the way loop can no longer be
/// resumed (a hop mismatch commits to the miss path: identity + receiver version
/// already matched, so no other way can answer for this receiver).
///
/// ── the miss must CALL, and this is a measured claim ──
/// The wave-20 map specified a DEOPT here, gated on a plan-time zero-miss check.
/// That cannot work. `register_ic_sites` hands every identity probe eight
/// empty-marker ways, and only the miss helpers reach `Jit::set_ic` to fill one.
/// A probe that never calls one misses on every access for the life of the region, and
/// evicts it. `ZIPP_BOXREF_MISS=deopt` emits that form so the claim is a
/// measurement rather than an argument; the default is the call.
///
/// `jit_get_prop_miss` is the ONLY helper this tier may call, and the reason it
/// is safe is worth stating: it never runs user code (an accessor returns
/// `PROP_VIA_IC`, an exotic receiver `SELF_CALL_DEOPT` — both deopt here), it
/// never touches `vm.heap`, and it resizes neither the version array nor the IC
/// table. So `r13`, `r14`, every pinned-Array snapshot and every `items` base
/// survive it unchanged — which is why there is no re-fetch, exactly as on the
/// memory tier, whose own probe skips the re-fetch on this same path.
///
/// What does NOT survive is the volatile register file: win64 lets a callee
/// clobber `rax/rcx/rdx/r8..r11` and `xmm0..xmm5`, and homes 2..5 plus all four
/// `BOOL_GPRS` live there. They are spilled to the frame around the call —
/// unconditionally, all eight, because "which home did I forget" is not a
/// question a reviewer should have to answer — and restored on BOTH exits,
/// including the deopt exit, since `flush_exit` writes every home back.
#[allow(clippy::too_many_arguments)]
fn emit_regalloc_ic_probe(
    ops: &mut crate::codegen::X64Asm,
    heap: &HeapHelpers,
    ic_site: u32,
    obj: u16,
    name: u32,
    probe_off: i32,
    spill_off: i32,
    deopt: dynasmrt::DynamicLabel,
) {
    let off = (ic_site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
    let packed = ((heap.func_id as u64) << 32) | name as u64;
    let probe = ops.new_dynamic_label();
    let next = ops.new_dynamic_label();
    let hit = ops.new_dynamic_label();
    let hop = ops.new_dynamic_label();
    let miss = ops.new_dynamic_label();
    let got = ops.new_dynamic_label();
    let end = off + (JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
    dynasm!(ops
        ; lea rcx, [r14 + off]                 // way cursor
        ; lea rdx, [r14 + end]                 // one past the last way
        ; => probe
        // The receiver is re-loaded per way rather than parked in scratch: it is
        // an L1 hit, and it keeps `rax` free for the hop walk (which clobbers it
        // and can no longer return here -- see the `jne => miss` below).
        ; mov rax, [rbx + dreg(obj)]           // receiver bits (the box slot)
        ; cmp rax, [rcx]                       // identity (impossible empty marker never matches)
        ; jne => next
        ; mov eax, eax                         // receiver heap index = low 32
        ; mov eax, [r13 + rax * 4]             // live receiver version
        ; cmp eax, [rcx + 16]
        ; jne => next
        ; mov eax, [rcx + 20]
        ; shr eax, 24                          // tag byte: hop count | acc tags
        ; jz => hit                            // 0 hops, untagged ⇒ own data
        ; test eax, 0xC0                       // IC_ACC_TAG | IC_ACC_BAKED (post-shr)
        ; jnz => miss                          // an accessor way is not ours
        // ── CHAIN way ── identity AND receiver version already matched, so this
        // way is THE answer for this receiver or there is none: a stale hop goes
        // straight to the miss path rather than trying the rest. That is what
        // frees `rdx` (the way-loop bound) to become the hop cursor and `rax` to
        // become the version scratch, and it leaves the 8 bytes of frame scratch
        // carrying only the hop counter.
        ; and eax, 0x3F                        // hop count, 1..=JIT_IC_MAX_HOPS
        ; mov [rsp + probe_off], eax
        ; lea rdx, [rcx + 24]                  // hop cursor
        ; => hop
        ; mov eax, [rdx]                       // hop heap index
        ; mov eax, [r13 + rax * 4]             // live hop version
        ; cmp eax, [rdx + 4]
        ; jne => miss                          // chain moved: no other way answers
        ; add rdx, 8
        ; dec DWORD [rsp + probe_off]
        ; jnz => hop
        ; => hit
        // `slot_nhops` packs the slot in the low 24 bits, so masking is part of
        // reading a slot at all.
        ; mov eax, [rcx + 20]
        ; and eax, 0x00FF_FFFF
        ; mov rdx, [rcx + 8]                   // holder vals_ptr
        ; mov rax, [rdx + rax * 8]             // vals[slot] (CALL-FREE)
        ; jmp => got
        ; => next
        ; add rcx, JIT_IC_STRIDE as i32
        ; cmp rcx, rdx
        ; jb => probe
        ; => miss
    );
    if boxref_miss_deopts() {
        // The map's form, kept for measurement only — see the doc above.
        dynasm!(ops ; jmp => deopt);
    } else {
        let restore_deopt = ops.new_dynamic_label();
        emit_probe_spill(ops, spill_off, true);
        dynasm!(ops
            ; mov rcx, rdi                     // vm
            ; mov rdx, [rbx + dreg(obj)]       // receiver bits
            ; mov r8d, ic_site as i32          // site_idx
            ; mov r9, QWORD packed as i64      // (func_id<<32)|name_idx
            ; mov rax, QWORD heap.get_prop_miss as i64
            ; call rax
            ; mov rcx, QWORD SELF_CALL_DEOPT as i64
            ; cmp rax, rcx
            ; je => restore_deopt
            ; mov rcx, QWORD PROP_VIA_IC as i64
            ; cmp rax, rcx                     // accessor/class ⇒ interpreter
            ; je => restore_deopt
            ; mov [rsp + probe_off], rax       // park the answer across the reloads
        );
        emit_probe_spill(ops, spill_off, false);
        dynasm!(ops
            ; mov rax, [rsp + probe_off]
            ; jmp => got
            ; => restore_deopt
        );
        // `flush_exit` writes every home back, so the homes must be whole before
        // the deopt jump — not only before the fall-through.
        emit_probe_spill(ops, spill_off, false);
        dynasm!(ops ; jmp => deopt);
    }
    dynasm!(ops ; => got);
}

/// Register-tier direct-miss sibling of [`emit_regalloc_ic_probe`]. The stable
/// site has already proved that receiver-identity ways thrash while its shape
/// memo hits, so omit the probe loop and enter the same safe helper directly.
/// The spill/restore and sentinel protocol are byte-for-byte equivalent to the
/// ordinary probe's miss tail.
#[allow(clippy::too_many_arguments)]
fn emit_regalloc_ic_direct(
    ops: &mut crate::codegen::X64Asm,
    heap: &HeapHelpers,
    ic_site: u32,
    obj: u16,
    name: u32,
    probe_off: i32,
    spill_off: i32,
    deopt: dynasmrt::DynamicLabel,
) {
    let packed = ((heap.func_id as u64) << 32) | name as u64;
    let restore_deopt = ops.new_dynamic_label();
    let got = ops.new_dynamic_label();
    emit_probe_spill(ops, spill_off, true);
    dynasm!(ops
        ; mov rcx, rdi                     // vm
        ; mov rdx, [rbx + dreg(obj)]       // receiver bits
        ; mov r8d, ic_site as i32          // site_idx
        ; mov r9, QWORD packed as i64      // (func_id<<32)|name_idx
        ; mov rax, QWORD heap.get_prop_miss as i64
        ; call rax
        ; mov rcx, QWORD SELF_CALL_DEOPT as i64
        ; cmp rax, rcx
        ; je => restore_deopt
        ; mov rcx, QWORD PROP_VIA_IC as i64
        ; cmp rax, rcx                     // accessor/class ⇒ interpreter
        ; je => restore_deopt
        ; mov [rsp + probe_off], rax
    );
    emit_probe_spill(ops, spill_off, false);
    dynasm!(ops
        ; mov rax, [rsp + probe_off]
        ; jmp => got
        ; => restore_deopt
    );
    emit_probe_spill(ops, spill_off, false);
    dynasm!(ops
        ; jmp => deopt
        ; => got
    );
}

/// Spill (`save`) or reload the volatile register homes around the register
/// tier's one permitted call. `xmm2..xmm5` are the volatile half of the numeric
/// home pool ([`HOME_XMM_FIRST`] is 2; xmm6..15 are saved by the prologue AND
/// callee-saved across a win64 call) and `r8..r11` are [`BOOL_GPRS`] in full.
///
/// All eight, always, whether or not the plan allocated them: the area is
/// already reserved, the path is the cold one, and an unconditional sequence has
/// no "is this home live here" question for a reviewer — or for the next arm
/// that reaches for a register.
fn emit_probe_spill(ops: &mut crate::codegen::X64Asm, spill_off: i32, save: bool) {
    for k in 0..4i32 {
        let x = 2 + k as u8;
        if save {
            dynasm!(ops ; movdqu [rsp + spill_off + k * 16], Rx(x));
        } else {
            dynasm!(ops ; movdqu Rx(x), [rsp + spill_off + k * 16]);
        }
    }
    for (i, &g) in BOOL_GPRS.iter().enumerate() {
        let o = spill_off + 64 + i as i32 * 8;
        if save {
            dynasm!(ops ; mov [rsp + o], Rq(g));
        } else {
            dynasm!(ops ; mov Rq(g), [rsp + o]);
        }
    }
}

/// The one accessor body the BOXREF tier can execute without running user code:
///
/// ```text
/// get v() { return this.field; }
/// ```
///
/// The accessor planner has already proved that this is a plain, non-arrow
/// getter and that `field` is an own DATA slot of the guarded receiver. Keep the
/// emitter gate exact anyway: widening it here would silently skip an accessor
/// body's effects. The returned tuple is the accessor-function address/bits
/// guard plus the baked DATA-field slot.
fn boxref_passthrough_getter(shape: &MethodInlineShape) -> Option<(u64, u64, u32)> {
    if shape.param_count != 0
        || !shape.supers.is_empty()
        || shape.method_slot.is_some()
        || shape.proto_method.is_some()
    {
        return None;
    }
    let name = match shape.body.as_slice() {
        [Instr::GetProp { dst, obj: 0, name }, Instr::Return { src }] if dst == src => *name,
        _ => return None,
    };
    let slot = *shape.field_slots.get(&name)?;
    let (acc_addr, acc_bits) = shape.own_acc?;
    Some((acc_addr, acc_bits, slot))
}

env_off_switch! {
    /// Same-binary A/B switch for the exact BOXREF own-getter prefix. Plan-time
    /// only; OFF leaves the register tier's pre-bridge byte stream unchanged, so the
    /// first accessor fill takes the existing site-gate eviction and MEM retry.
    fn boxref_own_getter_enabled() = "ZIPP_NO_BOXREF_OWN_GETTER"
}

env_off_switch! {
    /// Same-binary A/B switch for the counted Float32Array/Float64Array inner
    /// dot-product/MAC prefix in DOUBLE regions.
    fn ta_mac_loop_enabled() = "ZIPP_NO_TA_MAC_LOOP"
}

env_off_switch! {
    /// Same-binary A/B switch for the 2-way ILP unrolled binary decision-tree
    /// kernel and out-of-line int-threshold/leaf fast path in DOUBLE regions.
    fn tree_kernel_2x_enabled() = "ZIPP_NO_TREE_KERNEL_2X"
}

env_off_switch! {
    /// Same-binary A/B switch for the 4-way lockstep branchless complete-tree
    /// GBDT kernel (`internal = 2^d - 1`, branchless `split < 0` and `i32`/`f64`
    /// threshold/leaf decoding, Step 46F).
    fn tree_kernel_4x_enabled() = "ZIPP_NO_TREE_KERNEL_4X"
}

/// What a register-homed region's code makes use of.
#[derive(Clone, Copy, Default)]
pub(crate) struct RegionForms {
    /// Boxed values, and inline-cache probes for them (`Region::is_boxref`).
    pub(crate) boxref: bool,
    /// A loop that runs many elements at a time: see `vector_loop_shape`.
    pub(crate) vectors: bool,
}

/// Whether the code `head..=end` has a loop of a shape one of the vector
/// prefixes below serves (`emit_ta_mac_loop_prefix`, `emit_ta_saxpy_loop_prefix`,
/// `emit_ta_gemv_loop_prefix`, whose inner loop is the first's, and
/// `emit_gbdt_tree_loop_prefix`), over the arrays each access met (`kinds`,
/// `Jit::ta_site_kinds`): a region runs it many elements at a time. Their
/// matchers, which want the region's plan, have the last word.
pub(crate) fn vector_loop_shape(code: &[Instr], head: usize, end: usize, kinds: &[u8]) -> bool {
    let end = end.min(code.len().saturating_sub(1));
    let float = |ip: usize| matches!(kinds.get(ip), Some(8 | 9));
    let sums = |ip: usize| {
        let Instr::JumpIfNotLt { a: n, target, .. } = code[ip] else {
            return false;
        };
        let Some(last) = (target as usize).checked_sub(1).filter(|&l| l > ip + 5 && l <= end.min(ip + 12)) else {
            return false;
        };
        let steps = matches!(code[last - 1], Instr::AddInt { dst, a, imm: 1, .. } if dst == n && a == n);
        if !steps || !matches!(code[last], Instr::Jump { target } if target as usize == ip) {
            return false;
        }
        let (mut reads, mut writes, mut products) = (0, 0, 0);
        for at in ip + 1..last - 1 {
            match code[at] {
                Instr::GetIndex { .. } if float(at) => reads += 1,
                Instr::SetIndex { .. } if float(at) => writes += 1,
                Instr::Mul { .. } => products += 1,
                Instr::Add { .. } | Instr::ToPropKey { .. } | Instr::GetProp { .. } => {}
                _ => return false,
            }
        }
        reads == 2 && products == 1 && writes <= 1
    };
    let trees = |ip: usize| {
        ip + 29 <= end
            && matches!(code[ip], Instr::JumpIfNotLt { target, .. } if target as usize == ip + 30)
            && matches!(code[ip + 1], Instr::Mul { .. })
            && matches!(code[ip + 3], Instr::JumpIfNotLt { target, .. } if target as usize == ip + 23)
            && [5, 10, 12].iter().all(|&k| matches!(code[ip + k], Instr::GetIndex { .. }))
            && matches!(code[ip + 22], Instr::Jump { target } if target as usize == ip + 3)
            && matches!(code[ip + 29], Instr::Jump { target } if target as usize == ip)
    };
    ta_mac_loop_enabled() && (head..=end).any(|ip| sums(ip) || trees(ip))
}

struct TaMacLoop {
    col: u16,
    cols: u16,
    sum: u16,
    base1: Option<u16>,
    base2: Option<u16>,
    pin1: usize,
    kind1: u8,
    pin2: usize,
    kind2: u8,
    exit_target: u32,
}

fn match_ta_mac_loop(
    proto: &FuncProto,
    ip: usize,
    end: usize,
    plan: &RegionPlan,
    ta_plan: &TaPinPlan,
) -> Option<TaMacLoop> {
    let code = &proto.code;
    let Instr::JumpIfNotLt {
        a: col,
        b: cols,
        target: exit_target,
    } = code[ip]
    else {
        return None;
    };
    let exit_ip = exit_target as usize;
    if exit_ip < ip + 7 || exit_ip > ip + 9 || exit_ip - 1 > end {
        return None;
    }
    let loop_end = exit_ip - 1;
    // Must end with a direct back-edge to `ip` and have no internal jump targets.
    if !matches!(code[loop_end], Instr::Jump { target } if target as usize == ip) {
        return None;
    }
    for k in (ip + 1)..=loop_end {
        if plan.jump_targets.contains(&k) {
            return None;
        }
    }
    let mut cur = ip + 1;
    let mut temps = [u16::MAX; 5];
    let mut ntemps = 0usize;
    let mut push_temp = |r: u16| {
        if ntemps < temps.len() {
            temps[ntemps] = r;
            ntemps += 1;
        }
    };
    // Operand 1: optional `Add { dst: idx1, base1 + col }` then `GetIndex { dst: v1, key }`.
    let (base1, v1, pin1, kind1) = {
        let mut base = None;
        let mut key_reg = col;
        if let Instr::Add { dst, a, b } = code[cur] {
            if a == col && b != col {
                base = Some(b);
                key_reg = dst;
                push_temp(dst);
                cur += 1;
            } else if b == col && a != col {
                base = Some(a);
                key_reg = dst;
                push_temp(dst);
                cur += 1;
            }
        }
        let Instr::GetIndex { dst: v, key, .. } = code.get(cur).copied()? else {
            return None;
        };
        if key != key_reg {
            return None;
        }
        let j = *ta_plan.access.get(&cur)? as usize;
        if !plan.hoist_pins.contains(&(j as u8)) {
            return None;
        }
        let kind = ta_plan.pins[j].kind;
        if kind != 7 && kind != 8 {
            return None;
        }
        push_temp(v);
        cur += 1;
        (base, v, j, kind)
    };
    // Operand 2: optional `Add { dst: idx2, base2 + col }` then `GetIndex { dst: v2, key }`.
    let (base2, v2, pin2, kind2) = {
        let mut base = None;
        let mut key_reg = col;
        if let Instr::Add { dst, a, b } = code.get(cur).copied()? {
            if a == col && b != col {
                base = Some(b);
                key_reg = dst;
                push_temp(dst);
                cur += 1;
            } else if b == col && a != col {
                base = Some(a);
                key_reg = dst;
                push_temp(dst);
                cur += 1;
            }
        }
        let Instr::GetIndex { dst: v, key, .. } = code.get(cur).copied()? else {
            return None;
        };
        if key != key_reg {
            return None;
        }
        let j = *ta_plan.access.get(&cur)? as usize;
        if !plan.hoist_pins.contains(&(j as u8)) {
            return None;
        }
        let kind = ta_plan.pins[j].kind;
        if kind != 7 && kind != 8 {
            return None;
        }
        push_temp(v);
        cur += 1;
        (base, v, j, kind)
    };
    // Mul, Add (sum += prod), AddInt (col += 1), Jump(ip).
    let Instr::Mul { dst: prod, a: ma, b: mb } = code.get(cur).copied()? else {
        return None;
    };
    if !((ma == v1 && mb == v2) || (ma == v2 && mb == v1)) {
        return None;
    }
    push_temp(prod);
    cur += 1;
    let Instr::Add { dst: sum, a: aa, b: ab } = code.get(cur).copied()? else {
        return None;
    };
    if !((aa == sum && ab == prod) || (ab == sum && aa == prod)) {
        return None;
    }
    cur += 1;
    let Instr::AddInt { dst: ci_dst, a: ci_a, imm: 1, .. } = code.get(cur).copied()? else {
        return None;
    };
    if ci_dst != col || ci_a != col || cur + 1 != loop_end {
        return None;
    }
    // Distinct Xmm homes and no write-through/split-recv aliasing on mutated homes.
    let col_h = match plan.reg_home.get(&col)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let cols_h = match plan.reg_home.get(&cols)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let sum_h = match plan.reg_home.get(&sum)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    if col == cols
        || col == sum
        || cols == sum
        || col_h == cols_h
        || col_h == sum_h
        || cols_h == sum_h
        || plan.write_through.contains(&col)
        || plan.write_through.contains(&sum)
        || plan.split_recvs.contains(&col)
        || plan.split_recvs.contains(&sum)
    {
        return None;
    }
    for b_opt in [base1, base2] {
        if let Some(br) = b_opt {
            let bh = match plan.reg_home.get(&br)? {
                Home::Xmm(h) => *h,
                _ => return None,
            };
            if br == col || br == sum || bh == col_h || bh == sum_h {
                return None;
            }
        }
    }
    // Verify none of the internal temps are live/read outside `ip..=loop_end`.
    let temp_slice = &temps[..ntemps];
    for &t in temp_slice {
        if t == col || t == cols || t == sum || Some(t) == base1 || Some(t) == base2 {
            return None;
        }
        if plan.write_through.contains(&t) || plan.split_recvs.contains(&t) {
            return None;
        }
    }
    for (k, instr) in code.iter().enumerate() {
        if k >= ip && k <= loop_end {
            continue;
        }
        for u in crate::codegen::instr_uses(instr) {
            if temp_slice.contains(&u) {
                return None;
            }
        }
    }
    Some(TaMacLoop {
        col,
        cols,
        sum,
        base1,
        base2,
        pin1,
        kind1,
        pin2,
        kind2,
        exit_target,
    })
}

/// Check that XMM home `h` holds an exact non-negative integer <= 2^40 and
/// store it to `[rsp + slot]`, branching to `fallback` otherwise. Shared by
/// `emit_ta_mac_loop_prefix` and `emit_ta_saxpy_loop_prefix`.
fn emit_ta_int_check(
    ops: &mut crate::codegen::X64Asm,
    int_proven: &rustc_hash::FxHashSet<u16>,
    reg: u16,
    h: u8,
    slot: i32,
    fallback: dynasmrt::DynamicLabel,
) {
    dynasm!(ops
        ; cvttsd2si rax, Rx(h)
        ; test rax, rax
        ; js => fallback
        ; mov rcx, QWORD (1i64 << 40)
        ; cmp rax, rcx
        ; ja => fallback
    );
    if !int_proven.contains(&reg) {
        dynasm!(ops
            ; cvtsi2sd xmm0, rax
            ; ucomisd xmm0, Rx(h)
            ; jne => fallback
            ; jp => fallback
        );
    }
    dynasm!(ops ; mov [rsp + slot], rax);
}

/// Emit a pure-prefix, bit-identical counted Float32Array/Float64Array MAC loop
/// using only scratch `rax/rcx/rdx/xmm0/xmm1` and Win64 shadow `[rsp + 0..32]`.
fn emit_ta_mac_loop_prefix(
    ops: &mut crate::codegen::X64Asm,
    m: &TaMacLoop,
    plan: &RegionPlan,
    int_proven: &rustc_hash::FxHashSet<u16>,
    ta_base: i32,
    after_loop: dynasmrt::DynamicLabel,
) {
    let col_h = xh(plan, m.col);
    let cols_h = xh(plan, m.cols);
    let sum_h = xh(plan, m.sum);
    let off1 = ta_base + 32 * m.pin1 as i32;
    let off2 = ta_base + 32 * m.pin2 as i32;
    let fallback = ops.new_dynamic_label();
    let loop8 = ops.new_dynamic_label();
    let check4 = ops.new_dynamic_label();
    let loop4 = ops.new_dynamic_label();
    let tail = ops.new_dynamic_label();
    let loop1 = ops.new_dynamic_label();
    let done_mac = ops.new_dynamic_label();
    let sum_ok = ops.new_dynamic_label();

    // 1. Empty-trip check: if !(col < cols) (including NaN), exit directly.
    dynasm!(ops
        ; ucomisd Rx(col_h), Rx(cols_h)
        ; jae => after_loop
        ; jp => after_loop
    );
    emit_ta_int_check(ops, int_proven, m.col, col_h, 0, fallback);
    emit_ta_int_check(ops, int_proven, m.cols, cols_h, 8, fallback);
    match m.base1 {
        Some(b1) => emit_ta_int_check(ops, int_proven, b1, xh(plan, b1), 16, fallback),
        None => dynasm!(ops ; mov QWORD [rsp + 16], 0),
    }
    match m.base2 {
        Some(b2) => emit_ta_int_check(ops, int_proven, b2, xh(plan, b2), 24, fallback),
        None => dynasm!(ops ; mov QWORD [rsp + 24], 0),
    }
    // 2. Hoisted bounds checks: base1 + cols <= len1 && base2 + cols <= len2.
    dynasm!(ops
        ; mov rax, [rsp + 16]
        ; add rax, [rsp + 8]
        ; cmp rax, [rsp + off1 + 16]
        ; ja => fallback
        ; mov rax, [rsp + 24]
        ; add rax, [rsp + 8]
        ; cmp rax, [rsp + off2 + 16]
        ; ja => fallback
    );
    // 3. Element pointers `rax` (pin1) and `rdx` (pin2), trip count `rcx = cols - col`.
    dynasm!(ops
        ; mov rcx, [rsp + 16]
        ; add rcx, [rsp + 0]
        ; mov rax, [rsp + off1 + 8]
    );
    if m.kind1 == 7 {
        dynasm!(ops ; lea rax, [rax + rcx * 4]);
    } else {
        dynasm!(ops ; lea rax, [rax + rcx * 8]);
    }
    dynasm!(ops
        ; mov rcx, [rsp + 24]
        ; add rcx, [rsp + 0]
        ; mov rdx, [rsp + off2 + 8]
    );
    if m.kind2 == 7 {
        dynasm!(ops ; lea rdx, [rdx + rcx * 4]);
    } else {
        dynasm!(ops ; lea rdx, [rdx + rcx * 8]);
    }
    dynasm!(ops
        ; mov rcx, [rsp + 8]
        ; sub rcx, [rsp + 0]
    );
    let s1 = if m.kind1 == 7 { 4i32 } else { 8i32 };
    let s2 = if m.kind2 == 7 { 4i32 } else { 8i32 };
    if m.kind1 == 7 && m.kind2 == 7 {
        dynasm!(ops
            ; cmp rcx, 8
            ; jb => check4
            ; => loop8
        );
        for pair in 0..4i32 {
            let off = pair * 8;
            dynasm!(ops
                ; cvtps2pd xmm0, QWORD [rax + off]
                ; cvtps2pd xmm1, QWORD [rdx + off]
                ; mulpd xmm0, xmm1
                ; addsd Rx(sum_h), xmm0
                ; unpckhpd xmm0, xmm0
                ; addsd Rx(sum_h), xmm0
            );
        }
        dynasm!(ops
            ; add rax, 32
            ; add rdx, 32
            ; sub rcx, 8
            ; cmp rcx, 8
            ; jae => loop8
            ; => check4
            ; cmp rcx, 4
            ; jb => tail
            ; => loop4
        );
        for pair in 0..2i32 {
            let off = pair * 8;
            dynasm!(ops
                ; cvtps2pd xmm0, QWORD [rax + off]
                ; cvtps2pd xmm1, QWORD [rdx + off]
                ; mulpd xmm0, xmm1
                ; addsd Rx(sum_h), xmm0
                ; unpckhpd xmm0, xmm0
                ; addsd Rx(sum_h), xmm0
            );
        }
    } else {
        dynasm!(ops
            ; cmp rcx, 4
            ; jb => tail
            ; => loop4
        );
        if m.kind1 == 8 && m.kind2 == 8 {
            for pair in 0..2i32 {
                let off = pair * 16;
                dynasm!(ops
                    ; movupd xmm0, [rax + off]
                    ; movupd xmm1, [rdx + off]
                    ; mulpd xmm0, xmm1
                    ; addsd Rx(sum_h), xmm0
                    ; unpckhpd xmm0, xmm0
                    ; addsd Rx(sum_h), xmm0
                );
            }
        } else {
            for lane in 0..4i32 {
                let o1 = lane * s1;
                let o2 = lane * s2;
                if m.kind1 == 7 {
                    dynasm!(ops ; movss xmm0, [rax + o1] ; cvtss2sd xmm0, xmm0);
                } else {
                    dynasm!(ops ; movsd xmm0, [rax + o1]);
                }
                if m.kind2 == 7 {
                    dynasm!(ops ; movss xmm1, [rdx + o2] ; cvtss2sd xmm1, xmm1);
                } else {
                    dynasm!(ops ; movsd xmm1, [rdx + o2]);
                }
                dynasm!(ops
                    ; mulsd xmm0, xmm1
                    ; addsd Rx(sum_h), xmm0
                );
            }
        }
    }
    dynasm!(ops
        ; add rax, 4 * s1
        ; add rdx, 4 * s2
        ; sub rcx, 4
        ; cmp rcx, 4
        ; jae => loop4
        ; => tail
        ; test rcx, rcx
        ; jz => done_mac
        ; => loop1
    );
    if m.kind1 == 7 {
        dynasm!(ops ; movss xmm0, [rax] ; cvtss2sd xmm0, xmm0);
    } else {
        dynasm!(ops ; movsd xmm0, [rax]);
    }
    if m.kind2 == 7 {
        dynasm!(ops ; movss xmm1, [rdx] ; cvtss2sd xmm1, xmm1);
    } else {
        dynasm!(ops ; movsd xmm1, [rdx]);
    }
    dynasm!(ops
        ; mulsd xmm0, xmm1
        ; addsd Rx(sum_h), xmm0
        ; add rax, s1
        ; add rdx, s2
        ; dec rcx
        ; jnz => loop1
        ; => done_mac
        // Canonicalize sum once if any element produced NaN.
        ; ucomisd Rx(sum_h), Rx(sum_h)
        ; jnp => sum_ok
        ; mov rax, QWORD QNAN_BITS as i64
        ; movq Rx(sum_h), rax
        ; => sum_ok
        ; movaps Rx(col_h), Rx(cols_h)
        ; jmp => after_loop
        ; => fallback
    );
}

/// Matched counted Float32Array/Float64Array SAXPY loop:
/// `for (let k = k0; k < width; k++) out[off_out + k] += (obj.prop|src)[off_src + k] * scale;`
struct TaSaxpyLoop {
    k: u16,
    width: u16,
    scale: u16,
    out_base: Option<u16>,
    src_base: Option<u16>,
    out_pin: usize,
    out_kind: u8,
    src_pin: usize,
    src_kind: u8,
    prop_dst: Option<u16>,
    exit_target: u32,
}

fn match_ta_saxpy_loop(
    proto: &FuncProto,
    ip: usize,
    end: usize,
    plan: &RegionPlan,
    ta_plan: &TaPinPlan,
) -> Option<TaSaxpyLoop> {
    let code = &proto.code;
    let Instr::JumpIfNotLt {
        a: k_reg,
        b: width_reg,
        target: exit_target,
    } = code[ip]
    else {
        return None;
    };
    let exit_ip = exit_target as usize;
    if exit_ip < ip + 8 || exit_ip > ip + 13 || exit_ip - 1 > end {
        return None;
    }
    let loop_end = exit_ip - 1;
    if !matches!(code[loop_end], Instr::Jump { target } if target as usize == ip) {
        return None;
    }
    for j in (ip + 1)..=loop_end {
        if plan.jump_targets.contains(&j) {
            return None;
        }
    }
    let mut cur = ip + 1;
    let mut temps = [u16::MAX; 8];
    let mut ntemps = 0usize;
    let mut push_temp = |r: u16| {
        if ntemps < temps.len() {
            temps[ntemps] = r;
            ntemps += 1;
        }
    };
    // Optional `Add(idx_out = out_base + k)` then optional `ToPropKey(key_out = idx_out)`.
    let mut out_base = None;
    let mut out_key = k_reg;
    if let Instr::Add { dst, a, b } = code.get(cur).copied()? {
        if a == k_reg && b != k_reg {
            out_base = Some(b);
            out_key = dst;
            push_temp(dst);
            cur += 1;
        } else if b == k_reg && a != k_reg {
            out_base = Some(a);
            out_key = dst;
            push_temp(dst);
            cur += 1;
        }
    }
    if let Instr::ToPropKey { dst, src, .. } = code.get(cur).copied()? {
        if src == out_key {
            out_key = dst;
            push_temp(dst);
            cur += 1;
        }
    }
    // `GetIndex { dst: cur_out, obj: out_obj, key: out_key }` (hoisted f32/f64 pin).
    let Instr::GetIndex {
        dst: cur_out,
        obj: out_obj,
        key: gk_out,
    } = code.get(cur).copied()?
    else {
        return None;
    };
    if gk_out != out_key {
        return None;
    }
    let out_pin = *ta_plan.access.get(&cur)? as usize;
    if !plan.hoist_pins.contains(&(out_pin as u8)) {
        return None;
    }
    let out_kind = ta_plan.pins[out_pin].kind;
    if out_kind != 7 && out_kind != 8 {
        return None;
    }
    push_temp(cur_out);
    cur += 1;
    // Optional loop-invariant hoisted `GetProp { dst: prop_dst, .. }` feeding `src_pin`.
    let mut prop_dst = None;
    let mut prop_pin = None;
    if let Instr::GetProp { dst, .. } = code.get(cur).copied()? {
        if (plan.ta_recv_regs.contains(&dst) || plan.split_recv_lg.contains(&cur))
            && ta_plan
                .prop_defs
                .get(&cur)
                .is_some_and(|&j| plan.hoist_pins.contains(&j))
        {
            prop_dst = Some(dst);
            prop_pin = Some(ta_plan.prop_defs[&cur] as usize);
            cur += 1;
        }
    }
    // Optional `Add(idx_src = src_base + k)` then `GetIndex { dst: v_src, key: src_key }`.
    let mut src_base = None;
    let mut src_key = k_reg;
    if let Instr::Add { dst, a, b } = code.get(cur).copied()? {
        if a == k_reg && b != k_reg {
            src_base = Some(b);
            src_key = dst;
            push_temp(dst);
            cur += 1;
        } else if b == k_reg && a != k_reg {
            src_base = Some(a);
            src_key = dst;
            push_temp(dst);
            cur += 1;
        }
    }
    let Instr::GetIndex {
        dst: v_src,
        key: gk_src,
        ..
    } = code.get(cur).copied()?
    else {
        return None;
    };
    if gk_src != src_key {
        return None;
    }
    let src_pin = *ta_plan.access.get(&cur)? as usize;
    if !plan.hoist_pins.contains(&(src_pin as u8)) {
        return None;
    }
    if let Some(pp) = prop_pin {
        if pp != src_pin {
            return None;
        }
    }
    let src_kind = ta_plan.pins[src_pin].kind;
    if src_kind != 7 && src_kind != 8 {
        return None;
    }
    push_temp(v_src);
    cur += 1;
    // `Mul { dst: prod, a, b }` multiplying `v_src` by loop-invariant `scale`.
    let Instr::Mul { dst: prod, a: ma, b: mb } = code.get(cur).copied()? else {
        return None;
    };
    let scale_reg = if ma == v_src {
        mb
    } else if mb == v_src {
        ma
    } else {
        return None;
    };
    push_temp(prod);
    cur += 1;
    // `Add { dst: sum_reg, a, b }` adding `cur_out + prod`.
    let Instr::Add { dst: sum_reg, a: aa, b: ab } = code.get(cur).copied()? else {
        return None;
    };
    if !((aa == cur_out && ab == prod) || (ab == cur_out && aa == prod)) {
        return None;
    }
    push_temp(sum_reg);
    cur += 1;
    // `SetIndex { obj, key, val }` writing `sum_reg` back to `(out_obj, out_key)` at `out_pin`.
    let Instr::SetIndex {
        obj: s_obj,
        key: s_key,
        val: s_val,
    } = code.get(cur).copied()?
    else {
        return None;
    };
    if s_obj != out_obj
        || s_key != out_key
        || s_val != sum_reg
        || *ta_plan.access.get(&cur)? as usize != out_pin
    {
        return None;
    }
    cur += 1;
    // `AddInt { dst: k, a: k, imm: 1 }` then `Jump { target: ip }`.
    let Instr::AddInt { dst: ci_dst, a: ci_a, imm: 1, .. } = code.get(cur).copied()? else {
        return None;
    };
    if ci_dst != k_reg || ci_a != k_reg || cur + 1 != loop_end {
        return None;
    }
    // Check distinct XMM homes and ensure `k_reg` / `scale_reg` / bases are unaliased.
    let k_h = match plan.reg_home.get(&k_reg)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let width_h = match plan.reg_home.get(&width_reg)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let scale_h = match plan.reg_home.get(&scale_reg)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    if k_reg == width_reg
        || k_reg == scale_reg
        || k_h == width_h
        || k_h == scale_h
        || plan.write_through.contains(&k_reg)
        || plan.split_recvs.contains(&k_reg)
    {
        return None;
    }
    for b_opt in [out_base, src_base] {
        if let Some(br) = b_opt {
            let bh = match plan.reg_home.get(&br)? {
                Home::Xmm(h) => *h,
                _ => return None,
            };
            if br == k_reg || bh == k_h {
                return None;
            }
        }
    }
    let temp_slice = &temps[..ntemps];
    for &t in temp_slice {
        if t == k_reg
            || t == width_reg
            || t == scale_reg
            || Some(t) == out_base
            || Some(t) == src_base
        {
            return None;
        }
        if plan.write_through.contains(&t) || plan.split_recvs.contains(&t) {
            return None;
        }
    }
    for (j, instr) in code.iter().enumerate() {
        if j >= ip && j <= loop_end {
            continue;
        }
        for u in crate::codegen::instr_uses(instr) {
            if temp_slice.contains(&u) {
                return None;
            }
        }
    }
    Some(TaSaxpyLoop {
        k: k_reg,
        width: width_reg,
        scale: scale_reg,
        out_base,
        src_base,
        out_pin,
        out_kind,
        src_pin,
        src_kind,
        prop_dst,
        exit_target,
    })
}

/// Emit a pure-prefix, bit-identical counted Float32Array/Float64Array SAXPY loop
/// using only scratch `rax/rcx/rdx/xmm0/xmm1` and 16-byte-aligned `[rsp + 0..32]`.
fn emit_ta_saxpy_loop_prefix(
    ops: &mut crate::codegen::X64Asm,
    m: &TaSaxpyLoop,
    plan: &RegionPlan,
    int_proven: &rustc_hash::FxHashSet<u16>,
    ta_base: i32,
    after_loop: dynasmrt::DynamicLabel,
) {
    let k_h = xh(plan, m.k);
    let width_h = xh(plan, m.width);
    let scale_h = xh(plan, m.scale);
    let out_off = ta_base + 32 * m.out_pin as i32;
    let src_off = ta_base + 32 * m.src_pin as i32;
    let fallback = ops.new_dynamic_label();
    let no_overlap = ops.new_dynamic_label();
    let loop4 = ops.new_dynamic_label();
    let tail = ops.new_dynamic_label();
    let loop1 = ops.new_dynamic_label();
    let done_saxpy = ops.new_dynamic_label();

    // 1. Empty-trip check: if !(k < width) (including NaN), exit directly.
    dynasm!(ops
        ; ucomisd Rx(k_h), Rx(width_h)
        ; jae => after_loop
        ; jp => after_loop
    );
    emit_ta_int_check(ops, int_proven, m.k, k_h, 0, fallback);
    emit_ta_int_check(ops, int_proven, m.width, width_h, 8, fallback);
    match m.out_base {
        Some(b) => emit_ta_int_check(ops, int_proven, b, xh(plan, b), 16, fallback),
        None => dynasm!(ops ; mov QWORD [rsp + 16], 0),
    }
    match m.src_base {
        Some(b) => emit_ta_int_check(ops, int_proven, b, xh(plan, b), 24, fallback),
        None => dynasm!(ops ; mov QWORD [rsp + 24], 0),
    }
    // 2. Hoisted bounds checks: out_base + width <= out_len && src_base + width <= src_len.
    dynasm!(ops
        ; mov rax, [rsp + 16]
        ; add rax, [rsp + 8]
        ; cmp rax, [rsp + out_off + 16]
        ; ja => fallback
        ; mov rax, [rsp + 24]
        ; add rax, [rsp + 8]
        ; cmp rax, [rsp + src_off + 16]
        ; ja => fallback
    );
    // 3. Element pointers `rax` (out) and `rdx` (src), trip count `rcx = width - k`.
    dynasm!(ops
        ; mov rcx, [rsp + 16]
        ; add rcx, [rsp + 0]
        ; mov rax, [rsp + out_off + 8]
    );
    if m.out_kind == 7 {
        dynasm!(ops ; lea rax, [rax + rcx * 4]);
    } else {
        dynasm!(ops ; lea rax, [rax + rcx * 8]);
    }
    dynasm!(ops
        ; mov rcx, [rsp + 24]
        ; add rcx, [rsp + 0]
        ; mov rdx, [rsp + src_off + 8]
    );
    if m.src_kind == 7 {
        dynasm!(ops ; lea rdx, [rdx + rcx * 4]);
    } else {
        dynasm!(ops ; lea rdx, [rdx + rcx * 8]);
    }
    dynasm!(ops
        ; mov rcx, [rsp + 8]
        ; sub rcx, [rsp + 0]
    );
    let s_out = if m.out_kind == 7 { 4i32 } else { 8i32 };
    let s_src = if m.src_kind == 7 { 4i32 } else { 8i32 };
    // 4. Disjointness check (byte ranges [out, out + count*s_out) and [src, src + count*s_src)).
    dynasm!(ops
        ; mov [rsp + 0], rax
        ; mov [rsp + 8], rdx
        ; mov [rsp + 16], rcx
        ; mov rax, rcx
    );
    if m.out_kind == 7 {
        dynasm!(ops ; shl rax, 2);
    } else {
        dynasm!(ops ; shl rax, 3);
    }
    dynasm!(ops
        ; add rax, [rsp + 0]
        ; cmp rax, [rsp + 8]
        ; jbe => no_overlap
        ; mov rax, [rsp + 16]
    );
    if m.src_kind == 7 {
        dynasm!(ops ; shl rax, 2);
    } else {
        dynasm!(ops ; shl rax, 3);
    }
    dynasm!(ops
        ; add rax, [rsp + 8]
        ; cmp rax, [rsp + 0]
        ; ja => fallback
        ; => no_overlap
        ; mov rax, [rsp + 0]
        ; mov rdx, [rsp + 8]
        ; mov rcx, [rsp + 16]
    );
    let use_saxpy_fast = crate::vm::saxpy_avx_enabled();
    let has_avx = if use_saxpy_fast {
        use std::sync::atomic::{AtomicU8, Ordering};
        static HAS_AVX: AtomicU8 = AtomicU8::new(0);
        match HAS_AVX.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => {
                let d = crate::codegen::x86_has!("avx");
                HAS_AVX.store(if d { 2 } else { 1 }, Ordering::Relaxed);
                d
            }
        }
    } else {
        false
    };
    if use_saxpy_fast
        && has_avx
        && ((m.out_kind == 7 && m.src_kind == 7) || (m.out_kind == 8 && m.src_kind == 8))
    {
        let avx_done = ops.new_dynamic_label();
        dynasm!(ops
            ; cmp rcx, 4
            ; jb => tail
            // Store `scale` as a single 8-byte write and broadcast via 8B→8B
            // load (eliminating the two-8B-store -> 16B-load STLF stall).
            // Save `scale` before saving `xmm2` in case `scale_h == 2`.
            ; movsd [rsp + 16], Rx(scale_h)
            ; movdqu [rsp + 0], xmm2
            ; vbroadcastsd ymm2, QWORD [rsp + 16]
        );
        if m.out_kind == 7 && m.src_kind == 7 {
            let loop8 = ops.new_dynamic_label();
            let rem4 = ops.new_dynamic_label();
            dynasm!(ops
                ; cmp rcx, 8
                ; jb => rem4
                ; => loop8
                ; vcvtps2pd ymm1, OWORD [rdx]
                ; vmulpd ymm1, ymm1, ymm2
                ; vcvtps2pd ymm0, OWORD [rax]
                ; vaddpd ymm0, ymm0, ymm1
                ; vcvtpd2ps xmm0, ymm0
                ; vmovups OWORD [rax], xmm0
                ; vcvtps2pd ymm1, OWORD [rdx + 16]
                ; vmulpd ymm1, ymm1, ymm2
                ; vcvtps2pd ymm0, OWORD [rax + 16]
                ; vaddpd ymm0, ymm0, ymm1
                ; vcvtpd2ps xmm0, ymm0
                ; vmovups OWORD [rax + 16], xmm0
                ; add rax, 32
                ; add rdx, 32
                ; sub rcx, 8
                ; cmp rcx, 8
                ; jae => loop8
                ; => rem4
                ; cmp rcx, 4
                ; jb => avx_done
                ; vcvtps2pd ymm1, OWORD [rdx]
                ; vmulpd ymm1, ymm1, ymm2
                ; vcvtps2pd ymm0, OWORD [rax]
                ; vaddpd ymm0, ymm0, ymm1
                ; vcvtpd2ps xmm0, ymm0
                ; vmovups OWORD [rax], xmm0
                ; add rax, 16
                ; add rdx, 16
                ; sub rcx, 4
            );
        } else {
            dynasm!(ops
                ; => loop4
                ; vmovupd ymm1, YWORD [rdx]
                ; vmulpd ymm1, ymm1, ymm2
                ; vmovupd ymm0, YWORD [rax]
                ; vaddpd ymm0, ymm0, ymm1
                ; vmovupd YWORD [rax], ymm0
                ; add rax, 32
                ; add rdx, 32
                ; sub rcx, 4
                ; cmp rcx, 4
                ; jae => loop4
            );
        }
        dynasm!(ops
            ; => avx_done
            ; vzeroupper
            ; movdqu xmm2, [rsp + 0]
            ; => tail
            ; test rcx, rcx
            ; jz => done_saxpy
            ; => loop1
        );
    } else {
        if use_saxpy_fast {
            // Single 16-byte splat store avoids the 2×8B -> 16B STLF stall.
            dynasm!(ops
                ; movsd xmm0, Rx(scale_h)
                ; unpcklpd xmm0, xmm0
                ; movdqu [rsp + 0], xmm0
                ; cmp rcx, 4
                ; jb => tail
                ; => loop4
            );
        } else {
            // Legacy splat `scale` into 16-byte-aligned `[rsp + 0..16]`.
            dynasm!(ops
                ; movsd [rsp + 0], Rx(scale_h)
                ; movsd [rsp + 8], Rx(scale_h)
                ; cmp rcx, 4
                ; jb => tail
                ; => loop4
            );
        }
        if m.out_kind == 7 && m.src_kind == 7 {
            for pair in 0..2i32 {
                let off = pair * 8;
                dynasm!(ops
                    ; cvtps2pd xmm1, QWORD [rdx + off]
                    ; mulpd xmm1, [rsp + 0]
                    ; cvtps2pd xmm0, QWORD [rax + off]
                    ; addpd xmm0, xmm1
                    ; cvtpd2ps xmm0, xmm0
                    ; movsd QWORD [rax + off], xmm0
                );
            }
        } else if m.out_kind == 8 && m.src_kind == 8 {
            for pair in 0..2i32 {
                let off = pair * 16;
                dynasm!(ops
                    ; movupd xmm1, [rdx + off]
                    ; mulpd xmm1, [rsp + 0]
                    ; movupd xmm0, [rax + off]
                    ; addpd xmm0, xmm1
                    ; movupd [rax + off], xmm0
                );
            }
        } else {
            for lane in 0..4i32 {
                let oo = lane * s_out;
                let os = lane * s_src;
                if m.src_kind == 7 {
                    dynasm!(ops ; movss xmm1, [rdx + os] ; cvtss2sd xmm1, xmm1);
                } else {
                    dynasm!(ops ; movsd xmm1, [rdx + os]);
                }
                dynasm!(ops ; mulsd xmm1, Rx(scale_h));
                if m.out_kind == 7 {
                    dynasm!(ops
                        ; movss xmm0, [rax + oo]
                        ; cvtss2sd xmm0, xmm0
                        ; addsd xmm0, xmm1
                        ; cvtsd2ss xmm0, xmm0
                        ; movss [rax + oo], xmm0
                    );
                } else {
                    dynasm!(ops
                        ; movsd xmm0, [rax + oo]
                        ; addsd xmm0, xmm1
                        ; movsd [rax + oo], xmm0
                    );
                }
            }
        }
        dynasm!(ops
            ; add rax, 4 * s_out
            ; add rdx, 4 * s_src
            ; sub rcx, 4
            ; cmp rcx, 4
            ; jae => loop4
            ; => tail
            ; test rcx, rcx
            ; jz => done_saxpy
            ; => loop1
        );
    }
    if m.src_kind == 7 {
        dynasm!(ops ; movss xmm1, [rdx] ; cvtss2sd xmm1, xmm1);
    } else {
        dynasm!(ops ; movsd xmm1, [rdx]);
    }
    dynasm!(ops ; mulsd xmm1, Rx(scale_h));
    if m.out_kind == 7 {
        dynasm!(ops
            ; movss xmm0, [rax]
            ; cvtss2sd xmm0, xmm0
            ; addsd xmm0, xmm1
            ; cvtsd2ss xmm0, xmm0
            ; movss [rax], xmm0
        );
    } else {
        dynasm!(ops
            ; movsd xmm0, [rax]
            ; addsd xmm0, xmm1
            ; movsd [rax], xmm0
        );
    }
    dynasm!(ops
        ; add rax, s_out
        ; add rdx, s_src
        ; dec rcx
        ; jnz => loop1
        ; => done_saxpy
    );
    if let Some(pd) = m.prop_dst {
        dynasm!(ops
            ; mov rax, [rsp + src_off]
            ; mov [rbx + dreg(pd)], rax
        );
    }
    dynasm!(ops
        ; movaps Rx(k_h), Rx(width_h)
        ; jmp => after_loop
        ; => fallback
    );
}

/// Matched counted GBDT tree-ensemble loop:
/// ```js
/// for (let tree = 0; tree < trees; tree++) {
///   const offset = tree * internal;
///   let node = 0;
///   while (node < internal) {
///     const feature = splitFeatures[offset + node];
///     node = feature < 0 || features[row + feature] <= thresholds[offset + node]
///       ? 2 * node + 1 : 2 * node + 2;
///   }
///   sum += leaves[tree * leafCount + node - internal];
/// }
/// ```
struct GbdtTreeLoop {
    tree: u16,
    trees: u16,
    internal: u16,
    leaf_count: u16,
    row: u16,
    sum: u16,
    split_pin: usize,
    feat_pin: usize,
    feat_kind: u8,
    thr_pin: usize,
    leaves_pin: usize,
    exit_target: u32,
}

fn match_gbdt_tree_loop(
    proto: &FuncProto,
    ip: usize,
    end: usize,
    plan: &RegionPlan,
    ta_plan: &TaPinPlan,
) -> Option<GbdtTreeLoop> {
    let code = &proto.code;
    // Exact 30-instruction structure `ip..=ip+29` (`exit_target == ip + 30`).
    let exit_ip = ip + 30;
    if exit_ip - 1 > end {
        return None;
    }
    let Instr::JumpIfNotLt {
        a: tree,
        b: trees,
        target: exit_target,
    } = code[ip]
    else {
        return None;
    };
    if exit_target as usize != exit_ip {
        return None;
    }
    let loop_end = ip + 29;
    // ip+1: Mul(offset = tree * internal)
    let Instr::Mul { dst: offset, a: ma, b: mb } = code[ip + 1] else {
        return None;
    };
    let internal = if ma == tree {
        mb
    } else if mb == tree {
        ma
    } else {
        return None;
    };
    // ip+2: LoadInt(node = 0)
    let Instr::LoadInt { dst: node, val: 0 } = code[ip + 2] else {
        return None;
    };
    // ip+3: JumpIfNotLt(node < internal -> ip+23)
    let Instr::JumpIfNotLt {
        a: na,
        b: nb,
        target: inner_exit,
    } = code[ip + 3]
    else {
        return None;
    };
    if na != node || nb != internal || inner_exit as usize != ip + 23 {
        return None;
    }
    // ip+4: Add(idx1 = offset + node)
    let Instr::Add { dst: idx1, a: a1, b: b1 } = code[ip + 4] else {
        return None;
    };
    if !((a1 == offset && b1 == node) || (a1 == node && b1 == offset)) {
        return None;
    }
    // ip+5: GetIndex(feat_idx = splitFeatures[idx1])
    let Instr::GetIndex { dst: feat_idx, key: k1, .. } = code[ip + 5] else {
        return None;
    };
    if k1 != idx1 {
        return None;
    }
    let split_pin = *ta_plan.access.get(&(ip + 5))? as usize;
    if !plan.hoist_pins.contains(&(split_pin as u8)) || !is_arr_pin(ta_plan.pins[split_pin].kind) {
        return None;
    }
    // ip+6: LoadInt(z0 = 0), ip+7: Lt(cond = feat_idx < z0), ip+8: JumpIfTrue(cond -> ip+14)
    let Instr::LoadInt { dst: z0, val: 0 } = code[ip + 6] else {
        return None;
    };
    let Instr::Lt { dst: cond, a: lta, b: ltb } = code[ip + 7] else {
        return None;
    };
    if lta != feat_idx || ltb != z0 {
        return None;
    }
    let Instr::JumpIfTrue { cond: jc1, target: t1 } = code[ip + 8] else {
        return None;
    };
    if jc1 != cond || t1 as usize != ip + 14 {
        return None;
    }
    // ip+9: Add(idx2 = row + feat_idx)
    let Instr::Add { dst: idx2, a: a2, b: b2 } = code[ip + 9] else {
        return None;
    };
    let row = if a2 == feat_idx {
        b2
    } else if b2 == feat_idx {
        a2
    } else {
        return None;
    };
    // ip+10: GetIndex(feat_val = features[idx2])
    let Instr::GetIndex { dst: feat_val, key: k2, .. } = code[ip + 10] else {
        return None;
    };
    if k2 != idx2 {
        return None;
    }
    let feat_pin = *ta_plan.access.get(&(ip + 10))? as usize;
    if !plan.hoist_pins.contains(&(feat_pin as u8)) {
        return None;
    }
    let feat_kind = ta_plan.pins[feat_pin].kind;
    if feat_kind != 7 && feat_kind != 8 {
        return None;
    }
    // ip+11: Add(idx3 = offset + node)
    let Instr::Add { dst: idx3, a: a3, b: b3 } = code[ip + 11] else {
        return None;
    };
    if !((a3 == offset && b3 == node) || (a3 == node && b3 == offset)) {
        return None;
    }
    // ip+12: GetIndex(thr_val = thresholds[idx3])
    let Instr::GetIndex { dst: thr_val, key: k3, .. } = code[ip + 12] else {
        return None;
    };
    if k3 != idx3 {
        return None;
    }
    let thr_pin = *ta_plan.access.get(&(ip + 12))? as usize;
    if !plan.hoist_pins.contains(&(thr_pin as u8)) || !is_arr_pin(ta_plan.pins[thr_pin].kind) {
        return None;
    }
    // ip+13: Le(cond = feat_val <= thr_val), ip+14: JumpIfFalse(cond -> ip+19)
    let Instr::Le { dst: cond2, a: lea, b: leb } = code[ip + 13] else {
        return None;
    };
    if cond2 != cond || lea != feat_val || leb != thr_val {
        return None;
    }
    let Instr::JumpIfFalse { cond: jc2, target: t2 } = code[ip + 14] else {
        return None;
    };
    if jc2 != cond || t2 as usize != ip + 19 {
        return None;
    }
    // ip+15..18: node = 2 * node + 1; Jump(ip+22)
    let Instr::LoadInt { dst: c2a, val: 2 } = code[ip + 15] else {
        return None;
    };
    let Instr::Mul { dst: m2a, a: m2aa, b: m2ab } = code[ip + 16] else {
        return None;
    };
    if !((m2aa == c2a && m2ab == node) || (m2ab == c2a && m2aa == node)) {
        return None;
    }
    let Instr::AddInt { dst: ad1, a: aa1, imm: 1, .. } = code[ip + 17] else {
        return None;
    };
    if ad1 != node || aa1 != m2a {
        return None;
    }
    let Instr::Jump { target: j_latch } = code[ip + 18] else {
        return None;
    };
    if j_latch as usize != ip + 22 {
        return None;
    }
    // ip+19..22: node = 2 * node + 2; Jump(ip+3)
    let Instr::LoadInt { dst: c2b, val: 2 } = code[ip + 19] else {
        return None;
    };
    let Instr::Mul { dst: m2b, a: m2ba, b: m2bb } = code[ip + 20] else {
        return None;
    };
    if !((m2ba == c2b && m2bb == node) || (m2bb == c2b && m2ba == node)) {
        return None;
    }
    let Instr::AddInt { dst: ad2, a: aa2, imm: 2, .. } = code[ip + 21] else {
        return None;
    };
    if ad2 != node || aa2 != m2b {
        return None;
    }
    let Instr::Jump { target: j_inner } = code[ip + 22] else {
        return None;
    };
    if j_inner as usize != ip + 3 {
        return None;
    }
    // ip+23..29: sum += leaves[tree * leafCount + node - internal]; tree++; Jump(ip)
    let Instr::Mul { dst: tlc, a: lma, b: lmb } = code[ip + 23] else {
        return None;
    };
    let leaf_count = if lma == tree {
        lmb
    } else if lmb == tree {
        lma
    } else {
        return None;
    };
    let Instr::Add { dst: lsum, a: lsa, b: lsb } = code[ip + 24] else {
        return None;
    };
    if !((lsa == tlc && lsb == node) || (lsb == tlc && lsa == node)) {
        return None;
    }
    let Instr::Sub { dst: lidx, a: sba, b: sbb } = code[ip + 25] else {
        return None;
    };
    if sba != lsum || sbb != internal {
        return None;
    }
    let Instr::GetIndex { dst: leaf_val, key: lk, .. } = code[ip + 26] else {
        return None;
    };
    if lk != lidx {
        return None;
    }
    let leaves_pin = *ta_plan.access.get(&(ip + 26))? as usize;
    if !plan.hoist_pins.contains(&(leaves_pin as u8)) || !is_arr_pin(ta_plan.pins[leaves_pin].kind) {
        return None;
    }
    let Instr::Add { dst: sum, a: suma, b: sumb } = code[ip + 27] else {
        return None;
    };
    if !((suma == sum && sumb == leaf_val) || (sumb == sum && suma == leaf_val)) {
        return None;
    }
    let Instr::AddInt { dst: td, a: ta, imm: 1, .. } = code[ip + 28] else {
        return None;
    };
    if td != tree || ta != tree {
        return None;
    }
    let Instr::Jump { target: j_outer } = code[ip + 29] else {
        return None;
    };
    if j_outer as usize != ip {
        return None;
    }
    // Only the expected internal branch targets may be jump targets inside `ip+1..=loop_end`.
    for j in (ip + 1)..=loop_end {
        if plan.jump_targets.contains(&j)
            && !matches!(j - ip, 3 | 14 | 19 | 22 | 23)
        {
            return None;
        }
    }
    // All outer live regs must have distinct XMM homes and no write-through/split-recv aliasing.
    let live_regs = [tree, trees, internal, leaf_count, row, sum];
    let mut live_homes = [0u8; 6];
    for (k, &r) in live_regs.iter().enumerate() {
        live_homes[k] = match plan.reg_home.get(&r)? {
            Home::Xmm(h) => *h,
            _ => return None,
        };
    }
    if tree == sum
        || tree == trees
        || sum == trees
        || live_homes[0] == live_homes[5]
        || live_homes[0] == live_homes[1]
        || live_homes[5] == live_homes[1]
        || plan.write_through.contains(&tree)
        || plan.write_through.contains(&sum)
        || plan.split_recvs.contains(&tree)
        || plan.split_recvs.contains(&sum)
    {
        return None;
    }
    let temps = [
        offset, node, idx1, feat_idx, z0, cond, idx2, feat_val, idx3, thr_val, c2a, m2a, c2b, m2b,
        tlc, lsum, lidx, leaf_val,
    ];
    for &t in &temps {
        if live_regs.contains(&t) || plan.split_recvs.contains(&t) {
            return None;
        }
        // Each temp is defined before use on every iteration of `ip..=loop_end`.
        // Skipping writes to `t` in the GBDT prefix is sound iff `t` is dead at
        // `exit_ip` (no path from `exit_ip` reads `t` before overwriting it).
        if !reg_dead_at(proto, exit_ip, t) {
            return None;
        }
    }
    Some(GbdtTreeLoop {
        tree,
        trees,
        internal,
        leaf_count,
        row,
        sum,
        split_pin,
        feat_pin,
        feat_kind,
        thr_pin,
        leaves_pin,
        exit_target,
    })
}

/// True if register `reg` is provably dead at `start_ip` — i.e., no control-flow
/// path from `start_ip` reads `reg` before unconditionally overwriting it.
/// Fails closed on async/generator/eval/handler/fused ops.
fn reg_dead_at(proto: &FuncProto, start_ip: usize, reg: u16) -> bool {
    if proto.is_async
        || proto.is_generator
        || !proto.eval_sites.is_empty()
        || proto.arguments_reg == Some(reg)
        || proto.rest_reg == Some(reg)
        || proto.val_capture_regs.contains(&reg)
        || crate::codegen::proto_has_handler_ops(proto)
    {
        return false;
    }
    let code = &proto.code;
    let n = code.len();
    let mut visited = vec![false; n];
    let mut work = Vec::with_capacity(16);
    let mut uses = Vec::with_capacity(8);
    work.push(start_ip);
    while let Some(pc) = work.pop() {
        if pc >= n || visited[pc] {
            continue;
        }
        visited[pc] = true;
        let ins = &code[pc];
        uses.clear();
        crate::codegen::instr_uses_into(ins, &mut uses);
        if uses.contains(&reg) {
            return false;
        }
        if crate::codegen::writes_reg(ins) == Some(reg) {
            continue;
        }
        match *ins {
            Instr::Return { .. }
            | Instr::ReturnUndefined
            | Instr::Throw { .. }
            | Instr::TailCall { .. }
            | Instr::TailCallWithThis { .. } => {}
            Instr::Jump { target } => work.push(target as usize),
            Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => {
                work.push(pc + 1);
                work.push(target as usize);
            }
            Instr::Yield { .. }
            | Instr::YieldDelegate { .. }
            | Instr::Await { .. }
            | Instr::JumpFinally { .. }
            | Instr::PushHandler { .. }
            | Instr::PushFinally { .. }
            | Instr::EndFinally { .. }
            | Instr::FuseEqJump { .. }
            | Instr::FuseIntEqJump { .. }
            | Instr::FuseIntNeJump { .. }
            | Instr::FuseConstEqJump { .. }
            | Instr::FuseStrSwitch { .. }
            | Instr::FuseIntSwitch { .. }
            | Instr::FuseTypeOfJump { .. }
            | Instr::FuseNotJump { .. }
            | Instr::FuseNullJump { .. }
            | Instr::FuseIntCmpJump { .. }
            | Instr::FuseGlobalCmpJump { .. }
            | Instr::FuseAddIntJump { .. }
            | Instr::FusePopHandlerJump { .. }
            | Instr::FuseGlobalIntCmpJump { .. }
            | Instr::FuseGlobalIncJump { .. } => return false,
            _ => work.push(pc + 1),
        }
    }
    true
}

/// Emit a pure-prefix, branchless integer-register GBDT tree-ensemble loop
/// using only scratch `rax/rcx/rdx/xmm0/xmm1` and Win64 shadow `[rsp + 0..32]`.
/// Falls back mid-loop at tree boundary (`tree_h = current_tree`) if any array
/// element is non-numeric or out-of-bounds, preserving 100% JS bit-exactness.
fn emit_gbdt_tree_loop_prefix(
    ops: &mut crate::codegen::X64Asm,
    m: &GbdtTreeLoop,
    plan: &RegionPlan,
    int_proven: &rustc_hash::FxHashSet<u16>,
    ta_base: i32,
    after_loop: dynasmrt::DynamicLabel,
) {
    let tree_h = xh(plan, m.tree);
    let trees_h = xh(plan, m.trees);
    let internal_h = xh(plan, m.internal);
    let leaf_count_h = xh(plan, m.leaf_count);
    let row_h = xh(plan, m.row);
    let sum_h = xh(plan, m.sum);
    let split_off = ta_base + 32 * m.split_pin as i32;
    let feat_off = ta_base + 32 * m.feat_pin as i32;
    let thr_off = ta_base + 32 * m.thr_pin as i32;
    let leaves_off = ta_base + 32 * m.leaves_pin as i32;

    let fallback = ops.new_dynamic_label();
    let mid_fallback = ops.new_dynamic_label();
    let tree_loop = ops.new_dynamic_label();
    let node_loop = ops.new_dynamic_label();
    let take_left = ops.new_dynamic_label();
    let leaf_read = ops.new_dynamic_label();
    let sum_ok = ops.new_dynamic_label();

    // 1. Empty-trip check: if !(tree < trees) (including NaN), exit directly.
    dynasm!(ops
        ; ucomisd Rx(tree_h), Rx(trees_h)
        ; jae => after_loop
        ; jp => after_loop
    );
    // Helper: check exact non-negative integer <= 2^30 - 1, store 32-bit at `[rsp + slot]`
    // (or validate only when `slot < 0`).
    let emit_u30_check = |ops: &mut crate::codegen::X64Asm, reg: u16, h: u8, slot: i32| {
        dynasm!(ops
            ; cvttsd2si rax, Rx(h)
            ; cmp rax, 0x3FFF_FFFFi32
            ; ja => fallback
        );
        if !int_proven.contains(&reg) {
            dynasm!(ops
                ; cvtsi2sd xmm0, rax
                ; ucomisd xmm0, Rx(h)
                ; jne => fallback
                ; jp => fallback
            );
        }
        if slot >= 0 {
            dynasm!(ops ; mov DWORD [rsp + slot], eax);
        }
    };
    // Stack scratch `[rsp+0..24]` (Win64 shadow area):
    //   [rsp+0..4]   = tree (u32)
    //   [rsp+4..8]   = internal (u32)
    //   [rsp+8..12]  = row (u32)
    //   [rsp+12..16] = trees (u32)
    //   [rsp+16..20] = leaf_count (u32)
    emit_u30_check(ops, m.tree, tree_h, 0);
    emit_u30_check(ops, m.internal, internal_h, 4);
    emit_u30_check(ops, m.row, row_h, 8);
    emit_u30_check(ops, m.trees, trees_h, 12);
    emit_u30_check(ops, m.leaf_count, leaf_count_h, 16);
    // 2. Hoisted bounds & overflow checks (before pushing r8..r15 so `fallback` needs no pops):
    //    - internal >= 1, trees * internal <= split_len & thr_len & 2^30-1
    //    - row <= feat_len (so `feat_rem = feat_len - row` is exact unsigned)
    //    - internal < leaf_count && trees * leaf_count <= leaves_len
    //      (binary tree exit satisfies `0 <= node - internal <= internal < leaf_count`,
    //       proving every `leaves[tree * leaf_count + node - internal]` in bounds!)
    dynasm!(ops
        ; mov eax, DWORD [rsp + 4]        // internal
        ; test eax, eax
        ; jz => fallback
        ; mov ecx, DWORD [rsp + 12]       // trees
        ; imul rax, rcx                   // trees * internal (64-bit, exact)
        ; mov rdx, 0x3FFF_FFFFi32
        ; cmp rax, rdx
        ; ja => fallback
        ; cmp rax, [rsp + split_off + 16]
        ; ja => fallback
        ; cmp rax, [rsp + thr_off + 16]
        ; ja => fallback
        ; mov eax, DWORD [rsp + 8]        // row
        ; cmp rax, [rsp + feat_off + 16]
        ; ja => fallback
        ; mov eax, DWORD [rsp + 16]       // leaf_count
        ; cmp eax, DWORD [rsp + 4]        // require leaf_count > internal
        ; jbe => fallback
        ; imul rax, rcx                   // trees * leaf_count
        ; cmp rax, [rsp + leaves_off + 16]
        ; ja => fallback
    );
    if tree_kernel_2x_enabled() {
        // Pick two scratch XMMs disjoint from xmm0, xmm1, and `sum_h`.
        let mut scratch_xmms = [15u8, 14, 13, 12]
            .into_iter()
            .filter(|&x| x != sum_h);
        let x2 = scratch_xmms.next().expect("x2");
        let x3 = scratch_xmms.next().expect("x3");

        let pair_tree_loop = ops.new_dynamic_label();
        let pair_node_loop = ops.new_dynamic_label();
        let pair_exit_check = ops.new_dynamic_label();
        let pair_leaves = ops.new_dynamic_label();
        let single_tree_loop = ops.new_dynamic_label();
        let single_node_loop = ops.new_dynamic_label();
        let done_trees = ops.new_dynamic_label();
        let t0_done = ops.new_dynamic_label();
        let t0_left = ops.new_dynamic_label();
        let t0_thr_cold = ops.new_dynamic_label();
        let t0_thr_ok = ops.new_dynamic_label();
        let t1_done = ops.new_dynamic_label();
        let t1_left = ops.new_dynamic_label();
        let t1_thr_cold = ops.new_dynamic_label();
        let t1_thr_ok = ops.new_dynamic_label();
        let l0_cold = ops.new_dynamic_label();
        let l0_ok = ops.new_dynamic_label();
        let l1_cold = ops.new_dynamic_label();
        let l1_ok = ops.new_dynamic_label();
        let s_done = ops.new_dynamic_label();
        let s_left = ops.new_dynamic_label();
        let s_thr_cold = ops.new_dynamic_label();
        let s_thr_ok = ops.new_dynamic_label();
        let s_leaf_cold = ops.new_dynamic_label();
        let s_leaf_ok = ops.new_dynamic_label();
        let finish_t0 = ops.new_dynamic_label();
        let finish_t1 = ops.new_dynamic_label();

        // Save 11 GPRs (88B) + 40B local scratch (x2 at +0, x3 at +16) = 128B (16B-aligned).
        dynasm!(ops
            ; push rbx
            ; push rsi
            ; push rdi
            ; push r8
            ; push r9
            ; push r10
            ; push r11
            ; push r12
            ; push r13
            ; push r14
            ; push r15
            ; sub rsp, 40
            ; movdqu [rsp + 0], Rx(x2)
            ; movdqu [rsp + 16], Rx(x3)
            ; mov r12d, DWORD [rsp + 4 + 128]   // internal
            ; mov eax, DWORD [rsp + 0 + 128]    // tree
            ; mov r14d, DWORD [rsp + 12 + 128]  // trees
            ; sub r14d, eax                     // trees_rem >= 1
            ; mov rcx, rax
            ; imul rcx, r12
            ; shl rcx, 3                        // tree * internal * 8
            ; mov r9, [rsp + split_off + 8 + 128]
            ; add r9, rcx
            ; mov r10, [rsp + thr_off + 8 + 128]
            ; add r10, rcx
            ; shl r12, 3                        // r12 = split_stride = internal * 8
            ; mov r15d, DWORD [rsp + 16 + 128]  // leaf_count
            ; mov rcx, rax
            ; imul rcx, r15
            ; shl rcx, 3                        // tree * leaf_count * 8
            ; mov r13, [rsp + leaves_off + 8 + 128]
            ; add r13, rcx
            ; shl r15, 3                        // r15 = leaf_stride = leaf_count * 8
            ; mov edx, DWORD [rsp + 8 + 128]    // row
            ; mov r11, [rsp + feat_off + 16 + 128]
            ; sub r11, rdx                      // feat_rem = feat_len - row
            ; mov r8, [rsp + feat_off + 8 + 128]
        );
        if m.feat_kind == 7 {
            dynasm!(ops ; lea r8, [r8 + rdx * 4]);
        } else {
            dynasm!(ops ; lea r8, [r8 + rdx * 8]);
        }
        // 3.0. 4-way lockstep complete-tree loop (`internal = 2^d - 1`, `trees_rem >= 4`).
        //      Every tree takes exactly `d` steps (zero per-step `cmp node, internal` exit
        //      checks or finish_t0/t1 divergence), `split < 0` skips both feature and threshold
        //      loads, integer thresholds/leaves decode out-of-line (avoiding GPR<->XMM crossings
        //      on the common f64 path), and `cmovb` selects next node in one cycle.
        //      Leaves are validated before modifying `sum_h` and summed in exact left-to-right
        //      tree order `(((sum + l0) + l1) + l2) + l3`.
        if tree_kernel_4x_enabled() {
            let skip_quad = ops.new_dynamic_label();
            let quad_tree_loop = ops.new_dynamic_label();
            let quad_node_loop = ops.new_dynamic_label();
            let quad_mid_fallback = ops.new_dynamic_label();
            let q_left = [
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
            ];
            let q_thr_cold = [
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
            ];
            let q_thr_ok = [
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
            ];
            let q_done = [
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
            ];
            let ql_cold = [
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
            ];
            let ql_ok = [
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
                ops.new_dynamic_label(),
            ];
            dynasm!(ops
                ; cmp r14d, 4
                ; jb => skip_quad
                ; mov eax, DWORD [rsp + 4 + 128]   // internal (>= 1)
                ; lea ecx, [rax + 1]
                ; test eax, ecx                    // complete binary tree iff internal & (internal + 1) == 0
                ; jnz => skip_quad
                ; bsf ecx, ecx                     // exact tree depth d >= 1
                // Extra 64B frame (`push rbp` 8B + `sub rsp, 56` = 64B, keeps 16B alignment):
                //   [rsp +  0] = split_base_3    [rsp +  8] = thr_base_3
                //   [rsp + 16] = depth_rem (u32) [rsp + 20] = depth (u32)
                //   [rsp + 24] = split_stride    [rsp + 32] = leaf_stride
                //   [rsp + 40] = leaves_ptr      [rsp + 48] = trees_rem (u32)
                ; push rbp
                ; sub rsp, 56
                ; mov DWORD [rsp + 20], ecx
                ; mov [rsp + 24], r12
                ; mov [rsp + 32], r15
                ; mov [rsp + 40], r13
                ; mov DWORD [rsp + 48], r14d
                ; lea rax, [r9 + r12]              // split_base_1
                ; lea rdx, [r10 + r12]             // thr_base_1
                ; lea r14, [rax + r12]             // split_base_2
                ; lea r15, [rdx + r12]             // thr_base_2
                ; lea rcx, [r14 + r12]             // split_base_3
                ; mov [rsp + 0], rcx
                ; lea rcx, [r15 + r12]             // thr_base_3
                ; mov [rsp + 8], rcx
                ; mov r12, rax
                ; mov r13, rdx
                ; => quad_tree_loop
                ; mov ebx, DWORD [rsp + 20]        // ebx = depth_rem (zero stack RMW in inner loop!)
                ; xor eax, eax                     // node0_b = 0
                ; xor esi, esi                     // node1_b = 0
                ; xor edi, edi                     // node2_b = 0
                ; xor ebp, ebp                     // node3_b = 0
                ; => quad_node_loop
            );
            let emit_quad_step = |ops: &mut crate::codegen::X64Asm,
                                  lane: usize,
                                  node_reg: u8,
                                  sp_reg: Option<u8>,
                                  th_reg: Option<u8>,
                                  xf: u8,
                                  xt: u8| {
                if let Some(sr) = sp_reg {
                    dynasm!(ops ; mov rcx, [Rq(sr) + Rq(node_reg)]);
                } else {
                    dynasm!(ops
                        ; mov rcx, [rsp + 0]
                        ; mov rcx, [rcx + Rq(node_reg)]
                    );
                }
                dynasm!(ops
                    ; mov rdx, rcx
                    ; shr rdx, 48
                    ; cmp edx, INT_TAG_HI as i32
                    ; jne => quad_mid_fallback
                    ; movsxd rcx, ecx
                    ; test ecx, ecx
                    ; js => q_left[lane]
                    ; cmp rcx, r11
                    ; jae => quad_mid_fallback
                );
                if m.feat_kind == 7 {
                    dynasm!(ops
                        ; movss Rx(xf), [r8 + rcx * 4]
                        ; cvtss2sd Rx(xf), Rx(xf)
                    );
                } else {
                    dynasm!(ops ; movsd Rx(xf), [r8 + rcx * 8]);
                }
                if let Some(tr) = th_reg {
                    dynasm!(ops ; mov rcx, [Rq(tr) + Rq(node_reg)]);
                } else {
                    dynasm!(ops
                        ; mov rcx, [rsp + 8]
                        ; mov rcx, [rcx + Rq(node_reg)]
                    );
                }
                dynasm!(ops
                    ; mov rdx, rcx
                    ; shr rdx, 48
                    ; sub edx, INT_TAG_HI as i32
                    ; cmp edx, 4
                    ; jbe => q_thr_cold[lane]
                    ; movq Rx(xt), rcx
                    ; => q_thr_ok[lane]
                    ; ucomisd Rx(xt), Rx(xf)
                    ; lea rdx, [Rq(node_reg) + Rq(node_reg) + 16]
                    ; lea Rq(node_reg), [Rq(node_reg) + Rq(node_reg) + 8]
                    ; cmovb Rq(node_reg), rdx
                    ; => q_done[lane]
                );
            };
            // GPR encodings: rax=0, rbp=5, rsi=6, rdi=7, r9=9, r10=10, r12=12, r13=13, r14=14, r15=15.
            emit_quad_step(ops, 0, 0, Some(9), Some(10), 0, 1);
            emit_quad_step(ops, 1, 6, Some(12), Some(13), x2, x3);
            emit_quad_step(ops, 2, 7, Some(14), Some(15), 0, 1);
            emit_quad_step(ops, 3, 5, None, None, x2, x3);
            dynasm!(ops
                ; dec ebx
                ; jnz => quad_node_loop
                // Validate and decode all 4 leaves BEFORE updating `sum_h`.
                ; mov rbx, [rsp + 24]              // split_stride
                ; sub rax, rbx
                ; sub rsi, rbx
                ; sub rdi, rbx
                ; sub rbp, rbx
                ; mov rbx, [rsp + 40]              // leaves_ptr
            );
            let emit_quad_leaf = |ops: &mut crate::codegen::X64Asm,
                                  lane: usize,
                                  node_reg: u8,
                                  dst_x: u8| {
                dynasm!(ops
                    ; mov rcx, [rbx + Rq(node_reg)]
                    ; mov rdx, rcx
                    ; shr rdx, 48
                    ; sub edx, INT_TAG_HI as i32
                    ; cmp edx, 4
                    ; jbe => ql_cold[lane]
                    ; movq Rx(dst_x), rcx
                    ; => ql_ok[lane]
                );
            };
            emit_quad_leaf(ops, 0, 0, 0);
            dynasm!(ops ; add rbx, [rsp + 32]);
            emit_quad_leaf(ops, 1, 6, 1);
            dynasm!(ops ; add rbx, [rsp + 32]);
            emit_quad_leaf(ops, 2, 7, x2);
            dynasm!(ops ; add rbx, [rsp + 32]);
            emit_quad_leaf(ops, 3, 5, x3);
            dynasm!(ops
                ; add rbx, [rsp + 32]
                ; mov [rsp + 40], rbx
                ; addsd Rx(sum_h), xmm0
                ; addsd Rx(sum_h), xmm1
                ; addsd Rx(sum_h), Rx(x2)
                ; addsd Rx(sum_h), Rx(x3)
                ; mov rcx, [rsp + 24]
                ; shl rcx, 2                       // 4 * split_stride
                ; add r9, rcx
                ; add r10, rcx
                ; add r12, rcx
                ; add r13, rcx
                ; add r14, rcx
                ; add r15, rcx
                ; add [rsp + 0], rcx
                ; add [rsp + 8], rcx
                ; mov eax, DWORD [rsp + 48]
                ; sub eax, 4
                ; mov DWORD [rsp + 48], eax
                ; cmp eax, 4
                ; jae => quad_tree_loop
                // Restore 2-way/1-way loop invariants for remainder `0..=3`.
                ; mov r12, [rsp + 24]
                ; mov r15, [rsp + 32]
                ; mov r13, [rsp + 40]
                ; mov r14d, eax
                ; add rsp, 56
                ; pop rbp
                ; test r14d, r14d
                ; jz => done_trees
                ; jmp => skip_quad
            );
            // Out-of-line cold tails for negative split features and integer thresholds/leaves.
            for (lane, (node_reg, xt)) in [(0u8, 1u8), (6, x3), (7, 1), (5, x3)].into_iter().enumerate() {
                dynasm!(ops
                    ; => q_left[lane]
                    ; lea Rq(node_reg), [Rq(node_reg) + Rq(node_reg) + 8]
                    ; jmp => q_done[lane]
                    ; => q_thr_cold[lane]
                    ; test edx, edx
                    ; jnz => quad_mid_fallback
                    ; cvtsi2sd Rx(xt), ecx
                    ; jmp => q_thr_ok[lane]
                );
            }
            for (lane, dst_x) in [0u8, 1, x2, x3].into_iter().enumerate() {
                dynasm!(ops
                    ; => ql_cold[lane]
                    ; test edx, edx
                    ; jnz => quad_mid_fallback
                    ; cvtsi2sd Rx(dst_x), ecx
                    ; jmp => ql_ok[lane]
                );
            }
            dynasm!(ops
                ; => quad_mid_fallback
                ; mov r14d, DWORD [rsp + 48]
                ; add rsp, 56
                ; pop rbp
                ; jmp => mid_fallback
                ; => skip_quad
            );
        }
        dynasm!(ops
            ; cmp r14d, 2
            ; jb => single_tree_loop
            ; lea rbx, [r9 + r12]               // split_cur_1 = split_cur + split_stride
            ; lea rdi, [r10 + r12]              // thr_cur_1   = thr_cur   + split_stride
            // 3a. 2-way ILP tree loop (trees t and t+1 walked concurrently; sum updated in exact order).
            ; => pair_tree_loop
            ; xor eax, eax                      // node0_b = 0
            ; xor esi, esi                      // node1_b = 0
            ; => pair_node_loop
            // --- Tree 0 step ---
            ; mov rcx, [r9 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; cmp edx, INT_TAG_HI as i32
            ; jne => mid_fallback
            ; movsxd rcx, ecx
            ; test ecx, ecx
            ; js => t0_left
            ; cmp rcx, r11
            ; jae => mid_fallback
        );
        if m.feat_kind == 7 {
            dynasm!(ops
                ; movss xmm0, [r8 + rcx * 4]
                ; cvtss2sd xmm0, xmm0
            );
        } else {
            dynasm!(ops ; movsd xmm0, [r8 + rcx * 8]);
        }
        dynasm!(ops
            ; mov rcx, [r10 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe => t0_thr_cold
            ; movq xmm1, rcx
            ; => t0_thr_ok
            ; ucomisd xmm1, xmm0
            ; setb cl
            ; movzx ecx, cl
            ; lea rax, [rax + rax + 8]
            ; lea rax, [rax + rcx * 8]
            ; => t0_done
            // --- Tree 1 step (independent data chain for OoO ILP) ---
            ; mov rcx, [rbx + rsi]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; cmp edx, INT_TAG_HI as i32
            ; jne => mid_fallback
            ; movsxd rcx, ecx
            ; test ecx, ecx
            ; js => t1_left
            ; cmp rcx, r11
            ; jae => mid_fallback
        );
        if m.feat_kind == 7 {
            dynasm!(ops
                ; movss Rx(x2), [r8 + rcx * 4]
                ; cvtss2sd Rx(x2), Rx(x2)
            );
        } else {
            dynasm!(ops ; movsd Rx(x2), [r8 + rcx * 8]);
        }
        dynasm!(ops
            ; mov rcx, [rdi + rsi]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe => t1_thr_cold
            ; movq Rx(x3), rcx
            ; => t1_thr_ok
            ; ucomisd Rx(x3), Rx(x2)
            ; setb cl
            ; movzx ecx, cl
            ; lea rsi, [rsi + rsi + 8]
            ; lea rsi, [rsi + rcx * 8]
            ; => t1_done
            ; cmp rax, r12
            ; jae => pair_exit_check
            ; cmp rsi, r12
            ; jb => pair_node_loop
            ; jmp => finish_t0
            ; => pair_exit_check
            ; cmp rsi, r12
            ; jb => finish_t1
            // Both trees finished: validate BOTH leaves before touching sum_h.
            ; => pair_leaves
            ; sub rax, r12
            ; mov rcx, [r13 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe => l0_cold
            ; movq xmm0, rcx
            ; => l0_ok
            ; sub rsi, r12
            ; add rsi, r15
            ; mov rcx, [r13 + rsi]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe => l1_cold
            ; movq Rx(x2), rcx
            ; => l1_ok
            ; addsd Rx(sum_h), xmm0
            ; addsd Rx(sum_h), Rx(x2)
            ; lea rcx, [r12 * 2]
            ; add r9, rcx
            ; add r10, rcx
            ; add rbx, rcx
            ; add rdi, rcx
            ; lea rcx, [r15 * 2]
            ; add r13, rcx
            ; sub r14d, 2
            ; cmp r14d, 2
            ; jae => pair_tree_loop
            ; test r14d, r14d
            ; jz => done_trees
            // 3b. Odd final tree (r14d == 1).
            ; => single_tree_loop
            ; xor eax, eax
            ; => single_node_loop
            ; mov rcx, [r9 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; cmp edx, INT_TAG_HI as i32
            ; jne => mid_fallback
            ; movsxd rcx, ecx
            ; test ecx, ecx
            ; js => s_left
            ; cmp rcx, r11
            ; jae => mid_fallback
        );
        if m.feat_kind == 7 {
            dynasm!(ops
                ; movss xmm0, [r8 + rcx * 4]
                ; cvtss2sd xmm0, xmm0
            );
        } else {
            dynasm!(ops ; movsd xmm0, [r8 + rcx * 8]);
        }
        dynasm!(ops
            ; mov rcx, [r10 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe => s_thr_cold
            ; movq xmm1, rcx
            ; => s_thr_ok
            ; ucomisd xmm1, xmm0
            ; setb cl
            ; movzx ecx, cl
            ; lea rax, [rax + rax + 8]
            ; lea rax, [rax + rcx * 8]
            ; => s_done
            ; cmp rax, r12
            ; jb => single_node_loop
            ; sub rax, r12
            ; mov rcx, [r13 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe => s_leaf_cold
            ; movq xmm0, rcx
            ; => s_leaf_ok
            ; addsd Rx(sum_h), xmm0
            ; add r9, r12
            ; add r10, r12
            ; add r13, r15
            ; dec r14d
            ; jnz => single_tree_loop
            ; => done_trees
            ; movdqu Rx(x2), [rsp + 0]
            ; movdqu Rx(x3), [rsp + 16]
            ; add rsp, 40
            ; pop r15
            ; pop r14
            ; pop r13
            ; pop r12
            ; pop r11
            ; pop r10
            ; pop r9
            ; pop r8
            ; pop rdi
            ; pop rsi
            ; pop rbx
            ; ucomisd Rx(sum_h), Rx(sum_h)
            ; jnp => sum_ok
            ; mov rax, QWORD QNAN_BITS as i64
            ; movq Rx(sum_h), rax
            ; => sum_ok
            ; movaps Rx(tree_h), Rx(trees_h)
            ; jmp => after_loop
            // Out-of-line cold tails (int thresholds/leaves, feature < 0, non-pow2 tails).
            ; => t0_left
            ; lea rax, [rax + rax + 8]
            ; jmp => t0_done
            ; => t1_left
            ; lea rsi, [rsi + rsi + 8]
            ; jmp => t1_done
            ; => t0_thr_cold
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd xmm1, ecx
            ; jmp => t0_thr_ok
            ; => t1_thr_cold
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd Rx(x3), ecx
            ; jmp => t1_thr_ok
            ; => l0_cold
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd xmm0, ecx
            ; jmp => l0_ok
            ; => l1_cold
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd Rx(x2), ecx
            ; jmp => l1_ok
            ; => s_left
            ; lea rax, [rax + rax + 8]
            ; jmp => s_done
            ; => s_thr_cold
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd xmm1, ecx
            ; jmp => s_thr_ok
            ; => s_leaf_cold
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd xmm0, ecx
            ; jmp => s_leaf_ok
            // Non-power-of-two internal tail: finish tree 0 (`rax < r12`) while `rsi >= r12`.
            ; => finish_t0
            ; mov rcx, [r9 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; cmp edx, INT_TAG_HI as i32
            ; jne => mid_fallback
            ; movsxd rcx, ecx
            ; test ecx, ecx
            ; js > f0_left
            ; cmp rcx, r11
            ; jae => mid_fallback
        );
        if m.feat_kind == 7 {
            dynasm!(ops
                ; movss xmm0, [r8 + rcx * 4]
                ; cvtss2sd xmm0, xmm0
            );
        } else {
            dynasm!(ops ; movsd xmm0, [r8 + rcx * 8]);
        }
        dynasm!(ops
            ; mov rcx, [r10 + rax]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe > f0_thr_int
            ; movq xmm1, rcx
            ; jmp > f0_cmp
            ; f0_thr_int:
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd xmm1, ecx
            ; f0_cmp:
            ; ucomisd xmm1, xmm0
            ; setb cl
            ; movzx ecx, cl
            ; lea rax, [rax + rax + 8]
            ; lea rax, [rax + rcx * 8]
            ; cmp rax, r12
            ; jb => finish_t0
            ; jmp => pair_leaves
            ; f0_left:
            ; lea rax, [rax + rax + 8]
            ; cmp rax, r12
            ; jb => finish_t0
            ; jmp => pair_leaves
            // Non-power-of-two internal tail: finish tree 1 (`rsi < r12`) while `rax >= r12`.
            ; => finish_t1
            ; mov rcx, [rbx + rsi]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; cmp edx, INT_TAG_HI as i32
            ; jne => mid_fallback
            ; movsxd rcx, ecx
            ; test ecx, ecx
            ; js > f1_left
            ; cmp rcx, r11
            ; jae => mid_fallback
        );
        if m.feat_kind == 7 {
            dynasm!(ops
                ; movss Rx(x2), [r8 + rcx * 4]
                ; cvtss2sd Rx(x2), Rx(x2)
            );
        } else {
            dynasm!(ops ; movsd Rx(x2), [r8 + rcx * 8]);
        }
        dynasm!(ops
            ; mov rcx, [rdi + rsi]
            ; mov rdx, rcx
            ; shr rdx, 48
            ; sub edx, INT_TAG_HI as i32
            ; cmp edx, 4
            ; jbe > f1_thr_int
            ; movq Rx(x3), rcx
            ; jmp > f1_cmp
            ; f1_thr_int:
            ; test edx, edx
            ; jnz => mid_fallback
            ; cvtsi2sd Rx(x3), ecx
            ; f1_cmp:
            ; ucomisd Rx(x3), Rx(x2)
            ; setb cl
            ; movzx ecx, cl
            ; lea rsi, [rsi + rsi + 8]
            ; lea rsi, [rsi + rcx * 8]
            ; cmp rsi, r12
            ; jb => finish_t1
            ; jmp => pair_leaves
            ; f1_left:
            ; lea rsi, [rsi + rsi + 8]
            ; cmp rsi, r12
            ; jb => finish_t1
            ; jmp => pair_leaves
            ; => mid_fallback
            ; mov eax, DWORD [rsp + 12 + 128]
            ; sub eax, r14d
            ; movdqu Rx(x2), [rsp + 0]
            ; movdqu Rx(x3), [rsp + 16]
            ; add rsp, 40
            ; pop r15
            ; pop r14
            ; pop r13
            ; pop r12
            ; pop r11
            ; pop r10
            ; pop r9
            ; pop r8
            ; pop rdi
            ; pop rsi
            ; pop rbx
            ; cvtsi2sd Rx(tree_h), rax
            ; => fallback
        );
        return;
    }
    dynasm!(ops
        // Save r8..r15 (8 × 8B = 64B, preserving 16B stack alignment) and keep
        // all 8 loop invariants in GPRs (zero stack loads inside node_loop/tree_loop):
        //   r8  = feat_row_ptr = feat_ptr + row * elem_size
        //   r9  = split_cur    = split_ptr + tree * internal * 8
        //   r10 = thr_cur      = thr_ptr   + tree * internal * 8
        //   r11 = feat_rem     = feat_len - row
        //   r12 = internal     (u64)
        //   r13 = leaves_cur   = leaves_ptr + tree * leaf_count * 8
        //   r14 = trees_rem    = trees - tree (u32 countdown >= 1)
        //   r15 = leaf_stride  = leaf_count * 8 (u64)
        ; push r8
        ; push r9
        ; push r10
        ; push r11
        ; push r12
        ; push r13
        ; push r14
        ; push r15
        ; mov r12d, DWORD [rsp + 4 + 64]  // internal (zero-extended)
        ; mov eax, DWORD [rsp + 0 + 64]   // tree
        ; mov r14d, DWORD [rsp + 12 + 64] // trees
        ; sub r14d, eax                   // trees_rem = trees - tree >= 1
        ; mov rcx, rax
        ; imul rcx, r12
        ; shl rcx, 3                      // tree * internal * 8
        ; mov r9, [rsp + split_off + 8 + 64]
        ; add r9, rcx
        ; mov r10, [rsp + thr_off + 8 + 64]
        ; add r10, rcx
        ; mov r15d, DWORD [rsp + 16 + 64] // leaf_count (zero-extended)
        ; mov rcx, rax
        ; imul rcx, r15
        ; shl rcx, 3                      // tree * leaf_count * 8
        ; mov r13, [rsp + leaves_off + 8 + 64]
        ; add r13, rcx
        ; shl r15, 3                      // leaf_stride = leaf_count * 8
        ; mov edx, DWORD [rsp + 8 + 64]   // row (zero-extended)
        ; mov r11, [rsp + feat_off + 16 + 64]
        ; sub r11, rdx                    // feat_rem = feat_len - row
        ; mov r8, [rsp + feat_off + 8 + 64]
    );
    if m.feat_kind == 7 {
        dynasm!(ops ; lea r8, [r8 + rdx * 4]);
    } else {
        dynasm!(ops ; lea r8, [r8 + rdx * 8]);
    }
    // 3. Outer tree loop: `for (trees_rem; trees_rem > 0; trees_rem--)`.
    dynasm!(ops
        ; => tree_loop
        ; xor eax, eax                    // node = 0
        ; => node_loop
        // Load splitFeatures[offset + node] directly via `r9` (`split_cur`).
        ; mov rcx, [r9 + rax * 8]
        ; mov rdx, rcx
        ; shr rdx, 48
        ; cmp edx, INT_TAG_HI as i32
        ; jne => mid_fallback
        ; movsxd rcx, ecx                 // feature = i32 (sign-extended)
        ; test ecx, ecx
        ; js => take_left
        // feature >= 0: load features[row + feature] via `r8` (`feat_row_ptr`) & `r11` (`feat_rem`).
        ; cmp rcx, r11
        ; jae => mid_fallback
    );
    if m.feat_kind == 7 {
        dynasm!(ops
            ; movss xmm0, [r8 + rcx * 4]
            ; cvtss2sd xmm0, xmm0
        );
    } else {
        dynasm!(ops ; movsd xmm0, [r8 + rcx * 8]);
    }
    // Load thresholds[offset + node] directly via `r10` (`thr_cur`) into xmm1.
    dynasm!(ops
        ; mov rcx, [r10 + rax * 8]
        ; mov rdx, rcx
        ; shr rdx, 48
        ; cmp edx, INT_TAG_HI as i32
        ; je > thr_is_int
        ; sub edx, (INT_TAG_HI + 1) as i32
        ; cmp edx, 3
        ; jbe => mid_fallback
        ; movq xmm1, rcx
        ; jmp > thr_ready
        ; thr_is_int:
        ; cvtsi2sd xmm1, ecx
        ; thr_ready:
        // Branchless split: ucomisd(thresh, feat) sets CF=1 iff feat > thresh OR either NaN!
        ; ucomisd xmm1, xmm0
        ; setb cl
        ; movzx ecx, cl
        ; lea rax, [rax + rax + 1]
        ; add rax, rcx
        ; cmp rax, r12
        ; jb => node_loop
        ; jmp => leaf_read
        ; => take_left
        ; lea rax, [rax + rax + 1]
        ; cmp rax, r12
        ; jb => node_loop
        // 4. Leaf read: leaves[tree * leafCount + (node - internal)] (bounds hoisted in prologue).
        ; => leaf_read
        ; sub rax, r12
        ; mov rax, [r13 + rax * 8]
    );
    emit_box_to_home(ops, 0, mid_fallback);
    dynasm!(ops
        ; addsd Rx(sum_h), xmm0
        // Advance split_cur, thr_cur, leaves_cur and decrement trees_rem.
        ; lea rcx, [r12 * 8]
        ; add r9, rcx
        ; add r10, rcx
        ; add r13, r15
        ; dec r14d
        ; jnz => tree_loop
        ; pop r15
        ; pop r14
        ; pop r13
        ; pop r12
        ; pop r11
        ; pop r10
        ; pop r9
        ; pop r8
        // Canonicalize sum once if any leaf produced NaN.
        ; ucomisd Rx(sum_h), Rx(sum_h)
        ; jnp => sum_ok
        ; mov rax, QWORD QNAN_BITS as i64
        ; movq Rx(sum_h), rax
        ; => sum_ok
        ; movaps Rx(tree_h), Rx(trees_h)
        ; jmp => after_loop
        ; => mid_fallback
        // Recover exact current tree = trees - trees_rem before restoring r8..r15.
        ; mov eax, DWORD [rsp + 12 + 64]
        ; sub eax, r14d
        ; pop r15
        ; pop r14
        ; pop r13
        ; pop r12
        ; pop r11
        ; pop r10
        ; pop r9
        ; pop r8
        ; cvtsi2sd Rx(tree_h), rax
        ; => fallback
    );
}

/// Argument block passed to [`jit_ta_gemv_f32`] on the stack.
#[repr(C)]
struct TaGemvArgs {
    w_ptr: *const f32,
    x_ptr: *const f32,
    out_ptr: *mut f32,
    bias_ptr: *const u8,
    n_rows: usize,
    cols: usize,
    /// `0` = zero bias, `1` = boxed `Value` array, `7` = `Float32Array`, `8` = `Float64Array`.
    bias_kind: u32,
    _pad: u32,
}

#[inline(always)]
fn gemv_ranges_overlap(a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> bool {
    let a_end = a_start.saturating_add(a_len);
    let b_end = b_start.saturating_add(b_len);
    a_start < b_end && b_start < a_end
}

#[inline(always)]
unsafe fn gemv_load_bias(bias_ptr: *const u8, bias_kind: u32, r: usize) -> f64 {
    match bias_kind {
        0 => 0.0,
        1 => unsafe { (*(bias_ptr as *const Value).add(r)).as_number_f64() },
        7 => unsafe { *(bias_ptr as *const f32).add(r) as f64 },
        8 => unsafe { *(bias_ptr as *const f64).add(r) },
        _ => 0.0,
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
#[inline]
unsafe fn gemv_tile4x4_add_xc(
    acc: core::arch::x86_64::__m256d,
    base: *const f32,
    cols: usize,
    xc0: core::arch::x86_64::__m256d,
    xc1: core::arch::x86_64::__m256d,
    xc2: core::arch::x86_64::__m256d,
    xc3: core::arch::x86_64::__m256d,
) -> core::arch::x86_64::__m256d {
    use core::arch::x86_64::*;
    let a0 = unsafe { _mm_loadu_ps(base) };
    let a1 = unsafe { _mm_loadu_ps(base.add(cols)) };
    let a2 = unsafe { _mm_loadu_ps(base.add(cols * 2)) };
    let a3 = unsafe { _mm_loadu_ps(base.add(cols * 3)) };
    let t0 = _mm_unpacklo_ps(a0, a1);
    let t1 = _mm_unpacklo_ps(a2, a3);
    let t2 = _mm_unpackhi_ps(a0, a1);
    let t3 = _mm_unpackhi_ps(a2, a3);
    let acc = _mm256_add_pd(acc, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(t0, t1)), xc0));
    let acc = _mm256_add_pd(acc, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(t1, t0)), xc1));
    let acc = _mm256_add_pd(acc, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(t2, t3)), xc2));
    _mm256_add_pd(acc, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(t3, t2)), xc3))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
#[inline]
unsafe fn gemv_tile4x1_add_f64(
    acc: core::arch::x86_64::__m256d,
    base: *const f32,
    cols: usize,
    xc: core::arch::x86_64::__m256d,
) -> core::arch::x86_64::__m256d {
    use core::arch::x86_64::*;
    let v = unsafe { _mm_set_ps(*base.add(cols * 3), *base.add(cols * 2), *base.add(cols), *base) };
    _mm256_add_pd(acc, _mm256_mul_pd(_mm256_cvtps_pd(v), xc))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
#[inline]
unsafe fn gemv_load_bias4(bias_ptr: *const u8, bias_kind: u32, r: usize) -> core::arch::x86_64::__m256d {
    unsafe {
        core::arch::x86_64::_mm256_set_pd(
            gemv_load_bias(bias_ptr, bias_kind, r + 3),
            gemv_load_bias(bias_ptr, bias_kind, r + 2),
            gemv_load_bias(bias_ptr, bias_kind, r + 1),
            gemv_load_bias(bias_ptr, bias_kind, r),
        )
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
#[inline]
unsafe fn gemv_widen_x(x_ptr: *const f32, dst: *mut f64, len: usize) {
    use core::arch::x86_64::*;
    let mut i = 0usize;
    while i + 4 <= len {
        unsafe {
            let v = _mm_loadu_ps(x_ptr.add(i));
            _mm256_storeu_pd(dst.add(i), _mm256_cvtps_pd(v));
        }
        i += 4;
    }
    while i < len {
        unsafe {
            *dst.add(i) = *x_ptr.add(i) as f64;
        }
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn gemv_tile8x4_add_xc(
    acc: core::arch::x86_64::__m512d,
    base: *const f32,
    cols: usize,
    xc0: core::arch::x86_64::__m512d,
    xc1: core::arch::x86_64::__m512d,
    xc2: core::arch::x86_64::__m512d,
    xc3: core::arch::x86_64::__m512d,
) -> core::arch::x86_64::__m512d {
    use core::arch::x86_64::*;
    let base4 = unsafe { base.add(cols * 4) };
    let r0 = unsafe {
        _mm256_insertf128_ps::<1>(
            _mm256_castps128_ps256(_mm_loadu_ps(base)),
            _mm_loadu_ps(base4),
        )
    };
    let r1 = unsafe {
        _mm256_insertf128_ps::<1>(
            _mm256_castps128_ps256(_mm_loadu_ps(base.add(cols))),
            _mm_loadu_ps(base4.add(cols)),
        )
    };
    let r2 = unsafe {
        _mm256_insertf128_ps::<1>(
            _mm256_castps128_ps256(_mm_loadu_ps(base.add(cols * 2))),
            _mm_loadu_ps(base4.add(cols * 2)),
        )
    };
    let r3 = unsafe {
        _mm256_insertf128_ps::<1>(
            _mm256_castps128_ps256(_mm_loadu_ps(base.add(cols * 3))),
            _mm_loadu_ps(base4.add(cols * 3)),
        )
    };
    let t0 = _mm256_unpacklo_ps(r0, r1);
    let t1 = _mm256_unpacklo_ps(r2, r3);
    let t2 = _mm256_unpackhi_ps(r0, r1);
    let t3 = _mm256_unpackhi_ps(r2, r3);
    let c0 = _mm256_shuffle_ps::<0x44>(t0, t1);
    let c1 = _mm256_shuffle_ps::<0xEE>(t0, t1);
    let c2 = _mm256_shuffle_ps::<0x44>(t2, t3);
    let c3 = _mm256_shuffle_ps::<0xEE>(t2, t3);
    let acc = _mm512_add_pd(acc, _mm512_mul_pd(_mm512_cvtps_pd(c0), xc0));
    let acc = _mm512_add_pd(acc, _mm512_mul_pd(_mm512_cvtps_pd(c1), xc1));
    let acc = _mm512_add_pd(acc, _mm512_mul_pd(_mm512_cvtps_pd(c2), xc2));
    _mm512_add_pd(acc, _mm512_mul_pd(_mm512_cvtps_pd(c3), xc3))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn gemv_tile8x1_add_f64(
    acc: core::arch::x86_64::__m512d,
    base: *const f32,
    cols: usize,
    xc: core::arch::x86_64::__m512d,
) -> core::arch::x86_64::__m512d {
    use core::arch::x86_64::*;
    let v = unsafe {
        _mm256_set_ps(
            *base.add(cols * 7),
            *base.add(cols * 6),
            *base.add(cols * 5),
            *base.add(cols * 4),
            *base.add(cols * 3),
            *base.add(cols * 2),
            *base.add(cols),
            *base,
        )
    };
    _mm512_add_pd(acc, _mm512_mul_pd(_mm512_cvtps_pd(v), xc))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn gemv_load_bias8(
    bias_ptr: *const u8,
    bias_kind: u32,
    r: usize,
) -> core::arch::x86_64::__m512d {
    use core::arch::x86_64::*;
    match bias_kind {
        0 => _mm512_setzero_pd(),
        7 => unsafe { _mm512_cvtps_pd(_mm256_loadu_ps((bias_ptr as *const f32).add(r))) },
        8 => unsafe { _mm512_loadu_pd((bias_ptr as *const f64).add(r)) },
        _ => unsafe {
            _mm512_set_pd(
                gemv_load_bias(bias_ptr, bias_kind, r + 7),
                gemv_load_bias(bias_ptr, bias_kind, r + 6),
                gemv_load_bias(bias_ptr, bias_kind, r + 5),
                gemv_load_bias(bias_ptr, bias_kind, r + 4),
                gemv_load_bias(bias_ptr, bias_kind, r + 3),
                gemv_load_bias(bias_ptr, bias_kind, r + 2),
                gemv_load_bias(bias_ptr, bias_kind, r + 1),
                gemv_load_bias(bias_ptr, bias_kind, r),
            )
        },
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn gemv_widen_x_avx512(x_ptr: *const f32, dst: *mut f64, len: usize) {
    use core::arch::x86_64::*;
    let mut i = 0usize;
    while i + 8 <= len {
        unsafe {
            let v = _mm256_loadu_ps(x_ptr.add(i));
            _mm512_storeu_pd(dst.add(i), _mm512_cvtps_pd(v));
        }
        i += 8;
    }
    while i < len {
        unsafe {
            *dst.add(i) = *x_ptr.add(i) as f64;
        }
        i += 1;
    }
}

/// 48/32/16/8-row × 4-col transposed AVX-512F GEMV preserving strict
/// `vmulpd` + `vaddpd` (never FMA) in exact left-to-right column order
/// (100% bit-for-bit IEEE-754 identical to JS execution, Step 46G).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn gemv_f32_avx512(
    w_ptr: *const f32,
    x_ptr: *const f32,
    out_ptr: *mut f32,
    bias_ptr: *const u8,
    n_rows: usize,
    cols: usize,
    bias_kind: u32,
) {
    use core::arch::x86_64::*;
    const X_CHUNK: usize = 256;
    if n_rows < 8 || cols < 4 {
        unsafe {
            gemv_f32_avx(w_ptr, x_ptr, out_ptr, bias_ptr, n_rows, cols, bias_kind);
        }
        return;
    }
    let mut x_buf = core::mem::MaybeUninit::<[f64; X_CHUNK]>::uninit();
    let x_buf_ptr = x_buf.as_mut_ptr() as *mut f64;
    let pre_widened = cols <= X_CHUNK;
    if pre_widened {
        unsafe { gemv_widen_x_avx512(x_ptr, x_buf_ptr, cols) };
    }
    let row8 = cols * 8;
    let mut r = 0usize;
    // 48-row (6 ZMM accumulators): hits 96 = 2×48 with zero tail; skips 64 -> 2×32.
    while r + 48 <= n_rows && (n_rows - r) != 64 {
        let mut a0 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r) };
        let mut a1 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 8) };
        let mut a2 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 16) };
        let mut a3 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 24) };
        let mut a4 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 32) };
        let mut a5 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 40) };
        let w_base = unsafe { w_ptr.add(r * cols) };
        let mut c0 = 0usize;
        while c0 < cols {
            let chunk = (cols - c0).min(X_CHUNK);
            if !pre_widened {
                unsafe { gemv_widen_x_avx512(x_ptr.add(c0), x_buf_ptr, chunk) };
            }
            let xp_base = x_buf_ptr as *const f64;
            let mut k = 0usize;
            while k + 4 <= chunk {
                let xp = unsafe { xp_base.add(k) };
                let xc0 = unsafe { _mm512_set1_pd(*xp) };
                let xc1 = unsafe { _mm512_set1_pd(*xp.add(1)) };
                let xc2 = unsafe { _mm512_set1_pd(*xp.add(2)) };
                let xc3 = unsafe { _mm512_set1_pd(*xp.add(3)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile8x4_add_xc(a0, p, cols, xc0, xc1, xc2, xc3);
                    a1 = gemv_tile8x4_add_xc(a1, p.add(row8), cols, xc0, xc1, xc2, xc3);
                    a2 = gemv_tile8x4_add_xc(a2, p.add(row8 * 2), cols, xc0, xc1, xc2, xc3);
                    a3 = gemv_tile8x4_add_xc(a3, p.add(row8 * 3), cols, xc0, xc1, xc2, xc3);
                    a4 = gemv_tile8x4_add_xc(a4, p.add(row8 * 4), cols, xc0, xc1, xc2, xc3);
                    a5 = gemv_tile8x4_add_xc(a5, p.add(row8 * 5), cols, xc0, xc1, xc2, xc3);
                }
                k += 4;
            }
            while k < chunk {
                let xc = unsafe { _mm512_set1_pd(*xp_base.add(k)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile8x1_add_f64(a0, p, cols, xc);
                    a1 = gemv_tile8x1_add_f64(a1, p.add(row8), cols, xc);
                    a2 = gemv_tile8x1_add_f64(a2, p.add(row8 * 2), cols, xc);
                    a3 = gemv_tile8x1_add_f64(a3, p.add(row8 * 3), cols, xc);
                    a4 = gemv_tile8x1_add_f64(a4, p.add(row8 * 4), cols, xc);
                    a5 = gemv_tile8x1_add_f64(a5, p.add(row8 * 5), cols, xc);
                }
                k += 1;
            }
            c0 += chunk;
        }
        unsafe {
            _mm256_storeu_ps(out_ptr.add(r), _mm512_cvtpd_ps(a0));
            _mm256_storeu_ps(out_ptr.add(r + 8), _mm512_cvtpd_ps(a1));
            _mm256_storeu_ps(out_ptr.add(r + 16), _mm512_cvtpd_ps(a2));
            _mm256_storeu_ps(out_ptr.add(r + 24), _mm512_cvtpd_ps(a3));
            _mm256_storeu_ps(out_ptr.add(r + 32), _mm512_cvtpd_ps(a4));
            _mm256_storeu_ps(out_ptr.add(r + 40), _mm512_cvtpd_ps(a5));
        }
        r += 48;
    }
    while r + 32 <= n_rows {
        let mut a0 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r) };
        let mut a1 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 8) };
        let mut a2 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 16) };
        let mut a3 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 24) };
        let w_base = unsafe { w_ptr.add(r * cols) };
        let mut c0 = 0usize;
        while c0 < cols {
            let chunk = (cols - c0).min(X_CHUNK);
            if !pre_widened {
                unsafe { gemv_widen_x_avx512(x_ptr.add(c0), x_buf_ptr, chunk) };
            }
            let xp_base = x_buf_ptr as *const f64;
            let mut k = 0usize;
            while k + 4 <= chunk {
                let xp = unsafe { xp_base.add(k) };
                let xc0 = unsafe { _mm512_set1_pd(*xp) };
                let xc1 = unsafe { _mm512_set1_pd(*xp.add(1)) };
                let xc2 = unsafe { _mm512_set1_pd(*xp.add(2)) };
                let xc3 = unsafe { _mm512_set1_pd(*xp.add(3)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile8x4_add_xc(a0, p, cols, xc0, xc1, xc2, xc3);
                    a1 = gemv_tile8x4_add_xc(a1, p.add(row8), cols, xc0, xc1, xc2, xc3);
                    a2 = gemv_tile8x4_add_xc(a2, p.add(row8 * 2), cols, xc0, xc1, xc2, xc3);
                    a3 = gemv_tile8x4_add_xc(a3, p.add(row8 * 3), cols, xc0, xc1, xc2, xc3);
                }
                k += 4;
            }
            while k < chunk {
                let xc = unsafe { _mm512_set1_pd(*xp_base.add(k)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile8x1_add_f64(a0, p, cols, xc);
                    a1 = gemv_tile8x1_add_f64(a1, p.add(row8), cols, xc);
                    a2 = gemv_tile8x1_add_f64(a2, p.add(row8 * 2), cols, xc);
                    a3 = gemv_tile8x1_add_f64(a3, p.add(row8 * 3), cols, xc);
                }
                k += 1;
            }
            c0 += chunk;
        }
        unsafe {
            _mm256_storeu_ps(out_ptr.add(r), _mm512_cvtpd_ps(a0));
            _mm256_storeu_ps(out_ptr.add(r + 8), _mm512_cvtpd_ps(a1));
            _mm256_storeu_ps(out_ptr.add(r + 16), _mm512_cvtpd_ps(a2));
            _mm256_storeu_ps(out_ptr.add(r + 24), _mm512_cvtpd_ps(a3));
        }
        r += 32;
    }
    while r + 16 <= n_rows {
        let mut a0 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r) };
        let mut a1 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r + 8) };
        let w_base = unsafe { w_ptr.add(r * cols) };
        let mut c0 = 0usize;
        while c0 < cols {
            let chunk = (cols - c0).min(X_CHUNK);
            if !pre_widened {
                unsafe { gemv_widen_x_avx512(x_ptr.add(c0), x_buf_ptr, chunk) };
            }
            let xp_base = x_buf_ptr as *const f64;
            let mut k = 0usize;
            while k + 4 <= chunk {
                let xp = unsafe { xp_base.add(k) };
                let xc0 = unsafe { _mm512_set1_pd(*xp) };
                let xc1 = unsafe { _mm512_set1_pd(*xp.add(1)) };
                let xc2 = unsafe { _mm512_set1_pd(*xp.add(2)) };
                let xc3 = unsafe { _mm512_set1_pd(*xp.add(3)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile8x4_add_xc(a0, p, cols, xc0, xc1, xc2, xc3);
                    a1 = gemv_tile8x4_add_xc(a1, p.add(row8), cols, xc0, xc1, xc2, xc3);
                }
                k += 4;
            }
            while k < chunk {
                let xc = unsafe { _mm512_set1_pd(*xp_base.add(k)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile8x1_add_f64(a0, p, cols, xc);
                    a1 = gemv_tile8x1_add_f64(a1, p.add(row8), cols, xc);
                }
                k += 1;
            }
            c0 += chunk;
        }
        unsafe {
            _mm256_storeu_ps(out_ptr.add(r), _mm512_cvtpd_ps(a0));
            _mm256_storeu_ps(out_ptr.add(r + 8), _mm512_cvtpd_ps(a1));
        }
        r += 16;
    }
    while r + 8 <= n_rows {
        let mut a0 = unsafe { gemv_load_bias8(bias_ptr, bias_kind, r) };
        let w_base = unsafe { w_ptr.add(r * cols) };
        let mut c0 = 0usize;
        while c0 < cols {
            let chunk = (cols - c0).min(X_CHUNK);
            if !pre_widened {
                unsafe { gemv_widen_x_avx512(x_ptr.add(c0), x_buf_ptr, chunk) };
            }
            let xp_base = x_buf_ptr as *const f64;
            let mut k = 0usize;
            while k + 4 <= chunk {
                let xp = unsafe { xp_base.add(k) };
                let xc0 = unsafe { _mm512_set1_pd(*xp) };
                let xc1 = unsafe { _mm512_set1_pd(*xp.add(1)) };
                let xc2 = unsafe { _mm512_set1_pd(*xp.add(2)) };
                let xc3 = unsafe { _mm512_set1_pd(*xp.add(3)) };
                let p = unsafe { w_base.add(c0 + k) };
                a0 = unsafe { gemv_tile8x4_add_xc(a0, p, cols, xc0, xc1, xc2, xc3) };
                k += 4;
            }
            while k < chunk {
                let xc = unsafe { _mm512_set1_pd(*xp_base.add(k)) };
                let p = unsafe { w_base.add(c0 + k) };
                a0 = unsafe { gemv_tile8x1_add_f64(a0, p, cols, xc) };
                k += 1;
            }
            c0 += chunk;
        }
        unsafe {
            _mm256_storeu_ps(out_ptr.add(r), _mm512_cvtpd_ps(a0));
        }
        r += 8;
    }
    if r < n_rows {
        let bias_tail = match bias_kind {
            0 => bias_ptr,
            7 => unsafe { bias_ptr.add(r * 4) },
            _ => unsafe { bias_ptr.add(r * 8) },
        };
        unsafe {
            gemv_f32_avx(
                w_ptr.add(r * cols),
                x_ptr,
                out_ptr.add(r),
                bias_tail,
                n_rows - r,
                cols,
                bias_kind,
            );
        }
    }
}

/// 24/16/8-row × 4-col transposed AVX GEMV with uninitialized pre-widened
/// `x_f64` stack buffer and in-register `xc0..xc3` broadcasts (zero stack
/// memset, zero YMM spills). Keeps 6 (or 4) independent `__m256d` `vaddpd`
/// chains in flight while preserving strict `vmulpd` + `vaddpd` (never FMA)
/// in exact left-to-right column order (100% bit-for-bit IEEE-754 identical).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
unsafe fn gemv_f32_avx_wide(
    w_ptr: *const f32,
    x_ptr: *const f32,
    out_ptr: *mut f32,
    bias_ptr: *const u8,
    n_rows: usize,
    cols: usize,
    bias_kind: u32,
) {
    use core::arch::x86_64::*;
    const X_CHUNK: usize = 256;
    if n_rows < 16 || cols < 4 {
        unsafe {
            gemv_f32_avx(w_ptr, x_ptr, out_ptr, bias_ptr, n_rows, cols, bias_kind);
        }
        return;
    }
    let mut x_buf = core::mem::MaybeUninit::<[f64; X_CHUNK]>::uninit();
    let x_buf_ptr = x_buf.as_mut_ptr() as *mut f64;
    let pre_widened = cols <= X_CHUNK;
    if pre_widened {
        unsafe { gemv_widen_x(x_ptr, x_buf_ptr, cols) };
    }
    let row4 = cols * 4;
    let mut r = 0usize;
    // Prefer 24-row (6 accumulators) when `n_rows >= 24` and leaving a multiple of 16 or 0,
    // so 96 = 4×24 (zero tail), 64 = 4×16 (zero tail), 32 = 2×16 (zero tail).
    while r + 24 <= n_rows && (n_rows - r) != 32 && (n_rows - r) != 64 {
        let mut a0 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r) };
        let mut a1 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 4) };
        let mut a2 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 8) };
        let mut a3 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 12) };
        let mut a4 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 16) };
        let mut a5 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 20) };
        let w_base = unsafe { w_ptr.add(r * cols) };
        let mut c0 = 0usize;
        while c0 < cols {
            let chunk = (cols - c0).min(X_CHUNK);
            if !pre_widened {
                unsafe { gemv_widen_x(x_ptr.add(c0), x_buf_ptr, chunk) };
            }
            let xp_base = x_buf_ptr as *const f64;
            let mut k = 0usize;
            while k + 4 <= chunk {
                let xp = unsafe { xp_base.add(k) };
                let xc0 = unsafe { _mm256_broadcast_sd(&*xp) };
                let xc1 = unsafe { _mm256_broadcast_sd(&*xp.add(1)) };
                let xc2 = unsafe { _mm256_broadcast_sd(&*xp.add(2)) };
                let xc3 = unsafe { _mm256_broadcast_sd(&*xp.add(3)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile4x4_add_xc(a0, p, cols, xc0, xc1, xc2, xc3);
                    a1 = gemv_tile4x4_add_xc(a1, p.add(row4), cols, xc0, xc1, xc2, xc3);
                    a2 = gemv_tile4x4_add_xc(a2, p.add(row4 * 2), cols, xc0, xc1, xc2, xc3);
                    a3 = gemv_tile4x4_add_xc(a3, p.add(row4 * 3), cols, xc0, xc1, xc2, xc3);
                    a4 = gemv_tile4x4_add_xc(a4, p.add(row4 * 4), cols, xc0, xc1, xc2, xc3);
                    a5 = gemv_tile4x4_add_xc(a5, p.add(row4 * 5), cols, xc0, xc1, xc2, xc3);
                }
                k += 4;
            }
            while k < chunk {
                let xc = unsafe { _mm256_broadcast_sd(&*xp_base.add(k)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile4x1_add_f64(a0, p, cols, xc);
                    a1 = gemv_tile4x1_add_f64(a1, p.add(row4), cols, xc);
                    a2 = gemv_tile4x1_add_f64(a2, p.add(row4 * 2), cols, xc);
                    a3 = gemv_tile4x1_add_f64(a3, p.add(row4 * 3), cols, xc);
                    a4 = gemv_tile4x1_add_f64(a4, p.add(row4 * 4), cols, xc);
                    a5 = gemv_tile4x1_add_f64(a5, p.add(row4 * 5), cols, xc);
                }
                k += 1;
            }
            c0 += chunk;
        }
        unsafe {
            _mm_storeu_ps(out_ptr.add(r), _mm256_cvtpd_ps(a0));
            _mm_storeu_ps(out_ptr.add(r + 4), _mm256_cvtpd_ps(a1));
            _mm_storeu_ps(out_ptr.add(r + 8), _mm256_cvtpd_ps(a2));
            _mm_storeu_ps(out_ptr.add(r + 12), _mm256_cvtpd_ps(a3));
            _mm_storeu_ps(out_ptr.add(r + 16), _mm256_cvtpd_ps(a4));
            _mm_storeu_ps(out_ptr.add(r + 20), _mm256_cvtpd_ps(a5));
        }
        r += 24;
    }
    while r + 16 <= n_rows {
        let mut a0 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r) };
        let mut a1 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 4) };
        let mut a2 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 8) };
        let mut a3 = unsafe { gemv_load_bias4(bias_ptr, bias_kind, r + 12) };
        let w_base = unsafe { w_ptr.add(r * cols) };
        let mut c0 = 0usize;
        while c0 < cols {
            let chunk = (cols - c0).min(X_CHUNK);
            if !pre_widened {
                unsafe { gemv_widen_x(x_ptr.add(c0), x_buf_ptr, chunk) };
            }
            let xp_base = x_buf_ptr as *const f64;
            let mut k = 0usize;
            while k + 4 <= chunk {
                let xp = unsafe { xp_base.add(k) };
                let xc0 = unsafe { _mm256_broadcast_sd(&*xp) };
                let xc1 = unsafe { _mm256_broadcast_sd(&*xp.add(1)) };
                let xc2 = unsafe { _mm256_broadcast_sd(&*xp.add(2)) };
                let xc3 = unsafe { _mm256_broadcast_sd(&*xp.add(3)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile4x4_add_xc(a0, p, cols, xc0, xc1, xc2, xc3);
                    a1 = gemv_tile4x4_add_xc(a1, p.add(row4), cols, xc0, xc1, xc2, xc3);
                    a2 = gemv_tile4x4_add_xc(a2, p.add(row4 * 2), cols, xc0, xc1, xc2, xc3);
                    a3 = gemv_tile4x4_add_xc(a3, p.add(row4 * 3), cols, xc0, xc1, xc2, xc3);
                }
                k += 4;
            }
            while k < chunk {
                let xc = unsafe { _mm256_broadcast_sd(&*xp_base.add(k)) };
                let p = unsafe { w_base.add(c0 + k) };
                unsafe {
                    a0 = gemv_tile4x1_add_f64(a0, p, cols, xc);
                    a1 = gemv_tile4x1_add_f64(a1, p.add(row4), cols, xc);
                    a2 = gemv_tile4x1_add_f64(a2, p.add(row4 * 2), cols, xc);
                    a3 = gemv_tile4x1_add_f64(a3, p.add(row4 * 3), cols, xc);
                }
                k += 1;
            }
            c0 += chunk;
        }
        unsafe {
            _mm_storeu_ps(out_ptr.add(r), _mm256_cvtpd_ps(a0));
            _mm_storeu_ps(out_ptr.add(r + 4), _mm256_cvtpd_ps(a1));
            _mm_storeu_ps(out_ptr.add(r + 8), _mm256_cvtpd_ps(a2));
            _mm_storeu_ps(out_ptr.add(r + 12), _mm256_cvtpd_ps(a3));
        }
        r += 16;
    }
    if r < n_rows {
        let bias_stride = match bias_kind {
            1 | 8 => 8usize,
            7 => 4usize,
            _ => 0usize,
        };
        let bias_tail = if bias_stride == 0 {
            bias_ptr
        } else {
            unsafe { bias_ptr.add(r * bias_stride) }
        };
        unsafe {
            gemv_f32_avx(
                w_ptr.add(r * cols),
                x_ptr,
                out_ptr.add(r),
                bias_tail,
                n_rows - r,
                cols,
                bias_kind,
            );
        }
    }
}

/// 8-row × 4-col transposed AVX GEMV (`out[r] = bias[r] + sum_c (f64)W[r,c] * (f64)x[c]`).
/// Uses strict `vmulpd` + `vaddpd` (never FMA) in exact left-to-right column order
/// so every output element is 100% bit-for-bit IEEE-754 identical to the scalar JS loop.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
unsafe fn gemv_f32_avx(
    w_ptr: *const f32,
    x_ptr: *const f32,
    out_ptr: *mut f32,
    bias_ptr: *const u8,
    n_rows: usize,
    cols: usize,
    bias_kind: u32,
) {
    use core::arch::x86_64::*;
    let mut r = 0usize;
    while r + 8 <= n_rows {
        let mut acc0 = unsafe {
            _mm256_set_pd(
                gemv_load_bias(bias_ptr, bias_kind, r + 3),
                gemv_load_bias(bias_ptr, bias_kind, r + 2),
                gemv_load_bias(bias_ptr, bias_kind, r + 1),
                gemv_load_bias(bias_ptr, bias_kind, r),
            )
        };
        let mut acc1 = unsafe {
            _mm256_set_pd(
                gemv_load_bias(bias_ptr, bias_kind, r + 7),
                gemv_load_bias(bias_ptr, bias_kind, r + 6),
                gemv_load_bias(bias_ptr, bias_kind, r + 5),
                gemv_load_bias(bias_ptr, bias_kind, r + 4),
            )
        };
        let w0 = unsafe { w_ptr.add(r * cols) };
        let w1 = unsafe { w_ptr.add((r + 1) * cols) };
        let w2 = unsafe { w_ptr.add((r + 2) * cols) };
        let w3 = unsafe { w_ptr.add((r + 3) * cols) };
        let w4 = unsafe { w_ptr.add((r + 4) * cols) };
        let w5 = unsafe { w_ptr.add((r + 5) * cols) };
        let w6 = unsafe { w_ptr.add((r + 6) * cols) };
        let w7 = unsafe { w_ptr.add((r + 7) * cols) };
        let mut c = 0usize;
        while c + 4 <= cols {
            let xc0 = _mm256_set1_pd(unsafe { *x_ptr.add(c) as f64 });
            let xc1 = _mm256_set1_pd(unsafe { *x_ptr.add(c + 1) as f64 });
            let xc2 = _mm256_set1_pd(unsafe { *x_ptr.add(c + 2) as f64 });
            let xc3 = _mm256_set1_pd(unsafe { *x_ptr.add(c + 3) as f64 });
            // Tile 0: rows r..r+4, cols c..c+4 (4x4 SSE transpose)
            let a0 = unsafe { _mm_loadu_ps(w0.add(c)) };
            let a1 = unsafe { _mm_loadu_ps(w1.add(c)) };
            let a2 = unsafe { _mm_loadu_ps(w2.add(c)) };
            let a3 = unsafe { _mm_loadu_ps(w3.add(c)) };
            let t0 = _mm_unpacklo_ps(a0, a1);
            let t1 = _mm_unpacklo_ps(a2, a3);
            let t2 = _mm_unpackhi_ps(a0, a1);
            let t3 = _mm_unpackhi_ps(a2, a3);
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(t0, t1)), xc0));
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(t1, t0)), xc1));
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(t2, t3)), xc2));
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(t3, t2)), xc3));
            // Tile 1: rows r+4..r+8, cols c..c+4
            let b0 = unsafe { _mm_loadu_ps(w4.add(c)) };
            let b1 = unsafe { _mm_loadu_ps(w5.add(c)) };
            let b2 = unsafe { _mm_loadu_ps(w6.add(c)) };
            let b3 = unsafe { _mm_loadu_ps(w7.add(c)) };
            let u0 = _mm_unpacklo_ps(b0, b1);
            let u1 = _mm_unpacklo_ps(b2, b3);
            let u2 = _mm_unpackhi_ps(b0, b1);
            let u3 = _mm_unpackhi_ps(b2, b3);
            acc1 = _mm256_add_pd(acc1, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(u0, u1)), xc0));
            acc1 = _mm256_add_pd(acc1, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(u1, u0)), xc1));
            acc1 = _mm256_add_pd(acc1, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(u2, u3)), xc2));
            acc1 = _mm256_add_pd(acc1, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(u3, u2)), xc3));
            c += 4;
        }
        while c < cols {
            let xc = _mm256_set1_pd(unsafe { *x_ptr.add(c) as f64 });
            let v0 = unsafe { _mm_set_ps(*w3.add(c), *w2.add(c), *w1.add(c), *w0.add(c)) };
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(v0), xc));
            let v1 = unsafe { _mm_set_ps(*w7.add(c), *w6.add(c), *w5.add(c), *w4.add(c)) };
            acc1 = _mm256_add_pd(acc1, _mm256_mul_pd(_mm256_cvtps_pd(v1), xc));
            c += 1;
        }
        unsafe {
            _mm_storeu_ps(out_ptr.add(r), _mm256_cvtpd_ps(acc0));
            _mm_storeu_ps(out_ptr.add(r + 4), _mm256_cvtpd_ps(acc1));
        }
        r += 8;
    }
    while r + 4 <= n_rows {
        let mut acc0 = unsafe {
            _mm256_set_pd(
                gemv_load_bias(bias_ptr, bias_kind, r + 3),
                gemv_load_bias(bias_ptr, bias_kind, r + 2),
                gemv_load_bias(bias_ptr, bias_kind, r + 1),
                gemv_load_bias(bias_ptr, bias_kind, r),
            )
        };
        let w0 = unsafe { w_ptr.add(r * cols) };
        let w1 = unsafe { w_ptr.add((r + 1) * cols) };
        let w2 = unsafe { w_ptr.add((r + 2) * cols) };
        let w3 = unsafe { w_ptr.add((r + 3) * cols) };
        let mut c = 0usize;
        while c + 4 <= cols {
            let xc0 = _mm256_set1_pd(unsafe { *x_ptr.add(c) as f64 });
            let xc1 = _mm256_set1_pd(unsafe { *x_ptr.add(c + 1) as f64 });
            let xc2 = _mm256_set1_pd(unsafe { *x_ptr.add(c + 2) as f64 });
            let xc3 = _mm256_set1_pd(unsafe { *x_ptr.add(c + 3) as f64 });
            let a0 = unsafe { _mm_loadu_ps(w0.add(c)) };
            let a1 = unsafe { _mm_loadu_ps(w1.add(c)) };
            let a2 = unsafe { _mm_loadu_ps(w2.add(c)) };
            let a3 = unsafe { _mm_loadu_ps(w3.add(c)) };
            let t0 = _mm_unpacklo_ps(a0, a1);
            let t1 = _mm_unpacklo_ps(a2, a3);
            let t2 = _mm_unpackhi_ps(a0, a1);
            let t3 = _mm_unpackhi_ps(a2, a3);
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(t0, t1)), xc0));
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(t1, t0)), xc1));
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movelh_ps(t2, t3)), xc2));
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(_mm_movehl_ps(t3, t2)), xc3));
            c += 4;
        }
        while c < cols {
            let xc = _mm256_set1_pd(unsafe { *x_ptr.add(c) as f64 });
            let v0 = unsafe { _mm_set_ps(*w3.add(c), *w2.add(c), *w1.add(c), *w0.add(c)) };
            acc0 = _mm256_add_pd(acc0, _mm256_mul_pd(_mm256_cvtps_pd(v0), xc));
            c += 1;
        }
        unsafe { _mm_storeu_ps(out_ptr.add(r), _mm256_cvtpd_ps(acc0)) };
        r += 4;
    }
    while r < n_rows {
        let mut sum = unsafe { gemv_load_bias(bias_ptr, bias_kind, r) };
        let wr = unsafe { w_ptr.add(r * cols) };
        for c in 0..cols {
            sum += unsafe { (*wr.add(c) as f64) * (*x_ptr.add(c) as f64) };
        }
        unsafe { *out_ptr.add(r) = sum as f32 };
        r += 1;
    }
}

/// 4-row SSE2 fallback GEMV for x86-64 CPUs without AVX (100% bit-exact IEEE-754).
#[cfg(target_arch = "x86_64")]
unsafe fn gemv_f32_sse2(
    w_ptr: *const f32,
    x_ptr: *const f32,
    out_ptr: *mut f32,
    bias_ptr: *const u8,
    n_rows: usize,
    cols: usize,
    bias_kind: u32,
) {
    use core::arch::x86_64::*;
    let mut r = 0usize;
    while r + 4 <= n_rows {
        let mut acc0 = unsafe {
            _mm_set_pd(
                gemv_load_bias(bias_ptr, bias_kind, r + 1),
                gemv_load_bias(bias_ptr, bias_kind, r),
            )
        };
        let mut acc1 = unsafe {
            _mm_set_pd(
                gemv_load_bias(bias_ptr, bias_kind, r + 3),
                gemv_load_bias(bias_ptr, bias_kind, r + 2),
            )
        };
        let w0 = unsafe { w_ptr.add(r * cols) };
        let w1 = unsafe { w_ptr.add((r + 1) * cols) };
        let w2 = unsafe { w_ptr.add((r + 2) * cols) };
        let w3 = unsafe { w_ptr.add((r + 3) * cols) };
        for c in 0..cols {
            let xc = _mm_set1_pd(unsafe { *x_ptr.add(c) as f64 });
            let p0 = unsafe { _mm_set_pd(*w1.add(c) as f64, *w0.add(c) as f64) };
            acc0 = _mm_add_pd(acc0, _mm_mul_pd(p0, xc));
            let p1 = unsafe { _mm_set_pd(*w3.add(c) as f64, *w2.add(c) as f64) };
            acc1 = _mm_add_pd(acc1, _mm_mul_pd(p1, xc));
        }
        unsafe {
            let lo = _mm_cvtpd_ps(acc0);
            let hi = _mm_cvtpd_ps(acc1);
            _mm_storeu_ps(out_ptr.add(r), _mm_movelh_ps(lo, hi));
        }
        r += 4;
    }
    while r < n_rows {
        let mut sum = unsafe { gemv_load_bias(bias_ptr, bias_kind, r) };
        let wr = unsafe { w_ptr.add(r * cols) };
        for c in 0..cols {
            sum += unsafe { (*wr.add(c) as f64) * (*x_ptr.add(c) as f64) };
        }
        unsafe { *out_ptr.add(r) = sum as f32 };
        r += 1;
    }
}

/// Win64 helper for [`emit_ta_gemv_loop_prefix`]. Validates disjointness and
/// numeric bias elements before writing any element to `out`, returning `1` on
/// completion or `0` to fall back cleanly to the scalar JIT loop.
#[cfg(target_arch = "aarch64")]
extern "efiapi" fn jit_ta_gemv_f32(_args: *const TaGemvArgs) -> u64 { 0 }
#[cfg(target_arch = "x86_64")]
extern "efiapi" fn jit_ta_gemv_f32(args: *const TaGemvArgs) -> u64 {
    let a = unsafe { &*args };
    let n_rows = a.n_rows;
    let cols = a.cols;
    let out_bytes = n_rows.saturating_mul(4);
    let w_bytes = n_rows.saturating_mul(cols).saturating_mul(4);
    let x_bytes = cols.saturating_mul(4);
    let out_addr = a.out_ptr as usize;
    if gemv_ranges_overlap(out_addr, out_bytes, a.w_ptr as usize, w_bytes)
        || gemv_ranges_overlap(out_addr, out_bytes, a.x_ptr as usize, x_bytes)
    {
        return 0;
    }
    match a.bias_kind {
        0 => {}
        1 => {
            let b_bytes = n_rows.saturating_mul(8);
            if gemv_ranges_overlap(out_addr, out_bytes, a.bias_ptr as usize, b_bytes) {
                return 0;
            }
            let vals = a.bias_ptr as *const Value;
            for r in 0..n_rows {
                if !unsafe { *vals.add(r) }.is_number() {
                    return 0;
                }
            }
        }
        7 => {
            if gemv_ranges_overlap(out_addr, out_bytes, a.bias_ptr as usize, out_bytes) {
                return 0;
            }
        }
        8 => {
            let b_bytes = n_rows.saturating_mul(8);
            if gemv_ranges_overlap(out_addr, out_bytes, a.bias_ptr as usize, b_bytes) {
                return 0;
            }
        }
        _ => return 0,
    }
    static HAS_SIMD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let simd = match HAS_SIMD.load(std::sync::atomic::Ordering::Relaxed) {
        0 => {
            let lvl = if crate::codegen::x86_has!("avx512f") {
                3
            } else if crate::codegen::x86_has!("avx") {
                2
            } else {
                1
            };
            HAS_SIMD.store(lvl, std::sync::atomic::Ordering::Relaxed);
            lvl
        }
        v => v,
    };
    unsafe {
        if simd >= 3 && crate::vm::gemv_avx512_enabled() {
            gemv_f32_avx512(
                a.w_ptr,
                a.x_ptr,
                a.out_ptr,
                a.bias_ptr,
                n_rows,
                cols,
                a.bias_kind,
            );
        } else if simd >= 2 {
            if crate::vm::gemv_wide_avx_enabled() {
                gemv_f32_avx_wide(
                    a.w_ptr,
                    a.x_ptr,
                    a.out_ptr,
                    a.bias_ptr,
                    n_rows,
                    cols,
                    a.bias_kind,
                );
            } else {
                gemv_f32_avx(
                    a.w_ptr,
                    a.x_ptr,
                    a.out_ptr,
                    a.bias_ptr,
                    n_rows,
                    cols,
                    a.bias_kind,
                );
            }
        } else {
            gemv_f32_sse2(
                a.w_ptr,
                a.x_ptr,
                a.out_ptr,
                a.bias_ptr,
                n_rows,
                cols,
                a.bias_kind,
            );
        }
    }
    1
}

/// Matched outer matrix-vector multiply (GEMV) loop:
/// ```js
/// for (let row = 0, base = 0; row < rows; row++, base += cols) {
///   let sum = bias === undefined ? 0 : bias[row]; // or `0` or `bias[row]`
///   for (let col = 0; col < cols; col++) {
///     sum += values[base + col] * input[inputOffset + col];
///   }
///   out[row] = sum;
/// }
/// ```
struct TaGemvLoop {
    row: u16,
    rows: u16,
    cols: u16,
    base: u16,
    x_off: Option<u16>,
    values_pin: usize,
    input_pin: usize,
    out_pin: usize,
    bias_pin: Option<(usize, u32)>,
    exit_target: u32,
}

fn match_ta_gemv_loop(
    proto: &FuncProto,
    ip: usize,
    end: usize,
    plan: &RegionPlan,
    ta_plan: &TaPinPlan,
) -> Option<TaGemvLoop> {
    let code = &proto.code;
    let Instr::JumpIfNotLt {
        a: row,
        b: rows,
        target: exit_target,
    } = code[ip]
    else {
        return None;
    };
    let exit_ip = exit_target as usize;
    if exit_ip <= ip + 12 || exit_ip - 1 > end {
        return None;
    }
    let loop_end = exit_ip - 1;
    let mut temps = [0u16; 20];
    let mut ntemps = 0usize;
    let mut push_temp = |r: u16| {
        if ntemps < temps.len() {
            temps[ntemps] = r;
            ntemps += 1;
        }
    };
    let mut allowed_targets = [0usize; 6];
    let mut n_targets = 0usize;
    let mut push_target = |t: usize| {
        if n_targets < allowed_targets.len() {
            allowed_targets[n_targets] = t;
            n_targets += 1;
        }
    };

    // 1. Optional bias init:
    //    (a) `LoadUndefined; Eq; JumpIfFalse(t_get); LoadInt(sum,0); Jump(t_col); GetIndex(sum, bias, row)`
    //    (b) `LoadInt(sum, 0)`
    //    (c) `GetIndex(sum, bias, row)`
    let mut cur = ip + 1;
    let (sum, bias_pin): (u16, Option<(usize, u32)>) = match code.get(cur).copied()? {
        Instr::LoadUndefined { dst: u_tmp } => {
            push_temp(u_tmp);
            let Instr::Eq { dst: bcond, a: ea, b: eb } = code.get(cur + 1).copied()? else {
                return None;
            };
            let bias_reg = if ea == u_tmp {
                eb
            } else if eb == u_tmp {
                ea
            } else {
                return None;
            };
            push_temp(bcond);
            let Instr::JumpIfFalse { cond: jc, target: t_get } = code.get(cur + 2).copied()?
            else {
                return None;
            };
            if jc != bcond || t_get as usize != cur + 5 {
                return None;
            }
            let Instr::LoadInt { dst: s0, val: 0 } = code.get(cur + 3).copied()? else {
                return None;
            };
            let Instr::Jump { target: t_col } = code.get(cur + 4).copied()? else {
                return None;
            };
            if t_col as usize != cur + 6 {
                return None;
            }
            let Instr::GetIndex {
                dst: s1,
                obj: b_obj,
                key: b_key,
            } = code.get(cur + 5).copied()?
            else {
                return None;
            };
            if s1 != s0 || b_obj != bias_reg || b_key != row {
                return None;
            }
            let bp = *ta_plan.access.get(&(cur + 5))? as usize;
            if !plan.hoist_pins.contains(&(bp as u8)) {
                return None;
            }
            let bk = ta_plan.pins[bp].kind;
            let bias_kind = if is_arr_pin(bk) {
                1u32
            } else if bk == 7 || bk == 8 {
                u32::from(bk)
            } else {
                return None;
            };
            push_target(cur + 5);
            push_target(cur + 6);
            cur += 6;
            (s0, Some((bp, bias_kind)))
        }
        Instr::LoadInt { dst: s0, val: 0 } => {
            cur += 1;
            (s0, None)
        }
        Instr::GetIndex { dst: s0, key: b_key, .. } if b_key == row => {
            let bp = *ta_plan.access.get(&cur)? as usize;
            if !plan.hoist_pins.contains(&(bp as u8)) {
                return None;
            }
            let bk = ta_plan.pins[bp].kind;
            let bias_kind = if is_arr_pin(bk) {
                1u32
            } else if bk == 7 || bk == 8 {
                u32::from(bk)
            } else {
                return None;
            };
            cur += 1;
            (s0, Some((bp, bias_kind)))
        }
        _ => return None,
    };
    push_temp(sum);

    // 2. Inner MAC loop: `col = 0; while (col < cols) { sum += values[base+col] * input[x_off+col]; col++; }`
    let Instr::LoadInt { dst: col, val: 0 } = code.get(cur).copied()? else {
        return None;
    };
    push_temp(col);
    cur += 1;
    let inner_hdr = cur;
    push_target(inner_hdr);
    let Instr::JumpIfNotLt {
        a: ca,
        b: cols,
        target: inner_exit_t,
    } = code.get(cur).copied()?
    else {
        return None;
    };
    if ca != col {
        return None;
    }
    let inner_exit = inner_exit_t as usize;
    push_target(inner_exit);
    cur += 1;

    // Operand 1: `Add(w_idx = base + col)` then `GetIndex(w_val = values[w_idx])` (Float32Array)
    let Instr::Add { dst: w_idx, a: wa, b: wb } = code.get(cur).copied()? else {
        return None;
    };
    let base = if wa == col {
        wb
    } else if wb == col {
        wa
    } else {
        return None;
    };
    push_temp(w_idx);
    cur += 1;
    let Instr::GetIndex { dst: w_val, key: wk, .. } = code.get(cur).copied()? else {
        return None;
    };
    if wk != w_idx {
        return None;
    }
    let values_pin = *ta_plan.access.get(&cur)? as usize;
    if !plan.hoist_pins.contains(&(values_pin as u8)) || ta_plan.pins[values_pin].kind != 7 {
        return None;
    }
    push_temp(w_val);
    cur += 1;

    // Operand 2: optional `Add(x_idx = x_off + col)` then `GetIndex(x_val = input[x_idx])` (Float32Array)
    let (x_off, x_key) = match code.get(cur).copied()? {
        Instr::Add { dst: x_idx, a: xa, b: xb } if xa == col || xb == col => {
            let off = if xa == col { xb } else { xa };
            push_temp(x_idx);
            cur += 1;
            (Some(off), x_idx)
        }
        _ => (None, col),
    };
    let Instr::GetIndex { dst: x_val, key: xk, .. } = code.get(cur).copied()? else {
        return None;
    };
    if xk != x_key {
        return None;
    }
    let input_pin = *ta_plan.access.get(&cur)? as usize;
    if !plan.hoist_pins.contains(&(input_pin as u8)) || ta_plan.pins[input_pin].kind != 7 {
        return None;
    }
    push_temp(x_val);
    cur += 1;

    // Mul(prod = w_val * x_val), Add(sum = sum + prod), AddInt(col += 1), Jump(inner_hdr)
    let Instr::Mul { dst: prod, a: ma, b: mb } = code.get(cur).copied()? else {
        return None;
    };
    if !((ma == w_val && mb == x_val) || (ma == x_val && mb == w_val)) {
        return None;
    }
    push_temp(prod);
    cur += 1;
    let Instr::Add { dst: sd, a: sa, b: sb } = code.get(cur).copied()? else {
        return None;
    };
    if sd != sum || !((sa == sum && sb == prod) || (sb == sum && sa == prod)) {
        return None;
    }
    cur += 1;
    let Instr::AddInt { dst: cd, a: cda, imm: 1, .. } = code.get(cur).copied()? else {
        return None;
    };
    if cd != col || cda != col {
        return None;
    }
    cur += 1;
    let Instr::Jump { target: j_in } = code.get(cur).copied()? else {
        return None;
    };
    if j_in as usize != inner_hdr || cur + 1 != inner_exit {
        return None;
    }
    cur += 1;

    // 3. Store `out[row] = sum` (Float32Array)
    let Instr::SetIndex { key: ok, val: ov, .. } = code.get(cur).copied()? else {
        return None;
    };
    if ok != row || ov != sum {
        return None;
    }
    let out_pin = *ta_plan.access.get(&cur)? as usize;
    if !plan.hoist_pins.contains(&(out_pin as u8)) || ta_plan.pins[out_pin].kind != 7 {
        return None;
    }
    cur += 1;

    // 4. Latch: `row++` (either `AddInt(tmp, row, 0); AddInt(row, tmp, 1)` or `AddInt(row, row, 1)`),
    //    `base += cols`, optional `Move(b_tmp, base)`, `Jump(ip)`.
    match code.get(cur).copied()? {
        Instr::AddInt { dst: r_tmp, a: ra, imm: 0, .. } if ra == row => {
            push_temp(r_tmp);
            cur += 1;
            let Instr::AddInt { dst: rd, a: ra2, imm: 1, .. } = code.get(cur).copied()? else {
                return None;
            };
            if rd != row || ra2 != r_tmp {
                return None;
            }
            cur += 1;
        }
        Instr::AddInt { dst: rd, a: ra, imm: 1, .. } if rd == row && ra == row => {
            cur += 1;
        }
        _ => return None,
    }
    let Instr::Add { dst: bd, a: ba, b: bb } = code.get(cur).copied()? else {
        return None;
    };
    if bd != base || !((ba == base && bb == cols) || (bb == base && ba == cols)) {
        return None;
    }
    cur += 1;
    if let Some(Instr::Move { dst: b_tmp, src: bs }) = code.get(cur).copied() {
        if bs == base && b_tmp != base && b_tmp != row && b_tmp != rows && b_tmp != cols && Some(b_tmp) != x_off {
            push_temp(b_tmp);
            cur += 1;
        }
    }
    let Instr::Jump { target: j_out } = code.get(cur).copied()? else {
        return None;
    };
    if j_out as usize != ip || cur != loop_end {
        return None;
    }

    // Only expected internal branch targets may be jump targets inside `ip+1..=loop_end`.
    let allowed = &allowed_targets[..n_targets];
    for j in (ip + 1)..=loop_end {
        if plan.jump_targets.contains(&j) && !allowed.contains(&j) {
            return None;
        }
    }

    // Live numeric regs must have XMM homes, unaliased mutables (`row`, `base`), no write-through.
    let row_h = match plan.reg_home.get(&row)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let rows_h = match plan.reg_home.get(&rows)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let cols_h = match plan.reg_home.get(&cols)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    let base_h = match plan.reg_home.get(&base)? {
        Home::Xmm(h) => *h,
        _ => return None,
    };
    if row == rows
        || row == base
        || base == rows
        || row == cols
        || base == cols
        || row_h == rows_h
        || row_h == base_h
        || base_h == rows_h
        || row_h == cols_h
        || base_h == cols_h
        || plan.write_through.contains(&row)
        || plan.write_through.contains(&base)
        || plan.split_recvs.contains(&row)
        || plan.split_recvs.contains(&base)
    {
        return None;
    }
    if let Some(xo) = x_off {
        let xh_o = match plan.reg_home.get(&xo)? {
            Home::Xmm(h) => *h,
            _ => return None,
        };
        if xo == row || xo == base || xh_o == row_h || xh_o == base_h {
            return None;
        }
    }

    let temp_slice = &temps[..ntemps];
    for &t in temp_slice {
        if t == row
            || t == rows
            || t == cols
            || t == base
            || Some(t) == x_off
            || plan.split_recvs.contains(&t)
            || !reg_dead_at(proto, exit_ip, t)
        {
            return None;
        }
    }

    Some(TaGemvLoop {
        row,
        rows,
        cols,
        base,
        x_off,
        values_pin,
        input_pin,
        out_pin,
        bias_pin,
        exit_target,
    })
}

/// Emit a pure-prefix, 100% bit-exact GEMV dispatch to [`jit_ta_gemv_f32`]
/// (8-row × 4-col transposed AVX / 4-row SSE2). Saves/restores volatile
/// `xmm2..xmm5` and `r8..r11` (`BOOL_GPRS`) across the single Win64 call.
fn emit_ta_gemv_loop_prefix(
    ops: &mut crate::codegen::X64Asm,
    m: &TaGemvLoop,
    plan: &RegionPlan,
    int_proven: &rustc_hash::FxHashSet<u16>,
    ta_base: i32,
    after_loop: dynasmrt::DynamicLabel,
) {
    let row_h = xh(plan, m.row);
    let rows_h = xh(plan, m.rows);
    let cols_h = xh(plan, m.cols);
    let base_h = xh(plan, m.base);
    let values_off = ta_base + 32 * m.values_pin as i32;
    let input_off = ta_base + 32 * m.input_pin as i32;
    let out_off = ta_base + 32 * m.out_pin as i32;
    let fallback = ops.new_dynamic_label();

    // 1. Empty-trip check: if !(row < rows) (including NaN), exit directly.
    dynasm!(ops
        ; ucomisd Rx(row_h), Rx(rows_h)
        ; jae => after_loop
        ; jp => after_loop
    );
    let emit_u30 = |ops: &mut crate::codegen::X64Asm, reg: u16, h: u8, slot: i32| {
        dynasm!(ops
            ; cvttsd2si rax, Rx(h)
            ; cmp rax, 0x3FFF_FFFFi32
            ; ja => fallback
        );
        if !int_proven.contains(&reg) {
            dynasm!(ops
                ; cvtsi2sd xmm0, rax
                ; ucomisd xmm0, Rx(h)
                ; jne => fallback
                ; jp => fallback
            );
        }
        dynasm!(ops ; mov DWORD [rsp + slot], eax);
    };
    // Scratch `[rsp+0..24]`: [0]=row, [4]=rows, [8]=cols, [12]=base, [16]=x_off, [20]=end_base
    emit_u30(ops, m.row, row_h, 0);
    emit_u30(ops, m.rows, rows_h, 4);
    emit_u30(ops, m.cols, cols_h, 8);
    emit_u30(ops, m.base, base_h, 12);
    match m.x_off {
        Some(xo) => emit_u30(ops, xo, xh(plan, xo), 16),
        None => dynasm!(ops ; mov DWORD [rsp + 16], 0),
    }

    // 2. Hoisted bounds & overflow checks:
    //    n_rows = rows - row > 0; end_base = base + n_rows * cols <= min(2^30-1, values_len);
    //    x_off + cols <= input_len; rows <= out_len; rows <= bias_len (if bias_pin).
    dynasm!(ops
        ; mov eax, DWORD [rsp + 4]        // rows
        ; cmp rax, [rsp + out_off + 16]
        ; ja => fallback
        ; mov ecx, DWORD [rsp + 0]        // row
        ; sub eax, ecx                    // n_rows (> 0)
        ; mov ecx, DWORD [rsp + 8]        // cols
        ; imul rax, rcx                   // n_rows * cols (64-bit)
        ; mov ecx, DWORD [rsp + 12]       // base
        ; add rax, rcx                    // end_base
        ; mov rdx, 0x3FFF_FFFFi32
        ; cmp rax, rdx
        ; ja => fallback
        ; cmp rax, [rsp + values_off + 16]
        ; ja => fallback
        ; mov DWORD [rsp + 20], eax       // save end_base
        ; mov eax, DWORD [rsp + 16]       // x_off
        ; mov ecx, DWORD [rsp + 8]        // cols
        ; add rax, rcx
        ; cmp rax, [rsp + input_off + 16]
        ; ja => fallback
    );
    if let Some((bp, _)) = m.bias_pin {
        let bias_off = ta_base + 32 * bp as i32;
        dynasm!(ops
            ; mov eax, DWORD [rsp + 4]    // rows
            ; cmp rax, [rsp + bias_off + 16]
            ; ja => fallback
        );
    }

    // 3. Allocate 192-byte (16B-aligned) Win64 call frame:
    //    [0..32]    Win64 shadow
    //    [32..88]   TaGemvArgs
    //    [96..160]  xmm2..xmm5 save (movdqu)
    //    [160..192] r8..r11 save (BOOL_GPRS)
    const CF: i32 = 192;
    dynasm!(ops
        ; sub rsp, CF
        ; movdqu [rsp + 96], xmm2
        ; movdqu [rsp + 112], xmm3
        ; movdqu [rsp + 128], xmm4
        ; movdqu [rsp + 144], xmm5
        ; mov [rsp + 160], r8
        ; mov [rsp + 168], r9
        ; mov [rsp + 176], r10
        ; mov [rsp + 184], r11
        // w_ptr = values_ptr + base * 4
        ; mov eax, DWORD [rsp + CF + 12]
        ; mov rdx, [rsp + CF + values_off + 8]
        ; lea rdx, [rdx + rax * 4]
        ; mov [rsp + 32], rdx
        // x_ptr = input_ptr + x_off * 4
        ; mov eax, DWORD [rsp + CF + 16]
        ; mov rdx, [rsp + CF + input_off + 8]
        ; lea rdx, [rdx + rax * 4]
        ; mov [rsp + 40], rdx
        // out_ptr = out_ptr + row * 4
        ; mov eax, DWORD [rsp + CF + 0]
        ; mov rdx, [rsp + CF + out_off + 8]
        ; lea rdx, [rdx + rax * 4]
        ; mov [rsp + 48], rdx
    );
    match m.bias_pin {
        None => {
            dynasm!(ops
                ; mov QWORD [rsp + 56], 0
                ; mov DWORD [rsp + 80], 0
            );
        }
        Some((bp, bk)) => {
            let bias_off = ta_base + 32 * bp as i32;
            dynasm!(ops
                ; mov eax, DWORD [rsp + CF + 0]
                ; mov rdx, [rsp + CF + bias_off + 8]
            );
            if bk == 7 {
                dynasm!(ops ; lea rdx, [rdx + rax * 4]);
            } else {
                dynasm!(ops ; lea rdx, [rdx + rax * 8]);
            }
            dynasm!(ops
                ; mov [rsp + 56], rdx
                ; mov DWORD [rsp + 80], bk as i32
            );
        }
    }
    dynasm!(ops
        // n_rows = rows - row, cols = cols
        ; mov eax, DWORD [rsp + CF + 4]
        ; sub eax, DWORD [rsp + CF + 0]
        ; mov [rsp + 64], rax
        ; mov eax, DWORD [rsp + CF + 8]
        ; mov [rsp + 72], rax
        // Call `jit_ta_gemv_f32(&args)`
        ; lea rcx, [rsp + 32]
        ; mov rax, QWORD jit_ta_gemv_f32 as *const () as usize as i64
        ; call rax
        // Restore volatile registers and frame.
        ; mov r11, [rsp + 184]
        ; mov r10, [rsp + 176]
        ; mov r9, [rsp + 168]
        ; mov r8, [rsp + 160]
        ; movdqu xmm5, [rsp + 144]
        ; movdqu xmm4, [rsp + 128]
        ; movdqu xmm3, [rsp + 112]
        ; movdqu xmm2, [rsp + 96]
        ; add rsp, CF
        ; test rax, rax
        ; jz => fallback
        ; movaps Rx(row_h), Rx(rows_h)
        ; mov eax, DWORD [rsp + 20]
        ; cvtsi2sd Rx(base_h), rax
        ; jmp => after_loop
        ; => fallback
    );
}

/// Restore only the callee-saved `xmm6..15` homes actually used by this region,
/// pop the saved gprs, and `ret`.
fn emit_region_restore_used(
    ops: &mut crate::codegen::X64Asm,
    xmm_off: i32,
    frame: i32,
    used_xmm: &[u8],
) {
    for (k, &xi) in used_xmm.iter().enumerate() {
        dynasm!(ops ; movdqu Rx(xi), [rsp + xmm_off + (k as i32) * 16]);
    }
    if frame > 0 {
        dynasm!(ops ; add rsp, frame);
    }
    dynasm!(ops
        ; pop r14
        ; pop r13
        ; pop r12
        ; pop rdi
        ; pop rsi
        ; pop rbx
        ; ret
    );
}

/// Like `emit_box_to_home`, but also requires a double live-in to be an exact
/// integer (so `int_proven` index ops inside the region can skip the per-access
/// `cvtsi2sd` + `ucomisd` round-trip check). `TAG_INT` inputs take the exact
/// same fast path with zero extra instructions.
fn emit_box_int_to_home(
    ops: &mut crate::codegen::X64Asm,
    home: u8,
    bail: dynasmrt::DynamicLabel,
) {
    let int_path = ops.new_dynamic_label();
    let done = ops.new_dynamic_label();
    dynasm!(ops
        ; mov rdx, rax
        ; shr rdx, 48
        ; cmp edx, INT_TAG_HI as i32
        ; je => int_path
        ; sub edx, (INT_TAG_HI + 1) as i32
        ; cmp edx, 3
        ; jbe => bail
        ; movq Rx(home), rax
        ; cvttsd2si rcx, Rx(home)
        ; cvtsi2sd xmm0, rcx
        ; ucomisd xmm0, Rx(home)
        ; jne => bail
        ; jp => bail
        ; jmp => done
        ; => int_path
        ; cvtsi2sd Rx(home), eax
        ; => done
    );
}

/// Compute the set of XMM-homed local registers in `proto.code[s..=e]` whose
/// runtime `f64` value is mathematically guaranteed to belong to
/// `Z ∪ {±Inf, NaN}` (assuming any live-in member passes `emit_box_int_to_home`
/// once at region entry). Because IEEE-754 `f64` `+`, `-`, `*`, and unary `-`
/// are closed on `Z ∪ {±Inf, NaN}`, any `GetIndex` / `SetIndex` keyed by a
/// member needs only `cvttsd2si` + unsigned `cmp rcx, len; jae => deopt`.
fn compute_int_proven(
    proto: &FuncProto,
    s: usize,
    e: usize,
    plan: &RegionPlan,
    ta_plan: &TaPinPlan,
) -> (rustc_hash::FxHashSet<u16>, rustc_hash::FxHashSet<usize>) {
    let mut idx_sources = rustc_hash::FxHashSet::default();
    for instr in &proto.code[s..=e] {
        if let Instr::GetIndex { key, .. } | Instr::SetIndex { key, .. } = *instr {
            idx_sources.insert(key);
        }
    }
    if idx_sources.is_empty() {
        return (idx_sources, rustc_hash::FxHashSet::default());
    }
    loop {
        let before = idx_sources.len();
        for instr in &proto.code[s..=e] {
            match *instr {
                Instr::Move { dst, src }
                | Instr::AddInt { dst, a: src, .. }
                | Instr::Neg { dst, a: src }
                    if idx_sources.contains(&dst) =>
                {
                    idx_sources.insert(src);
                }
                Instr::Add { dst, a, b }
                | Instr::Sub { dst, a, b }
                | Instr::Mul { dst, a, b }
                    if idx_sources.contains(&dst) =>
                {
                    idx_sources.insert(a);
                    idx_sources.insert(b);
                }
                _ => {}
            }
        }
        if idx_sources.len() == before {
            break;
        }
    }
    let live_in_set: rustc_hash::FxHashSet<u16> = plan.live_in_regs.iter().map(|&(r, _)| r).collect();
    let mut written = rustc_hash::FxHashSet::default();
    for instr in &proto.code[s..=e] {
        if let Some(d) = writes_reg(instr) {
            written.insert(d);
        }
    }
    let mut proven = rustc_hash::FxHashSet::default();
    for (&r, &h) in &plan.reg_home {
        if !matches!(h, Home::Xmm(_))
            || plan.split_recvs.contains(&r)
            || plan.box_regs.contains(&r)
        {
            continue;
        }
        let is_live_in = live_in_set.contains(&r);
        if (is_live_in && idx_sources.contains(&r)) || (!is_live_in && written.contains(&r)) {
            proven.insert(r);
        }
    }
    loop {
        let mut changed = false;
        for (rel, instr) in proto.code[s..=e].iter().enumerate() {
            let ip = s + rel;
            let Some(d) = writes_reg(instr) else {
                continue;
            };
            if !proven.contains(&d) {
                continue;
            }
            let ok = match *instr {
                Instr::LoadInt { .. } => true,
                Instr::LoadConst { idx, .. } => {
                    let v = proto.constants[idx as usize];
                    v.is_int()
                        || (v.is_double() && {
                            let f = v.as_f64();
                            f.is_finite() && f.fract() == 0.0
                        })
                }
                Instr::Move { src, .. }
                | Instr::AddInt { a: src, .. }
                | Instr::Neg { a: src, .. } => proven.contains(&src),
                Instr::Add { a, b, .. }
                | Instr::Sub { a, b, .. }
                | Instr::Mul { a, b, .. } => proven.contains(&a) && proven.contains(&b),
                Instr::GetIndex { dst, obj, key } => {
                    dst != obj
                        && dst != key
                        && !plan.write_through.contains(&dst)
                        && !plan.split_recvs.contains(&dst)
                        && idx_sources.contains(&dst)
                        && ta_plan
                            .access
                            .get(&ip)
                            .is_some_and(|&j| is_arr_pin(ta_plan.pins[j as usize].kind))
                }
                _ => false,
            };
            if !ok {
                proven.remove(&d);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Keep only live-ins actually needed by a proven index expression so we never
    // add spurious entry integer guards on unrelated registers.
    proven.retain(|r| !live_in_set.contains(r) || idx_sources.contains(r));
    let mut arr_int_loads = rustc_hash::FxHashSet::default();
    for (rel, instr) in proto.code[s..=e].iter().enumerate() {
        let ip = s + rel;
        if let Instr::GetIndex { dst, .. } = *instr {
            if proven.contains(&dst)
                && ta_plan
                    .access
                    .get(&ip)
                    .is_some_and(|&j| is_arr_pin(ta_plan.pins[j as usize].kind))
            {
                arr_int_loads.insert(ip);
            }
        }
    }
    (proven, arr_int_loads)
}

/// Register-promoting region codegen: each region value lives in a fixed xmm
/// (numbers) or gpr (booleans) home for the whole loop. Live-in values are
/// loaded + type-guarded ONCE at entry; the loop body is then pure register SSE
/// with NO per-op guards or memory traffic (this is what makes it competitive
/// with V8). All homes are flushed back to the reg file / globals on every exit.
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn compile_region_regalloc(
    proto: &FuncProto,
    start: u32,
    end: u32,
    globals_base_helper: usize,
    ta_plan: &TaPinPlan,
    ta_snapshot: usize,
    // W20 BOXREF: the heap helper block + this region's inline-cache site base.
    // `None` for the SROA/numeric caller, whose rewritten bytecode has no heap
    // op at all — so the boxed arms are unreachable there by construction.
    heap: Option<&HeapHelpers>,
    // The ordinary region compiler's guarded method/accessor plans. The
    // register tier consumes only the exact, call-free own-getter shape screened
    // by `boxref_passthrough_getter`; `None` for the numeric/SROA caller.
    method_plan: Option<&FxHashMap<usize, MethodInlinePlan>>,
    // Per-site accessor-arm flags, in the same order `register_ic_sites` built
    // them (the k-th GetProp/SetProp of the region).
    ic_emit: &[IcSiteEmit],
    // Cleared by `Jit::compile_region` for a region whose BOXREF compile has
    // already evicted once — see `region_boxref_blacklist`.
    boxref_ok: bool,
    // Exact object global for a selected SROA rewrite; None for ordinary
    // regions, whose LoadGlobal ranges must retain the generic plan.
    sroa_obj_global: Option<u32>,
    meter: Option<crate::codegen::meter::Meter>,
    // `(code, forms, ta_pin_caches)`. The forms ride back so `Jit::compile_region` can
    // tag the installed region: a BOXREF region that evicts must retry WITHOUT
    // the boxed arms rather than be blacklisted, which for a DOUBLE region means
    // the loop runs interpreted (B102's 11x).
) -> Option<(JitFn, RegionForms, Box<[crate::codegen::TaPinCache]>)> {
    if !region_can_compile(proto, start, end, None) {
        return None;
    }
    // ── W20 BOXREF admission ──
    // An ACCESSOR-armed site is excluded wholesale: its probe would have to
    // dispatch a getter, which is user code, which this tier cannot run. A site
    // that turns accessor LATER resolves the same way at runtime — the miss
    // helper answers `PROP_VIA_IC`, the arm deopts, and the region falls back —
    // so this gate is about not emitting a probe that is known to be useless,
    // not about soundness.
    let boxref = if heap.is_some() && boxref_ok && !ic_emit.iter().any(|s| s.acc) {
        BoxRefAdmit {
            elems: box_home_enabled(),
            ro_recv: regalloc_getprop_enabled(),
        }
    } else {
        BoxRefAdmit::NONE
    };
    // The regalloc path uses boxed-double semantics and cannot host Bitwise
    // (int32-lane) ops — they decline to the memory path here.
    let plan = plan_region(
        proto,
        start,
        end,
        ta_plan,
        false,
        true,
        true,
        boxref,
        sroa_obj_global,
    )?;
    // W28: type splits are planned ONLY for `admit_dv`/`share_homes` plans,
    // which route exclusively into the GPR emitter — this call passes neither,
    // so the map is empty by construction. Refuse rather than assume: this
    // emitter's `gh`/`Move`/`flush_exit` contract has never been proven against
    // a register with two homes of different KINDS.
    if !plan.ty_splits.is_empty() {
        decline_emit("regalloc-emit: type-split plan");
        return None;
    }
    // A statement-completion register has no home, and only the INT emitters
    // write its defs to the frame. Its `LoadUndefined` has no arm here, so no
    // region with one compiles; a `Move` to it met first would look up a home
    // that does not exist.
    if !plan.undef_dead.is_empty() {
        decline_emit("regalloc-emit: statement-completion register");
        return None;
    }
    // W20: does this region carry the inline-cache probe? That decides the frame
    // layout (a shadow window + a volatile-home spill area + 16 bytes of probe
    // scratch) and whether the prologue pins r13/r14. Empty ⇒ every byte below is
    // what the pre-wave emitter produced.
    let needs_ic = !plan.getprop_ips.is_empty();
    let heap = heap.filter(|_| needs_ic);
    if needs_ic && heap.is_none() {
        decline_emit("regalloc-emit: GetProp arm planned without heap helpers");
        return None;
    }
    if !plan.split_recvs.is_empty() && crate::jitlog_enabled() {
        let mut srs: Vec<u16> = plan.split_recvs.iter().copied().collect();
        srs.sort_unstable();
        for sr in srs {
            // The receiver `LoadGlobal` ips come with it: they are what tells an
            // exit taken INSIDE the receiver window from one outside it, which
            // is the only thing that makes a parity case on this shape
            // non-vacuous.
            let mut lg: Vec<usize> = plan
                .split_recv_lg
                .iter()
                .copied()
                .filter(|&i| matches!(proto.code[i], Instr::LoadGlobal { dst, .. } if dst == sr))
                .collect();
            lg.sort_unstable();
            eprintln!("[jit] DOUBLE region [{start},{end}] B94 split receiver r{sr} lg={lg:?}");
        }
    }
    let mut ops = crate::codegen::new_x64_asm();
    let (s, e) = (start as usize, end as usize);

    let in_region: Vec<_> = (s..=e).map(|_| ops.new_dynamic_label()).collect();
    let mut exit_stubs: FxHashMap<u32, dynasmrt::DynamicLabel> = FxHashMap::default();
    let flush_exit = ops.new_dynamic_label(); // flush homes, then restore + ret
    let entry_bail = ops.new_dynamic_label(); // entry guard failed: restore + ret, NO flush
    let lbl = |ip: u32, in_region: &[dynasmrt::DynamicLabel]| in_region[(ip - start) as usize];
    // Step metering (a metered VM only) — see codegen::meter.
    let blocks = crate::codegen::meter::block_map(meter, &proto.code, s, e);

    // ── prologue ── save callee-saved gprs, fetch globals base, save the
    // nonvolatile xmm6..15 (we may use them as homes), load live-in homes, jump
    // to the loop header. No call occurs after the globals-base fetch, so stack
    // alignment past that point is irrelevant and movdqu (unaligned) is fine.
    // r13/r14 are pushed (unused by the double path) to share the one restore
    // sequence with the int path, which uses them for guard constants.
    // Frame: with pinned TypedArrays, reserve [shadow 32][TA snapshot slots 32·n_ta]
    // [xmm6..15 save 160][pad 8] — the shadow sits at the BOTTOM so the prologue TA
    // snapshot calls (the only calls after the globals fetch) have their 32-byte
    // shadow space, and `frame ≡ 8 (mod 16)` keeps rsp 16-aligned for them. With no
    // pins this is exactly the legacy 160-byte xmm frame (xmm_off/ta_base = 0).
    // W20: with the inline-cache probe the frame grows by a 96-byte VOLATILE
    // HOME SPILL area and 16 bytes of PROBE SCRATCH, and the 32-byte shadow is
    // reserved even with no pins (the miss helper is a win64 call):
    //   [shadow 32][TA slots 32n][xmm6..15 save 160][spill 96][probe 16][pad 8]
    // 312 ≡ 8 (mod 16), the same residue the pinned layout already needs, so rsp
    // is 16-aligned at every call in both shapes.
    let (int_proven, arr_int_loads) = compute_int_proven(proto, s, e, &plan, ta_plan);
    let has_f32_load = (s..=e).any(|ip| {
        matches!(proto.code[ip], Instr::GetIndex { .. })
            && ta_plan
                .access
                .get(&ip)
                .is_some_and(|&j| ta_plan.pins[j as usize].kind == 7)
    });
    let mut used_xmm: Vec<u8> = Vec::new();
    let mut push_xmm = |x: u8| {
        if x >= 6 && !used_xmm.contains(&x) {
            used_xmm.push(x);
        }
    };
    for h in plan.reg_home.values() {
        if let Home::Xmm(x) = *h {
            push_xmm(x);
        }
    }
    for &(_, x) in &plan.num_regs {
        push_xmm(x);
    }
    for &(_, x) in &plan.live_in_regs {
        push_xmm(x);
    }
    for &(_, x) in &plan.globs {
        push_xmm(x);
    }
    for &(_, x) in &plan.live_in_globs {
        push_xmm(x);
    }
    for &x in plan.addint_imm_home.values() {
        push_xmm(x);
    }
    used_xmm.sort_unstable();
    let needs_globals = !plan.live_in_globs.is_empty()
        || !plan.globs.is_empty()
        || ta_plan
            .pins
            .iter()
            .any(|p| matches!(p.src, TaPinSrc::Global(_)))
        || proto.code[s..=e].iter().any(|i| {
            matches!(
                i,
                Instr::LoadGlobal { .. }
                    | Instr::LoadGlobalOrUndefined { .. }
                    | Instr::StoreGlobal { .. }
                    | Instr::StoreGlobalStrict { .. }
                    | Instr::StoreGlobalResolved { .. }
            )
        });
    let field_stream_packed = if meter.is_none()
        && !matches!(proto.code[s], Instr::UpvalGet { .. })
        && field_read_stream_enabled()
        && field_read_stream_shape(proto, s, e)
    {
        heap.and_then(|h| pack_field_stream_region(h.func_id, s, e).map(|packed| (h, packed)))
    } else {
        None
    };

    let n_ta = ta_plan.pins.len() as i32;
    let xmm_bytes = 16 * used_xmm.len() as i32;
    // `%` of a fraction is a call (the arm's `m_frac`).
    let needs_spill = needs_ic || proto.code[s..=e].iter().any(|i| matches!(i, Instr::Mod { .. }));
    let (frame, xmm_off, ta_base, spill_off, probe_off) = if needs_spill {
        let xo = 32 + 32 * n_ta;
        let so = xo + xmm_bytes;
        let po = so + 96;
        let raw = po + 16;
        let f = if raw % 16 == 8 { raw } else { raw + 8 };
        (f, xo, 32i32, so, po)
    } else if n_ta > 0 || field_stream_packed.is_some() {
        let xo = 32 + 32 * n_ta;
        let raw = xo + xmm_bytes;
        let f = if raw % 16 == 8 { raw } else { raw + 8 };
        (f, xo, 32i32, 0i32, 0i32)
    } else {
        (xmm_bytes, 0i32, 0i32, 0i32, 0i32)
    };
    dynasm!(ops
        ; push rbx
        ; push rsi
        ; push rdi
        ; push r12
        ; push r13
        ; push r14
        ; mov rbx, rcx
        ; mov rsi, rdx
        ; mov rdi, r8
    );
    #[cfg(not(feature = "safe-sandbox"))]
    let need_prologue_call_window = heap.is_some();
    #[cfg(feature = "safe-sandbox")]
    let need_prologue_call_window = needs_globals || heap.is_some();
    #[cfg(not(feature = "safe-sandbox"))]
    if needs_globals {
        let _ = globals_base_helper;
        dynasm!(ops
            ; mov r12, [rdi + crate::vm::host_api::JIT_GLOBALS_RAW_OFFSET as i32]
        );
    }
    if need_prologue_call_window {
        dynasm!(ops ; sub rsp, 40); // shadow space (32) + 8 pad ⇒ rsp 16-aligned
        #[cfg(feature = "safe-sandbox")]
        if needs_globals {
            dynasm!(ops
                ; mov rcx, rdi
                ; mov rax, QWORD globals_base_helper as i64
                ; call rax
                ; mov r12, rax
            );
        }
        if let Some(h) = heap {
            dynasm!(ops
                ; mov rcx, rdi
                ; mov rax, QWORD h.versions_base as i64
                ; call rax
                ; mov r13, rax
                ; mov rcx, rdi
                ; mov rax, QWORD h.ic_base as i64
                ; call rax
                ; mov r14, rax
            );
        }
        dynasm!(ops ; add rsp, 40);
    }
    if frame > 0 {
        dynasm!(ops ; sub rsp, frame); // [shadow][TA slots][used xmm6..15 save][pad]
    }
    for (k, &xi) in used_xmm.iter().enumerate() {
        dynasm!(ops ; movdqu [rsp + xmm_off + (k as i32) * 16], Rx(xi));
    }
    // A pure cyclic field-read loop can finish as one guarded projection and
    // modular reduction.  This prefix runs before any home is loaded; a guard
    // miss has changed no JS state and falls through to the byte-identical
    // ordinary prologue.  Metered VMs must observe every bytecode charge, so
    // they never receive the prefix.
    if let Some((h, packed)) = field_stream_packed {
        if crate::jitlog_enabled() {
            eprintln!(
                "[jit] DOUBLE region fn{} [{start},{end}] field-read-stream prefix",
                h.func_id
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
        );
        emit_region_restore_used(&mut ops, xmm_off, frame, &used_xmm);
        dynasm!(ops ; => fallback);
    }
    // ── pinned-TypedArray snapshots ── BEFORE loading any numeric home: jit_ta_snapshot
    // is a win64 call that clobbers volatile xmm0..5 (which double as home registers),
    // but used xmm6..15 are already saved above and no home is loaded yet. Each slot gets
    // {obj_bits, base, len} (or {0,0,0} if the live receiver is no longer a kind-`kind`
    // view → the per-access identity guard then misses → deopt). r12/rbx are
    // callee-saved across the call. This is the last call before the loop.
    let ta_pin_caches = crate::codegen::alloc_ta_pin_caches(ta_plan, meter);
    for (j, pin) in ta_plan.pins.iter().enumerate() {
        crate::codegen::emit::emit_ta_pin_snapshot_cached(
            &mut ops,
            pin,
            ta_base + 32 * j as i32,
            ta_snapshot,
            crate::codegen::ta_pin_cache_ptr(&ta_pin_caches, j, pin),
        );
    }
    // ── W7 hoisted pin identity guards ── one snapshot-validity check per
    // hoisted pin replaces the per-access source load + compare: the snapshot
    // was just taken FROM the source, and `hoistable_pins` proved the region
    // cannot write the source nor run anything that could detach/resize/grow
    // the pinned object. A miss takes `entry_bail` exactly like a failed
    // live-in type guard (no flush, resume at the header, counts as a deopt).
    for j in 0..ta_plan.pins.len() {
        if plan.hoist_pins.contains(&(j as u8)) {
            dynasm!(ops ; cmp QWORD [rsp + ta_base + 32 * j as i32], 0 ; je => entry_bail);
        }
    }
    // Load live-in globals (guarded) and live-in registers (guarded).
    for &(gi, x) in &plan.live_in_globs {
        dynasm!(ops ; mov rax, [r12 + (gi as i32) * 8]);
        emit_box_to_home(&mut ops, x, entry_bail);
    }
    for &(r, x) in &plan.live_in_regs {
        dynasm!(ops ; mov rax, [rbx + dreg(r)]);
        if int_proven.contains(&r) {
            emit_box_int_to_home(&mut ops, x, entry_bail);
        } else {
            emit_box_to_home(&mut ops, x, entry_bail);
        }
    }
    // Bool homes last. This ORDER is no longer load-bearing — no entry-load
    // helper scratches a BOOL_GPR any more (see the register contract on
    // `BOOL_GPRS`) — but it is kept: it is the order the other two tiers use.
    region_int::emit_bool_home_zero(&mut ops, &plan);
    for &(r, g) in &plan.live_in_bools {
        dynasm!(ops ; mov rax, [rbx + dreg(r)]);
        emit_bool_entry_load(&mut ops, g, entry_bail);
    }
    // Hoisted loop-invariant constants: materialise once, here.
    for &hip in &plan.hoist_ips {
        emit_load_const(&mut ops, &plan, &proto.code[hip], proto);
    }
    // AddInt immediates as f64 const homes (an i32 converts to f64 exactly).
    {
        let mut imms: Vec<(i32, u8)> = plan.addint_imm_home.iter().map(|(&i, &h)| (i, h)).collect();
        imms.sort_unstable();
        for (imm, h) in imms {
            let bits = (imm as f64).to_bits();
            dynasm!(ops ; mov rax, QWORD bits as i64 ; movq Rx(h), rax);
        }
    }
    dynasm!(ops ; jmp => lbl(start, &in_region));

    // ── body ──
    // Compare→branch flag fusion (ordered f64 compares only — Eq/Ne need the
    // parity fix-up, so they keep the boxed-bool `test` path).
    let mut flag_cmp: Option<(usize, u16, Cmp)> = None;
    // Redundant-copy tracker (see `LastCopy`).
    let mut lc: LastCopy = None;
    // W20: the inline-cache site cursor. `register_ic_sites` numbered the k-th
    // GetProp/SetProp of the region `ic_base_idx + k`, so this must advance on
    // exactly the same ops in the same order. It advances on GetProp only —
    // which is sound because a SetProp DECLINES the whole region at the
    // catch-all below, so no site after one is ever emitted.
    let mut ic_site = heap.map_or(0, |h| h.ic_base_idx);
    let mut own_getter_arms = 0usize;
    let mut vectors = false;
    for ip in s..=e {
        dynasm!(ops ; => lbl(ip as u32, &in_region));
        let charged = crate::codegen::meter::charge_block(&mut ops, &blocks, ip, &mut exit_stubs);
        if plan.jump_targets.contains(&ip) {
            lc = None; // control may arrive here with different home contents
        }
        if meter.is_none()
            && ta_mac_loop_enabled()
            && matches!(proto.code[ip], Instr::JumpIfNotLt { .. })
        {
            if let Some(gemv) = match_ta_gemv_loop(proto, ip, e, &plan, ta_plan) {
                let after = region_target(
                    gemv.exit_target,
                    start,
                    end,
                    &in_region,
                    &mut exit_stubs,
                    &mut ops,
                );
                emit_ta_gemv_loop_prefix(&mut ops, &gemv, &plan, &int_proven, ta_base, after);
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] DOUBLE region [{start},{end}] ta-gemv prefix at ip={ip}..{}",
                        gemv.exit_target - 1
                    );
                }
                flag_cmp = None;
                lc = None;
                vectors = true;
            } else if let Some(mac) = match_ta_mac_loop(proto, ip, e, &plan, ta_plan) {
                let after =
                    region_target(mac.exit_target, start, end, &in_region, &mut exit_stubs, &mut ops);
                emit_ta_mac_loop_prefix(&mut ops, &mac, &plan, &int_proven, ta_base, after);
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] DOUBLE region [{start},{end}] ta-mac prefix at ip={ip}..{}",
                        mac.exit_target - 1
                    );
                }
                flag_cmp = None;
                lc = None;
                vectors = true;
            } else if let Some(saxpy) = match_ta_saxpy_loop(proto, ip, e, &plan, ta_plan) {
                let after = region_target(
                    saxpy.exit_target,
                    start,
                    end,
                    &in_region,
                    &mut exit_stubs,
                    &mut ops,
                );
                emit_ta_saxpy_loop_prefix(&mut ops, &saxpy, &plan, &int_proven, ta_base, after);
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] DOUBLE region [{start},{end}] ta-saxpy prefix at ip={ip}..{}",
                        saxpy.exit_target - 1
                    );
                }
                flag_cmp = None;
                lc = None;
                vectors = true;
            } else if let Some(gbdt) = match_gbdt_tree_loop(proto, ip, e, &plan, ta_plan) {
                let after = region_target(
                    gbdt.exit_target,
                    start,
                    end,
                    &in_region,
                    &mut exit_stubs,
                    &mut ops,
                );
                emit_gbdt_tree_loop_prefix(&mut ops, &gbdt, &plan, &int_proven, ta_base, after);
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[jit] DOUBLE region [{start},{end}] gbdt-tree prefix at ip={ip}..{}",
                        gbdt.exit_target - 1
                    );
                }
                flag_cmp = None;
                lc = None;
                vectors = true;
            }
        }
        // A hoisted constant's home was filled in the prologue; the body op is a
        // no-op (fall through to the next ip, its label preserved for jumps).
        if let Instr::LoadInt { dst, .. } | Instr::LoadConst { dst, .. } = proto.code[ip] {
            if plan.hoisted.contains(&dst) {
                continue;
            }
        }
        // A DV-flag-fused Eq emits NOTHING here: the adjacent pinned-DV call
        // computes ToBoolean(a === b) inline from the operands' homes, and its
        // deopt resumes AT this ip so the interpreter recomputes the flag into
        // the frame slot before re-running the call. Like a hoisted constant,
        // flags and the copy tracker survive (no instruction is emitted).
        if plan.dv_flag_elide.contains(&ip) {
            continue;
        }
        // Dead-code elimination: skip a pure op whose result is never read (see
        // plan_region `dead`). A `split_recv_lg` load/GetProp is not such an op:
        // it writes the boxed reference a guard exit replays (see region_int).
        if let Some(d) = writes_reg(&proto.code[ip]) {
            if plan.dead.contains(&d)
                && !plan.split_recv_lg.contains(&ip)
                && !plan.pinned_nullish_cmp.contains_key(&(ip + 1))
            {
                continue;
            }
        }
        // A metering charge clobbers flags, so a compare from an earlier ip can
        // no longer drive this ip's branch. See the note in region_int.
        let prev_flag = flag_cmp.take().filter(|_| !charged);
        match proto.code[ip] {
            Instr::LoadInt { .. } | Instr::LoadConst { .. } => {
                emit_load_const(&mut ops, &plan, &proto.code[ip], proto);
                if let Some(d) = writes_reg(&proto.code[ip]) {
                    copy_clobber(&mut lc, xh(&plan, d));
                }
            }
            // Register copies use movaps (a FULL-register copy): unlike
            // `movsd xmm, xmm`, it has no false dependency on the destination's
            // old value and is eliminated at rename — this keeps the loop's
            // carried dependency chains down to the actual addsd/mulsd.
            // ToPropKey compiles as Move on this tier: the plan proved (or
            // entry-guarded) the key numeric, ToPropertyKey of a number is the
            // identity, and the receiver's nullish check is subsumed by the pin
            // (see the plan's idx_obj note). Same or-pattern homes, same copy
            // elision.
            Instr::Move { dst, src } | Instr::ToPropKey { dst, src, .. } => {
                match home(&plan, dst) {
                    Home::Xmm(d) => {
                        let srx = xh(&plan, src);
                        if d != srx && !copy_is_noop(lc, d, srx) {
                            dynasm!(ops ; movaps Rx(d), Rx(srx));
                            copy_clobber(&mut lc, d);
                            lc = Some((d, srx));
                        } else {
                            flag_cmp = prev_flag; // nothing emitted; flags still live
                        }
                    }
                    Home::Gpr(d) => {
                        let sg = gh(&plan, src);
                        dynasm!(ops ; mov Rq(d), Rq(sg));
                    }
                }
            }
            // ── pinned receiver / B94 split receiver ── the object has no numeric
            // home (the element emitter reads it via the pin's source; a split
            // receiver's xmm home belongs to the register's NUMERIC half), so it
            // goes to the register's memory slot, which stays authoritative for
            // this register throughout the region. `emit_recv_slot_store` carries
            // why the ta_recv half is not a no-op.
            Instr::LoadGlobal { dst, idx }
                if plan.ta_recv_regs.contains(&dst)
                    || plan.split_recv_lg.contains(&ip)
                    || plan.box_regs.contains(&dst) =>
            {
                emit_recv_slot_store(&mut ops, dst, idx);
                flag_cmp = prev_flag;
            }
            Instr::LoadGlobal { dst, idx } => {
                let d = xh(&plan, dst);
                let g = plan.glob_home[&idx];
                if d != g && !copy_is_noop(lc, d, g) {
                    dynasm!(ops ; movaps Rx(d), Rx(g));
                    copy_clobber(&mut lc, d);
                    lc = Some((d, g));
                } else {
                    flag_cmp = prev_flag;
                }
            }
            Instr::StoreGlobal { idx, src }
            | Instr::StoreGlobalStrict { idx, src }
            | Instr::StoreGlobalResolved { idx, src } => {
                let g = plan.glob_home[&idx];
                let srx = xh(&plan, src);
                if g != srx && !copy_is_noop(lc, g, srx) {
                    dynasm!(ops ; movaps Rx(g), Rx(srx));
                    copy_clobber(&mut lc, g);
                    lc = Some((g, srx));
                } else {
                    flag_cmp = prev_flag;
                }
            }
            // B92: Bitwise on the DOUBLE path. Previously one `&`/`|`/`>>>`/`|0`
            // demoted the whole region to the memory tier — measured on an
            // otherwise identical 20M-iteration loop, 0.75ns/iter -> 4.15ns/iter
            // (node: 0.75 either way), i.e. a 5.5x cliff behind a single op.
            //
            // The homes here are f64, not the int path's sign-extended i64, so
            // each operand needs ToInt32. `cvttsd2si` in its 64-BIT form
            // truncates toward zero exactly for |x| < 2^63 — which covers every
            // u32, the case that matters for `dv.getUint32(...) >>> 24` — and
            // ToInt32 is then just the low 32 bits of that i64, because ToInt32
            // is trunc-then-mod-2^32 and the mod is what taking `eax` does.
            //
            // The one value `cvttsd2si` cannot represent is the "integer
            // indefinite" INT64_MIN it returns for NaN, ±Infinity and |x| >=
            // 2^63. Those bail to the interpreter, which computes the real
            // answer (0 for NaN/Inf; a modular reduction for the huge case).
            // A legitimate operand of exactly INT64_MIN also bails — correct,
            // just slower, and unreachable from an f64 that is not already huge.
            //
            // Scratch is rax/rcx/rdx only. The INT64_MIN sentinel used to be
            // materialised in r10, which is `BOOL_GPRS[2]`: every `|`, `&`,
            // `^`, `<<`, `>>`, `>>>` — including the `| 0` an int-flavoured JS
            // loop writes on every line — destroyed the region's THIRD `Bool`
            // home, for the rest of the region and across the backedge. That
            // flushed a raw sentinel into a JS variable holding `false` (W16).
            Instr::Bitwise { dst, a, b, op } => {
                use crate::bytecode::BitwiseOp as B;
                let (d, ax, bx) = (xh(&plan, dst), xh(&plan, a), xh(&plan, b));
                copy_clobber(&mut lc, d);
                let bw_bail = ops.new_dynamic_label();
                let bw_done = ops.new_dynamic_label();
                // `x | 0` of an x already an int32 is x, so a loop's
                // `s = (s + v) | 0` need not take its running total through
                // two conversions: 17 of an iteration's 19 cycles, carried
                // from one iteration to the next. The round trip here only
                // decides a branch, which the core predicts past.
                if op == B::Or
                    && ip > s
                    && !plan.jump_targets.contains(&ip)
                    && matches!(proto.code[ip - 1], Instr::LoadInt { dst: z, val: 0 } if z == b)
                {
                    let full = ops.new_dynamic_label();
                    let zero = ops.new_dynamic_label();
                    dynasm!(ops
                        ; cvttsd2si eax, Rx(ax)
                        ; xorps xmm0, xmm0
                        ; cvtsi2sd xmm0, eax
                        ; ucomisd xmm0, Rx(ax)
                        ; jne => full
                        ; jp => full
                        ; test eax, eax
                        ; jz => zero              // either zero is +0 after `| 0`
                    );
                    if d != ax {
                        dynasm!(ops ; movaps Rx(d), Rx(ax));
                    }
                    dynasm!(ops
                        ; jmp => bw_done
                        ; => zero
                        ; xorps Rx(d), Rx(d)
                        ; jmp => bw_done
                        ; => full
                    );
                }
                dynasm!(ops
                    ; cvttsd2si rax, Rx(ax)
                    ; mov rdx, QWORD i64::MIN
                    ; cmp rax, rdx
                    ; je => bw_bail
                    ; cvttsd2si rcx, Rx(bx)
                    ; cmp rcx, rdx
                    ; je => bw_bail
                );
                // x86 masks the shift count in cl to 5 bits, which is exactly
                // JS's `& 31`.
                match op {
                    B::And => dynasm!(ops ; and eax, ecx ; movsxd rax, eax),
                    B::Or => dynasm!(ops ; or eax, ecx ; movsxd rax, eax),
                    B::Xor => dynasm!(ops ; xor eax, ecx ; movsxd rax, eax),
                    B::Shl => dynasm!(ops ; shl eax, cl ; movsxd rax, eax),
                    B::Shr => dynasm!(ops ; sar eax, cl ; movsxd rax, eax),
                    // `>>>` yields a u32 (0..2^32-1); the 32-bit `shr` zero-
                    // extends into rax, and converting the 64-bit rax gives the
                    // unsigned value as a double rather than a negative one.
                    B::Ushr => dynasm!(ops ; shr eax, cl),
                }
                // `xorps` first: `cvtsi2sd` merges into the low lane and would
                // otherwise carry a false dependency on the home's old contents.
                dynasm!(ops
                    ; xorps Rx(d), Rx(d)
                    ; cvtsi2sd Rx(d), rax
                    ; jmp => bw_done
                    // Resume at THIS ip: nothing has been written yet (the bail
                    // precedes the only store to `d`), so every home is still
                    // consistent and `flush_exit` writes them all back before
                    // the interpreter re-executes the op with full semantics.
                    ; => bw_bail
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => flush_exit
                    ; => bw_done
                );
            }
            Instr::Add { dst, a, b } => emit_dbin(&mut ops, &plan, dst, a, b, DOp::Add, &mut lc),
            Instr::Sub { dst, a, b } => emit_dbin(&mut ops, &plan, dst, a, b, DOp::Sub, &mut lc),
            Instr::Mul { dst, a, b } => emit_dbin(&mut ops, &plan, dst, a, b, DOp::Mul, &mut lc),
            Instr::Div { dst, a, b } => emit_dbin(&mut ops, &plan, dst, a, b, DOp::Div, &mut lc),
            // `%` on the DOUBLE path. B113 named this the blocker that dropped
            // typedarray-math's fill region ([16,47]) to the memory tier
            // (`[decline-reason] regalloc-emit-unhandled: Mod`) — same one-op
            // cliff class as B92's Bitwise. The fast shape is the one the hot
            // loops actually run (`(x >>> 0) % 100000`): both operands EXACT
            // integers in their f64 homes, so the remainder is the i64 `idiv`
            // remainder, and fmod exactness (the true remainder of two f64s is
            // itself an f64) makes the cvtsi2sd back into the home exact.
            // Everything else (a fraction, NaN, an infinity, |x| >= 2^63, a
            // divisor of 0, and of -1, which could fault) is `js_rem`'s, a call
            // with the volatile homes saved around it.
            // A ZERO remainder takes its sign from the ORIGINAL f64 dividend
            // (still unclobbered in its home — `d` is not written yet), which
            // covers both `-0.0 % n` (round-trips as integer 0) and `-6 % 3`
            // (JS: -0). Scratch is rax/rcx/rdx/xmm0 only — r8-r11 are BOOL_GPRS
            // homes. `ZIPP_NO_DOUBLE_MOD=1` restores the decline for A/B.
            Instr::Mod { dst, a, b } if double_mod_enabled() => {
                let (d, ax, bx) = (xh(&plan, dst), xh(&plan, a), xh(&plan, b));
                copy_clobber(&mut lc, d);
                let m_frac = ops.new_dynamic_label();
                let m_zero = ops.new_dynamic_label();
                let m_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; cvttsd2si rax, Rx(ax)
                    ; xorps xmm0, xmm0
                    ; cvtsi2sd xmm0, rax
                    ; ucomisd xmm0, Rx(ax)
                    ; jp => m_frac                 // NaN operand (unordered)
                    ; jne => m_frac                // non-integral / out of i64 range
                    ; cvttsd2si rcx, Rx(bx)
                    ; xorps xmm0, xmm0
                    ; cvtsi2sd xmm0, rcx
                    ; ucomisd xmm0, Rx(bx)
                    ; jp => m_frac
                    ; jne => m_frac
                    ; test rcx, rcx
                    ; jz => m_frac                 // b == 0 → NaN
                    ; cmp rcx, -1
                    ; je => m_frac                 // idiv #DE guard; a % -1 is ±0
                    ; cqo
                    ; idiv rcx                     // remainder → rdx, sign of dividend
                    ; test rdx, rdx
                    ; jz => m_zero
                    // `xorps` first: `cvtsi2sd` merges into the low lane and would
                    // otherwise carry a false dependency on the home's old contents.
                    ; xorps Rx(d), Rx(d)
                    ; cvtsi2sd Rx(d), rdx
                    ; jmp => m_done
                    ; => m_zero
                    // ±0 with the ORIGINAL dividend's sign: isolate its f64 sign bit.
                    ; movq rax, Rx(ax)
                    ; mov rcx, QWORD (1u64 << 63) as i64
                    ; and rax, rcx
                    ; movq Rx(d), rax
                    ; jmp => m_done
                    // `js_rem`, off the straight path.
                    ; => m_frac
                );
                emit_probe_spill(&mut ops, spill_off, true);
                dynasm!(ops
                    ; movq rcx, Rx(ax)
                    ; movq rdx, Rx(bx)
                    ; mov rax, QWORD crate::vm::jit_opt_fmod as *const () as i64
                    ; call rax
                );
                emit_probe_spill(&mut ops, spill_off, false);
                dynasm!(ops
                    ; movq Rx(d), rax
                    ; => m_done
                );
            }
            Instr::AddInt { dst, a, imm, upd } => {
                let d = xh(&plan, dst);
                let ax = xh(&plan, a);
                let skip_copy = d == ax || copy_is_noop(lc, d, ax);
                if imm == 0 && upd {
                    // ToNumeric of a number: the number, `-0` included.
                    if !skip_copy {
                        dynasm!(ops ; movaps Rx(d), Rx(ax));
                    }
                } else if let Some(&ch) = plan.addint_imm_home.get(&imm) {
                    // The immediate sits (as f64) in a prologue-filled const home.
                    if !skip_copy {
                        dynasm!(ops ; movaps Rx(d), Rx(ax));
                    }
                    dynasm!(ops ; addsd Rx(d), Rx(ch));
                } else {
                    // Materialise the immediate's f64 bits via a gpr: `movq` writes
                    // the full register (no cvtsi2sd false dependency on xmm0).
                    let bits = (imm as f64).to_bits();
                    dynasm!(ops ; mov rax, QWORD bits as i64 ; movq xmm0, rax);
                    if !skip_copy {
                        dynasm!(ops ; movaps Rx(d), Rx(ax));
                    }
                    dynasm!(ops ; addsd Rx(d), xmm0);
                }
                copy_clobber(&mut lc, d);
            }
            Instr::Neg { dst, a } => {
                let d = xh(&plan, dst);
                let ax = xh(&plan, a);
                // FLIP THE SIGN BIT, don't subtract from zero. Under round-to-
                // nearest `0.0 - 0.0` is `+0.0`, so `-(+0)` came out `+0` and
                // `1 / -0` printed `Infinity` instead of `-Infinity`. JS negation
                // is defined on the sign bit, and `-0` is not exotic here: the
                // compiler lowers the literal `-0` itself to `LoadInt 0; Neg`.
                dynasm!(ops
                    ; mov rax, QWORD (1u64 << 63) as i64
                    ; movq xmm0, rax
                    ; movapd Rx(d), Rx(ax)
                    ; xorpd Rx(d), xmm0
                );
                copy_clobber(&mut lc, d);
            }
            Instr::Lt { dst, a, b } => {
                emit_dcmp(&mut ops, &plan, dst, a, b, Cmp::Lt);
                flag_cmp = Some((ip, dst, Cmp::Lt));
            }
            Instr::Le { dst, a, b } => {
                emit_dcmp(&mut ops, &plan, dst, a, b, Cmp::Le);
                flag_cmp = Some((ip, dst, Cmp::Le));
            }
            Instr::Gt { dst, a, b } => {
                emit_dcmp(&mut ops, &plan, dst, a, b, Cmp::Gt);
                flag_cmp = Some((ip, dst, Cmp::Gt));
            }
            Instr::Ge { dst, a, b } => {
                emit_dcmp(&mut ops, &plan, dst, a, b, Cmp::Ge);
                flag_cmp = Some((ip, dst, Cmp::Ge));
            }
            Instr::LoadUndefined { dst } if plan.pinned_nullish_cmp.contains_key(&(ip + 1)) => {
                if !plan.reg_home.contains_key(&dst) {
                    dynasm!(ops
                        ; mov rax, QWORD crate::value::Value::UNDEFINED.bits() as i64
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                flag_cmp = prev_flag;
            }
            Instr::LoadNull { dst } if plan.pinned_nullish_cmp.contains_key(&(ip + 1)) => {
                if !plan.reg_home.contains_key(&dst) {
                    dynasm!(ops
                        ; mov rax, QWORD crate::value::Value::NULL.bits() as i64
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                flag_cmp = prev_flag;
            }
            Instr::Eq { dst, .. } | Instr::Ne { dst, .. }
                if plan.pinned_nullish_cmp.contains_key(&ip) =>
            {
                let g = gh(&plan, dst);
                if plan.pinned_nullish_cmp[&ip] {
                    dynasm!(ops ; mov Rq(g), 1);
                } else {
                    dynasm!(ops ; xor Rq(g), Rq(g));
                }
            }
            Instr::Eq { dst, a, b } => emit_dcmp(&mut ops, &plan, dst, a, b, Cmp::Eq),
            Instr::Ne { dst, a, b } => emit_dcmp(&mut ops, &plan, dst, a, b, Cmp::Ne),
            Instr::Jump { target } => {
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                dynasm!(ops ; jmp => t);
            }
            Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
                let if_false = matches!(proto.code[ip], Instr::JumpIfFalse { .. });
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                // Flag fusion off the preceding ucomisd (ordered compares only).
                // emit_dcmp computed `Lt/Le` as `ucomisd b, a` (seta/setae) and
                // `Gt/Ge` as `ucomisd a, b` — the unsigned-style jcc below mirror
                // that operand order, and NaN (CF=ZF=PF=1) makes every ordered
                // comparison FALSE: the `if_false` jcc is then taken, exactly as
                // the interpreter's NaN comparison semantics demand.
                let fused = match prev_flag {
                    Some((cip, creg, op))
                        if creg == cond
                            && !(cip + 1..=ip).any(|p| plan.jump_targets.contains(&p)) =>
                    {
                        Some(op)
                    }
                    _ => None,
                };
                match fused {
                    Some(op) => match (op, if_false) {
                        (Cmp::Lt, true) => dynasm!(ops ; jbe => t), // !(b > a)
                        (Cmp::Le, true) => dynasm!(ops ; jb => t),  // !(b >= a)
                        (Cmp::Gt, true) => dynasm!(ops ; jbe => t), // !(a > b)
                        (Cmp::Ge, true) => dynasm!(ops ; jb => t),  // !(a >= b)
                        (Cmp::Lt, false) => dynasm!(ops ; ja => t),
                        (Cmp::Le, false) => dynasm!(ops ; jae => t),
                        (Cmp::Gt, false) => dynasm!(ops ; ja => t),
                        (Cmp::Ge, false) => dynasm!(ops ; jae => t),
                        _ => unreachable!("flag fusion records ordered compares only"),
                    },
                    None => {
                        let c = gh(&plan, cond);
                        if if_false {
                            dynasm!(ops ; test Rq(c), Rq(c) ; jz => t);
                        } else {
                            dynasm!(ops ; test Rq(c), Rq(c) ; jnz => t);
                        }
                    }
                }
            }
            Instr::JumpIfNotLt { a, b, target } => {
                let (ax, bx) = (xh(&plan, a), xh(&plan, b));
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                dynasm!(ops ; ucomisd Rx(bx), Rx(ax) ; jbe => t); // !(a<b)
            }
            Instr::JumpIfNotLe { a, b, target } => {
                let (ax, bx) = (xh(&plan, a), xh(&plan, b));
                let t = region_target(target, start, end, &in_region, &mut exit_stubs, &mut ops);
                dynasm!(ops ; ucomisd Rx(bx), Rx(ax) ; jb => t); // !(a<=b)
            }
            Instr::Return { .. } | Instr::ReturnUndefined => {
                dynasm!(ops ; mov DWORD [rsi], ip as i32 ; jmp => flush_exit);
            }
            // ── W20 BOXREF element read ── `o = arr[i]` where the elements are
            // OBJECTS. Same three guards as the numeric arm below, and then the
            // element's `Value` BITS are stored verbatim into the register's
            // interpreter frame slot: that slot IS this register's home (see
            // `RegionPlan::box_regs`), so there is nothing to unbox, nothing to
            // re-encode, and no forgery risk.
            //
            // A HOLE deopts rather than storing, EXACTLY mirroring the memory
            // tier's arm and `jit_get_index`: an absent index resolves through the
            // PROTOTYPE CHAIN, which is a different answer from the bits sitting
            // in the dense Vec. OOB / negative / fractional / NaN keys and an
            // identity miss deopt for the same reason. Nothing is written before
            // any of those, so re-executing the op is sound.
            Instr::GetIndex { dst, key, .. } if plan.box_regs.contains(&dst) => {
                let j = ta_plan.access[&ip] as usize;
                let off = ta_base + 32 * j as i32;
                let kx = xh(&plan, key);
                let deopt = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                if !plan.hoist_pins.contains(&(j as u8)) {
                    crate::codegen::emit::emit_ta_pin_src_rax(&mut ops, ta_plan.pins[j].src);
                    dynasm!(ops
                        ; cmp rax, [rsp + off]        // receiver vs snapshot obj_bits
                        ; jne => deopt
                    );
                }
                dynasm!(ops ; cvttsd2si rcx, Rx(kx)); // index = trunc(key home)
                if !int_proven.contains(&key) {
                    dynasm!(ops
                        ; cvtsi2sd xmm0, rcx
                        ; ucomisd xmm0, Rx(kx)
                        ; jne => deopt                    // non-integral index
                        ; jp => deopt                     // NaN index
                    );
                }
                dynasm!(ops
                    ; cmp rcx, [rsp + off + 16]       // unsigned: i < len (catches <0, NaN/Inf)
                    ; jae => deopt
                    ; mov rdx, [rsp + off + 8]        // pinned items base
                    ; mov rax, [rdx + rcx * 8]        // items[i] (Value bits)
                    ; mov rdx, QWORD ARR_HOLE_BITS as i64
                    ; cmp rax, rdx
                    ; je => deopt                     // HOLE → interpreter (proto walk)
                    ; mov [rbx + dreg(dst)], rax      // the frame slot IS the home
                    ; jmp => done
                    ; => deopt
                    ; mov DWORD [rsi], ip as i32      // resume AT this ip
                    ; jmp => flush_exit
                    ; => done
                );
                lc = None;
            }
            // ── pinned-Float64Array element read ── x[i] → a direct movsd into the
            // dst xmm home (UNBOXED). Guards (any miss DEOPTs to the interpreter AT
            // this ip — index ops are all-or-nothing, so re-execution is sound):
            // (1) receiver identity vs the prologue snapshot; (2) integral index
            // (cvttsd2si round-trip unless `int_proven`); (3) unsigned bounds.
            Instr::GetIndex { dst, key, .. } => {
                let j = ta_plan.access[&ip] as usize;
                let off = ta_base + 32 * j as i32;
                let d = xh(&plan, dst);
                let kx = xh(&plan, key);
                let deopt = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                // W7: a hoisted pin's identity was checked ONCE at entry and
                // the region provably cannot change it — only the semantic
                // index/bounds/tag guards remain per access.
                if !plan.hoist_pins.contains(&(j as u8)) {
                    crate::codegen::emit::emit_ta_pin_src_rax(&mut ops, ta_plan.pins[j].src);
                    dynasm!(ops
                        ; cmp rax, [rsp + off]        // receiver vs snapshot obj_bits
                        ; jne => deopt
                    );
                }
                dynasm!(ops ; cvttsd2si rcx, Rx(kx)); // index = trunc(key home)
                if !int_proven.contains(&key) {
                    dynasm!(ops
                        ; cvtsi2sd xmm0, rcx
                        ; ucomisd xmm0, Rx(kx)
                        ; jne => deopt                    // non-integral index
                        ; jp => deopt                     // NaN index
                    );
                }
                dynasm!(ops
                    ; cmp rcx, [rsp + off + 16]       // unsigned: i < len (catches <0, NaN/Inf)
                    ; jae => deopt
                    ; mov rdx, [rsp + off + 8]        // pinned base
                );
                if is_arr_pin(ta_plan.pins[j].kind) {
                    // B95 dense ORDINARY Array: the element is a NaN-boxed Value
                    // (stride 8). `emit_box_to_home` is the same guard the prologue
                    // uses on a live-in — Int → cvtsi2sd, real double → movq,
                    // anything else (HOLE, bool, null/undefined, heap) → deopt.
                    // When this load feeds an index expression (`arr_int_loads`),
                    // `emit_box_int_to_home` keeps the same 3-insn `TAG_INT` fast
                    // path while proving integer-ness so downstream `GetIndex` ops
                    // skip `cvtsi2sd + ucomisd`.
                    dynasm!(ops ; mov rax, [rdx + rcx * 8]);
                    if arr_int_loads.contains(&ip) {
                        emit_box_int_to_home(&mut ops, d, deopt);
                    } else {
                        emit_box_to_home(&mut ops, d, deopt);
                    }
                    dynasm!(ops ; jmp => done);
                } else if ta_plan.pins[j].kind == 7 {
                    // kind-7 Float32Array: 4-byte f32 widened to f64. Inside unboxed
                    // XMM homes every SSE op handles arbitrary IEEE-754 NaN payloads
                    // identically, so NaN canonicalization is deferred to
                    // `write_through` / `flush_exit` (outside the hot loop).
                    dynasm!(ops
                        ; movss xmm0, [rdx + rcx * 4]
                        ; cvtss2sd Rx(d), xmm0
                        ; jmp => done
                    );
                } else {
                    // kind-8 Float64Array: the element IS a raw f64.
                    dynasm!(ops
                        ; movsd Rx(d), [rdx + rcx * 8]
                        ; jmp => done
                    );
                }
                dynasm!(ops
                    ; => deopt
                    ; mov DWORD [rsi], ip as i32      // resume AT this ip
                    ; jmp => flush_exit
                    ; => done
                );
                copy_clobber(&mut lc, d);
                lc = None;
            }
            // ── pinned-Float32Array/Float64Array element write ── x[i] = v → direct
            // store from the val xmm home. Same guards; an OOB store deopts (the
            // interpreter does the spec coerce-then-silent-noop). `val` is already
            // an f64 home, so the store is exact for every number.
            Instr::SetIndex { key, val, .. } => {
                let j = ta_plan.access[&ip] as usize;
                let off = ta_base + 32 * j as i32;
                let kx = xh(&plan, key);
                let vx = xh(&plan, val);
                let deopt = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                // W7: identity hoisted to entry for a hoisted pin (see GetIndex).
                if !plan.hoist_pins.contains(&(j as u8)) {
                    crate::codegen::emit::emit_ta_pin_src_rax(&mut ops, ta_plan.pins[j].src);
                    dynasm!(ops
                        ; cmp rax, [rsp + off]
                        ; jne => deopt
                    );
                }
                dynasm!(ops ; cvttsd2si rcx, Rx(kx));
                if !int_proven.contains(&key) {
                    dynasm!(ops
                        ; cvtsi2sd xmm0, rcx
                        ; ucomisd xmm0, Rx(kx)
                        ; jne => deopt
                        ; jp => deopt
                    );
                }
                dynasm!(ops
                    ; cmp rcx, [rsp + off + 16]
                    ; jae => deopt
                    ; mov rdx, [rsp + off + 8]
                );
                if ta_plan.pins[j].kind == 7 {
                    dynasm!(ops
                        ; cvtsd2ss xmm0, Rx(vx)
                        ; movss [rdx + rcx * 4], xmm0
                    );
                } else {
                    dynasm!(ops ; movsd [rdx + rcx * 8], Rx(vx)); // home f64 → element
                }
                dynasm!(ops
                    ; jmp => done
                    ; => deopt
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => flush_exit
                    ; => done
                );
                lc = None;
            }
            // Captured DataView member lookup.  The compiler evaluates the
            // reference before arguments (`GetProp; ...; CallWithThis`); the
            // pin snapshot revalidates the exact pristine prototype method and
            // this arm materialises that callable in the boxed frame slot.
            Instr::GetProp { .. }
                if ta_plan.captured_get(ip).is_some_and(|_| {
                    ta_plan
                        .access
                        .get(&ip)
                        .is_some_and(|&j| ta_plan.pins[j as usize].kind == DV_PIN_KIND)
                }) =>
            {
                let site = ta_plan.captured_get(ip).expect("captured DataView GetProp");
                debug_assert!(matches!(
                    proto.code[ip],
                    Instr::GetProp { obj, .. } if obj == site.obj
                ));
                let j = ta_plan.access[&ip] as usize;
                let off = ta_base + 32 * j as i32;
                let deopt = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                if !plan.hoist_pins.contains(&(j as u8)) {
                    crate::codegen::emit::emit_ta_pin_src_rax(&mut ops, ta_plan.pins[j].src);
                    dynasm!(ops
                        ; cmp rax, [rsp + off]
                        ; jne => deopt
                    );
                }
                dynasm!(ops
                    ; mov rax, QWORD site.callee_bits as i64
                    ; mov [rbx + dreg(site.callee)], rax
                    ; jmp => done
                    ; => deopt
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => flush_exit
                    ; => done
                );
                flag_cmp = None;
                lc = None;
            }
            // ── pinned-DataView get* read ── dv.getUint32(pos[, le]) → an inline
            // byte load, UNBOXED into the dst f64 home. `plan_region` admits a
            // CallMethod on this path ONLY as a pinned-DV get* (`pinned_dv`), with
            // pos typed Num and any read flag typed Bool, so this is the only
            // CallMethod shape that reaches the emitter. Guards mirror the
            // pinned-Float64Array GetIndex arm above — any miss DEOPTs to the
            // interpreter AT this ip, and the access is all-or-nothing (nothing is
            // written before the deopt), so re-execution is sound and the
            // interpreter's re-run raises whatever the miss stands for (the
            // RangeError for an OOB pos, the TypeError for a detached buffer):
            //   (1) receiver identity vs the prologue snapshot (a detached /
            //       shrunk-resizable / non-DataView receiver snapshots {0,0,0});
            //   (2) integral pos via the cvttsd2si round-trip (fractional/NaN pos
            //       deopts — the interpreter runs the ToIndex truncation);
            //   (3) signed bounds: pos < 0 or pos > byteLength - size deopts.
            // The result lands directly in the f64 home: an int kind converts
            // (exact — a u32 <= 2^32-1), a float kind moves but CANONICALISES NaN,
            // because raw bytes flushed from a home as Value bits could otherwise
            // alias a NaN-box tag. Scratch stays rax/rcx/rdx/xmm0: r8-r11 are
            // BOOL_GPRS homes (the endian flags live there).
            Instr::CallMethod { .. } | Instr::CallWithThis { .. } => {
                let (dst, arg_base, argc, name) = match proto.code[ip] {
                    Instr::CallMethod {
                        dst,
                        arg_base,
                        argc,
                        name,
                        ..
                    } => (dst, arg_base, argc, name),
                    Instr::CallWithThis { .. } => {
                        let site = match ta_plan.captured_call(ip) {
                            Some(site)
                                if ta_plan.access.get(&ip).is_some_and(|&j| {
                                    ta_plan.pins[j as usize].kind == DV_PIN_KIND
                                }) =>
                            {
                                site
                            }
                            _ => {
                                decline_emit(format_args!(
                                    "regalloc-emit-unhandled: {:?}",
                                    proto.code[ip]
                                ));
                                return None;
                            }
                        };
                        (site.dst, site.arg_base, site.argc, site.name)
                    }
                    _ => unreachable!(),
                };
                let kindid = match proto
                    .string_constants
                    .get(name as usize)
                    .and_then(|k| dv_get_kind(k))
                {
                    Some(k) => k,
                    None => {
                        decline_emit(format_args!(
                            "regalloc-emit-unhandled: {:?}",
                            proto.code[ip]
                        ));
                        return None;
                    }
                };
                let j = match ta_plan.access.get(&ip) {
                    Some(&j) if ta_plan.pins[j as usize].kind == DV_PIN_KIND => j as usize,
                    _ => {
                        decline_emit("regalloc-emit: DV CallMethod without a DataView pin");
                        return None;
                    }
                };
                let off = ta_base + 32 * j as i32;
                let size = [1i32, 1, 1, 2, 2, 4, 4, 4, 8][kindid as usize];
                let d = xh(&plan, dst);
                let px = xh(&plan, arg_base);
                let deopt = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                // W7: identity hoisted to entry for a hoisted pin (see the
                // GetIndex arm); the pos/bounds guards — the RangeError
                // semantics — stay per access.
                if !plan.hoist_pins.contains(&(j as u8)) {
                    crate::codegen::emit::emit_ta_pin_src_rax(&mut ops, ta_plan.pins[j].src);
                    dynasm!(ops
                        ; cmp rax, [rsp + off]        // receiver vs snapshot obj_bits
                        ; jne => deopt
                    );
                }
                dynasm!(ops
                    ; cvttsd2si rcx, Rx(px)           // pos = trunc(pos home)
                    ; cvtsi2sd xmm0, rcx
                    ; ucomisd xmm0, Rx(px)
                    ; jne => deopt                    // non-integral pos
                    ; jp => deopt                     // NaN pos
                    ; test rcx, rcx
                    ; js => deopt                     // negative → RangeError
                    ; mov rdx, [rsp + off + 16]       // byteLength
                    ; sub rdx, size
                    ; cmp rcx, rdx                    // signed: pos > byteLength-size
                    ; jg => deopt                     //  (incl. byteLength < size)
                    ; mov rdx, [rsp + off + 8]        // pinned base (data + byteOffset)
                );
                let le_big = ops.new_dynamic_label();
                let loaded = ops.new_dynamic_label();
                if size > 1 {
                    if let Some(&(fa, fb)) = plan.dv_flag_fuse.get(&ip) {
                        // Fused adjacent Eq: the flag is ToBoolean(a === b)
                        // over two Num homes. NaN (parity) or unequal → false
                        // → big-endian — exactly emit_dcmp's Eq (sete + setnp).
                        let (ax, bx) = (xh(&plan, fa), xh(&plan, fb));
                        dynasm!(ops
                            ; ucomisd Rx(ax), Rx(bx)
                            ; jp => le_big
                            ; jne => le_big
                        );
                    } else if argc == 2 {
                        // The flag is a Bool gpr home holding 0/1 — `test` IS
                        // ToBoolean here, exactly as on the INT tier (B22).
                        let lg = gh(&plan, arg_base + 1);
                        dynasm!(ops ; test Rq(lg), Rq(lg) ; jz => le_big);
                    } else {
                        // Absent flag = undefined = big-endian.
                        dynasm!(ops ; jmp => le_big);
                    }
                }
                // ── little-endian load ── ints land in eax, floats in xmm0.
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
                // ── land in the dst home ── `xorps` first: `cvtsi2sd` merges into
                // the low lane and would otherwise carry a false dependency on the
                // home's old contents (same idiom as the Bitwise arm above).
                match kindid {
                    // Uint32: the 32-bit load/bswap zero-extended eax into rax;
                    // the 64-bit convert is exact for every u32.
                    6 => dynasm!(ops
                        ; xorps Rx(d), Rx(d)
                        ; cvtsi2sd Rx(d), rax
                    ),
                    7 | 8 => {
                        // A loaded NaN keeps its payload through f64 arithmetic,
                        // and the exit flush writes home bits verbatim as a
                        // Value — so a payload aliasing a NaN-box tag would
                        // forge a tagged value. Canonicalise, exactly as the
                        // MEM tier's emit_box_f64_canon does.
                        let canon = ops.new_dynamic_label();
                        let fdone = ops.new_dynamic_label();
                        dynasm!(ops
                            ; ucomisd xmm0, xmm0
                            ; jp => canon                 // NaN → canonical QNAN
                            ; movapd Rx(d), xmm0
                            ; jmp => fdone
                            ; => canon
                            ; mov rax, QWORD QNAN_BITS as i64
                            ; movq Rx(d), rax
                            ; => fdone
                        );
                    }
                    // Int8/Uint8/Int16/Uint16/Int32: a signed i32 in eax.
                    _ => dynasm!(ops
                        ; xorps Rx(d), Rx(d)
                        ; cvtsi2sd Rx(d), eax
                    ),
                }
                // A FUSED access resumes at the ELIDED Eq (ip-1): the
                // interpreter recomputes the flag into the frame slot — which
                // native code never writes — then re-runs the call. The
                // re-executed window is exactly the pure Eq, whose operands'
                // homes were flushed holding the values it would have read.
                let resume_ip = if plan.dv_flag_fuse.contains_key(&ip) {
                    ip - 1
                } else {
                    ip
                };
                dynasm!(ops
                    ; jmp => done
                    ; => deopt
                    ; mov DWORD [rsi], resume_ip as i32
                    ; jmp => flush_exit
                    ; => done
                );
                copy_clobber(&mut lc, d);
                lc = None;
            }
            // ── pinned TypedArray `.length` ── the prologue snapshot's effective
            // length, converted into the dst's f64 home. The snapshot helper
            // took it only under the live pristine-getter proof (and never for a
            // length-tracking view of a growable shared buffer), and nothing
            // admitted on this tier can detach or resize a buffer -- there are
            // no calls -- so it stays exact for the whole native run. A hoisted
            // pin's identity was checked at entry; otherwise the live receiver
            // is compared against the snapshot and a miss resumes the
            // interpreter AT this read. The name is re-checked: the pin planner
            // makes a length marker only for `length`, and this keeps that an
            // assertion rather than an assumption.
            // Loop-invariant `GetProp` feeding a hoisted `TaPinSrc::Prop` pin
            // (e.g. `table.values[base + k]`, `model.mean[k]`): mirror the
            // entry-guarded TypedArray Value into the frame slot so any exit or
            // bail observes the exact JS value without executing a property IC.
            Instr::GetProp { dst, .. }
                if (plan.ta_recv_regs.contains(&dst) || plan.split_recv_lg.contains(&ip))
                    && ta_plan
                        .prop_defs
                        .get(&ip)
                        .is_some_and(|&j| plan.hoist_pins.contains(&j)) =>
            {
                let j = ta_plan.prop_defs[&ip] as usize;
                let off = ta_base + 32 * j as i32;
                dynasm!(ops
                    ; mov rax, [rsp + off]
                    ; mov [rbx + dreg(dst)], rax
                );
                flag_cmp = prev_flag;
            }
            Instr::GetProp { dst, name, .. }
                if double_ta_length_enabled()
                    && ta_plan
                        .access
                        .get(&ip)
                        .is_some_and(|&j| is_ta_len_pin(ta_plan.pins[j as usize].kind))
                    && proto.string_constants.get(name as usize).is_some_and(|k| k == "length") =>
            {
                let j = ta_plan.access[&ip] as usize;
                let off = ta_base + 32 * j as i32;
                let d = xh(&plan, dst);
                if plan.hoist_pins.contains(&(j as u8)) {
                    dynasm!(ops
                        ; mov rax, [rsp + off + 16]       // snapshot length
                        ; cvtsi2sd Rx(d), rax
                    );
                } else {
                    let deopt = ops.new_dynamic_label();
                    let done = ops.new_dynamic_label();
                    crate::codegen::emit::emit_ta_pin_src_rax(&mut ops, ta_plan.pins[j].src);
                    dynasm!(ops
                        ; cmp rax, [rsp + off]            // receiver vs snapshot obj_bits
                        ; jne => deopt
                        ; mov rax, [rsp + off + 16]       // snapshot length
                        ; cvtsi2sd Rx(d), rax
                        ; jmp => done
                        ; => deopt
                        ; mov DWORD [rsi], ip as i32      // resume AT this ip
                        ; jmp => flush_exit
                        ; => done
                    );
                }
                copy_clobber(&mut lc, d);
                lc = None;
            }
            // ── W20 ── `o.p` on the REGISTER tier. The receiver comes from its
            // frame slot (a `box_regs` member: either the element this loop just
            // read, or a live-in the region never writes), the 8-way probe runs
            // call-free on a hit, and the result is tag-guarded into the dst's
            // f64 home. See `emit_regalloc_ic_probe` for the register contract —
            // it is the reason this is a bespoke probe and not `emit_ic_probe`.
            Instr::GetProp { dst, obj, name } if plan.getprop_ips.contains(&ip) => {
                let h = heap.expect("getprop_ips non-empty implies heap helpers");
                let d = xh(&plan, dst);
                let deopt = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();

                // W21: a BOXREF receiver may be the row's one OWN accessor.
                // Intercept only the already-planned, byte-for-byte pass-through
                // getter before the IC probe. The guards are the same guards the
                // memory-tier accessor prefix uses, rewritten to clobber only
                // rax/rcx/rdx: r8..r11 are live Bool homes on this tier.
                //
                // No call, allocation or other user code occurs between the
                // receiver-version check and either absolute pointer read. A key
                // mutation/realloc therefore misses before a stale pointer is
                // dereferenced; an in-place __defineGetter__ swap is caught by
                // the independent accessor-function re-read. The field result is
                // dynamically guarded into the numeric home, so Int and double
                // both hit while any other Value falls through to the unchanged
                // probe/site-gate path with no home modified.
                if boxref_own_getter_enabled() {
                    if let Some(gp) = method_plan.and_then(|plans| plans.get(&ip)) {
                        for shape in &gp.shapes {
                            let Some((acc_addr, acc_bits, field_slot)) =
                                boxref_passthrough_getter(shape)
                            else {
                                continue;
                            };
                            own_getter_arms += 1;
                            let next = ops.new_dynamic_label();
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; mov rcx, QWORD shape.recv_bits as i64
                                ; cmp rax, rcx
                                ; jne => next
                                ; mov ecx, eax
                                ; mov edx, [r13 + rcx * 4]
                                ; cmp edx, DWORD shape.recv_ver as i32
                                ; jne => next
                                // The version check MUST precede both baked-address
                                // reads: either Vec may have reallocated.
                                ; mov rcx, QWORD acc_addr as i64
                                ; mov rcx, [rcx]
                                ; mov rdx, QWORD acc_bits as i64
                                ; cmp rcx, rdx
                                ; jne => next
                                ; mov rcx, QWORD shape.vals_ptr as i64
                                ; mov rax, [rcx + (field_slot as i32) * 8]
                            );
                            emit_box_to_home(&mut ops, d, next);
                            dynasm!(ops
                                ; jmp => done
                                ; => next
                            );
                        }
                    }
                }
                let direct_miss = ic_emit
                    .get((ic_site - h.ic_base_idx) as usize)
                    .is_some_and(|s| s.direct_miss);
                if direct_miss {
                    emit_regalloc_ic_direct(
                        &mut ops, h, ic_site, obj, name, probe_off, spill_off, deopt,
                    );
                } else {
                    emit_regalloc_ic_probe(
                        &mut ops, h, ic_site, obj, name, probe_off, spill_off, deopt,
                    );
                }
                // rax = the property's Value bits. Int → cvtsi2sd, double → movq,
                // anything else (a string, an object, undefined, a bool) DEOPTs:
                // the dst is an f64 home and cannot hold it. Nothing has been
                // written yet, so re-execution at this ip is sound.
                emit_box_to_home(&mut ops, d, deopt);
                dynasm!(ops
                    ; jmp => done
                    ; => deopt
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => flush_exit
                    ; => done
                );
                ic_site += 1;
                copy_clobber(&mut lc, d);
                lc = None;
            }
            // POST-PLAN hole: this region passed `region_can_compile` AND
            // `plan_region` (which types e.g. `Mod` and `MathOp{Imul,2}` as Num
            // defs), but this emitter has no arm for the op. The decline must be
            // NAMED: an unnamed fall to the memory tier makes the ABSENT
            // [decline-reason] line read as "runs regalloc" under the documented
            // tier-attribution rule (B32/B53). Behavior unchanged — still None.
            _ => {
                decline_emit(format_args!(
                    "regalloc-emit-unhandled: {:?}",
                    proto.code[ip]
                ));
                return None;
            }
        }
        // ── B94/B97 write-through ── a numeric def of a split receiver (B94) or
        // of a shared home read after the region (B97) must reach MEMORY as well
        // as its home, because `flush_exit` deliberately skips these registers
        // and memory is what the interpreter reads on any exit. Two
        // instructions, once per def; the receiver `LoadGlobal` half already
        // stored the object, and `wt_def_at` is what keeps this store off that
        // ip — for EITHER set, since a register can be in both. A
        // `dv_flag_elide` ip is NOT that class and deliberately keeps its
        // write-through: plan_region's "DV endian-flag fusion" admission proves
        // every exit inside the fused window resumes inside it and re-runs the
        // killing def, so that store is load-bearing, not symmetrical noise.
        if ta_plan.captured_get(ip).is_none() {
            if let Some(d) = wt_def_at(proto, &plan, ip) {
                if plan.split_recvs.contains(&d) || plan.write_through.contains(&d) {
                    if let Some(&Home::Xmm(h)) = plan.reg_home.get(&d) {
                        if has_f32_load {
                            dynasm!(ops
                                ; movq rax, Rx(h)
                                ; ucomisd Rx(h), Rx(h)
                                ; jnp > wt_ok
                                ; mov rax, QWORD QNAN_BITS as i64
                                ; wt_ok:
                                ; mov [rbx + dreg(d)], rax
                            );
                        } else {
                            dynasm!(ops
                                ; movq rax, Rx(h)
                                ; mov [rbx + dreg(d)], rax
                            );
                        }
                    }
                }
            }
        }
    }

    // ── exit stubs ── set the resume ip, then flush+restore+ret.
    for (target, label) in &exit_stubs {
        dynasm!(ops
            ; => *label
            ; mov DWORD [rsi], *target as i32
            ; jmp => flush_exit
        );
    }

    // ── flush_exit ── write every home back to the reg file / globals (so the
    // interpreter resumes with consistent state), restore xmm6..15 + the stack,
    // and return. [rsi] already holds the resume ip.
    dynasm!(ops ; => flush_exit);
    for &(r, x) in &plan.num_regs {
        // The B94 split receiver is written through at each def, so memory is
        // already current; flushing its home here would overwrite the receiver
        // object at any exit taken inside the receiver range.
        // B97: a shared home may hold ANOTHER register's value by now; the
        // write-through at each def already put this one's value in its slot.
        if plan.split_recvs.contains(&r) || plan.write_through.contains(&r) {
            continue;
        }
        if has_f32_load {
            dynasm!(ops
                ; movq rax, Rx(x)
                ; ucomisd Rx(x), Rx(x)
                ; jnp > fl_ok
                ; mov rax, QWORD QNAN_BITS as i64
                ; fl_ok:
                ; mov [rbx + dreg(r)], rax
            );
        } else {
            dynasm!(ops ; movq rax, Rx(x) ; mov [rbx + dreg(r)], rax);
        }
    }
    for &(r, g) in &plan.bool_regs {
        // Box the 0/1 in the gpr into a Bool Value.
        dynasm!(ops
            ; mov rax, QWORD BOOL_TAG as i64
            ; or rax, Rq(g)
            ; mov [rbx + dreg(r)], rax
        );
    }
    for &(gi, x) in &plan.globs {
        if has_f32_load {
            dynasm!(ops
                ; movq rax, Rx(x)
                ; ucomisd Rx(x), Rx(x)
                ; jnp > gl_ok
                ; mov rax, QWORD QNAN_BITS as i64
                ; gl_ok:
                ; mov [r12 + (gi as i32) * 8], rax
            );
        } else {
            dynasm!(ops ; movq rax, Rx(x) ; mov [r12 + (gi as i32) * 8], rax);
        }
    }
    emit_region_restore_used(&mut ops, xmm_off, frame, &used_xmm);

    // ── entry_bail ── a live-in type guard failed; nothing was computed yet, so
    // restore (NO flush — reg file / globals are still consistent) and resume at
    // the header. [rsi] is set here to the loop header.
    dynasm!(ops
        ; => entry_bail
        ; mov DWORD [rsi], start as i32
    );
    emit_region_restore_used(&mut ops, xmm_off, frame, &used_xmm);

    let buf = match crate::codegen::finalize_code(ops) {
        Some(b) => b,
        None => {
            decline_emit("regalloc-emit: assembler finalize failed");
            return None;
        }
    };
    // W7 attribution: code-byte length with pins, so the hoist's size delta is
    // one grep away (run again under ZIPP_NO_GUARD_HOIST=1 and diff the line).
    if !ta_plan.pins.is_empty() && crate::jitlog_enabled() {
        eprintln!(
            "[jit] DOUBLE region [{start},{end}] guard-hoist pins={}/{} code={}b",
            plan.hoist_pins.len(),
            ta_plan.pins.len(),
            buf.len()
        );
        log_pinned_recvs("DOUBLE", start, end, proto, &plan);
    }
    if needs_ic && crate::jitlog_enabled() {
        let mut gps: Vec<usize> = plan.getprop_ips.iter().copied().collect();
        gps.sort_unstable();
        eprintln!(
            "[jit] DOUBLE region [{start},{end}] BOXREF box_regs={} getprops={gps:?} own_getters={own_getter_arms} code={}b",
            plan.box_regs.len(),
            buf.len()
        );
    }
    let entry_ptr = buf.ptr(dynasmrt::AssemblyOffset(0));
    Some((
        JitFn {
            _buf: buf,
            entry: entry_ptr,
            self_binding: None,
            int_tier: false,
            osr_heads: Box::default(),
        },
        RegionForms { boxref: needs_ic, vectors },
        ta_pin_caches,
    ))
}
