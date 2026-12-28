// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

/// Mark explicit returns whose bytecode lies in a structured `PushFinally`
/// protected interval. The compiler lays each protected body out strictly
/// between its push and the forward handler target; the target itself runs
/// after that handler has been popped. Nested intervals naturally raise the
/// depth above one.
///
/// This is deliberately a compile-time map: unprotected returns retain their
/// byte-identical `NO_BAIL` epilogue, while a protected return can hand its
/// exact instruction back to the interpreter to perform completion routing.
/// The difference sweep is linear even for hostile deeply-nested source.
fn tierc_protected_return_map(code: &[Instr]) -> Vec<bool> {
    if !code.iter().any(|i| matches!(i, Instr::PushFinally { .. })) {
        return Vec::new();
    }
    let mut depth_delta = vec![0i32; code.len() + 1];
    for (push_ip, instr) in code.iter().enumerate() {
        let Instr::PushFinally { target, .. } = *instr else {
            continue;
        };
        let start = push_ip + 1;
        let end = (target as usize).min(code.len());
        if start < end {
            depth_delta[start] += 1;
            depth_delta[end] -= 1;
        }
    }

    let mut depth = 0i32;
    let mut protected = vec![false; code.len()];
    for (ip, instr) in code.iter().enumerate() {
        depth += depth_delta[ip];
        debug_assert!(depth >= 0, "unbalanced structured finally intervals");
        protected[ip] =
            depth != 0 && matches!(instr, Instr::Return { .. } | Instr::ReturnUndefined);
    }
    protected
}

env_off_switch!(
    /// `ZIPP_NO_TIERC_THROW=1` leaves every function holding a `throw`
    /// interpreted, as before Tier C admitted it.
    fn tierc_throw_enabled() = "ZIPP_NO_TIERC_THROW"
);

env_off_switch!(
    /// `ZIPP_NO_TIERC_TRY=1` leaves every function holding a `try`/`catch`
    /// (or a BigInt literal) interpreted, as before Tier C admitted them.
    fn tierc_try_enabled() = "ZIPP_NO_TIERC_TRY"
);

env_off_switch!(
    /// Defer flat-ASCII builder metadata across a compiler-proved call-free
    /// Tier-C loop. `ZIPP_NO_STR_APPEND_CURSOR=1` restores one
    /// `jit_str_append_index_ascii` boundary crossing per appended character.
    fn str_append_cursor_enabled() = "ZIPP_NO_STR_APPEND_CURSOR"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TiercStrAppendCursorPlan {
    append_ip: usize,
    acc: u16,
    obj: u16,
    key: u16,
}

/// A cursor may carry the mutable builder only in its canonical accumulator
/// register. The local-accumulator lowering already proves its in-loop
/// statement-result copies dead, but cursor lifetime extends through the
/// function epilogue, where post-loop bytecode is otherwise unrestricted.
/// Re-run the compiler's whole-function dominating-write proof for every
/// non-self copy so no copied builder bits can reach a later read, including a
/// truthiness helper, another Move, a store, or Return.
fn tierc_str_append_cursor_moves_safe(code: &[Instr], header: usize, acc: u16) -> bool {
    let mut targets = vec![false; code.len()];
    for instr in code {
        if let Some(target) = bytecode_control_target(instr).map(|target| target as usize) {
            if target < targets.len() {
                targets[target] = true;
            }
        }
    }
    for (ip, instr) in code.iter().enumerate().skip(header) {
        if let Instr::Move { dst, src } = *instr {
            if src == acc
                && dst != acc
                && !crate::compile::write_dst_unobservable(code, &targets, dst, ip, None)
            {
                return false;
            }
        }
    }
    true
}

/// Once a cursor is active, native control may not leave the audited
/// `header..code.len()` span except through Return/fallthrough and the shared
/// epilogue. The selected unconditional loop back-edge is the sole permitted
/// backward edge; in particular a backward conditional must not jump into
/// unaudited bytecode while raw bytes are still unpublished.
fn tierc_str_append_cursor_flow_closed(code: &[Instr], header: usize, backedge: usize) -> bool {
    for (ip, instr) in code.iter().enumerate().skip(header) {
        let Some(target) = bytecode_control_target(instr).map(|target| target as usize) else {
            continue;
        };
        if target < header || target > code.len() {
            return false;
        }
        if target < ip
            && !(ip == backedge && target == header && matches!(instr, Instr::Jump { .. }))
        {
            return false;
        }
    }
    true
}

/// Admit one deferred ASCII append cursor only when the bytecode and the
/// already-selected Tier-C reductions prove its whole live span contains no
/// allocation, helper/user call, or observation of the builder's contents.
///
/// The sole nontrivial allowance is a B205 random-scale head: its covered
/// `Math.random()*k|0` source window contains a CallMethod in bytecode, but the
/// emitter replaces that entire window with guarded xorshift arithmetic. Any
/// guard miss exits through the shared epilogue before interpreter replay.
fn tierc_str_append_cursor_plan(
    proto: &FuncProto,
    random_fuse: &FxHashMap<usize, crate::codegen::RandomScaleFusePlan>,
    random_fuse_covered: &[bool],
    meter: Option<crate::codegen::meter::Meter>,
) -> Option<TiercStrAppendCursorPlan> {
    // (A generator's loop can suspend with the cursor live.)
    if !str_append_cursor_enabled() || meter.is_some() || proto.code.is_empty() || proto.is_generator || proto.is_async {
        return None;
    }
    let mut found = None;
    for (ip, instr) in proto.code.iter().enumerate() {
        if let Instr::StrAppendIndex {
            dst, a, obj, key, ..
        } = *instr
        {
            if found.is_some() || dst != a || obj == a || key == a {
                return None;
            }
            found = Some(TiercStrAppendCursorPlan {
                append_ip: ip,
                acc: a,
                obj,
                key,
            });
        }
    }
    let plan = found?;

    // The append must be inside one explicit back-edge. Starting the proof at
    // that header covers every later iteration after the cursor becomes live;
    // extending it to function end covers all loop exits before Return.
    let (header, backedge) = proto
        .code
        .iter()
        .enumerate()
        .skip(plan.append_ip + 1)
        .find_map(|(ip, instr)| match *instr {
            Instr::Jump { target }
                if (target as usize) <= plan.append_ip && plan.append_ip <= ip =>
            {
                Some((target as usize, ip))
            }
            _ => None,
        })?;

    if !tierc_str_append_cursor_flow_closed(&proto.code, header, backedge)
        || !tierc_str_append_cursor_moves_safe(&proto.code, header, plan.acc)
    {
        return None;
    }

    for ip in header..proto.code.len() {
        if random_fuse_covered.get(ip).copied().unwrap_or(false) {
            continue;
        }
        if random_fuse.contains_key(&ip)
            && random_fuse_covered.get(ip + 1).copied().unwrap_or(false)
        {
            continue;
        }
        let instr = &proto.code[ip];

        // `Move` only transports Value bits. The independent whole-function
        // check above proves every non-self accumulator copy is overwritten
        // before any read, so no copied builder alias can reach these uses.
        if instr_uses(instr).contains(&plan.acc)
            && !matches!(
                instr,
                Instr::StrAppendIndex { .. } | Instr::Move { .. } | Instr::Return { .. }
            )
        {
            return None;
        }
        let allowed_acc_write = matches!(instr, Instr::StrAppendIndex { .. })
            || matches!(instr, Instr::Move { dst, src } if dst == src);
        if writes_reg(instr) == Some(plan.acc) && !allowed_acc_write {
            return None;
        }

        // Closed call-free emission set. Every runtime type mismatch in these
        // arms jumps directly to the epilogue; none calls a helper before it.
        let pure = matches!(
            instr,
            Instr::LoadInt { .. }
                | Instr::LoadBool { .. }
                | Instr::LoadNull { .. }
                | Instr::LoadUndefined { .. }
                | Instr::LoadConst { .. }
                | Instr::LoadGlobal { .. }
                | Instr::Move { .. }
                | Instr::AddInt { .. }
                | Instr::Mul { .. }
                | Instr::Bitwise { .. }
                | Instr::Gt { .. }
                | Instr::Jump { .. }
                | Instr::JumpIfFalse { .. }
                | Instr::StrAppendIndex { .. }
                | Instr::Return { .. }
                | Instr::ReturnUndefined
        ) || matches!(instr, Instr::UpvalGet { .. }) && tierc_upval_inline_enabled();
        if !pure {
            return None;
        }
    }
    Some(plan)
}

#[cfg(test)]
mod str_append_cursor_proof_tests {
    use super::*;

    #[test]
    fn copied_accumulator_must_be_overwritten_before_any_read() {
        let observable = vec![
            Instr::Move { dst: 3, src: 2 },
            Instr::JumpIfFalse { cond: 3, target: 3 },
            Instr::Return { src: 2 },
            Instr::Return { src: 2 },
        ];
        assert!(!tierc_str_append_cursor_moves_safe(&observable, 0, 2));

        let overwritten = vec![
            Instr::Move { dst: 3, src: 2 },
            Instr::LoadInt { dst: 3, val: 1 },
            Instr::JumpIfFalse { cond: 3, target: 3 },
            Instr::Return { src: 2 },
        ];
        assert!(tierc_str_append_cursor_moves_safe(&overwritten, 0, 2));
    }

    #[test]
    fn conditional_backedge_cannot_escape_the_audited_span() {
        let closed = vec![
            Instr::LoadInt { dst: 1, val: 1 },
            Instr::JumpIfFalse { cond: 1, target: 3 },
            Instr::Jump { target: 0 },
            Instr::Return { src: 1 },
        ];
        assert!(tierc_str_append_cursor_flow_closed(&closed, 0, 2));

        let escaping = vec![
            Instr::LoadInt { dst: 1, val: 1 },
            Instr::JumpIfFalse { cond: 1, target: 0 },
            Instr::Jump { target: 1 },
            Instr::Return { src: 1 },
        ];
        assert!(!tierc_str_append_cursor_flow_closed(&escaping, 1, 2));
    }
}

env_off_switch! {
    /// Admit numeric remainder into Tier C.  The emitted prefix handles only
    /// integer-valued Number operands; zero divisors, fractional values, BigInts,
    /// and observable ToNumeric coercions decline before doing any work and resume
    /// at the original bytecode.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_mod_enabled() = "ZIPP_NO_TIERC_MOD"
}

env_off_switch! {
    /// Admit RequireObjectCoercible into Tier C.  It is a no-op for every value
    /// except null/undefined; those two exact bit patterns exit before effects so
    /// the interpreter remains responsible for constructing and throwing the
    /// TypeError.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_check_coercible_enabled() = "ZIPP_NO_TIERC_CHECK_COERCIBLE"
}

env_off_switch! {
    /// Admit the two non-callback Map mutations used by warm application code.
    /// Generated code still proves the live receiver resolves to the main-realm
    /// intrinsic before the helper performs any mutation.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_coll_mutate_enabled() = "ZIPP_NO_TIERC_COLL_MUTATE"
}

env_off_switch! {
    /// Admit guarded primitive-string `toUpperCase()` into Tier C.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_string_upper_enabled() = "ZIPP_NO_TIERC_STRING_UPPER"
}

env_off_switch! {
    /// Admit the dynamically-resolved zero-argument `random` method into Tier C.
    /// This deliberately remains a `CallMethod`: the helper re-reads the live
    /// property on every IC miss, so replacing `Math.random` is still observable.
    /// The same-binary switch isolates the whole-function-entry benefit from the
    /// arrow-local/string changes used by the NanoID workload.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_random_method_enabled() = "ZIPP_NO_TIERC_RANDOM_METHOD"
}

env_off_switch! {
    /// Native-to-native prefix for an admitted Tier-C `CallMethod`. The helper
    /// resolves the live data property through the interpreter IC and declines to
    /// the unchanged generic call helper unless the current callee has a Tier-C
    /// entry. Kept separately switchable from admission for direct A/B evidence.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_method_crosscall_enabled() = "ZIPP_NO_METHOD_CROSSCALL"
}

env_off_switch! {
    /// Bounded own-data `CallMethod` prefix: consume an already-filled guardable
    /// `OwnData { shape, slot }` IC way without cloning/hashing the property name.
    /// The runtime helper revalidates exact shape/slot/key/descriptor and re-reads
    /// the live callee before delegating to the unchanged Tier-C cross-call.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_method_own_slot_direct_enabled() = "ZIPP_NO_METHOD_OWN_SLOT_DIRECT"
}

env_off_switch! {
    /// Inline a root-realm own-data method whose closed numeric body accesses
    /// directly-routable globals through the transactional typed lane.
    /// `ZIPP_NO_TIERC_METHOD_GLOBAL_INLINE=1` restores the unchanged live
    /// method-cross-call path for same-binary mechanism measurements.
    fn tierc_method_global_inline_enabled() = "ZIPP_NO_TIERC_METHOD_GLOBAL_INLINE"
}

env_off_switch! {
    /// Scalar-replace a fresh one-step object/array literal when every use is
    /// an exact projection in one return-ending Tier-C basic block. Metered and
    /// GC-stress VMs decline separately; `ZIPP_NO_TIERC_BLOCK_SROA=1` restores
    /// the ordinary allocation/property helpers for a same-binary A/B.
    fn tierc_block_sroa_enabled() = "ZIPP_NO_TIERC_BLOCK_SROA"
}

env_off_switch! {
    /// `ZIPP_NO_TIERC_YIELD_ENTRY=1`: a Tier C body bails at every yield
    /// head, as before `jit_tierc_run_region`.
    #[cfg(jit_native)]
    fn tierc_yield_entry_enabled() = "ZIPP_NO_TIERC_YIELD_ENTRY"
}

env_off_switch! {
    /// `ZIPP_NO_TIERC_YIELD_ROUTE_EPOCH=1`: keep requiring `global_route_epoch == 0`
    /// on Tier C direct `yield_entry` transitions even when the target region
    /// executes no global loads or stores (same-binary A/B).
    fn tierc_yield_route_epoch_enabled() = "ZIPP_NO_TIERC_YIELD_ROUTE_EPOCH"
}

env_off_switch! {
    /// `ZIPP_NO_TIERC_DV_LANE=1`: a Tier C DataView accessor call takes the
    /// general method route, as before `jit_dv_method_call`.
    #[cfg(jit_native)]
    fn tierc_dv_lane_enabled() = "ZIPP_NO_TIERC_DV_LANE"
}

env_off_switch! {
    /// `ZIPP_NO_TIERC_BITWISE_SLOW=1`: a Tier C bitwise op whose operand is
    /// off the inline path bails, as before `jit_bitwise_slow`.
    #[cfg(jit_native)]
    fn tierc_bitwise_slow_enabled() = "ZIPP_NO_TIERC_BITWISE_SLOW"
}

env_off_switch! {
    /// Admit unary numeric negation into Tier C. The emitted path flips the f64
    /// sign bit (preserving JavaScript's `-(+0) === -0`) and side-effectlessly
    /// declines non-numeric operands to the exact interpreter instruction.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_neg_enabled() = "ZIPP_NO_TIERC_NEG"
}

env_off_switch! {
    /// Admit a statically named property delete as a deliberately cold exact-ip
    /// exit from Tier C.  The common path keeps the surrounding function native;
    /// if execution reaches the delete, generated code performs no part of the
    /// operation and resumes the interpreter at that bytecode.  This preserves
    /// ToObject, configurability, strict-mode throwing and proxy semantics without
    /// duplicating any of them in native code.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_cold_delete_enabled() = "ZIPP_NO_TIERC_COLD_DELETE"
}

env_off_switch! {
    /// Forward an immediately preceding captured read/write into the next read of
    /// the same upvalue. There is no call, allocation, branch target, or other VM
    /// action between the two bytecodes, so the source register and the cell must
    /// still contain identical `Value` bits. This removes one win64 helper crossing
    /// per hostile-pipeline activation while retaining an exact-ip TDZ guard.
    /// `ZIPP_NO_TIERC_UPVAL_FORWARD=1` restores the helper call for A/B evidence.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_upval_forward_enabled() = "ZIPP_NO_TIERC_UPVAL_FORWARD"
}

env_off_switch! {
    /// Fuse the compiler's exact captured-counter lowering
    /// `get; 1; add; 0; or; set` through one resolved-cell helper. Disabled for a
    /// metered VM by the planner below: skipping five bytecodes must never reduce a
    /// sandbox's instruction charge. `ZIPP_NO_TIERC_UPVAL_INC_I32=1` restores the
    /// unfused sequence for a same-binary A/B.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_upval_inc_i32_enabled() = "ZIPP_NO_TIERC_UPVAL_INC_I32"
}

env_off_switch! {
    /// B189: emit `UpvalGet` as three inline loads (activation upvalue base →
    /// cell index → cell-value mirror) instead of the resolving helper call.
    /// `ZIPP_NO_TIERC_UPVAL_INLINE=1` restores the helper for a same-binary A/B.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_upval_inline_enabled() = "ZIPP_NO_TIERC_UPVAL_INLINE"
}

env_off_switch! {
    /// Fuse a bounded straight-line chain of captured i32 xorshift assignments.
    /// This is deliberately a bytecode-shape optimization, not a PRNG intrinsic:
    /// every accepted step may use an arbitrary constant count and any of `<<`,
    /// `>>`, or `>>>` in the generic expression `x ^= x SHIFT count`.
    ///
    /// The planner declines under instruction metering because one helper replaces
    /// several bytecodes. `ZIPP_NO_TIERC_UPVAL_XORSHIFT=1` keeps a same-binary
    /// unfused route for performance and semantic differential testing.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_upval_xorshift_enabled() = "ZIPP_NO_TIERC_UPVAL_XORSHIFT"
}

env_off_switch! {
    /// Direct-slot counterpart used by module/top-level lexical bindings. It has a
    /// distinct switch because a real workload may exercise the global shape while
    /// a closure microbenchmark exercises only the captured-cell helper.
    #[cfg(jit_native)]
    #[inline]
    fn tierc_global_xorshift_enabled() = "ZIPP_NO_TIERC_GLOBAL_XORSHIFT"
}

#[cfg(jit_native)]
#[derive(Clone, Copy)]
struct TiercUpvalIncI32 {
    idx: u16,
    old_dst: u16,
    one_dst: u16,
    add_dst: u16,
    zero_dst: u16,
    new_dst: u16,
}

#[cfg(jit_native)]
fn tierc_upval_inc_i32_at(code: &[Instr], ip: usize) -> Option<TiercUpvalIncI32> {
    let [Instr::UpvalGet { dst: old_dst, idx }, Instr::LoadInt {
        dst: one_dst,
        val: 1,
    }, Instr::Add {
        dst: add_dst,
        a: add_a,
        b: add_b,
    }, Instr::LoadInt {
        dst: zero_dst,
        val: 0,
    }, Instr::Bitwise {
        dst: new_dst,
        a: or_a,
        b: or_b,
        op: crate::bytecode::BitwiseOp::Or,
    }, Instr::UpvalSet { idx: set_idx, src }] = code.get(ip..ip.checked_add(6)?)?
    else {
        return None;
    };
    if old_dst == one_dst
        || add_dst == zero_dst
        || !((*add_a == *old_dst && *add_b == *one_dst)
            || (*add_b == *old_dst && *add_a == *one_dst))
        || !((*or_a == *add_dst && *or_b == *zero_dst) || (*or_b == *add_dst && *or_a == *zero_dst))
        || set_idx != idx
        || src != new_dst
    {
        return None;
    }
    Some(TiercUpvalIncI32 {
        idx: *idx,
        old_dst: *old_dst,
        one_dst: *one_dst,
        add_dst: *add_dst,
        zero_dst: *zero_dst,
        new_dst: *new_dst,
    })
}

#[cfg(jit_native)]
const TIER_C_XORSHIFT_MAX_STEPS: usize = 8;

#[cfg(jit_native)]
#[derive(Clone, Copy)]
struct TiercUpvalXorShiftStep {
    first_dst: u16,
    second_dst: u16,
    amount_dst: u16,
    shifted_dst: u16,
    result_dst: u16,
    /// 0 = Shl, 1 = Shr, 2 = Ushr. Kept compact for the helper plan word.
    kind: u8,
    amount_value: i32,
    amount: u8,
}

#[cfg(jit_native)]
const EMPTY_TIER_C_XORSHIFT_STEP: TiercUpvalXorShiftStep = TiercUpvalXorShiftStep {
    first_dst: 0,
    second_dst: 0,
    amount_dst: 0,
    shifted_dst: 0,
    result_dst: 0,
    kind: 0,
    amount_value: 0,
    amount: 0,
};

#[cfg(jit_native)]
#[derive(Clone, Copy)]
struct TiercUpvalXorShift {
    idx: u16,
    count: u8,
    /// Low nibble is the count; each following seven-bit instruction is
    /// `(amount << 2) | kind`. This fits eight generic steps in one u64 arg.
    packed: u64,
    steps: [TiercUpvalXorShiftStep; TIER_C_XORSHIFT_MAX_STEPS],
}

#[cfg(jit_native)]
fn tierc_upval_xorshift_step_at(
    code: &[Instr],
    ip: usize,
) -> Option<(u16, TiercUpvalXorShiftStep)> {
    use crate::bytecode::BitwiseOp as B;
    let [Instr::UpvalGet {
        dst: first_dst,
        idx,
    }, Instr::UpvalGet {
        dst: second_dst,
        idx: second_idx,
    }, Instr::LoadInt {
        dst: amount_dst,
        val: amount,
    }, Instr::Bitwise {
        dst: shifted_dst,
        a: shift_a,
        b: shift_b,
        op: shift_op,
    }, Instr::Bitwise {
        dst: result_dst,
        a: xor_a,
        b: xor_b,
        op: B::Xor,
    }, Instr::UpvalSet {
        idx: set_idx,
        src: set_src,
    }] = code.get(ip..ip.checked_add(6)?)?
    else {
        return None;
    };
    let kind = match shift_op {
        B::Shl => 0,
        B::Shr => 1,
        B::Ushr => 2,
        _ => return None,
    };
    // These exclusions prove that the generic algebraic value used by the
    // helper is also the value the register machine would read after its
    // preceding destination writes. Other aliases are harmless and are
    // materialized in exact bytecode order by the emitter.
    if second_idx != idx
        || set_idx != idx
        || set_src != result_dst
        || shift_a != second_dst
        || shift_b != amount_dst
        || !((*xor_a == *first_dst && *xor_b == *shifted_dst)
            || (*xor_b == *first_dst && *xor_a == *shifted_dst))
        || second_dst == amount_dst
        || first_dst == amount_dst
        || first_dst == shifted_dst
    {
        return None;
    }
    Some((
        *idx,
        TiercUpvalXorShiftStep {
            first_dst: *first_dst,
            second_dst: *second_dst,
            amount_dst: *amount_dst,
            shifted_dst: *shifted_dst,
            result_dst: *result_dst,
            kind,
            amount_value: *amount,
            amount: (*amount as u32 & 31) as u8,
        },
    ))
}

#[cfg(jit_native)]
fn tierc_upval_xorshift_at(
    code: &[Instr],
    targeted: &[bool],
    ip: usize,
) -> Option<TiercUpvalXorShift> {
    let mut plan = TiercUpvalXorShift {
        idx: 0,
        count: 0,
        packed: 0,
        steps: [EMPTY_TIER_C_XORSHIFT_STEP; TIER_C_XORSHIFT_MAX_STEPS],
    };
    for slot in 0..TIER_C_XORSHIFT_MAX_STEPS {
        let at = ip.checked_add(slot.checked_mul(6)?)?;
        let Some((idx, step)) = tierc_upval_xorshift_step_at(code, at) else {
            break;
        };
        if slot != 0 && idx != plan.idx {
            break;
        }
        let end = at.checked_add(6)?;
        // The first label remains a legal entry into the fused plan. Every
        // other skipped label, including a later chained step's first read,
        // must be unreachable from an internal edge.
        let check_from = at + usize::from(slot == 0);
        if targeted.get(check_from..end)?.iter().any(|&target| target) {
            break;
        }
        if slot == 0 {
            plan.idx = idx;
        }
        plan.steps[slot] = step;
        plan.count += 1;
        plan.packed |= ((step.kind as u64) | ((step.amount as u64) << 2)) << (4 + slot * 7);
    }
    if plan.count == 0 {
        None
    } else {
        plan.packed |= plan.count as u64;
        Some(plan)
    }
}

#[cfg(jit_native)]
#[derive(Clone, Copy)]
struct TiercGlobalXorShift {
    idx: u32,
    count: u8,
    steps: [TiercUpvalXorShiftStep; TIER_C_XORSHIFT_MAX_STEPS],
}

#[cfg(jit_native)]
fn tierc_global_xorshift_step_at(
    code: &[Instr],
    ip: usize,
) -> Option<(u32, TiercUpvalXorShiftStep)> {
    use crate::bytecode::BitwiseOp as B;
    let [Instr::LoadGlobal {
        dst: first_dst,
        idx,
    }, Instr::LoadGlobal {
        dst: second_dst,
        idx: second_idx,
    }, Instr::LoadInt {
        dst: amount_dst,
        val: amount,
    }, Instr::Bitwise {
        dst: shifted_dst,
        a: shift_a,
        b: shift_b,
        op: shift_op,
    }, Instr::Bitwise {
        dst: result_dst,
        a: xor_a,
        b: xor_b,
        op: B::Xor,
    }, Instr::StoreGlobal {
        idx: set_idx,
        src: set_src,
    }
    | Instr::StoreGlobalStrict {
        idx: set_idx,
        src: set_src,
    }
    | Instr::StoreGlobalResolved {
        idx: set_idx,
        src: set_src,
    }] = code.get(ip..ip.checked_add(6)?)?
    else {
        return None;
    };
    let kind = match shift_op {
        B::Shl => 0,
        B::Shr => 1,
        B::Ushr => 2,
        _ => return None,
    };
    if second_idx != idx
        || set_idx != idx
        || set_src != result_dst
        || shift_a != second_dst
        || shift_b != amount_dst
        || !((*xor_a == *first_dst && *xor_b == *shifted_dst)
            || (*xor_b == *first_dst && *xor_a == *shifted_dst))
        || second_dst == amount_dst
        || first_dst == amount_dst
        || first_dst == shifted_dst
    {
        return None;
    }
    Some((
        *idx,
        TiercUpvalXorShiftStep {
            first_dst: *first_dst,
            second_dst: *second_dst,
            amount_dst: *amount_dst,
            shifted_dst: *shifted_dst,
            result_dst: *result_dst,
            kind,
            amount_value: *amount,
            amount: (*amount as u32 & 31) as u8,
        },
    ))
}

#[cfg(jit_native)]
fn tierc_global_xorshift_at(
    code: &[Instr],
    targeted: &[bool],
    ip: usize,
) -> Option<TiercGlobalXorShift> {
    let mut plan = TiercGlobalXorShift {
        idx: 0,
        count: 0,
        steps: [EMPTY_TIER_C_XORSHIFT_STEP; TIER_C_XORSHIFT_MAX_STEPS],
    };
    for slot in 0..TIER_C_XORSHIFT_MAX_STEPS {
        let at = ip.checked_add(slot.checked_mul(6)?)?;
        let Some((idx, step)) = tierc_global_xorshift_step_at(code, at) else {
            break;
        };
        if slot != 0 && idx != plan.idx {
            break;
        }
        let end = at.checked_add(6)?;
        let check_from = at + usize::from(slot == 0);
        if targeted.get(check_from..end)?.iter().any(|&target| target) {
            break;
        }
        if slot == 0 {
            plan.idx = idx;
        }
        plan.steps[slot] = step;
        plan.count += 1;
    }
    (plan.count != 0).then_some(plan)
}

/// Starting with a tagged Int in RAX, reconstruct every destination written by
/// a recognized xorshift chain in exact bytecode order. The raw current i32 is
/// kept in R11D. The final boxed result remains in RAX for a direct global-slot
/// commit (the captured-cell helper has already committed its copy).
#[cfg(jit_native)]
fn emit_tierc_xorshift_registers(
    ops: &mut crate::codegen::X64Asm,
    steps: &[TiercUpvalXorShiftStep],
) {
    dynasm!(ops ; mov r11d, eax);
    for (step_no, &step) in steps.iter().enumerate() {
        if step_no == 0 {
            dynasm!(ops
                ; mov [rbx + dreg(step.first_dst)], rax
                ; mov [rbx + dreg(step.second_dst)], rax
            );
        } else {
            dynasm!(ops ; mov eax, r11d);
            box_eax(ops, step.first_dst);
            dynasm!(ops
                ; mov rax, [rbx + dreg(step.first_dst)]
                ; mov [rbx + dreg(step.second_dst)], rax
            );
        }
        let amount_bits = Value::int(step.amount_value).bits();
        dynasm!(ops
            ; mov rax, QWORD amount_bits as i64
            ; mov [rbx + dreg(step.amount_dst)], rax
            ; mov eax, r11d
            ; mov ecx, step.amount as i32
        );
        match step.kind {
            0 => dynasm!(ops ; shl eax, cl),
            1 => dynasm!(ops ; sar eax, cl),
            2 => dynasm!(ops ; shr eax, cl),
            _ => unreachable!("validated Tier-C xorshift kind"),
        }
        dynasm!(ops ; mov r10d, eax);
        if step.kind == 2 {
            let as_dbl = ops.new_dynamic_label();
            let done_u = ops.new_dynamic_label();
            dynasm!(ops
                ; test eax, eax
                ; js => as_dbl
            );
            box_eax(ops, step.shifted_dst);
            dynasm!(ops
                ; jmp => done_u
                ; => as_dbl
                ; mov eax, eax
                ; cvtsi2sd xmm0, rax
                ; movq rax, xmm0
                ; mov [rbx + dreg(step.shifted_dst)], rax
                ; => done_u
            );
        } else {
            box_eax(ops, step.shifted_dst);
        }
        dynasm!(ops
            ; xor r11d, r10d
            ; mov eax, r11d
        );
        box_eax(ops, step.result_dst);
    }
}

env_off_switch! {
    /// Same-binary switch: `ZIPP_NO_TIERC_ARGUMENTS=1` keeps every function that
    /// uses `arguments` out of Tier C again (it then runs interpreted, as every
    /// such function did).
    #[cfg(jit_native)]
    fn tierc_arguments_enabled() = "ZIPP_NO_TIERC_ARGUMENTS"
}

env_off_switch! {
    /// Same-binary switch: `ZIPP_NO_TIERC_REST=1` keeps every function with a rest
    /// parameter out of Tier C again (and so out of every frame-free entry).
    #[cfg(jit_native)]
    fn tierc_rest_enabled() = "ZIPP_NO_TIERC_REST"
}

/// Tier C eligibility: is every op of `proto` in the v1 whole-function mem-path
/// subset? Stricter than `region_can_compile` (no GetProp/SetProp/StrConcat/
/// Ops that Tier C admits in medium/large unmetered functions by emitting an
/// unconditional bail to the interpreter at `ip` (exact replay). Returns
/// `Some(true)` for ultra-cold ops (`JSON.stringify` / `JSON.parse`, typically
/// error-message builders), `Some(false)` for conditional-branch ops, and
/// `None` for everything else.
#[cfg(jit_native)]
#[inline]
fn tierc_cold_bail_op(_instr: &Instr) -> Option<bool> {
    None
}

/// Eligibility check for Tier C (whole-function memory-path JIT). Accepts
/// MathOp/Bitwise/Cell/etc. yet — those are later increments). Rejects
/// generators/async, rest/`arguments` (materialized by call setup, not emitted
/// code), and any op the emitter below doesn't implement.
#[cfg(jit_native)]
pub(crate) fn mem_can_compile(proto: &FuncProto, const_strs: &FxHashMap<u32, u64>) -> bool {
    if proto.code.is_empty() || proto.reg_count == 0 || proto.param_count >= proto.reg_count {
        return false;
    }
    // A Python body (see `codegen::py`): the fused instructions and the
    // Python body ops are admitted here, and nowhere in a JavaScript body.
    // Sync generators compile as multi-entry Tier-C bodies keyed on their
    // resume IPs (`osr_heads`), and async functions too, which are entered
    // past each `await`. Async generators, and a body with a direct eval
    // (whose scope is re-linked at each resume), remain interpreted.
    let py = has_py_ops(&proto.code);
    let gen_body = proto.is_generator
        && !proto.is_async
        && (py || (proto.eval_sites.is_empty() && crate::codegen::js_gen_enabled()))
        && proto.code.len() < 0x4000_0000;
    let async_body = proto.is_async
        && !proto.is_generator
        && !py
        && proto.eval_sites.is_empty()
        && crate::codegen::async_jit_enabled()
        && proto.code.len() < 0x4000_0000;
    if (proto.is_generator && !gen_body) || (proto.is_async && !async_body) {
        if crate::jitlog_enabled() {
            eprintln!("[tierC-reject] generator/async");
        }
        return false;
    }
    // The `arguments` object is built by the interpreter's call setup, not by
    // emitted code, so such a body is compiled without a cross entry (see
    // `Jit::compile`): every call reaches it through a call setup and the
    // frame's `try_run_jit`, and every frame-free entry declines it already
    // (CROSS3 plans, `call_compiled_windowed`, `native_cb_entry`, the leaf
    // and method inliners; an arrow has no `arguments` of its own). A rest
    // parameter's array is built by every entry: the call setups that push a
    // frame, and the generic frame-free cross call (`jit_cross_call_impl`)
    // from the arguments past the parameters; every other frame-free entry
    // declines a rest body (CROSS3 plans, the same-prototype arrow lane,
    // `call_compiled_windowed`, `native_cb_entry`, the leaf and method
    // inliners).
    if (proto.arguments_reg.is_some() && !tierc_arguments_enabled())
        || (proto.rest_reg.is_some() && !tierc_rest_enabled())
    {
        if crate::jitlog_enabled() {
            eprintln!("[tierC-reject] rest/arguments");
        }
        return false;
    }
    // B50 established that crossing the helper boundary for a tiny closure
    // whose body is mostly one captured read/write is slower than interpreting
    // it. Keep this lane deliberately bounded to medium bodies: at least twelve
    // OTHER ops must be rescued from dispatch. The hostile closure body has 34;
    // the old one/two-op probes remain blacklisted.
    let upval_ops = proto
        .code
        .iter()
        .filter(|ins| matches!(ins, Instr::UpvalGet { .. } | Instr::UpvalSet { .. }))
        .count();
    let tierc_upval_ok = upval_ops != 0
        && crate::codegen::tierc_upval_enabled()
        && proto.code.len().saturating_sub(upval_ops)
            >= crate::codegen::tierc_upval_min_other_ops();
    // Under `ZIPP_JITDUMP` the scan runs to completion and reports EVERY op this
    // tier has no arm for, instead of stopping at the first. Reporting only the
    // first is actively misleading when prioritising: admitting `UpvalGet` here
    // moved markdown-render's blacklist count by exactly zero, because the same
    // three functions were also using `UpvalSet`, `join` and `push` — which the
    // first-only report had never shown. Behaviour is unchanged when the flag is
    // off.
    let dump = {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::env_var_os("ZIPP_JITDUMP").is_some())
    };
    let mut ok = true;
    macro_rules! reject {
        ($($arg:tt)*) => {{
            if dump {
                eprintln!($($arg)*);
                ok = false;
            } else {
                if crate::jitlog_enabled() { eprintln!($($arg)*); }
                return false;
            }
        }};
    }
    let mut seen_branch = false;
    let mut cold_bail_ops = 0usize;
    let mut back_loops: Option<Vec<(usize, usize)>> = None;
    for (ip, instr) in proto.code.iter().enumerate() {
        // Tier C turns register operands into unchecked native displacements
        // and branch targets into label-table indices. Compiler-produced
        // FuncProtos already obey these bounds; revalidate them here so a
        // malformed internal proto declines at the final native-code boundary.
        if !tierc_operands_in_bounds(instr, proto.reg_count, proto.code.len()) {
            reject!("[tierC-reject] malformed operands at ip {ip}: {instr:?}");
            continue;
        }
        if matches!(
            *instr,
            Instr::JumpIfFalse { .. }
                | Instr::JumpIfTrue { .. }
                | Instr::JumpIfNotLt { .. }
                | Instr::JumpIfNotLe { .. }
        ) {
            seen_branch = true;
        }
        if py && (py_op_edges(instr).is_some() || py_body_op(instr)) {
            continue;
        }
        if gen_body
            && matches!(
                *instr,
                Instr::GenStart
                    | Instr::Yield { .. }
                    | Instr::GetIteratorObj { .. }
                    | Instr::IterDelegate { .. }
                    | Instr::YieldDelegate { .. }
            )
        {
            continue;
        }
        if async_body && (matches!(*instr, Instr::Await { .. }) || async_iter_op(instr)) {
            continue;
        }
        match *instr {
            Instr::LoadNewTarget { .. } if crate::codegen::jit_new_target_enabled() => {}
            Instr::LoadInt { .. }
            | Instr::LoadBool { .. }
            | Instr::LoadNull { .. }
            | Instr::LoadCallee { .. }
            | Instr::Move { .. }
            | Instr::LoadGlobal { .. }
            | Instr::LoadGlobalOrUndefined { .. }
            | Instr::StoreGlobal { .. }
            | Instr::StoreGlobalStrict { .. }
            | Instr::StoreGlobalResolved { .. }
            | Instr::GetIndex { .. }
            | Instr::GetProp { .. }
            // `o.x = v` — the region's 8-way IC write, minus the setter-inline
            // prefix and the TA refetch (Tier C has neither). The IC site budget
            // already counted SetProp (`compile`'s `n_sites` filter and the
            // desync assertion at the end of this function both name it), so the
            // op was gated out one line short of working. It is
            // class-prototype-hot's ONLY blacklisted function. A strict-FORCED
            // write (strict ClassTail region in a sloppy function) declines:
            // the slow helper reads strictness off the proto flag.
            | Instr::SetProp { strict: false, .. }
            | Instr::AddInt { .. }
            | Instr::Add { .. }
            | Instr::Sub { .. }
            | Instr::Mul { .. }
            | Instr::Lt { .. }
            | Instr::Le { .. }
            | Instr::Gt { .. }
            | Instr::Ge { .. }
            | Instr::Eq { .. }
            | Instr::Ne { .. }
            | Instr::TypeOf { .. }
            | Instr::TypeOfIs { .. }
            | Instr::TypeOfSame { .. }
            | Instr::IsArray { .. }
            | Instr::LenOf { .. }
            | Instr::ArgsObject { .. }
            | Instr::ForInKeys { .. }
            | Instr::ForInLive { .. }
            | Instr::Jump { .. }
            | Instr::JumpIfFalse { .. }
            | Instr::JumpIfTrue { .. }
            | Instr::JumpIfNotLt { .. }
            | Instr::JumpIfNotLe { .. }
            | Instr::Return { .. }
            | Instr::ReturnUndefined
            // Bitwise / `!` — self-contained register ops with the same
            // ToInt32-or-bail contract the region path uses. Their absence here
            // was the single most common Tier C rejection across the benches
            // (10 functions over three of them, tied with UpvalGet), and it is
            // silent: the whole function is blacklisted and INTERPRETED for the
            // rest of the run, so one `h ^= h << 13` costs the entire body.
            | Instr::Bitwise { .. }
            | Instr::BitNot { .. }
            | Instr::ToNum { .. }
            | Instr::Not { .. }
            // `undefined` as a constant — a single store of the canonical bits,
            // the exact shape of the `LoadNull` arm right above. It was in
            // NEITHER admission list, which is what kept map-set-heavy's
            // [39,110] region interpreted: three `LoadUndefined`s were its only
            // remaining blocker on the mem path.
            | Instr::LoadUndefined { .. }
            // `/` — `dbinop` handles it on the always-f64 path (JS `/` has no
            // integer form), the same call the region path makes.
            | Instr::Div { .. }
            // In-place string append — B56's local-accumulator rewrite now
            // plants these INSIDE function bodies (markdown's escapeHtml and
            // renderInline), so Tier C rejecting the op un-compiled functions
            // it previously compiled. Same helper protocol as the region arm;
            // allocates (grows the heap) ⇒ the emitter refetches r13/r14 when
            // the function pins them.
            | Instr::StrAppendInPlace { .. }
            | Instr::StrAppendIndex { .. }
            | Instr::AddRightPair { .. }
            | Instr::Pad2Concat { .. }
            | Instr::Pad2Conditional { .. }
            // W11 (B124) fused chain link — same helper protocol as the two
            // ops above (`jit_concat_chain`). Tier C NEEDS it: the fusion
            // plants chains INSIDE function bodies Tier C compiles today
            // (markdown-render's span()/block builders), so rejecting the op
            // would un-compile them — the exact B56 regression mode.
            | Instr::StrConcat { .. }
            | Instr::StrConcatChain { .. } => {}
            Instr::Mod { .. } => {
                if !tierc_mod_enabled() {
                    reject!("[tierC-reject] op Mod (disabled)");
                }
            }
            Instr::CheckCoercible { .. } => {
                if !tierc_check_coercible_enabled() {
                    reject!("[tierC-reject] op CheckCoercible (disabled)");
                }
            }
            // Static object literals: allocate a fresh ordinary object and
            // append only compiler-proved-new data properties.  The helpers
            // preserve current-realm provenance and decline exotic/malformed
            // inputs before mutation.  Kept independently ablatable because
            // each append crosses the helper ABI.
            Instr::NewObject { .. }
            | Instr::NewPlannedObject { .. }
            | Instr::AppendDataProp { .. }
            | Instr::FinalizeObject { .. } => {
                if !crate::vm::tierc_object_literal_enabled() {
                    reject!("[tierC-reject] object literal op (disabled)");
                }
            }
            // A class field's definition: `jit_define_field`'s append, or a
            // decline that replays the full definition in the interpreter.
            Instr::DefineField { .. } => {}
            // An object literal's spread (`{ ...e, left }`, everywhere in
            // TypeScript) and its named properties after one: the region's
            // `jit_obj_init_ic`, with the call protocol (a spread's getters
            // are user code).
            Instr::InitDataProp { name, .. } if name <= 0xFF_FFFF => {}
            Instr::ObjectSpread { .. } => {}
            // Every other intrinsic global call (`Number(x)`, `parseInt`, …)
            // through `jit_global_fn_ic`, with the call protocol.
            Instr::GlobalFn { op, argc, .. }
                if !(op == crate::bytecode::GlobalFn::String && argc == 1) => {}
            // An array literal's element or spread: `jit_array_append_ic` (and
            // Python's non-spread `emit_py_array_append`).
            Instr::ArrayAppend { .. } => {}
            // `f(...xs)`: the region's `jit_call_spread_ic`, with the call
            // protocol (the iterator and the callee are user code).
            Instr::CallSpread { .. } if !py => {}
            // A regular expression literal (one object per evaluation) or
            // `RegExp(p, f)`: `jit_new_regexp_ic`, with the call protocol.
            Instr::NewRegExp { .. } if !py => {}
            // `/re/.test(x)`: the probe (`jit_regexp_lit_probe`, a pure read)
            // and the fused call (`jit_regexp_lit_test`, a guarded direct
            // lane, then `jit_regexp_lit_test_ic` with the call protocol).
            // (The IC packs both constant indices below 2^24.)
            Instr::RegExpLitProbe { .. } if !py => {}
            Instr::RegExpLitTest { pattern, flags, .. }
                if !py && pattern < 1 << 24 && flags < 1 << 24 => {}
            // `o.#x = v`: `jit_private_prop_ic` (a private setter is user code).
            Instr::SetPrivate { name, .. } if !py && name <= 0xFF_FFFF => {}
            // Array destructuring (`const [a, b] = v`, `[x, y] = [y, x]`,
            // `[a, ...rest] = v`): `jit_iter_to_array_ic` takes full 32-bit
            // `count` in `packed_args >> 16`, so `u32::MAX` (drain-all) works.
            Instr::IterToArray { .. } if !py => {}
            // An object rest and a spread `Math` call: the interpreter's arms
            // through `jit_cold_op_ic` (a getter, a replaced `Math` method is
            // user code).
            Instr::ObjectRest {
                exclude_start,
                exclude_count,
                ..
            } if !py && (exclude_start as u64) <= 0xFFFF && (exclude_count as u64) <= 0xFFFF => {}
            Instr::MathSpread { .. } if !py => {}
            // DOM / spread / collection / JSON / derived-ctor ops routed via
            // `jit_cold_op_ic` or `jit_this_check_ic`: keeps derived class
            // constructors and computed-key helpers in Tier C without
            // whole-function blacklisting.
            Instr::NewMap { .. } => {}
            Instr::ArrayFrom { .. }
            | Instr::NewSet { .. }
            | Instr::CallWithThisSpread { .. }
            | Instr::NewSpread { .. }
            | Instr::DeleteIndex { .. }
            | Instr::JsonStringify { .. }
            | Instr::JsonParse { .. }
            | Instr::SuperCtorFetch { .. }
            | Instr::SuperCtor { .. }
            | Instr::SuperCtorSpread { .. }
            | Instr::ThisCheck { .. }
            | Instr::ToPropKey { .. }
            | Instr::InitDataPropDyn { .. }
            | Instr::FinalizeObjectKeyed { .. }
            | Instr::ArrayRest { .. }
            | Instr::ToConcatKey { .. }
                if !py => {}
            Instr::GetIndexConcat { name, .. }
            | Instr::SetIndexConcat { name, .. }
                if !py && (name as usize) < proto.string_constants.len() => {}
            Instr::CallMethodSpread { name, .. }
                if !py && (name as usize) < proto.string_constants.len() => {}
            // `Object.values(o)` / `Object.entries(o)`: the region's
            // `jit_obj_enum_ic` (a getter, a replaced builtin is user code).
            Instr::ObjectValues { .. } | Instr::ObjectEntries { .. } if !py => {}
            // A destructuring's close of an unexhausted iterator, and its
            // error-path form: the region's `jit_iter_op_ic` (`return()` is
            // user code).
            Instr::IterClose { .. } | Instr::IterCloseQuiet { .. } if !py => {
                if !crate::vm::tierc_iter_enabled() {
                    reject!("[tierC-reject] iterator/finally op (disabled)");
                }
            }
            Instr::NewArray { .. } => {
                if !crate::vm::tierc_new_array_enabled() {
                    reject!("[tierC-reject] op NewArray (disabled)");
                }
            }
            // Capture-free ordinary function literals and their method-home
            // side-table write.  Runtime helpers revalidate the immutable
            // MakeFunc site plus the exact active callee before any effect.
            Instr::MakeFunc { .. } | Instr::SetHomeObject { .. } => {
                if !crate::vm::tierc_makefunc_home_enabled() {
                    reject!("[tierC-reject] MakeFunc/SetHomeObject (disabled)");
                }
            }
            // Closure-CREATING ops: capture cells and real closures/arrows.
            // The helpers revalidate the immutable site against the exact
            // active callable and replicate the interpreter's lexical
            // inheritance (cells, `this`, `[[HomeObject]]`, `new.target`,
            // EvalScope, realm); every decline is a pure prefix. This is what
            // lets application-shaped render/handler code compile at all — a
            // React-style component allocates a handler arrow per item.
            Instr::MakeCell { .. }
            | Instr::MakeCellTdz { .. }
            | Instr::MakeCellFnName { .. }
            | Instr::MarkCellConst { .. }
            | Instr::MakeClosure { .. }
            | Instr::MakeArrow { .. }
            // Direct cell reads/writes in the CREATING function (a boxed local
            // is accessed through its cell once captured). Pure helpers; a TDZ
            // read/write declines so the interpreter throws its exact error.
            | Instr::CellGet { .. }
            | Instr::CellSet { .. }
            | Instr::CellSetChecked { .. } => {
                if !crate::vm::tierc_closure_make_enabled() {
                    reject!("[tierC-reject] closure-make op (disabled)");
                }
            }
            // Generic element write `a[i] = v` — the region path's exact
            // `jit_set_index` helper (dense store/grow, unpinned TypedArrays);
            // anything needing observable coercion or exotic receivers deopts.
            Instr::SetIndex { .. } => {
                if !crate::vm::tierc_closure_make_enabled() {
                    reject!("[tierC-reject] op SetIndex (disabled)");
                }
            }
            // `array[index](args…)` — the region path's guarded dense
            // computed-call helper; every miss is a pure prefix.
            Instr::CallMethodComputed { .. } => {
                if !(crate::vm::tierc_closure_make_enabled() && computed_call_dense_enabled()) {
                    reject!("[tierC-reject] op CallMethodComputed (disabled)");
                }
            }
            // `new Array(…)` — the interpreter arm's dense subset via a pure
            // helper; RangeError/sparse lengths decline to the interpreter.
            Instr::ArrayCtor { .. } => {
                if !crate::vm::tierc_closure_make_enabled() {
                    reject!("[tierC-reject] op ArrayCtor (disabled)");
                }
            }
            // Sync `for-of` machinery and its close-on-abrupt-exit finally
            // bracket. Every helper implements the interpreter arm's built-in
            // fast path (pristine dense-array iterator, no-op normal-completion
            // tails, frame handler pushes for the verified frame-backed
            // activation) and declines observable protocol steps purely.
            // Functions with handler ops never receive cross entries, so
            // frame-free activations cannot reach the bracket helpers.
            // `JumpFinally` (a `break`/`continue` leaving the bracket) routes
            // through the frame's handlers as the interpreter does.
            Instr::GetIterator { .. }
            | Instr::IterPrime { .. }
            | Instr::IterNext { .. }
            | Instr::PushFinally { .. }
            | Instr::PopFinally
            | Instr::EndFinally { .. }
            | Instr::JumpFinally { .. }
            | Instr::IterCloseFinally { .. }
            | Instr::ObjectKeys { .. } => {
                if !crate::vm::tierc_iter_enabled() {
                    reject!("[tierC-reject] iterator/finally op (disabled)");
                }
            }
            // `key in obj` (never the `#x in obj` brand form): dense-present
            // fast path, then the full proxy-aware [[HasProperty]] with the
            // call-protocol throw wiring.
            Instr::HasProp { brand: false, .. } => {
                if !crate::vm::tierc_iter_enabled() {
                    reject!("[tierC-reject] op HasProp (disabled)");
                }
            }
            // `#x in obj`: the brand check through `jit_private_in_ic`, which
            // declines whatever the private memo cannot resolve.
            Instr::HasProp { brand: true, .. } if !py => {}
            Instr::GlobalFn {
                op: crate::bytecode::GlobalFn::String,
                argc: 1,
                ..
            } => {
                if !crate::vm::tierc_int_string_enabled() {
                    reject!("[tierC-reject] GlobalFn String (disabled)");
                }
            }
            Instr::LooseEq { .. } | Instr::LooseNe { .. } => {
                // Full pure Abstract Equality / Inequality: inline for two Int32s
                // and nullish comparisons (incl. [[IsHTMLDDA]]), helper for
                // primitive-vs-primitive and object-vs-object identity, and clean
                // exact-ip bail for object-vs-non-nullish-primitive (ToPrimitive).
                if !crate::vm::tierc_loose_null_eq_enabled() {
                    reject!("[tierC-reject] LooseEq (not adjacent nullish comparison)");
                }
            }
            Instr::DeleteProp { .. } => {
                if !tierc_cold_delete_enabled() {
                    reject!("[tierC-reject] op DeleteProp (disabled)");
                }
            }
            Instr::Neg { .. } => {
                if !tierc_neg_enabled() {
                    reject!("[tierC-reject] op Neg (disabled)");
                }
            }
            // `throw v`: a committed throw through `jit_throw`, unwound by
            // every entry as a call's throw is. A guard clause's `throw` (an
            // argument check, a class-call check) used to leave its whole
            // function interpreted, and every call into it re-entered the
            // interpreter loop.
            Instr::Throw { .. } => {
                if !tierc_throw_enabled() {
                    reject!("[tierC-reject] op Throw (disabled)");
                }
            }
            // `try`/`catch`: the interpreter's handler push and pop, on the
            // activation's own frame (a body with handler ops takes only
            // frame-backed entries, as the `finally` bracket's do above). A
            // throw inside unwinds to the handler through the interpreter,
            // which runs the `catch`. A BigInt literal (`0n`): its immediate,
            // or the interpreter's constant for a large one.
            Instr::PushHandler { .. } | Instr::PopHandler => {
                if !tierc_try_enabled() {
                    reject!("[tierC-reject] try/catch (disabled)");
                }
            }
            Instr::LoadBigInt { value, .. } => {
                let known = Value::small_bigint(value.get()).is_some()
                    || !py && const_strs.contains_key(&(crate::codegen::BIG_LIT_BIT | ip as u32));
                if !tierc_try_enabled() || !known {
                    reject!("[tierC-reject] BigInt literal (disabled or not an immediate)");
                }
            }
            Instr::LoadBigIntBig { .. }
                if !py && tierc_try_enabled() && const_strs.contains_key(&(crate::codegen::BIG_LIT_BIT | ip as u32)) => {}
            // Captured accesses use Tier-C-specific helpers. A frame-free native
            // cross-call installs its live closure explicitly; using the region
            // helper here would read `frames.last()` (the CALLER) and silently
            // select the wrong cells. Writes preserve const / named-function /
            // TDZ semantics by declining before the store. The former blanket
            // rejection was right for tiny one-op closures (B50), but wrong for
            // medium bodies where blacklisting the other 30+ ops dominates.
            Instr::UpvalGet { .. } | Instr::UpvalSet { .. } if tierc_upval_ok => {}
            // `CellGet`/`CellSet` remain rejected: MakeCell functions are setup
            // heavy and need a separate profitability/activation design.
            //
            // `Math.<op>(…)` — the shared `emit_math_op`, gated by the same
            // predicate the region path uses.
            Instr::MathOp { op, argc, .. } => {
                if !math_op_emittable(op, argc) {
                    reject!("[tierC-reject] MathOp arity {argc} op {op:?}");
                }
            }
            // General plain call or an exact captured-callee call. The latter
            // carries its receiver explicitly and never re-resolves a member
            // name in native code.
            Instr::Call { .. }
            | Instr::CallWithThis { .. }
            | Instr::RegExpMethod { .. }
            | Instr::Pow { .. } => {}
            // `new F(…)`: the construct helper, with the call protocol.
            Instr::New { .. } => {}
            // `Object.assign(…)` and the other statics: the interpreter's
            // arm through `jit_static_fn_ic`, with the call protocol.
            Instr::StaticFn { op, argc, .. } => {
                if !crate::codegen::static_fn_jit_enabled() {
                    reject!("[tierC-reject] op StaticFn (disabled)");
                }
                // `Promise.resolve(x)`: a LOOP of it runs faster in an OSR
                // region. `Number.is*` tests are inlined in Tier C via
                // `heap.static_fn` too, so they never need to reject a body.
                if matches!(op, crate::bytecode::StaticFn::PromiseResolve) && argc == 1 {
                    let loops = back_loops.get_or_insert_with(|| {
                        let mut v = Vec::new();
                        for (j, ins) in proto.code.iter().enumerate() {
                            let target = match *ins {
                                Instr::Jump { target }
                                | Instr::JumpIfFalse { target, .. }
                                | Instr::JumpIfTrue { target, .. }
                                | Instr::JumpIfNotLt { target, .. }
                                | Instr::JumpIfNotLe { target, .. } => Some(target as usize),
                                _ => None,
                            };
                            if let Some(t) = target {
                                if t <= j {
                                    v.push((t, j));
                                }
                            }
                        }
                        v
                    });
                    if loops.iter().any(|&(s, e)| s <= ip && ip <= e) {
                        reject!("[tierC-reject] op StaticFn {op:?} (the region's)");
                    }
                }
            }
            // Rare / error-path ops (`JSON.stringify`, `...spread`, `delete o[k]`,
            // `Array.from`, `**`) inside medium/large conditional bodies emit
            // an unconditional bail at `ip` instead of blacklisting the entire
            // function (e.g. Babel's `print` and `validate2`, Prettier's 4878-op
            // printer). Metered compiles still decline cleanly in `compile_proto_mem`.
            ref cold if !py && tierc_cold_bail_op(cold).is_some() => {
                let ultra_cold = tierc_cold_bail_op(cold).unwrap_or(false);
                let min_ops = if ultra_cold || matches!(cold, Instr::ArrayFrom { .. }) {
                    24
                } else {
                    48
                };
                cold_bail_ops += 1;
                if proto.code.len() < min_ops
                    || proto.code.len() > 2048
                    || cold_bail_ops > 8
                    || (!ultra_cold && !seen_branch)
                {
                    reject!("[tierC-reject] cold op {cold:?}");
                }
            }
            // `v instanceof c`: the operator's helper, with the call protocol.
            Instr::InstanceOfDyn { .. } => {}
            // `${v}`: the conversion's helper, with the call protocol.
            Instr::ToStr { .. } => {}
            // A method naming its own class (`new C(...)` inside `class C`):
            // the binding's helper, with the call protocol for its TDZ.
            Instr::LoadClassValue { .. } => {}
            // `super.name` (the read half of `super.m()`): the interpreter's
            // super-property cache and walk through `jit_super_get_ic`, with
            // the call protocol for an inherited getter. A method calling
            // its parent's was kept out of compiled code by this op alone,
            // and every call into it from compiled code crossed tiers.
            Instr::SuperGet { .. } if !py => {}
            // Proper-tail-call PREFIX: the compiler always emits `TailCall`
            // immediately before an ordinary `Call`+`Return` of the same site
            // (compile/bindings.rs, compile/exprs.rs), and the interpreter's
            // arm is pure frame-reuse with that Call as its own fallback — so
            // Tier C admits it and emits only a depth guard (see the emitter
            // arm below): shallow tail calls run as ordinary native calls,
            // and a deep chain bails at the TailCall ip so the interpreter's
            // constant-stack reuse takes over. `TailCallWithThis` stays
            // rejected (with-bodies only).
            Instr::TailCall { .. } => {
                if !tierc_tailcall_enabled() {
                    reject!("[tierC-reject] op TailCall (disabled)");
                }
            }
            // Method calls: the INTRINSIC set only — the builtins with
            // dedicated pure win64 helpers, i.e. the region path's whitelist
            // minus its pin-dependent fast paths. NOT the generic
            // `jit_call_method_ic` route: that helper deopts on every NATIVE
            // callee, so admitting an arbitrary method name would turn a
            // `join`/`toUpperCase`-calling function into per-call
            // native-entry + bail — strictly worse than staying interpreted
            // (B50's Upval lesson: reaching a tier is not being faster in it).
            Instr::CallMethod { name, argc, .. } => {
                let key = proto.string_constants.get(name as usize).map(|s| s.as_str());
                let ok = matches!(
                    (key, argc),
                    (Some("charCodeAt"), 1)
                        | (Some("indexOf"), 1)
                        | (Some("push"), 1)
                        | (Some("get"), 1)
                        | (Some("has"), 1)
                        | (Some("substring"), 2)
                        | (Some("slice"), 2)
                ) || (argc == 0
                    && tierc_random_method_enabled()
                    && matches!(key, Some("random")))
                    || (tierc_coll_mutate_enabled()
                        && matches!(
                            (key, argc),
                            (Some("set"), 2) | (Some("clear"), 0) | (Some("add"), 1) | (Some("delete"), 1)
                        ))
                    || (argc == 0
                        && tierc_string_upper_enabled()
                        && matches!(key, Some("toUpperCase" | "toLowerCase")))
                    || (argc == 1
                        && substring1_intrinsic_enabled()
                        && matches!(key, Some("substring") | Some("slice")))
                    // Every other name/arity: the general live-IC route (see
                    // the emitter's final CallMethod arm). A user-closure
                    // callee runs natively; natives/exotics deopt per call.
                    || crate::vm::tierc_closure_make_enabled();
                if !ok {
                    reject!("[tierC-reject] CallMethod {key:?} argc={argc}");
                }
            }
            // Numeric / single-ASCII-char / pre-interned multi-char string
            // constants only (mirrors the region's LoadConst gate). const_strs
            // holds every multi-char string const interned by the caller.
            Instr::LoadConst { idx, .. } => match proto.constants.get(idx as usize) {
                Some(c) if c.is_number() => {}
                Some(&c) if single_char_const_bits(proto, c).is_some() => {}
                _ if const_strs.contains_key(&idx) => {}
                _ => {
                    reject!("[tierC-reject] LoadConst (non-numeric, non-interned string)");
                }
            },
            ref other => {
                reject!("[tierC-reject] op {other:?}");
            }
        }
    }
    ok
}

/// Whether `name` is a private name (`#x`), which Tier C reads and writes
/// through `jit_private_prop_ic` rather than the inline cache.
fn tierc_private_name(proto: &FuncProto, name: u32) -> bool {
    name <= 0xFF_FFFF
        && proto
            .string_constants
            .get(name as usize)
            .is_some_and(|s| crate::vm::is_private_key(s))
}

fn tierc_operands_in_bounds(instr: &Instr, reg_count: u16, code_len: usize) -> bool {
    let reg = |r: u16| r < reg_count;
    if control_targets(instr)
        .into_iter()
        .flatten()
        .any(|target| target as usize >= code_len)
    {
        return false;
    }
    if let Some((uses, defs)) = py_op_regs(instr) {
        return uses.into_iter().chain(defs).all(reg);
    }
    match *instr {
        Instr::LoadBigInt { dst, .. } | Instr::LoadBigIntBig { dst, .. } => return reg(dst),
        Instr::PushHandler { catch_reg, .. } => return reg(catch_reg),
        Instr::PopHandler => return true,
        Instr::Throw { src } => return reg(src),
        Instr::ArrayAppend { arr, val, .. } => return reg(arr) && reg(val),
        Instr::GenStart => return true,
        Instr::Yield { dst, val } | Instr::Await { dst, val } => return reg(dst) && reg(val),
        Instr::GetAsyncIterator { dst, src, sync_dst } => return reg(dst) && reg(src) && reg(sync_dst),
        Instr::ForAwaitNext { dst, iter, idx, next, sync } => {
            return reg(dst) && reg(iter) && reg(idx) && reg(next) && reg(sync)
        }
        Instr::AsyncIterReturnStep { dst, has_dst, iter, ret, sync } => {
            return reg(dst) && reg(has_dst) && reg(iter) && reg(ret) && reg(sync)
        }
        Instr::RequireObject { val } => return reg(val),
        Instr::GetIteratorObj { dst, src } => return reg(dst) && reg(src),
        Instr::IterDelegate { value_dst, done_dst, ret_dst, iter, mode, sent } => {
            return [value_dst, done_dst, ret_dst, iter, mode, sent].into_iter().all(reg)
        }
        Instr::YieldDelegate { mode_dst, val_dst, val } => return reg(mode_dst) && reg(val_dst) && reg(val),
        _ => {}
    }
    match *instr {
        Instr::PushFinally {
            kind_reg, val_reg, ..
        } => reg(kind_reg) && reg(val_reg),
        Instr::IterNext {
            value_dst,
            done_dst,
            iter,
            idx,
            next,
            ..
        } => {
            reg(value_dst)
                && reg(done_dst)
                && reg(iter)
                && reg(idx)
                && (next == crate::bytecode::NO_REG || reg(next))
        }
        _ => {
            let Some((uses, dst)) = cross_ud(instr) else {
                return false;
            };
            if !uses.all_below(reg_count) {
                return false;
            }
            dst.is_none_or(reg)
        }
    }
}

/// W7: the callee-window registers a Tier-C body may READ BEFORE WRITING, as a
/// u64 bitmask (bit r = register r), or `u64::MAX` when the analysis declines
/// (reg_count > 64, or an op outside the closed Tier-C admission set). Wide
/// functions use [`cross_uninit_wide_mask`] instead. The
/// cross-call helper zeroes exactly these slots (plus missing arguments) when
/// it reuses an already-initialized window via `set_len` instead of the
/// zero-filling `resize`; every other register is proven DEF-BEFORE-USE on
/// every path from entry, so the stale bits it transiently holds are
/// unobservable. That proof carries to the interpreter too: Tier C is the
/// memory tier — every def stores to the window before the next op — so a
/// mid-body bail resumes with exactly the defs the bytecode executed, and the
/// remaining path from the resume ip is one of the paths the dataflow covered.
/// (GC-completeness is argued separately at the fill site: exposed slots hold
/// valid, possibly stale, `Value`s — never uninitialized bytes.)
///
/// The dataflow is a forward MUST-DEFINED analysis over the bytecode CFG:
/// state = bitset of definitely-written regs; meet = AND at joins; top = `!0`
/// for not-yet-reached ips; entry state = {reg 0 (`this`)} ∪ {1..=param_count}
/// (the helper zeroes missing arguments per call, making the param assumption
/// true for short calls). Iterated to fixpoint (states only lose bits —
/// terminates), then every operand READ whose bit is unset in its in-state
/// marks the register. The op set is CLOSED: `mem_can_compile` admits no
/// try/catch handler op, so a Tier-C body has NO in-frame exception edges, and
/// any op this table doesn't recognize declines the whole analysis. USES must
/// be exact (a missed use could leave a readable stale slot unzeroed); DEFS
/// may be under-approximated (only costs precision).
#[cfg(jit_native)]
pub(crate) fn cross_uninit_mask(proto: &FuncProto) -> u64 {
    // Delegates to the shared fixpoint with the CROSS ud table verbatim —
    // W11 (B124) extracted the core so the leaf-splice fill could reuse the
    // same may-read-before-write analysis with its own op table
    // (`splice_uninit_mask`); the cross path's masks are bit-identical to
    // the pre-refactor form (cross_call.rs pins this).
    uninit_mask_over(
        &proto.code,
        (proto.reg_count as usize).max(1),
        proto.param_count as usize,
        cross_ud,
    )
}

/// True when `proto` has a rest parameter (`rreg == param_count + 1`) that is
/// never written, captured, or observed as an Array — every read feeds strictly
/// as the 2nd argument (`argArray`) of `CallMethod { name: "apply", argc: 2 }`
/// (directly or through an immediately preceding `Move { dst: tmp, src: rreg }`
/// whose `tmp` is dead on every path after the call).
///
/// Qualifying callees accept a zero-alloc `(rest_slot << 8) | rest_argc`
/// `TAG_INT` token from `cross3_dyn_stub` and unpack directly to `fn_apply_dyn`,
/// materializing the real Array lazily only on decline or mid-body bail.
#[cfg(jit_native)]
pub(crate) fn proto_rest_apply_only(proto: &FuncProto) -> bool {
    let Some(rreg) = proto.rest_reg else {
        return false;
    };
    let nregs = proto.reg_count as usize;
    if rreg != proto.param_count.saturating_add(1)
        || (rreg as usize) >= nregs
        || proto.param_count > 61
        || proto.is_generator
        || proto.is_async
        || proto.arguments_reg.is_some()
        || !proto.eval_sites.is_empty()
        || proto.code.is_empty()
        || crate::codegen::has_py_ops(&proto.code)
    {
        return false;
    }
    let code = &proto.code;
    let n = code.len();
    let mut is_target = vec![false; n];
    let mut handler_targets: Vec<usize> = Vec::new();
    for ins in code {
        if let Some(t) = bytecode_control_target(ins) {
            if (t as usize) < n {
                is_target[t as usize] = true;
            }
        }
        match *ins {
            Instr::PushHandler { catch_target, .. } if (catch_target as usize) < n => {
                is_target[catch_target as usize] = true;
                handler_targets.push(catch_target as usize);
            }
            Instr::PushFinally { target, .. } | Instr::JumpFinally { target, .. }
                if (target as usize) < n =>
            {
                is_target[target as usize] = true;
                handler_targets.push(target as usize);
            }
            _ => {}
        }
    }
    let is_apply_2 = |ins: &Instr, expect_arg1: u16| -> bool {
        matches!(
            *ins,
            Instr::CallMethod {
                obj,
                name,
                arg_base,
                argc: 2,
                ..
            } if obj != expect_arg1
                && arg_base != expect_arg1
                && arg_base + 1 == expect_arg1
                && proto
                    .string_constants
                    .get(name as usize)
                    .is_some_and(|s| s == "apply")
        )
    };
    let extra_write = |ins: &Instr, r: u16| -> bool {
        match *ins {
            Instr::IterNext {
                value_dst,
                done_dst,
                idx,
                ..
            } => value_dst == r || done_dst == r || idx == r,
            Instr::PushHandler { catch_reg, .. } => catch_reg == r,
            Instr::PushFinally {
                kind_reg, val_reg, ..
            } => kind_reg == r || val_reg == r,
            _ => false,
        }
    };
    let mut staged_tmps: Vec<(usize, u16)> = Vec::new();
    let mut saw_apply_use = false;
    for (ip, ins) in code.iter().enumerate() {
        let Some((uses, def)) = cross_ud(ins) else {
            return false;
        };
        if def == Some(rreg) || extra_write(ins, rreg) {
            return false;
        }
        if !uses.contains(rreg) {
            continue;
        }
        if matches!(*ins, Instr::ArgsObject { args, kind: crate::bytecode::ARGS_APPLY, f } if args == rreg && f != rreg) {
            // It reads no more than `f`, and leaves with the Array made.
        } else if is_apply_2(ins, rreg) {
            saw_apply_use = true;
        } else if let Instr::Move { dst: tmp, src } = *ins {
            if src != rreg
                || tmp == rreg
                || ip + 1 >= n
                || is_target[ip + 1]
                || !is_apply_2(&code[ip + 1], tmp)
            {
                return false;
            }
            staged_tmps.push((ip + 1, tmp));
            saw_apply_use = true;
        } else {
            return false;
        }
    }
    if !saw_apply_use {
        return false;
    }
    if !staged_tmps.is_empty() {
        let mut visited = vec![false; n];
        let mut work: Vec<usize> = Vec::new();
        for (call_ip, tmp) in staged_tmps {
            let call_overwrites_tmp =
                matches!(code[call_ip], Instr::CallMethod { dst, .. } if dst == tmp);
            if call_overwrites_tmp && handler_targets.is_empty() {
                continue;
            }
            visited.fill(false);
            work.clear();
            if !call_overwrites_tmp && call_ip + 1 < n {
                work.push(call_ip + 1);
            }
            for &ht in &handler_targets {
                work.push(ht);
            }
            while let Some(pc) = work.pop() {
                if pc >= n || visited[pc] {
                    continue;
                }
                visited[pc] = true;
                let ins = &code[pc];
                let Some((uses, def)) = cross_ud(ins) else {
                    return false;
                };
                if uses.contains(tmp) {
                    return false;
                }
                if def == Some(tmp) || extra_write(ins, tmp) {
                    continue;
                }
                match *ins {
                    Instr::Jump { target } => work.push(target as usize),
                    Instr::JumpIfFalse { target, .. }
                    | Instr::JumpIfTrue { target, .. }
                    | Instr::JumpIfNotLt { target, .. }
                    | Instr::JumpIfNotLe { target, .. } => {
                        work.push(pc + 1);
                        work.push(target as usize);
                    }
                    Instr::Return { .. } | Instr::ReturnUndefined | Instr::Throw { .. } => {}
                    Instr::JumpFinally { target, .. } => work.push(target as usize),
                    _ => work.push(pc + 1),
                }
            }
        }
    }
    true
}

/// `Instr::ArgsObject`: on where the use `kind` cannot tell the list of the
/// arguments from the object, with its other operand in the frame at
/// `f_disp`; to `bail`, where the interpreter makes the object, if it can.
/// Clobbers what a call does.
#[cfg(jit_native)]
pub(crate) fn emit_args_list_check(
    ops: &mut crate::codegen::X64Asm,
    kind: u8,
    f_disp: i32,
    bail: dynasmrt::DynamicLabel,
) {
    if kind == crate::bytecode::ARGS_KEY {
        // `Vm::args_list_will_do`: a non-negative int's bits, less its low 31.
        let int = (Value::int(0).bits() >> 31) as i64;
        dynasm!(ops
            ; cmp BYTE [rdi + crate::vm::host_api::JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
            ; jne => bail
            ; mov rax, [rbx + f_disp]
            ; shr rax, 31
            ; mov rcx, QWORD int
            ; cmp rax, rcx
            ; jne => bail
        );
        return;
    }
    dynasm!(ops
        ; mov rcx, rdi
        ; mov edx, kind as i32
        ; mov r8, [rbx + f_disp]
        ; mov rax, QWORD crate::vm::jit_args_list_will_do as *const () as i64
        ; call rax
        ; mov rcx, QWORD Value::TRUE.bits() as i64
        ; cmp rax, rcx
        ; jne => bail
    );
}

/// Whether the call at `ip` is an `apply(thisArg, rest)` site of a
/// [`proto_rest_apply_only`] function whose rest parameter is `rreg`. Its
/// second argument may be the token, which only that call's own lane may read.
#[cfg(jit_native)]
pub(crate) fn rest_apply_site(code: &[Instr], ip: usize, rreg: u16) -> bool {
    let Some(&Instr::CallMethod { arg_base, argc: 2, .. }) = code.get(ip) else {
        return false;
    };
    arg_base + 1 == rreg
        || (ip > 0 && matches!(code[ip - 1], Instr::Move { dst, src } if dst == arg_base + 1 && src == rreg))
}

/// Whether a Tier-C body never consults the running activation
/// (`Vm::jit_tierc_activation`: closure, callee, upvalue base), so a cross
/// call into it may leave the caller's activation installed. A WHITELIST: any
/// op not listed — upvalue and cell access, closure creation, class values,
/// `super`, private names, handlers, iterators, spreads — and generator,
/// async and `arguments` bodies keep the full activation protocol. (Readers
/// of the activation: the upvalue ops and `jit_tierc_cell`, closure creation
/// in `closure_make_jit`/`function_literal_jit`, and `jit_running_callee`,
/// which serves private names and declines on a function-id mismatch.)
/// Nothing the listed ops' helpers do reads it; `Error.stack` is built from
/// interpreter frames only.
#[cfg(jit_native)]
pub(crate) fn activation_free(proto: &FuncProto) -> bool {
    if proto.is_generator
        || proto.is_async
        || proto.arguments_reg.is_some()
        || proto.string_constants.iter().any(|s| crate::vm::is_private_key(s))
    {
        return false;
    }
    proto.code.iter().all(|i| {
        matches!(
            i,
            Instr::LoadConst { .. }
                | Instr::LoadInt { .. }
                | Instr::LoadUndefined { .. }
                | Instr::LoadNull { .. }
                | Instr::LoadBool { .. }
                | Instr::LoadGlobal { .. }
                | Instr::LoadGlobalOrUndefined { .. }
                | Instr::Move { .. }
                | Instr::StoreGlobal { .. }
                | Instr::StoreGlobalStrict { .. }
                | Instr::StoreGlobalResolved { .. }
                | Instr::Add { .. }
                | Instr::Sub { .. }
                | Instr::Mul { .. }
                | Instr::Div { .. }
                | Instr::Mod { .. }
                | Instr::Neg { .. }
                | Instr::ToNum { .. }
                | Instr::Not { .. }
                | Instr::Bitwise { .. }
                | Instr::BitNot { .. }
                | Instr::AddInt { .. }
                | Instr::Lt { .. }
                | Instr::Le { .. }
                | Instr::Gt { .. }
                | Instr::Ge { .. }
                | Instr::Eq { .. }
                | Instr::Ne { .. }
                | Instr::LooseEq { .. }
                | Instr::LooseNe { .. }
                | Instr::TypeOf { .. }
                | Instr::TypeOfIs { .. }
                | Instr::TypeOfSame { .. }
                | Instr::StrAppendInPlace { .. }
                | Instr::StrConcat { .. }
                | Instr::StrConcatChain { .. }
                | Instr::StrAppendIndex { .. }
                | Instr::AddRightPair { .. }
                | Instr::ToStr { .. }
                | Instr::GetProp { .. }
                | Instr::SetProp { .. }
                | Instr::GetIndex { .. }
                | Instr::SetIndex { .. }
                | Instr::LenOf { .. }
                | Instr::ArgsObject { .. }
                | Instr::NewObject { .. }
                | Instr::NewPlannedObject { .. }
                | Instr::FinalizeObject { .. }
                | Instr::InitDataProp { .. }
                | Instr::AppendDataProp { .. }
                | Instr::NewArray { .. }
                | Instr::Call { .. }
                | Instr::CallMethod { .. }
                | Instr::CallWithThis { .. }
                | Instr::TailCall { .. }
                // New gets the constructor and arguments from the window.
                // Its error site comes from the packed caller fid and IP.
                // Throw only publishes the pending value and exits the body.
                | Instr::New { .. }
                | Instr::Throw { .. }
                | Instr::MathOp { .. }
                | Instr::Jump { .. }
                | Instr::JumpIfFalse { .. }
                | Instr::JumpIfTrue { .. }
                | Instr::JumpIfNotLt { .. }
                | Instr::JumpIfNotLe { .. }
                | Instr::Return { .. }
                | Instr::ReturnUndefined
        )
    })
}

/// The owned, multi-word form of [`cross_uninit_mask`] for Tier-C callees with
/// more than 64 registers. `None` is fail-closed: the op/use table declined,
/// an operand was outside the declared register window, or the proto was not
/// wide. Each returned bit has the exact same may-read-before-write meaning as
/// its W7 counterpart; keeping the words owned by the JIT avoids embedding any
/// bytecode or heap pointers in cross-call metadata.
#[cfg(jit_native)]
pub(crate) fn cross_uninit_wide_mask(proto: &FuncProto) -> Option<Box<[u64]>> {
    let regs = (proto.reg_count as usize).max(1);
    if regs <= 64 {
        return None;
    }
    do_wide_mask_passes(&proto.code, regs, proto.param_count as usize, cross_ud)
}

/// W11 (B124): the leaf-SPLICE variant of the mask, over the plan's (possibly
/// nested-flattened) body. Differences from the cross table, each justified:
/// `Call` is a guard MARKER in a flat body (uses the callee reg only, defines
/// NOTHING — the dst is defined by the trailing `Move` `splice_nested_leaf`
/// inserts, and claiming the def here would be unsound if a layout ever put a
/// read between them); `Mod`/`Neg`/`UpvalGet` are ordinary defs the cross
/// table simply never needed; `UpvalSet` uses its src at its position (sound
/// for the deferred buffered commit because admission only allows it in
/// branch-free bodies). Unknown ops decline to full fill, as ever.
#[cfg(jit_native)]
pub(crate) fn splice_uninit_mask(code: &[Instr], reg_count: usize, param_count: usize) -> u64 {
    fn ud(i: &Instr) -> Option<(smallvec::Uses, Option<u16>)> {
        use smallvec::Uses;
        Some(match *i {
            Instr::Call { callee, .. } => (Uses::one(callee), None),
            Instr::Mod { dst, a, b } => (Uses::two(a, b), Some(dst)),
            Instr::Neg { dst, a } => (Uses::one(a), Some(dst)),
            Instr::UpvalGet { dst, .. } => (Uses::new(), Some(dst)),
            Instr::UpvalSet { src, .. } => (Uses::one(src), None),
            _ => return cross_ud(i),
        })
    }
    uninit_mask_over(code, reg_count, param_count, ud)
}

/// W11 (B124): the set of callee regs any body op DEFINES, for the arg-alias
/// proof (a param never defined may alias the caller's arg slot). `None` on
/// any op the splice table does not model — fail-closed, aliasing declines.
#[cfg(jit_native)]
pub(crate) fn splice_body_defs(code: &[Instr]) -> Option<u64> {
    fn ud(i: &Instr) -> Option<(smallvec::Uses, Option<u16>)> {
        use smallvec::Uses;
        Some(match *i {
            Instr::Call { callee, .. } => (Uses::one(callee), None),
            Instr::Mod { dst, a, b } => (Uses::two(a, b), Some(dst)),
            Instr::Neg { dst, a } => (Uses::one(a), Some(dst)),
            Instr::UpvalGet { dst, .. } => (Uses::new(), Some(dst)),
            Instr::UpvalSet { src, .. } => (Uses::one(src), None),
            _ => return cross_ud(i),
        })
    }
    let mut defs = 0u64;
    for i in code {
        let (_, d) = ud(i)?;
        if let Some(d) = d {
            if d as usize >= 64 {
                return None;
            }
            defs |= 1u64 << d;
        }
    }
    Some(defs)
}

/// The shared may-read-before-write fixpoint (see `cross_uninit_mask`'s doc
/// for the contract: USES exact, DEFS may under-approximate, unknown op ⇒
/// `u64::MAX` ⇒ full fill). `ud` supplies the per-op use/def table.
#[cfg(jit_native)]
fn uninit_mask_over(
    code: &[Instr],
    regs: usize,
    params: usize,
    ud: fn(&Instr) -> Option<(smallvec::Uses, Option<u16>)>,
) -> u64 {
    const DECLINE: u64 = u64::MAX;
    let n = code.len();
    if n == 0 || regs > 64 || 1 + params >= 64 {
        return DECLINE;
    }
    let _ = regs;
    do_mask_passes(code, params, ud)
}

/// The CROSS ud table — verbatim from the pre-W11 `cross_uninit_mask` (see
/// its doc for why USES must be exact and unlisted ops decline).
#[cfg(jit_native)]
fn cross_ud(i: &Instr) -> Option<(smallvec::Uses, Option<u16>)> {
    {
        use smallvec::Uses;
        let u0 = || Uses::new();
        let u1 = |a: u16| Uses::one(a);
        let u2 = |a: u16, b: u16| Uses::two(a, b);
        let u3 = |a: u16, b: u16, c: u16| Uses::three(a, b, c);
        let u4 = |a: u16, b: u16, c: u16, d: u16| Uses::four(a, b, c, d);
        Some(match *i {
            Instr::LoadConst { dst, .. }
            | Instr::LoadInt { dst, .. }
            | Instr::LoadUndefined { dst }
            | Instr::LoadNull { dst }
            | Instr::LoadBool { dst, .. }
            | Instr::LoadGlobal { dst, .. }
            | Instr::LoadGlobalOrUndefined { dst, .. }
            | Instr::LoadCallee { dst }
            | Instr::LoadNewTarget { dst }
            | Instr::NewObject { dst, .. }
            | Instr::NewPlannedObject { dst, .. }
            | Instr::MakeFunc { dst, .. } => (u0(), Some(dst)),
            Instr::Move { dst, src } => (u1(src), Some(dst)),
            Instr::UpvalGet { dst, .. } => (u0(), Some(dst)),
            Instr::UpvalSet { src, .. } => (u1(src), None),
            Instr::StoreGlobal { src, .. }
            | Instr::StoreGlobalStrict { src, .. }
            | Instr::StoreGlobalResolved { src, .. } => (u1(src), None),
            Instr::Add { dst, a, b }
            | Instr::Sub { dst, a, b }
            | Instr::Mul { dst, a, b }
            | Instr::Div { dst, a, b }
            | Instr::Mod { dst, a, b }
            | Instr::Bitwise { dst, a, b, .. }
            | Instr::StrAppendInPlace { dst, a, b }
            // B208: same uses/def licence as Add — bytecode.rs declares the op
            // semantically identical for every operand pair. Its absence (a
            // W11/B124 staleness: the table was frozen pre-W11) failed closed
            // as a full window zero-fill on EVERY cross call into a callee
            // containing a fused chain (243k fills/run on router+react).
            | Instr::StrConcat { dst, a, b }
            | Instr::StrConcatChain { dst, a, b }
            | Instr::Lt { dst, a, b }
            | Instr::Le { dst, a, b }
            | Instr::Gt { dst, a, b }
            | Instr::Ge { dst, a, b }
            | Instr::Eq { dst, a, b }
            | Instr::Ne { dst, a, b } => (u2(a, b), Some(dst)),
            Instr::StrAppendIndex {
                dst, a, obj, key, ..
            } => (u3(a, obj, key), Some(dst)),
            Instr::AddRightPair { dst, a, b, c, .. } => (u3(a, b, c), Some(dst)),
            Instr::Pad2Concat { dst, src, .. } => (u1(src), Some(dst)),
            Instr::Pad2Conditional { dst, src } => (u1(src), Some(dst)),
            Instr::AddInt { dst, a, .. } => (u1(a), Some(dst)),
            Instr::Neg { dst, a }
            | Instr::BitNot { dst, a }
            | Instr::ToNum { dst, a }
            | Instr::Not { dst, a }
            | Instr::TypeOf { dst, a }
            | Instr::TypeOfIs { dst, a, .. } => (u1(a), Some(dst)),
            Instr::TypeOfSame { dst, a, b, .. } => (u2(a, b), Some(dst)),
            Instr::IsArray {
                dst,
                a,
                callee,
                this_v,
            } => (u3(a, callee, this_v), Some(dst)),
            Instr::LenOf { dst, obj } | Instr::ForInKeys { dst, obj } => (u1(obj), Some(dst)),
            // Compiled code only asks (`emit_args_list_check`).
            Instr::ArgsObject { args, f, .. } => (u2(args, f), None),
            Instr::ForInLive { dst, obj, key, recv } => (u3(obj, key, recv), Some(dst)),
            Instr::GetIndex { dst, obj, key } => (u2(obj, key), Some(dst)),
            Instr::GetProp { dst, obj, .. } => (u1(obj), Some(dst)),
            Instr::SetProp { obj, val, .. } => (u2(obj, val), None),
            Instr::AppendDataProp { obj, val, .. } => (u2(obj, val), None),
            Instr::DefineField { obj, val, .. } => (u2(obj, val), None),
            // The literal's own bits come back into its register.
            Instr::InitDataProp { obj, val, .. } => (u2(obj, val), Some(obj)),
            Instr::ObjectSpread { target, src } => (u2(target, src), Some(target)),
            Instr::ArrayAppend { arr, val, .. } => (u2(arr, val), Some(arr)),
            Instr::CallSpread { dst, callee, args } => (u2(callee, args), Some(dst)),
            // A private write: `val`'s own bits come back into its register.
            Instr::SetPrivate { obj, val, .. } => (u2(obj, val), Some(val)),
            Instr::IterToArray { dst, src, .. } => (u1(src), Some(dst)),
            Instr::ObjectRest { dst, src, .. } => (u1(src), Some(dst)),
            Instr::MathSpread {
                dst, callee, this_v, args, ..
            } => (u3(callee, this_v, args), Some(dst)),
            Instr::NewMap { dst, src } | Instr::NewSet { dst, src } => {
                (src.map_or_else(u0, u1), Some(dst))
            }
            Instr::CallMethodSpread { dst, obj, args, .. } => (u2(obj, args), Some(dst)),
            Instr::NewSpread { dst, callee, args } => (u2(callee, args), Some(dst)),
            // The iterator's own bits come back into its register.
            Instr::IterClose { iter } | Instr::IterCloseQuiet { iter } => (u1(iter), Some(iter)),
            Instr::NewRegExp {
                dst, pattern, flags, ..
            } => (u2(pattern, flags), Some(dst)),
            // `pattern`/`flags` are constant indices, not registers.
            Instr::RegExpLitProbe { dst, .. } => (u0(), Some(dst)),
            Instr::RegExpLitTest { dst, arg, .. } => (u1(arg), Some(dst)),
            Instr::SetHomeObject { method, home } => (u2(method, home), None),
            Instr::DeleteProp { dst, obj, .. } => (u1(obj), Some(dst)),
            Instr::NewArray {
                dst,
                arg_base,
                argc,
            } => (Uses::range(arg_base, argc), Some(dst)),
            Instr::FinalizeObject {
                dst,
                val_base,
                count,
                ..
            } => (Uses::range(val_base, count), Some(dst)),
            // The keys, then the values: one block of twice the count.
            Instr::FinalizeObjectKeyed {
                dst,
                key_base,
                count,
                ..
            } => (Uses::range(key_base, count.saturating_mul(2)), Some(dst)),
            // Capture cells are read-modify-write on their register; closure
            // creation reads only named operands here (ParentLocal cell
            // sources were def'd by an earlier MakeCell* in the same body, so
            // entry-uninit analysis is unaffected — the instr_uses convention).
            Instr::MakeCell { reg } | Instr::MakeCellFnName { reg } => (u1(reg), Some(reg)),
            Instr::MakeCellTdz { reg } => (u0(), Some(reg)),
            Instr::MarkCellConst { reg } => (u1(reg), None),
            Instr::MakeClosure { dst, .. } => (u0(), Some(dst)),
            Instr::MakeArrow { dst, this_reg, .. } => (u1(this_reg), Some(dst)),
            Instr::CellGet { dst, cell } => (u1(cell), Some(dst)),
            Instr::CellSet { cell, src } | Instr::CellSetChecked { cell, src } => {
                (u2(cell, src), None)
            }
            Instr::SetIndex { obj, key, val } => (u3(obj, key, val), None),
            Instr::CallMethodComputed {
                dst,
                obj,
                key,
                arg_base,
                argc,
            } => (Uses::range(arg_base, argc).plus(obj).plus(key), Some(dst)),
            Instr::ArrayCtor {
                dst,
                callee,
                arg_base,
                argc,
                ..
            } => {
                let uses = match callee {
                    Some(reg) => Uses::range(arg_base, argc).plus(reg),
                    None => Uses::range(arg_base, argc),
                };
                (uses, Some(dst))
            }
            Instr::GetIterator { dst, src } => (u1(src), Some(dst)),
            Instr::IterPrime { dst, iter } => (u1(iter), Some(dst)),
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
            } => (u3(obj, callee, this_v), Some(dst)),
            Instr::HasProp { dst, key, obj, .. } => (u2(key, obj), Some(dst)),
            // The finally bracket manipulates frame state only; EndFinally and
            // IterCloseFinally read their completion registers on either path.
            Instr::PushFinally { .. } | Instr::PopFinally | Instr::JumpFinally { .. } => (u0(), None),
            // A catch's bracket too (`catch_reg` is the unwinder's to write
            // before the catch runs; read there, it only counts as unwritten).
            Instr::PushHandler { .. } | Instr::PopHandler => (u0(), None),
            Instr::EndFinally { kind_reg, val_reg } => (u2(kind_reg, val_reg), None),
            Instr::IterCloseFinally { iter, kind_reg } => (u2(iter, kind_reg), None),
            // IterNext always writes `done_dst`, and writes `value_dst`/`idx`
            // only on non-exhausted steps; reporting exact uses and `done_dst`
            // as the single guaranteed def is conservatively sound for the
            // must-defined fixpoint (matching the contract in `uninit_mask_over`).
            Instr::IterNext {
                done_dst,
                iter,
                idx,
                next,
                ..
            } => (
                if next == crate::bytecode::NO_REG {
                    u2(iter, idx)
                } else {
                    u3(iter, idx, next)
                },
                Some(done_dst),
            ),
            Instr::LooseEq { dst, a, b } | Instr::LooseNe { dst, a, b } => (u2(a, b), Some(dst)),
            Instr::MathOp {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                ..
            } => (
                if callee == crate::bytecode::NO_REG {
                    Uses::range(arg_base, argc)
                } else {
                    Uses::range(arg_base, argc).plus(callee).plus(this_v)
                },
                Some(dst),
            ),
            Instr::GlobalFn {
                dst,
                callee,
                arg_base,
                argc,
                ..
            } => (Uses::range(arg_base, argc).plus(callee), Some(dst)),
            Instr::Call {
                dst,
                callee,
                arg_base,
                argc,
            }
            | Instr::New {
                dst,
                callee,
                arg_base,
                argc,
            } => (Uses::range(arg_base, argc).plus(callee), Some(dst)),
            Instr::InstanceOfDyn { dst, val, ctor } => (u2(val, ctor), Some(dst)),
            Instr::StaticFn {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                ..
            } => (
                Uses::range(arg_base, argc).plus(callee).plus(this_v),
                Some(dst),
            ),
            Instr::ToStr { dst, a } => (u1(a), Some(dst)),
            Instr::LoadClassValue { dst, .. } => (u0(), Some(dst)),
            // `super.name` reads the receiver, register 0, for a getter.
            Instr::SuperGet { dst, .. } => (u1(0), Some(dst)),
            Instr::CallWithThis {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                ..
            }
            | Instr::RegExpMethod {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                ..
            } => (
                Uses::range(arg_base, argc).plus(callee).plus(this_v),
                Some(dst),
            ),
            // Frame-reuse prefix: the interpreter reads callee + args (USES
            // must be exact per the contract above); it defines nothing.
            Instr::TailCall {
                callee,
                arg_base,
                argc,
            } => (Uses::range(arg_base, argc).plus(callee), None),
            Instr::CallMethod {
                dst,
                obj,
                arg_base,
                argc,
                ..
            } => (Uses::range(arg_base, argc).plus(obj), Some(dst)),
            Instr::Jump { .. } | Instr::ReturnUndefined => (u0(), None),
            Instr::JumpIfFalse { cond, .. } | Instr::JumpIfTrue { cond, .. } => (u1(cond), None),
            Instr::JumpIfNotLt { a, b, .. } | Instr::JumpIfNotLe { a, b, .. } => (u2(a, b), None),
            Instr::CheckCoercible { src } => (u1(src), None),
            Instr::Return { src } => (u1(src), None),
            // Leaves the body; the fixpoint's fall-through edge after it only
            // costs precision.
            Instr::Throw { src } => (u1(src), None),
            // Cold bail-only ops admitted in medium/large unmetered Tier-C
            // bodies (`tierc_cold_bail_op`): exact uses so `cross_uninit_mask`
            // and `tierc_operands_in_bounds` cover interpreter replay at `ip`.
            Instr::JsonStringify {
                dst,
                val,
                space,
                callee,
                this_v,
            } => (u4(val, space, callee, this_v), Some(dst)),
            Instr::JsonParse {
                dst,
                a,
                callee,
                this_v,
            } => (u3(a, callee, this_v), Some(dst)),
            Instr::CallWithThisSpread {
                dst,
                callee,
                this_v,
                args,
            } => (u3(callee, this_v, args), Some(dst)),
            Instr::ArrayFrom {
                dst,
                src,
                mapfn,
                callee,
                this_v,
                ..
            } => (u4(src, mapfn, callee, this_v), Some(dst)),
            Instr::DeleteIndex { dst, obj, key, .. } => (u2(obj, key), Some(dst)),
            Instr::SuperCtorFetch { dst, .. } => (u0(), Some(dst)),
            Instr::SuperCtor {
                ctor,
                arg_base,
                argc,
                ..
            } => (Uses::range(arg_base, argc).plus(ctor).plus(0), Some(0)),
            Instr::SuperCtorSpread { ctor, args, .. } => (u3(0, ctor, args), Some(0)),
            Instr::ThisCheck { src } => (u1(src), Some(src)),
            Instr::ToPropKey { dst, obj, src } => (u2(obj, src), Some(dst)),
            Instr::InitDataPropDyn { obj, key, val } => (u3(obj, key, val), Some(obj)),
            Instr::ArrayRest { dst, src, .. } => (u1(src), Some(dst)),
            Instr::ToConcatKey { dst, src } => (u1(src), Some(dst)),
            Instr::GetIndexConcat { dst, obj, key, .. } => (u2(obj, key), Some(dst)),
            Instr::SetIndexConcat { obj, key, val, .. } => (u3(obj, key, val), None),
            Instr::Pow { dst, a, b } => (u2(a, b), Some(dst)),
            _ => return None,
        })
    }
}

/// A tiny inline use-list (compile-time only; avoids per-op Vec churn).
#[cfg(jit_native)]
mod smallvec {
    pub(super) struct Uses {
        regs: [u16; 4],
        len: u8,
        /// Contiguous extra range `[base, base+count)` (call/math args).
        range: (u16, u16),
    }
    impl Uses {
        pub(super) fn new() -> Uses {
            Uses {
                regs: [0; 4],
                len: 0,
                range: (0, 0),
            }
        }
        pub(super) fn one(a: u16) -> Uses {
            Uses {
                regs: [a, 0, 0, 0],
                len: 1,
                range: (0, 0),
            }
        }
        pub(super) fn two(a: u16, b: u16) -> Uses {
            Uses {
                regs: [a, b, 0, 0],
                len: 2,
                range: (0, 0),
            }
        }
        pub(super) fn three(a: u16, b: u16, c: u16) -> Uses {
            Uses {
                regs: [a, b, c, 0],
                len: 3,
                range: (0, 0),
            }
        }
        pub(super) fn four(a: u16, b: u16, c: u16, d: u16) -> Uses {
            Uses {
                regs: [a, b, c, d],
                len: 4,
                range: (0, 0),
            }
        }
        pub(super) fn range(base: u16, count: u16) -> Uses {
            Uses {
                regs: [0; 4],
                len: 0,
                range: (base, count),
            }
        }
        pub(super) fn plus(mut self, r: u16) -> Uses {
            self.regs[self.len as usize] = r;
            self.len += 1;
            self
        }
        pub(super) fn count(&self) -> usize {
            self.len as usize + self.range.1 as usize
        }
        pub(super) fn contains(&self, r: u16) -> bool {
            self.regs[..self.len as usize].contains(&r)
                || (self.range.1 > 0 && r >= self.range.0 && (r - self.range.0) < self.range.1)
        }
        /// Validate named registers and the complete half-open range. For an
        /// empty range the base may equal the register count, but it may not
        /// point beyond the activation merely because `for_each` visits no
        /// elements.
        pub(super) fn all_below(&self, limit: u16) -> bool {
            self.regs[..self.len as usize]
                .iter()
                .all(|&reg| reg < limit)
                && self
                    .range
                    .0
                    .checked_add(self.range.1)
                    .is_some_and(|end| end <= limit)
        }
        /// Visit every referenced register. A malformed internal range that
        /// overflows `u16` is rejected instead of wrapping or panicking.
        pub(super) fn for_each(&self, mut f: impl FnMut(u16)) -> bool {
            for k in 0..self.len as usize {
                f(self.regs[k]);
            }
            let Some(end) = self.range.0.checked_add(self.range.1) else {
                return false;
            };
            for r in self.range.0..end {
                f(r);
            }
            true
        }
    }
}

/// Compile-time-only Tier-C scalar replacement. Instruction indices stay
/// unchanged: an allocation becomes a benign tagged zero and each proved
/// projection becomes a register move. Unlike region-local SROA this lane has
/// no deopt materializer, so its live range admits only non-bailing transfers.
#[cfg(jit_native)]
#[derive(Default)]
struct TiercBlockSroaPlan {
    alloc_dst: Vec<Option<u16>>,
    read_src: Vec<Option<u16>>,
    finalized_sites: usize,
    array_sites: usize,
    reads: usize,
}

#[cfg(jit_native)]
impl TiercBlockSroaPlan {
    fn ensure_slots(&mut self, n: usize) {
        if self.alloc_dst.is_empty() {
            self.alloc_dst.resize(n, None);
            self.read_src.resize(n, None);
        }
    }

    fn is_empty(&self) -> bool {
        self.finalized_sites == 0 && self.array_sites == 0
    }
}

#[cfg(jit_native)]
enum TiercBlockAggregate<'a> {
    Array {
        arg_base: u16,
        argc: u16,
    },
    Finalized {
        plan: &'a crate::bytecode::StaticKeyPlan,
        val_base: u16,
    },
}

/// `reg` must still contain the bits copied by the erased allocation. A write
/// at the projection itself is conservatively rejected too; accepting the
/// self-move case is not worth widening this proof.
#[cfg(jit_native)]
fn tierc_block_sroa_source_unchanged(
    code: &[Instr],
    after: usize,
    through: usize,
    reg: u16,
) -> bool {
    code.get(after..=through).is_some_and(|slice| {
        slice
            .iter()
            .all(|instr| cross_ud(instr).is_some_and(|(_, dst)| dst != Some(reg)))
    })
}

/// Require the array index to be an immediate loaded after the allocation in
/// this same straight-line block. This deliberately does not propagate Moves
/// or constants across predecessors.
#[cfg(jit_native)]
fn tierc_block_sroa_reaching_int(code: &[Instr], after: usize, at: usize, reg: u16) -> Option<i32> {
    for instr in code.get(after..at)?.iter().rev() {
        let (_, dst) = cross_ud(instr)?;
        if dst == Some(reg) {
            return match *instr {
                Instr::LoadInt { val, .. } => Some(val),
                _ => None,
            };
        }
    }
    None
}

/// Prove one allocation and return its exact projection map. The 64-op cap is
/// both a profitability gate and an attacker-work bound; the public planner
/// also considers at most 16 aggregate sites per function.
#[cfg(jit_native)]
fn plan_tierc_block_sroa_site(
    proto: &FuncProto,
    targeted: &[bool],
    yield_heads: &[u32],
    alloc_ip: usize,
    dst: u16,
    aggregate: TiercBlockAggregate<'_>,
) -> Option<Vec<(usize, u16)>> {
    const MAX_BLOCK_OPS: usize = 64;

    let code = &proto.code;
    if dst >= proto.reg_count {
        return None;
    }
    let (source_base, source_end) = match &aggregate {
        TiercBlockAggregate::Array { arg_base, argc, .. } => {
            (*arg_base, arg_base.checked_add(*argc)?)
        }
        TiercBlockAggregate::Finalized { val_base, plan } => (
            *val_base,
            val_base.checked_add(u16::try_from(plan.len()).ok()?)?,
        ),
    };
    // The real instruction snapshots every source before defining dst. Our
    // filler writes dst first, so an overlapping source window is not safe.
    if (source_base..source_end).contains(&dst) {
        return None;
    }
    let scan_end = alloc_ip
        .checked_add(MAX_BLOCK_OPS)?
        .min(code.len().saturating_sub(1));
    let mut block_end = None;
    for ip in alloc_ip + 1..=scan_end {
        match code[ip] {
            Instr::Return { .. } | Instr::ReturnUndefined => {
                block_end = Some(ip);
                break;
            }
            Instr::Jump { .. }
            | Instr::JumpIfFalse { .. }
            | Instr::JumpIfTrue { .. }
            | Instr::JumpIfNotLt { .. }
            | Instr::JumpIfNotLe { .. }
            | Instr::JumpFinally { .. }
            | Instr::EndFinally { .. } => return None,
            _ => {}
        }
    }
    let block_end = block_end?;
    // No side entry may skip the allocation or any alias construction. A
    // region-yield exit in the live range would likewise require materializing
    // the erased aggregate, which this deliberately tiny lane never does.
    if targeted.get(alloc_ip + 1..=block_end)?.iter().any(|&v| v)
        || yield_heads
            .iter()
            .any(|&head| (alloc_ip + 1..=block_end).contains(&(head as usize)))
    {
        return None;
    }

    let mut aliases = FxHashSet::default();
    aliases.insert(dst);
    let mut reads = Vec::new();
    for ip in alloc_ip + 1..=block_end {
        let instr = &code[ip];
        // Closure creation also reads the child proto's ParentLocal capture
        // registers, which no per-instruction use table can see. Compiler
        // bytecode boxes those sources explicitly, but a hand-built malformed
        // proto must not reach a deopt after this allocation was erased.
        if !aliases.is_empty()
            && (matches!(instr, Instr::MakeClosure { .. } | Instr::MakeArrow { .. })
                || tierc_cold_bail_op(instr).is_some())
        {
            return None;
        }
        // Use the closed Tier-C table before inspecting operands. Besides
        // declining unknown ops, `Uses::for_each` rejects malformed range
        // operands whose `base + count` would overflow `u16`.
        let (uses, defined) = cross_ud(instr)?;
        if uses.count() > MAX_BLOCK_OPS {
            return None;
        }
        let mut invalid_use = false;
        let mut alias_uses = Vec::new();
        if !uses.for_each(|reg| {
            if reg >= proto.reg_count {
                invalid_use = true;
            } else if aliases.contains(&reg) {
                alias_uses.push(reg);
            }
        }) || invalid_use
        {
            return None;
        }
        let source_was_alias = matches!(*instr, Instr::Move { src, .. } if aliases.contains(&src));

        if !alias_uses.is_empty() {
            let projected = match (&aggregate, instr) {
                (
                    TiercBlockAggregate::Finalized { plan, val_base },
                    Instr::GetProp { obj, name, .. },
                ) if aliases.contains(obj) && alias_uses.iter().all(|&reg| reg == *obj) => {
                    let key = proto.string_constants.get(*name as usize)?;
                    let field = plan.keys().iter().position(|candidate| candidate == key)?;
                    val_base.checked_add(u16::try_from(field).ok()?)?
                }
                (
                    TiercBlockAggregate::Array { arg_base, argc },
                    Instr::GetIndex { obj, key, .. },
                ) if aliases.contains(obj)
                    && !aliases.contains(key)
                    && alias_uses.iter().all(|&reg| reg == *obj) =>
                {
                    let index = tierc_block_sroa_reaching_int(code, alloc_ip + 1, ip, *key)?;
                    if index < 0 || index >= *argc as i32 {
                        return None;
                    }
                    arg_base.checked_add(index as u16)?
                }
                (_, Instr::Move { src, .. }) if aliases.contains(src) => {
                    // Alias-only transfer; there is no projection at this ip.
                    u16::MAX
                }
                _ => return None,
            };
            if projected != u16::MAX {
                if projected >= proto.reg_count
                    || aliases.contains(&projected)
                    || !tierc_block_sroa_source_unchanged(code, alloc_ip + 1, ip, projected)
                {
                    return None;
                }
                reads.push((ip, projected));
            }
        }

        // cross_ud is the closed Tier-C one-def table. Unknown/multi-def ops
        // decline rather than risking a stale alias after a hidden write.
        if let Some(defined) = defined {
            if defined >= proto.reg_count {
                return None;
            }
            aliases.remove(&defined);
        }
        if source_was_alias {
            let Instr::Move { dst, .. } = *instr else {
                unreachable!()
            };
            aliases.insert(dst);
        }
    }
    if reads.is_empty() {
        return None;
    }

    // Between allocation and the final aggregate observation there may be no
    // helper, effect, guard, or control transfer. Thus generated code cannot
    // bail while an interpreter continuation would need the real allocation.
    let last_read = reads.last()?.0;
    for (offset, instr) in code.get(alloc_ip + 1..=last_read)?.iter().enumerate() {
        let ip = alloc_ip + 1 + offset;
        let pure = matches!(
            instr,
            Instr::LoadInt { .. }
                | Instr::LoadConst { .. }
                | Instr::LoadUndefined { .. }
                | Instr::LoadNull { .. }
                | Instr::LoadBool { .. }
                | Instr::Move { .. }
        ) || (reads.iter().any(|&(read_ip, _)| read_ip == ip)
            && matches!(instr, Instr::GetProp { .. } | Instr::GetIndex { .. }));
        if !pure {
            return None;
        }
    }
    Some(reads)
}

#[cfg(jit_native)]
fn plan_tierc_block_sroa(
    proto: &FuncProto,
    targeted: &[bool],
    yield_heads: &[u32],
) -> TiercBlockSroaPlan {
    const MAX_SITES: usize = 16;

    static GC_STRESS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let mut out = TiercBlockSroaPlan::default();
    if *GC_STRESS.get_or_init(|| crate::env_var_os("ZIPP_GC_STRESS").is_some())
        || !proto.eval_sites.is_empty()
        || proto.code.iter().any(|instr| {
            matches!(
                instr,
                Instr::PushFinally { .. }
                    | Instr::PopFinally
                    | Instr::EndFinally { .. }
                    | Instr::IterCloseFinally { .. }
            )
        })
    {
        return out;
    }

    let mut considered = 0usize;
    for (alloc_ip, instr) in proto.code.iter().enumerate() {
        let (dst, aggregate, finalized) = match *instr {
            Instr::NewArray {
                dst,
                arg_base,
                argc,
            } if argc != 0
                && arg_base
                    .checked_add(argc)
                    .is_some_and(|end| end <= proto.reg_count) =>
            {
                (dst, TiercBlockAggregate::Array { arg_base, argc }, false)
            }
            Instr::FinalizeObject {
                dst,
                plan,
                val_base,
                count,
            } if count != 0
                && val_base
                    .checked_add(count)
                    .is_some_and(|end| end <= proto.reg_count) =>
            {
                let Some(plan) = proto.static_key_plans.get(plan as usize) else {
                    continue;
                };
                if !plan.runtime_valid()
                    || plan.len() != count as usize
                    || plan.len() > crate::bytecode::FINALIZE_STAGE_SLOTS
                    || plan.has_element_key()
                {
                    continue;
                }
                (dst, TiercBlockAggregate::Finalized { plan, val_base }, true)
            }
            _ => continue,
        };
        considered += 1;
        if considered > MAX_SITES {
            break;
        }
        let Some(reads) =
            plan_tierc_block_sroa_site(proto, targeted, yield_heads, alloc_ip, dst, aggregate)
        else {
            continue;
        };
        if out.alloc_dst.get(alloc_ip).copied().flatten().is_some()
            || reads
                .iter()
                .any(|&(ip, _)| out.read_src.get(ip).copied().flatten().is_some())
        {
            continue;
        }
        out.ensure_slots(proto.code.len());
        out.alloc_dst[alloc_ip] = Some(dst);
        for (ip, src) in reads {
            out.read_src[ip] = Some(src);
            out.reads += 1;
        }
        if finalized {
            out.finalized_sites += 1;
        } else {
            out.array_sites += 1;
        }
    }
    out
}

#[cfg(all(test, jit_native))]
mod tierc_block_sroa_tests {
    use super::*;

    const ARRAY_SOURCE: &str = r#"
        function project(value) {
          const array = [value, 3];
          const alias = array;
          return (alias[0] + alias[1]) | 0;
        }
        project(7);
    "#;

    fn project_proto() -> FuncProto {
        let ast = crate::front::parse_script(ARRAY_SOURCE).expect("parse source");
        crate::compile::compile_program(&ast, ARRAY_SOURCE)
            .expect("compile source")
            .functions
            .into_iter()
            .find(|proto| proto.name == "project")
            .expect("project proto")
    }

    #[test]
    fn audit_20260912_malformed_tierc_register_windows_decline() {
        let proto = project_proto();
        let const_strs = FxHashMap::default();
        assert!(mem_can_compile(&proto, &const_strs));

        let mut bad_dst = proto.clone();
        let out = bad_dst.reg_count;
        let load = bad_dst
            .code
            .iter_mut()
            .find(|instr| matches!(instr, Instr::LoadInt { .. }))
            .expect("fixture load");
        let Instr::LoadInt { dst, .. } = load else {
            unreachable!()
        };
        *dst = out;
        assert!(!mem_can_compile(&bad_dst, &const_strs));

        let mut bad_range = proto;
        let new_array = bad_range
            .code
            .iter_mut()
            .find(|instr| matches!(instr, Instr::NewArray { .. }))
            .expect("fixture array");
        let Instr::NewArray { argc, .. } = new_array else {
            unreachable!()
        };
        *argc = u16::MAX;
        assert!(!mem_can_compile(&bad_range, &const_strs));

        let mut bad_empty_range = project_proto();
        let new_array = bad_empty_range
            .code
            .iter_mut()
            .find(|instr| matches!(instr, Instr::NewArray { .. }))
            .expect("fixture array");
        let Instr::NewArray { arg_base, argc, .. } = new_array else {
            unreachable!()
        };
        *arg_base = u16::MAX;
        *argc = 0;
        assert!(!mem_can_compile(&bad_empty_range, &const_strs));
    }

    #[test]
    fn audit_20260912_malformed_tierc_target_declines() {
        let source = r#"
            function sum(n) {
                let total = 0;
                for (let i = 0; i < n; i++) total = (total + i) | 0;
                return total;
            }
            sum(20);
        "#;
        let ast = crate::front::parse_script(source).expect("parse tier-c branch fixture");
        let mut proto = crate::compile::compile_program(&ast, source)
            .expect("compile tier-c branch fixture")
            .functions
            .into_iter()
            .find(|proto| proto.name == "sum")
            .expect("sum proto");
        let const_strs = FxHashMap::default();
        assert!(mem_can_compile(&proto, &const_strs));
        let out = proto.code.len() as u32;
        let branch = proto
            .code
            .iter_mut()
            .find(|instr| bytecode_control_target(instr).is_some())
            .expect("fixture branch");
        match branch {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. }
            | Instr::PushFinally { target, .. }
            | Instr::JumpFinally { target, .. } => *target = out,
            Instr::PushHandler { catch_target, .. } => *catch_target = out,
            _ => unreachable!(),
        }
        assert!(!mem_can_compile(&proto, &const_strs));
    }

    fn targets(proto: &FuncProto) -> Vec<bool> {
        let mut targets = vec![false; proto.code.len()];
        for instr in &proto.code {
            let target = match *instr {
                Instr::Jump { target }
                | Instr::JumpIfFalse { target, .. }
                | Instr::JumpIfTrue { target, .. }
                | Instr::JumpIfNotLt { target, .. }
                | Instr::JumpIfNotLe { target, .. } => Some(target as usize),
                _ => None,
            };
            if let Some(target) = target.filter(|&target| target < targets.len()) {
                targets[target] = true;
            }
        }
        targets
    }

    fn array_site(proto: &FuncProto) -> (usize, u16, u16) {
        proto
            .code
            .iter()
            .enumerate()
            .find_map(|(ip, instr)| match *instr {
                Instr::NewArray { dst, arg_base, .. } => Some((ip, dst, arg_base)),
                _ => None,
            })
            .expect("array site")
    }

    #[test]
    fn exact_array_plan_declines_side_entry() {
        let proto = project_proto();
        let mut targeted = targets(&proto);
        let read_ip = proto
            .code
            .iter()
            .position(|instr| matches!(instr, Instr::GetIndex { .. }))
            .expect("array read");
        let baseline = plan_tierc_block_sroa(&proto, &targeted, &[]);
        assert_eq!((baseline.array_sites, baseline.reads), (1, 2));

        // Model an edge from outside the block directly into its first read.
        // The production target map is purely structural, so setting this bit
        // exercises the same side-entry rejection without hand-authoring a
        // malformed jump target in otherwise compiler-generated bytecode.
        targeted[read_ip] = true;
        assert!(plan_tierc_block_sroa(&proto, &targeted, &[]).is_empty());
    }

    #[test]
    fn exact_array_plan_declines_escape_effect_and_source_overwrite() {
        let proto = project_proto();
        let (alloc_ip, dst, arg_base) = array_site(&proto);

        let mut escaped = proto.clone();
        escaped
            .code
            .insert(alloc_ip + 1, Instr::StoreGlobal { idx: 0, src: dst });
        assert!(plan_tierc_block_sroa(&escaped, &targets(&escaped), &[]).is_empty());

        let mut effected = proto.clone();
        effected.code.insert(
            alloc_ip + 1,
            Instr::StoreGlobal {
                idx: 0,
                src: arg_base,
            },
        );
        assert!(plan_tierc_block_sroa(&effected, &targets(&effected), &[]).is_empty());

        let mut overwritten = proto;
        overwritten.code.insert(
            alloc_ip + 1,
            Instr::LoadInt {
                dst: arg_base,
                val: 99,
            },
        );
        assert!(plan_tierc_block_sroa(&overwritten, &targets(&overwritten), &[]).is_empty());
    }

    #[test]
    fn exact_array_plan_declines_overflowing_use_window() {
        let mut proto = project_proto();
        let (alloc_ip, dst, _) = array_site(&proto);
        proto.code.insert(
            alloc_ip + 1,
            Instr::NewArray {
                dst,
                arg_base: u16::MAX,
                argc: 2,
            },
        );

        assert!(plan_tierc_block_sroa(&proto, &targets(&proto), &[]).is_empty());
    }

    #[test]
    fn exact_array_plan_declines_oversize_use_window() {
        let mut proto = project_proto();
        proto.reg_count = 128;
        let return_ip = proto
            .code
            .iter()
            .position(|instr| matches!(instr, Instr::Return { .. }))
            .expect("return site");
        proto.code.insert(
            return_ip,
            Instr::NewArray {
                dst: 100,
                arg_base: 32,
                argc: 65,
            },
        );

        assert!(plan_tierc_block_sroa(&proto, &targets(&proto), &[]).is_empty());
    }

    #[test]
    fn exact_array_plan_declines_hidden_closure_capture() {
        let mut proto = project_proto();
        let (_, dst, _) = array_site(&proto);
        let return_ip = proto
            .code
            .iter()
            .position(|instr| matches!(instr, Instr::Return { .. }))
            .expect("return site");
        proto.code.insert(
            return_ip,
            Instr::MakeClosure {
                dst,
                func_id: u32::MAX,
            },
        );

        assert!(plan_tierc_block_sroa(&proto, &targets(&proto), &[]).is_empty());
    }
}

/// The general Tier-C `CallMethod` route: try the own-slot direct inliner,
/// then the method cross-call, then the interpreter's live method IC — each
/// prefix pure, each fallback unchanged, `CALL_THREW` unwinding at this ip.
/// Extracted so the `random` intrinsic arm and every non-intrinsic name emit
/// the identical protocol.
#[cfg(jit_native)]
#[allow(clippy::too_many_arguments)]
fn emit_tierc_general_method(
    ops: &mut crate::codegen::X64Asm,
    ip: usize,
    bail: dynasmrt::DynamicLabel,
    epilogue: dynasmrt::DynamicLabel,
    call_method_ic: usize,
    packed_fip: u64,
    packed_args: u64,
    argc: u16,
    dst: u16,
    arg_base: u16,
    refetch: Option<(usize, usize)>,
    own_slot_direct: bool,
) {
    // A metered region deliberately skips the native prefixes: their callee
    // entries have not yet proved byte-for-byte charge equivalence with the
    // interpreter CallMethod (`own_slot_direct` is pre-gated on the meter).
    let method_cross = tierc_method_crosscall_enabled();
    let method_done = ops.new_dynamic_label();
    // When `method_cross` is enabled, `jit_cross_method_call` already resolves
    // `OwnData` (alongside `ClassMethod` and `ProtoData`) via `ic_call_method_mirror`
    // in one FFI call and one unwind boundary, making a separate pre-call to
    // `jit_cross_own_method_call` strictly redundant.
    if own_slot_direct && !method_cross {
        let direct_helper = crate::vm::jit_cross_own_method_call as *const () as usize;
        let direct_fallback = ops.new_dynamic_label();
        dynasm!(ops
            ; mov rcx, rdi                        // vm
            ; mov rdx, rbx                        // caller window base
            ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
            ; mov r9, QWORD packed_fip as i64
            ; mov rax, QWORD direct_helper as i64
            ; call rax
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => direct_fallback               // pure decline -> existing path
            ; .bytes crate::codegen::CMP_THREW
            ; je => bail                          // committed throw
            ; mov [rbx + dreg(dst)], rax
        );
        if let Some((vb, icb)) = refetch {
            emit_refetch_pinned(ops, vb, Some(icb));
        }
        dynasm!(ops
            ; jmp => method_done
            ; => direct_fallback
        );
    }
    if method_cross {
        let method_cross_helper = crate::vm::jit_cross_method_call as *const () as usize;
        let method_fallback = ops.new_dynamic_label();
        dynasm!(ops
            ; mov rcx, rdi                        // vm
            ; mov rdx, rbx                        // caller window base
            ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
            ; mov r9, QWORD packed_fip as i64
            ; mov rax, QWORD method_cross_helper as i64
            ; call rax
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => method_fallback               // pure decline → generic helper
            ; .bytes crate::codegen::CMP_THREW
            ; je => bail                          // committed throw
            ; mov [rbx + dreg(dst)], rax
        );
        if let Some((vb, icb)) = refetch {
            emit_refetch_pinned(ops, vb, Some(icb));
        }
        dynasm!(ops
            ; jmp => method_done
            ; => method_fallback
        );
    }
    emit_region_call_ic(
        ops,
        ip,
        bail,
        epilogue,
        call_method_ic,
        packed_fip,
        packed_args,
        argc,
        dst,
        refetch,
        None,
    );
    if own_slot_direct || method_cross {
        dynasm!(ops ; => method_done);
    }
}

/// Passes 1-3 of the mask analysis (see `cross_uninit_mask`'s doc).
#[cfg(jit_native)]
fn do_mask_passes(
    code: &[Instr],
    params: usize,
    ud: fn(&Instr) -> Option<(smallvec::Uses, Option<u16>)>,
) -> u64 {
    const DECLINE: u64 = u64::MAX;
    let n = code.len();
    // Pass 1: use/def per ip (decline on any unlisted op or out-of-range reg).
    let mut uses: Vec<smallvec::Uses> = Vec::with_capacity(n);
    let mut defs: Vec<Option<u16>> = Vec::with_capacity(n);
    for i in code.iter() {
        let Some((u, d)) = ud(i) else { return DECLINE };
        let mut bad = false;
        if !u.for_each(|r| bad |= r as usize >= 64) || bad || d.is_some_and(|r| r as usize >= 64) {
            return DECLINE; // defensive: reg_count said ≤ 64
        }
        uses.push(u);
        defs.push(d);
    }
    // Pass 2: fixpoint. `in_state[ip]` = regs definitely written on EVERY path
    // from entry to ip; `!0` = unreached (top).
    let entry_state: u64 = (1u64 << (1 + params)) - 1;
    let mut in_state = vec![u64::MAX; n];
    in_state[0] = entry_state;
    loop {
        let mut changed = false;
        for ip in 0..n {
            let s = in_state[ip];
            if s == u64::MAX {
                continue; // not (yet) reached
            }
            let out = s | defs[ip].map_or(0, |d| 1u64 << d);
            let (s1, s2) = match code[ip] {
                // A `break`/`continue` out of `try` blocks reaches its target or
                // a `finally` entry; a handler's entry (reached by such a jump or
                // a throw from anywhere in its block) gets the state at its push,
                // which every point of the block's has.
                Instr::Jump { target } | Instr::JumpFinally { target, .. } => (Some(target as usize), None),
                Instr::PushFinally { target, .. } => (Some(ip + 1), Some(target as usize)),
                Instr::PushHandler { catch_target, .. } => (Some(ip + 1), Some(catch_target as usize)),
                Instr::JumpIfFalse { target, .. }
                | Instr::JumpIfTrue { target, .. }
                | Instr::JumpIfNotLt { target, .. }
                | Instr::JumpIfNotLe { target, .. } => (Some(ip + 1), Some(target as usize)),
                Instr::Return { .. } | Instr::ReturnUndefined => (None, None),
                _ => (Some(ip + 1), None),
            };
            for t in [s1, s2].into_iter().flatten() {
                // `t == n` = falling off the end (ReturnUndefined) — no state.
                if t < n {
                    let m = in_state[t] & out;
                    if m != in_state[t] {
                        in_state[t] = m;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    // Pass 3: any READ of a not-definitely-written reg marks it.
    let mut mask = 0u64;
    for ip in 0..n {
        let s = in_state[ip];
        if s == u64::MAX {
            continue; // unreachable code never reads anything
        }
        if !uses[ip].for_each(|r| {
            if s & (1u64 << r) == 0 {
                mask |= 1u64 << r;
            }
        }) {
            return DECLINE;
        }
    }
    mask
}

/// Wide-register counterpart of [`do_mask_passes`]. `None` is the decline
/// sentinel; reached states are explicit `Option`s rather than an all-ones
/// bitset because an all-ones state is a legitimate value once the register
/// file spans multiple words. This runs once when a function is compiled, so
/// the small owned vectors keep the execution path simple without adding any
/// per-call allocation or pointer lifetime.
#[cfg(jit_native)]
const WIDE_MASK_MAX_REGS: usize = 1_024;
#[cfg(jit_native)]
const WIDE_MASK_MAX_WORDS: usize = WIDE_MASK_MAX_REGS.div_ceil(64);
/// Maximum backing storage for the reached-state bitsets alone. The fixed
/// tables are capped separately below; both checks run before allocation.
#[cfg(jit_native)]
const WIDE_MASK_MAX_STATE_BYTES: usize = 2 * 1024 * 1024;
#[cfg(jit_native)]
const WIDE_MASK_MAX_ANALYSIS_BYTES: usize = 8 * 1024 * 1024;
/// Operand visits cover both the validation and final marking passes.
#[cfg(jit_native)]
const WIDE_MASK_MAX_OPERAND_VISITS: usize = 4 * 1024 * 1024;
/// A pass clones at most one state and meets it into at most two successors.
#[cfg(jit_native)]
const WIDE_MASK_MAX_FIXPOINT_WORK: usize = 16 * 1024 * 1024;
#[cfg(jit_native)]
const WIDE_MASK_MAX_FIXPOINT_PASSES: usize = 256;

#[cfg(jit_native)]
fn do_wide_mask_passes(
    code: &[Instr],
    regs: usize,
    params: usize,
    ud: fn(&Instr) -> Option<(smallvec::Uses, Option<u16>)>,
) -> Option<Box<[u64]>> {
    let n = code.len();
    if n == 0 || regs <= 64 || regs > WIDE_MASK_MAX_REGS || params >= regs {
        return None;
    }
    let words = regs.div_ceil(64);
    if words > WIDE_MASK_MAX_WORDS {
        return None;
    }

    // Attacker-provided source can maximize both dimensions independently.
    // Budget the worst case BEFORE any O(code_len * words) allocation, and
    // decline to the ordinary full-fill path on overflow or excess. Include
    // the old per-row Vec allowance as a conservative ceiling for the
    // reachability and use/def tables so a function with enormous code
    // cannot hide most of its allocation outside the state-byte limit.
    let state_words = n.checked_mul(words)?;
    let state_bytes = state_words.checked_mul(std::mem::size_of::<u64>())?;
    if state_bytes > WIDE_MASK_MAX_STATE_BYTES {
        return None;
    }
    let fixed_row_bytes = std::mem::size_of::<Option<Vec<u64>>>()
        .checked_add(std::mem::size_of::<smallvec::Uses>())?
        .checked_add(std::mem::size_of::<Option<u16>>())?;
    let fixed_bytes = n.checked_mul(fixed_row_bytes)?;
    let analysis_bytes = state_bytes.checked_add(fixed_bytes)?;
    if analysis_bytes > WIDE_MASK_MAX_ANALYSIS_BYTES {
        return None;
    }
    let work_per_pass = state_words.checked_mul(3)?.checked_add(n)?;
    if work_per_pass == 0 || work_per_pass > WIDE_MASK_MAX_FIXPOINT_WORK {
        return None;
    }
    let pass_limit = WIDE_MASK_MAX_FIXPOINT_PASSES.min(WIDE_MASK_MAX_FIXPOINT_WORK / work_per_pass);
    if pass_limit == 0 {
        return None;
    }

    // Pass 1: the same closed use/def table as the <=64-register path, with
    // the proto's declared window as the bound instead of one machine word.
    let mut uses: Vec<smallvec::Uses> = Vec::with_capacity(n);
    let mut defs: Vec<Option<u16>> = Vec::with_capacity(n);
    let mut operand_visits = 0usize;
    for i in code {
        let (u, d) = ud(i)?;
        operand_visits = operand_visits.checked_add(u.count())?;
        if operand_visits.checked_mul(2)? > WIDE_MASK_MAX_OPERAND_VISITS {
            return None;
        }
        let mut bad = false;
        if !u.for_each(|r| bad |= r as usize >= regs)
            || bad
            || d.is_some_and(|r| r as usize >= regs)
        {
            return None;
        }
        uses.push(u);
        defs.push(d);
    }

    // Pass 2: meet incoming definitions with AND. Keep all rows in a
    // single allocation. The scratch copy is independent of the target,
    // including when a back edge goes to the instruction itself.
    let mut in_state = vec![0u64; state_words];
    let mut reached = vec![false; n];
    reached[0] = true;
    for r in 0..=params {
        in_state[r / 64] |= 1u64 << (r % 64);
    }
    let mut scratch = [0u64; WIDE_MASK_MAX_WORDS];
    let out = &mut scratch[..words];
    let mut converged = false;
    for _ in 0..pass_limit {
        let mut changed = false;
        for ip in 0..n {
            if !reached[ip] {
                continue;
            }
            out.copy_from_slice(&in_state[ip * words..][..words]);
            if let Some(d) = defs[ip] {
                let d = d as usize;
                out[d / 64] |= 1u64 << (d % 64);
            }
            let (s1, s2) = match code[ip] {
                // A `break`/`continue` out of `try` blocks reaches its target or
                // a `finally` entry; a handler's entry (reached by such a jump or
                // a throw from anywhere in its block) gets the state at its push,
                // which every point of the block's has.
                Instr::Jump { target } | Instr::JumpFinally { target, .. } => (Some(target as usize), None),
                Instr::PushFinally { target, .. } => (Some(ip + 1), Some(target as usize)),
                Instr::PushHandler { catch_target, .. } => (Some(ip + 1), Some(catch_target as usize)),
                Instr::JumpIfFalse { target, .. }
                | Instr::JumpIfTrue { target, .. }
                | Instr::JumpIfNotLt { target, .. }
                | Instr::JumpIfNotLe { target, .. } => (Some(ip + 1), Some(target as usize)),
                Instr::Return { .. } | Instr::ReturnUndefined => (None, None),
                _ => (Some(ip + 1), None),
            };
            for target in [s1, s2].into_iter().flatten().filter(|t| *t < n) {
                let prior = &mut in_state[target * words..][..words];
                if !reached[target] {
                    prior.copy_from_slice(out);
                    reached[target] = true;
                    changed = true;
                } else {
                    for (slot, &incoming) in prior.iter_mut().zip(out.iter()) {
                        let meet = *slot & incoming;
                        changed |= meet != *slot;
                        *slot = meet;
                    }
                }
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return None;
    }

    // Pass 3: mark each reachable read not definitely written on every path.
    let mut mask = vec![0u64; words];
    for ip in 0..n {
        if !reached[ip] {
            continue;
        }
        let state = &in_state[ip * words..][..words];
        if !uses[ip].for_each(|r| {
            let r = r as usize;
            if state[r / 64] & (1u64 << (r % 64)) == 0 {
                mask[r / 64] |= 1u64 << (r % 64);
            }
        }) {
            return None;
        }
    }
    Some(mask.into_boxed_slice())
}

/// A `try` or a `finally` bracket whose body compiled code runs with no
/// handler pushed.
pub(crate) struct LazyTry {
    pub(crate) push: usize,
    /// The last pop; `pops` holds every one (all skipped).
    pub(crate) pop: usize,
    pub(crate) pops: Vec<usize>,
    /// A `finally` bracket's target and completion registers.
    pub(crate) finally: Option<(u32, u16, u16)>,
    /// The pushes the exit stub makes, outermost first, each with whether it
    /// is a `finally` bracket's (`jit_push_finally`) or a catch's
    /// (`jit_push_catch`): the lazy brackets this one is nested in, whose
    /// bodies are left with its own, then its own.
    pub(crate) chain: Vec<(u64, bool)>,
}

/// The lazy brackets of a body, and where compiled code may run with a
/// handler on its frame.
pub(crate) struct LazyPlan {
    pub(crate) tries: Vec<LazyTry>,
    /// Per ip: in the body of a bracket that keeps its push, so the frame may
    /// hold a handler there (empty when uniform — see `pushed_default`).
    pushed: Vec<bool>,
    pushed_default: bool,
    /// Every bracket, lazy or not, in push order; empty when not analysed.
    pub(crate) brackets: Vec<PlanBracket>,
}

/// A bracket as `LazyPlan::jump_route` walks them.
pub(crate) struct PlanBracket {
    pub(crate) push: usize,
    pub(crate) pop: usize,
    pub(crate) finally: Option<(u32, u16, u16)>,
    /// A `finally` bracket's closing `EndFinally`.
    end: Option<usize>,
    pub(crate) lazy: bool,
}

/// Where a `break`/`continue` routing goes next (`LazyPlan::jump_route`).
#[derive(Clone, Copy)]
enum JumpRoute {
    /// Every bracket it leaves is done with: the jump's own target.
    Target,
    /// A lazy `finally` it leaves runs first, entered with the jump
    /// completion: its target and completion registers.
    Finally(u32, u16, u16),
    /// A bracket that keeps its push is next: the frame's routing helper
    /// takes it from here (the lazy ones inside it are done with).
    Helper,
}

impl LazyPlan {
    fn none(_n: usize) -> Self {
        LazyPlan {
            tries: Vec::new(),
            pushed: Vec::new(),
            pushed_default: true,
            brackets: Vec::new(),
        }
    }

    pub(crate) fn empty() -> Self {
        LazyPlan {
            tries: Vec::new(),
            pushed: Vec::new(),
            pushed_default: false,
            brackets: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn is_pushed(&self, ip: usize) -> bool {
        self.pushed.get(ip).copied().unwrap_or(self.pushed_default)
    }

    /// The next step of a jump to `target` from `ip` (a `JumpFinally`, or an
    /// `EndFinally` going on with its jump completion): the brackets whose
    /// body holds `ip` and that do not hold `target` are left, innermost
    /// first. A lazy catch's handler is only discarded; a lazy `finally` runs.
    fn jump_route(&self, ip: usize, target: usize) -> JumpRoute {
        if self.brackets.is_empty() {
            return JumpRoute::Helper;
        }
        let mut left: Vec<&PlanBracket> = self
            .brackets
            .iter()
            .filter(|b| b.push < ip && ip < b.pop && !(b.push < target && target <= b.pop))
            .collect();
        left.sort_by_key(|b| std::cmp::Reverse(b.push));
        for b in left {
            if !b.lazy {
                return JumpRoute::Helper;
            }
            if let Some((t, k, v)) = b.finally {
                return JumpRoute::Finally(t, k, v);
            }
        }
        JumpRoute::Target
    }

    /// The closing `EndFinally` of the lazy `finally` bracket whose target is
    /// `target`.
    fn finally_end(&self, target: u32) -> Option<usize> {
        self.brackets
            .iter()
            .find(|b| b.lazy && b.finally.is_some_and(|(t, _, _)| t == target))
            .and_then(|b| b.end)
    }
}

env_off_switch! {
    fn return_route_enabled() = "ZIPP_NO_RETURN_ROUTE"
}

env_off_switch! {
    /// `ZIPP_NO_LAZY_TRY=1` pushes every handler (the same-binary A/B).
    fn lazy_try_enabled() = "ZIPP_NO_LAZY_TRY"
}

env_off_switch! {
    /// `ZIPP_NO_LAZY_NEST=1`: a lazy bracket holds no other, a catch's body
    /// no return, and every `EndFinally` routes through the helper (the
    /// same-binary A/B).
    fn lazy_nest_enabled() = "ZIPP_NO_LAZY_NEST"
}

env_off_switch! {
    /// `ZIPP_NO_LAZY_JUMP=1`: a `break`/`continue` leaving a bracket keeps it
    /// pushed and routes through the frame (the same-binary A/B).
    fn lazy_jump_enabled() = "ZIPP_NO_LAZY_JUMP"
}

env_off_switch! {
    /// `ZIPP_NO_LAZY_FRAME_FREE=1`: a body whose brackets are all lazy keeps
    /// the frame-backed entry every handler body takes (the same-binary A/B).
    fn lazy_frame_free_enabled() = "ZIPP_NO_LAZY_FRAME_FREE"
}

/// The steps of a `for await` loop, which an async function's body makes
/// through one helper (`jit_async_iter_op`).
fn async_iter_op(i: &Instr) -> bool {
    matches!(
        i,
        Instr::GetAsyncIterator { .. }
            | Instr::ForAwaitNext { .. }
            | Instr::AsyncIterReturnStep { .. }
            | Instr::RequireObject { .. }
    )
}

/// Whether `proto`'s unmetered Tier C body may run with no frame of its own:
/// every bracket is lazy, so compiled code never holds a handler (the exit
/// stubs defer a push that finds no frame of the body's, `jit_lazy_push`), no
/// `break`/`continue` routes through a frame's handlers, and every return a
/// `finally` protects is a lazy body's. Iterators stay out: their helpers have
/// only ever run over the body's own frame.
pub(crate) fn lazy_frame_free(proto: &crate::bytecode::FuncProto) -> bool {
    if proto.is_generator
        || proto.is_async
        || has_py_ops(&proto.code)
        || !lazy_try_enabled()
        || !lazy_nest_enabled()
        || !lazy_frame_free_enabled()
    {
        return false;
    }
    let mut brackets = 0;
    for i in proto.code.iter() {
        match i {
            Instr::PushHandler { .. } | Instr::PushFinally { .. } => brackets += 1,
            // A routed `break`/`continue` stays off the frame's routing when
            // every bracket is lazy (`LazyPlan::jump_route`).
            Instr::JumpFinally { .. } if !lazy_jump_enabled() => return false,
            Instr::TailCall { .. }
            | Instr::IterDelegate { .. }
            | Instr::IterClose { .. }
            | Instr::IterCloseQuiet { .. }
            | Instr::IterToArray { .. }
            | Instr::GetIteratorObj { .. }
            | Instr::GetAsyncIterator { .. } => return false,
            _ => {}
        }
    }
    brackets != 0 && lazy_tries(&proto.code).tries.len() == brackets
}

/// Whether `proto`'s Tier O body may run with no frame of its own: every
/// bracket is lazy under whole-function-entry Tier O rules (`lazy_tries_opt`,
/// allowing internal loop back-edges inside single-pop brackets since Tier O
/// has no mid-function OSR entry), and `IterClose`/`IterCloseQuiet`/
/// `IterToArray` stay allowed because their helpers never inspect `vm.frames`.
pub(crate) fn lazy_frame_free_opt(proto: &crate::bytecode::FuncProto) -> bool {
    if proto.is_generator
        || proto.is_async
        || has_py_ops(&proto.code)
        || !lazy_try_enabled()
        || !lazy_nest_enabled()
        || !lazy_frame_free_enabled()
    {
        return false;
    }
    let mut brackets = 0;
    for i in proto.code.iter() {
        match i {
            Instr::PushHandler { .. } | Instr::PushFinally { .. } => brackets += 1,
            Instr::JumpFinally { .. } if !lazy_jump_enabled() => return false,
            Instr::TailCall { .. }
            | Instr::IterDelegate { .. }
            | Instr::GetIteratorObj { .. }
            | Instr::GetAsyncIterator { .. } => return false,
            _ => {}
        }
    }
    brackets != 0 && lazy_tries_opt(&proto.code).tries.len() == brackets
}

/// The innermost lazy `finally` bracket `ip` is in the body of: where a return
/// there goes, and the completion registers it fills. A lazy catch in between
/// is left on the way, as the routing discards its handler.
pub(crate) fn lazy_finally(lazy: &[LazyTry], ip: usize) -> Option<(u32, u16, u16)> {
    lazy.iter()
        .filter(|t| t.finally.is_some() && t.push < ip && ip < t.pop)
        .max_by_key(|t| t.push)
        .and_then(|t| t.finally)
}

/// The handler of a `try` is only ever read by what happens after the body is
/// left some way other than its `PopHandler`: a throw unwinding this frame, or
/// a bail, whose interpreter must find the frame as it would have left it. Both
/// leave compiled code through the epilogue, so the push can wait there and a
/// body that finishes costs nothing.
///
/// That takes a body with one way in and one way out: nothing outside jumps into
/// it, every branch in it stays in it and runs forward except for loops whose
/// heads cannot enter from the interpreter (which has pushed), and no `break`
/// or `continue` that routes through it, which reads the frame's handlers.
///
/// A `finally` bracket (`try ... finally`, a for-of's body, which paid a push and
/// a pop per iteration) is the same, and may also return: a return is a jump to
/// the innermost lazy `finally` with the completion the routing would deposit,
/// or through the frame's routing when the `finally` around it is pushed. A
/// catch's body may return too: its handler is only left on the way.
///
/// A bracket may hold others when they are lazy too, their `finally` blocks
/// included: the exit stub of an inner one pushes the outer handlers first, as
/// the interpreter would hold them, and an inner `EndFinally` resuming a return
/// goes on to the next lazy `finally` out (see `pushed`, which tells where no
/// handler can be on the frame for such a static routing).
fn lazy_tries(code: &[Instr]) -> LazyPlan {
    lazy_tries_with(code, false, &[])
}

#[test]
fn lazy_handler_requires_the_actual_loop_head_to_be_owned_by_a_region() {
    let mut body = [
        Instr::PushFinally { target: 5, kind_reg: 3, val_reg: 4 },
        Instr::LoadInt { dst: 1, val: 0 },
        Instr::JumpIfNotLt { a: 1, b: 2, target: 4 },
        Instr::Jump { target: 2 },
        Instr::PopFinally,
        Instr::EndFinally { kind_reg: 3, val_reg: 4 },
        Instr::ReturnUndefined,
    ];
    assert!(lazy_tries(&body).tries.is_empty());
    assert!(lazy_tries_with(&body, false, &[1]).tries.is_empty());
    assert_eq!(lazy_tries_with(&body, false, &[2]).tries.len(), 1);
    // An extra entry from outside the protected body still disqualifies it.
    body[6] = Instr::Jump { target: 1 };
    assert!(lazy_tries_with(&body, false, &[2]).tries.is_empty());
}

/// Whole-function-entry `LazyPlan` for Tier O (no mid-function OSR entry, so
/// single-pop brackets such as `for..of`, `try..catch`, and `try..finally`
/// may contain internal loop back-edges).
pub(crate) fn lazy_tries_opt(code: &[Instr]) -> LazyPlan {
    if !lazy_try_enabled() {
        return LazyPlan::none(code.len());
    }
    lazy_tries_with(code, true, &[])
}

fn lazy_tries_with(code: &[Instr], allow_back_edges: bool, yield_heads: &[u32]) -> LazyPlan {
    let n = code.len();
    let nest = lazy_nest_enabled();
    struct Bracket {
        push: usize,
        /// The last pop: the body is `(push, pop)`.
        pop: usize,
        /// Every pop, in order: `try ... catch ... finally` pops its `finally`
        /// once on the way out of the `try` and again out of the catch.
        pops: Vec<usize>,
        packed: u64,
        finally: Option<(u32, u16, u16)>,
        /// A `finally` bracket's closing `EndFinally`.
        end: Option<usize>,
        parent: Option<usize>,
    }
    // Pair each push with its pops: the brackets nest as the statements do.
    // A catch block runs under the `finally` of its `try ... catch ...
    // finally`, which the `try`'s way out has already popped: it opens again
    // at the catch, for the catch's own way out to pop.
    let mut brs: Vec<Bracket> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut reopen: FxHashMap<usize, usize> = FxHashMap::default();
    for (ip, ins) in code.iter().enumerate() {
        if let Some(&f) = reopen.get(&ip) {
            if !open.contains(&f) && !brs[f].pops.is_empty() {
                open.push(f);
            }
        }
        let (packed, finally) = match *ins {
            Instr::PushHandler { catch_target, catch_reg } => {
                (((catch_target as u64) << 16) | catch_reg as u64, None)
            }
            Instr::PushFinally { target, kind_reg, val_reg } => (
                ((target as u64) << 32) | ((kind_reg as u64) << 16) | val_reg as u64,
                Some((target, kind_reg, val_reg)),
            ),
            Instr::PopHandler | Instr::PopFinally => {
                let fin = matches!(ins, Instr::PopFinally);
                match open.pop() {
                    Some(b) if brs[b].finally.is_some() == fin => {
                        brs[b].pop = ip;
                        brs[b].pops.push(ip);
                    }
                    _ => return LazyPlan::none(n),
                }
                continue;
            }
            _ => continue,
        };
        let end = finally.and_then(|(target, k, v)| {
            (target as usize..n).find(|&e| {
                matches!(code[e], Instr::EndFinally { kind_reg, val_reg } if kind_reg == k && val_reg == v)
            })
        });
        let parent = open.last().copied();
        if let (Instr::PushHandler { catch_target, .. }, Some(p)) = (*ins, parent) {
            if brs[p].finally.is_some_and(|(t, _, _)| catch_target < t) {
                reopen.insert(catch_target as usize, p);
            }
        }
        open.push(brs.len());
        brs.push(Bracket { push: ip, pop: usize::MAX, pops: Vec::new(), packed, finally, end, parent });
    }
    if brs.is_empty() && open.is_empty() {
        return LazyPlan::empty();
    }
    if !open.is_empty() || brs.iter().any(|b| b.finally.is_some_and(|(t, _, _)| b.pop >= t as usize)) {
        return LazyPlan::none(n);
    }
    let mut push_of = vec![None; n];
    let mut pop_of = vec![None; n];
    let mut end_of = vec![None; n];
    for (b, br) in brs.iter().enumerate() {
        push_of[br.push] = Some(b);
        for &p in &br.pops {
            pop_of[p] = Some(b);
        }
        if let Some(e) = br.end {
            end_of[e] = Some(b);
        }
    }
    // Inner brackets first: a body may hold only lazy ones. A bracket whose
    // push, pop or `EndFinally` is in this body is nested in it (they pair as
    // the statements nest), and a lazy one's own nested brackets, `finally`
    // blocks included, lie inside its body.
    let mut lazy = vec![false; brs.len()];
    // A `break`/`continue` routed statically (`LazyPlan::jump_route`): the
    // brackets enclosing both it and its target must be exactly the `floor`
    // its loop recorded, and it may not jump back into the body it is in.
    let jumps = nest && lazy_jump_enabled();
    let jump_ok = |b: usize, ip: usize, target: u32, floor: u16| {
        let t = target as usize;
        let back_ok = allow_back_edges && brs[b].pops.len() == 1;
        let enclosing = brs.iter().filter(|c| c.push < ip && ip < c.pop && c.push < t && t <= c.pop).count();
        jumps && enclosing == floor as usize && (back_ok || !(brs[b].push < t && t <= ip))
    };
    // Pre-collect all control-flow edges once so functions with many `try`
    // brackets do not re-scan the entire bytecode O(brackets * code.len()) times.
    // kind: 1 = JumpFinally, 2 = plain Jump, 0 = other control op.
    let mut ctrl_edges: Vec<(usize, usize, u8)> = Vec::new();
    for (at, i) in code.iter().enumerate() {
        let targets = control_targets(i);
        if targets[0].is_none() && targets[1].is_none() {
            continue;
        }
        let kind = match i {
            Instr::JumpFinally { .. } => 1u8,
            Instr::Jump { .. } => 2u8,
            _ => 0u8,
        };
        for target in targets.into_iter().flatten() {
            ctrl_edges.push((at, target as usize, kind));
        }
    }
    for b in (0..brs.len()).rev() {
        let (push, pop) = (brs[b].push, brs[b].pop);
        let child = |c: Option<usize>| c.is_some_and(|c| nest && lazy[c]);
        let closed = (push + 1..pop).all(|ip| match code[ip] {
            Instr::TailCall { .. } => false,
            Instr::JumpFinally { target, floor } => jump_ok(b, ip, target, floor),
            Instr::PushHandler { .. } | Instr::PushFinally { .. } => {
                child(push_of[ip])
                    && push_of[ip].is_some_and(|c| brs[c].finally.is_none() || brs[c].end.is_some_and(|e| e < pop))
            }
            // Its own first pop (out of the `try`, before the catch) too.
            Instr::PopHandler | Instr::PopFinally => pop_of[ip] == Some(b) || child(pop_of[ip]),
            Instr::EndFinally { .. } => child(end_of[ip]),
            // A return goes to the innermost lazy `finally` around it, or
            // through the frame's routing to the pushed one, which a lazy
            // bracket never encloses; a catch on the way is only left.
            Instr::Return { .. } | Instr::ReturnUndefined => brs[b].finally.is_some() || nest,
            _ => true,
        }) && ctrl_edges.iter().all(|&(at, target, kind)| {
            // A routed jump leaves the body (`jump_ok`), forward or back; so
            // does the jump to this bracket's own `finally` after its first
            // pop (the `try`'s way out, before the catch block).
            let inside = at > push && at < pop;
            if inside {
                let leaves = jumps && kind == 1;
                let own_exit = at > 0 && kind == 2 && pop_of[at - 1] == Some(b);
                // A nested loop at the end of a for-of body can leave its
                // iterator-close handler lazy. Tier C excludes yield heads
                // from osr_heads, so the interpreter cannot enter this body
                // mid-loop with an already-pushed handler. A region bail
                // goes through the enclosing lazy exit as usual.
                let back_ok = brs[b].pops.len() == 1
                    && (allow_back_edges
                        || (kind == 2 && at + 1 == pop && yield_heads.contains(&(target as u32))));
                (target > at && (target <= pop || leaves))
                    || (back_ok && (kind != 1 || leaves) && target > push && target <= pop)
                    || (leaves && target <= push)
                    || (own_exit && brs[b].finally.is_some_and(|(t, _, _)| t as usize == target))
            } else {
                at == push || target <= push || target > pop
            }
        });
        lazy[b] = closed;
    }
    let mut pushed = vec![false; n];
    let mut tries = Vec::new();
    let mut brackets = Vec::with_capacity(brs.len());
    for (b, br) in brs.iter().enumerate() {
        brackets.push(PlanBracket { push: br.push, pop: br.pop, finally: br.finally, end: br.end, lazy: lazy[b] });
        if !lazy[b] {
            pushed[br.push + 1..br.pop].fill(true);
            continue;
        }
        let mut chain = vec![(br.packed, br.finally.is_some())];
        let mut up = br.parent;
        while let Some(p) = up.filter(|&p| lazy[p]) {
            chain.push((brs[p].packed, brs[p].finally.is_some()));
            up = brs[p].parent;
        }
        chain.reverse();
        tries.push(LazyTry { push: br.push, pop: br.pop, pops: br.pops.clone(), finally: br.finally, chain });
    }
    if !nest {
        // The former rule: no `EndFinally` is routed statically.
        pushed.fill(true);
    }
    if !jumps {
        // ...and no `break`/`continue` either.
        brackets.clear();
    }
    LazyPlan { tries, pushed, pushed_default: false, brackets }
}

/// B206 direct entry: whether the loop headed at a yield head `head` may run
/// its region straight from the Tier C body (`jit_tierc_run_region`), and the
/// clean exits the body can resume at. The loop `[head, back]` (`back` the
/// last `Jump` to `head`) must hold only ops that neither call (except the
/// pure `charCodeAt` and DataView accessor lanes) nor reach a captured
/// variable, so the region needs no interpreter frame: a frame-free Tier C
/// activation has none. The exits are the loop's jump targets outside it and
/// `back + 1`, kept only where they are jump targets of the body (where the
/// emitted code assumes nothing cached). Any other resume ip leaves through a
/// dynamic bail. `None`: the plain yield bail.
#[cfg(jit_native)]
fn yield_entry_exits(proto: &FuncProto, head: usize, targeted: &[bool]) -> Option<Vec<u32>> {
    let code = &proto.code;
    let back = code
        .iter()
        .enumerate()
        .skip(head)
        .filter(|(_, i)| matches!(i, Instr::Jump { target } if *target as usize == head))
        .map(|(ip, _)| ip)
        .max()?;
    let mut exits = vec![back as u32 + 1];
    for ip in head..=back {
        let ins = &code[ip];
        let pure = match *ins {
            Instr::LoadInt { .. }
            | Instr::LoadConst { .. }
            | Instr::LoadBool { .. }
            | Instr::LoadNull { .. }
            | Instr::LoadUndefined { .. }
            | Instr::Move { .. }
            | Instr::Add { .. }
            | Instr::Sub { .. }
            | Instr::Mul { .. }
            | Instr::Div { .. }
            | Instr::Mod { .. }
            | Instr::AddInt { .. }
            | Instr::Neg { .. }
            | Instr::Not { .. }
            | Instr::Bitwise { .. }
            | Instr::Lt { .. }
            | Instr::Le { .. }
            | Instr::Gt { .. }
            | Instr::Ge { .. }
            | Instr::Eq { .. }
            | Instr::Ne { .. }
            | Instr::Jump { .. }
            | Instr::JumpIfFalse { .. }
            | Instr::JumpIfTrue { .. }
            | Instr::JumpIfNotLt { .. }
            | Instr::JumpIfNotLe { .. }
            | Instr::GetIndex { .. }
            | Instr::SetIndex { .. }
            | Instr::ToPropKey { .. }
            | Instr::GetProp { .. }
            | Instr::LoadGlobal { .. }
            | Instr::StoreGlobal { .. }
            | Instr::MathOp { .. } => true,
            Instr::CallMethod { name, .. } => {
                let key = proto.string_constants.get(name as usize).map(String::as_str).unwrap_or("");
                key == "charCodeAt" || crate::vm::typedarray::dataview_proto_slot(key).is_some()
            }
            _ => false,
        };
        if !pure {
            return None;
        }
        if let Some(t) = bytecode_control_target(ins) {
            if (t as usize) < head || t as usize > back {
                exits.push(t);
            }
        }
    }
    exits.retain(|&e| targeted.get(e as usize) == Some(&true));
    exits.sort_unstable();
    exits.dedup();
    Some(exits)
}

/// Compile the WHOLE body of `proto` to native code via the memory-path op
/// emitters (Tier C). `globals_base_helper` pins r12 = `vm.globals` base;
/// `heap` carries the win64 helper addresses (get_index/char_code_at/call_ic/
/// strict_eq/truthy). Returns a `JitFn` with the standard ABI, or `None` if the
/// body is ineligible. v1 uses NO inline caches / TA pins / inline plans, so
/// r13/r14 are saved-but-unused and no post-call re-fetch is emitted (the
/// globals pin r12 stays valid across calls — `self.globals` never reallocates).
#[cfg(jit_native)]
#[cold]
pub(crate) fn compile_proto_mem(
    proto: &FuncProto,
    func_id: u32,
    globals_base_helper: usize,
    heap: HeapHelpers,
    shared: &mut StubSource<'_>,
    const_strs: &FxHashMap<u32, u64>,
    leaf_plan: &FxHashMap<usize, LeafInlinePlan>,
    // Tier-C transactional own-method/global plans. Kept distinct from the
    // ordinary region method plans because these bodies execute without a
    // callee scratch window and buffer every global write until all guards pass.
    method_plan: &FxHashMap<usize, MethodInlinePlan>,
    // Tier-C cross-call plan (B83): `Call` ips that get the native→native
    // cross-call attempt (fallback: the unchanged `call_ic` helper).
    cross_plan: &CrossCallPlan,
    // Per-site accessor-arm emission flags (the SITE GATE), indexed by the
    // local site number — see `compile_region_mem`'s twin parameter.
    ic_emit: &[IcSiteEmit],
    meter: Option<crate::codegen::meter::Meter>,
    // B206: loop-head ips owned by live reg-homed regions; the body bails
    // unconditionally at each so those loops stay with their regions.
    yield_heads: &[u32],
    // Direct native dispatch targets for pure reg-homed regions at `yield_heads`.
    direct_yield: &FxHashMap<usize, crate::codegen::DirectYieldTarget>,
    // B205: fused random-scale windows (window-start ip -> plan).
    random_fuse: &FxHashMap<usize, crate::codegen::RandomScaleFusePlan>,
    // B257 / C3: plain `MakeFunc` and inline `MakeClosure`/`MakeArrow` plans.
    callable_make: &crate::codegen::CallableMakePlan,
    // Arithmetic type feedback, one byte per ip (`Jit::arith_fb`), and the
    // address of that table's first byte (0 for none).
    arith_fb: Option<&[u8]>,
    arith_fb_base: u64,
    // The known-shape property lane's plan (`PropShapePlan`).
    prop_shape: &PropShapePlan,
    // The class-method lane's plan (`ClassReadPlan`).
    class_read: &crate::codegen::ClassReadPlan,
    atoms: &crate::codegen::AtomSet,
    lit_shapes: &crate::codegen::LitShapes,
    // `LoadClassValue` constants (`Vm::class_value_fixed`) and `SuperCtorFetch`
    // `(home_idx, parent_bits)` constants by class id, valid while their
    // stamps stand.
    class_consts: (
        &FxHashMap<u32, (u64, crate::codegen::ClassStamp)>,
        &FxHashMap<u32, (u32, u64, crate::codegen::ClassStamp)>,
    ),
    // Canonical VM-wide property key IDs indexed by `name_idx`.
    prop_key_ids: &[u32],
    // Constant enum-object switch jump-table plans keyed by chain start ip.
    enum_switches: &FxHashMap<usize, crate::codegen::EnumSwitchPlan>,
    // Global slots not directly routable at compile time, routed via pure helpers.
    slow_global_loads: &FxHashSet<u32>,
) -> Option<MemCode> {
    if !mem_can_compile(proto, const_strs) {
        return None;
    }
    if (proto.is_generator || proto.is_async) && meter.is_some() {
        return None;
    }
    // These arms can exit before executing their bytecode (or their helper can
    // defensively decline). A metered basic block charges its full native
    // length at entry, so interpreter replay could charge one of those
    // bytecodes twice.
    // Sandboxed/metered VMs therefore keep the exact interpreter route.
    if meter.is_some()
        && proto.code.iter().any(|instr| match instr {
            Instr::DeleteProp { .. }
            | Instr::JsonStringify { .. }
            | Instr::JsonParse { .. }
            | Instr::CallWithThisSpread { .. }
            | Instr::ArrayFrom { .. }
            | Instr::DeleteIndex { .. }
            | Instr::SuperCtorFetch { .. }
            | Instr::SuperCtor { .. }
            | Instr::SuperCtorSpread { .. }
            | Instr::ThisCheck { .. }
            | Instr::ToPropKey { .. }
            | Instr::InitDataPropDyn { .. }
            | Instr::FinalizeObjectKeyed { .. }
            | Instr::ArrayRest { .. }
            | Instr::ToConcatKey { .. }
            | Instr::GetIndexConcat { .. }
            | Instr::SetIndexConcat { .. }
            | Instr::Pow { .. }
            | Instr::LooseEq { .. }
            | Instr::LooseNe { .. }
            | Instr::BitNot { .. }
            | Instr::ToNum { .. }
            | Instr::LoadGlobalOrUndefined { .. }
            | Instr::LoadCallee { .. }
            | Instr::Mod { .. }
            | Instr::CheckCoercible { .. }
            | Instr::MakeFunc { .. }
            | Instr::SetHomeObject { .. }
            | Instr::GlobalFn {
                op: crate::bytecode::GlobalFn::String,
                argc: 1,
                ..
            } => true,
            Instr::LoadNewTarget { .. } => crate::codegen::jit_new_target_enabled(),
            Instr::CallMethod { name, argc, .. } => proto
                .string_constants
                .get(*name as usize)
                .is_some_and(|key| {
                    matches!(
                        (key.as_str(), *argc),
                        ("clear" | "toUpperCase" | "toLowerCase", 0) | ("set", 2)
                    )
                }),
            _ => false,
        })
    {
        return None;
    }
    let n = proto.code.len();
    let mut ops = crate::codegen::new_x64_body_asm(n);
    // A Python body (see `codegen::py`).
    let py = has_py_ops(&proto.code);
    let protected_returns = tierc_protected_return_map(&proto.code);
    // `ZIPP_NO_RETURN_ROUTE=1`: a `return` inside `try … finally` bails (the
    // same-binary A/B).
    let route_returns = meter.is_none() && !py && return_route_enabled();
    let method_own_slot_direct = meter.is_none() && tierc_method_own_slot_direct_enabled();
    if method_own_slot_direct && crate::jitlog_enabled() {
        let sites = proto
            .code
            .iter()
            .filter(|instr| {
                matches!(
                    instr,
                    Instr::CallMethod { name, argc: 0, .. }
                        if proto.string_constants.get(*name as usize).is_some_and(|key| key == "random")
                )
            })
            .count();
        if sites != 0 {
            eprintln!("[jit] fn{func_id} Tier-C own-slot-direct method sites={sites}");
        }
    }
    // The only forwarded shape is bytecode-adjacent, and a targetable second
    // ip is excluded: an internal edge could otherwise enter the UpvalGet
    // without executing its textual predecessor. Tier C admits no handler ops,
    // so ordinary jump targets are the complete non-fallthrough entry set.
    let mut targeted = vec![false; n];
    // For a generator or an async function, every resume point (`0`,
    // `Await + 1`, `GenStart + 1`, every
    // `Yield + 1` and `YieldDelegate + 1`, and past an `IterDelegate` whose
    // step was made without this body, `Vm::gen_native_delegate`) in bounds
    // is an external entry into the body.
    let resumes_past = |instr: &Instr| {
        matches!(
            *instr,
            Instr::GenStart
                | Instr::Yield { .. }
                | Instr::YieldDelegate { .. }
                | Instr::IterDelegate { .. }
                | Instr::Await { .. }
        )
    };
    let suspends = proto.is_generator || proto.is_async;
    let gen_resume_ips: Vec<u32> = if suspends {
        let mut v = vec![0u32];
        for (ip, instr) in proto.code.iter().enumerate() {
            if resumes_past(instr) && ip + 1 < n {
                v.push((ip + 1) as u32);
            }
        }
        v.sort_unstable();
        v.dedup();
        for &rip in &v {
            if (rip as usize) < n {
                targeted[rip as usize] = true;
            }
        }
        v
    } else {
        Vec::new()
    };
    for instr in &proto.code {
        let target = match *instr {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => Some(target as usize),
            _ => None,
        };
        if let Some(target) = target.filter(|&target| target < n) {
            targeted[target] = true;
        }
        // A Python body's fused-instruction edges (and its handler targets,
        // which only the interpreter's unwind reaches) enter blocks too.
        if let Some((slow, t)) = py_op_edges(instr) {
            for target in [Some(slow), t].into_iter().flatten() {
                if (target as usize) < n {
                    targeted[target as usize] = true;
                }
            }
        }
        if let Instr::PushHandler { catch_target, .. } = *instr {
            if (catch_target as usize) < n {
                targeted[catch_target as usize] = true;
            }
        }
    }
    // Such a step writes registers of its own (`Vm::async_iter_op`), so what
    // follows it starts a block.
    if proto.is_async {
        for ip in 1..n {
            if async_iter_op(&proto.code[ip - 1]) {
                targeted[ip] = true;
            }
        }
    }
    // Truncation-only `Add`/`Sub`/`AddInt` results wrap in i32 instead of
    // taking the f64 overflow path — `trunc_only_arith_ips` carries the proof,
    // `ZIPP_NO_INT32_TRUNC_ADD=1` the exact old emission.
    let trunc_arith = trunc_only_arith_ips(proto);
    let has_trunc_arith = trunc_arith.iter().any(|&t| t);
    if has_trunc_arith && crate::jitlog_enabled() {
        let n_trunc_arith = trunc_arith.iter().filter(|&&t| t).count();
        eprintln!("[jit] fn{func_id} Tier-C int32-trunc arith sites={n_trunc_arith}");
    }
    // Double-only arithmetic (`float_op_plan`), its operands and results kept
    // in `FloatCache` when the body has enough of it.
    let float_cands = float_op_candidates(proto, &trunc_arith, meter.is_some());
    let float_ops = float_op_plan(&proto.code, &float_cands, arith_fb);
    // A generic op the double-only form would serve records its first double
    // and has the body recompiled (`ArithFb::Notify`).
    let arith_fb_at = |ip: usize| -> ArithFb {
        if arith_fb_base != 0 && float_cands.get(ip) == Some(&true) && !float_ops[ip] {
            ArithFb::Notify {
                addr: arith_fb_base + ip as u64,
                func_id,
                ip: ip as u32,
            }
        } else {
            ArithFb::None
        }
    };
    // The byte in which a typed-array site notes the element kind.
    let ta_note = |ip: usize| if arith_fb_base != 0 { arith_fb_base + (proto.code.len() + ip) as u64 } else { 0 };
    let n_float_ops = float_ops.iter().filter(|&&f| f).count();
    let has_loop = proto
        .code
        .iter()
        .enumerate()
        .any(|(ip, ins)| bytecode_control_target(ins).is_some_and(|t| (t as usize) <= ip));
    let min_float_ops = if has_loop { 3 } else { FloatCache::MIN_OPS };
    // The cache's registers are saved and restored on every entry, which a
    // straight-line body with a few double-only ops does not earn back; a
    // looping body (e.g. `out[k] += w[k] * inv`, 3 ops) earns back 3 slots.
    let fc_slots = if n_float_ops < min_float_ops {
        0
    } else {
        n_float_ops.clamp(2, FloatCache::MAX_SLOTS)
    };
    let mut fc = FloatCache::new(fc_slots);
    let mut fc_pending = FcEffect::None;
    if n_float_ops != 0 && crate::jitlog_enabled() {
        eprintln!("[jit] fn{func_id} Tier-C float ops={n_float_ops} cache slots={fc_slots}");
    }
    // Known-shape receivers kept across a straight run (`RecvCache`).
    let rc_slots = recv_cache_slots(proto, prop_shape, meter.is_some());
    let mut rc = RecvCache::new(rc_slots);
    let mut rc_pending = FcEffect::Clear;
    if rc_slots != 0 && crate::jitlog_enabled() {
        eprintln!("[jit] fn{func_id} Tier-C receiver cache slots={rc_slots}");
    }
    // Typed-array receivers kept across calls (`emit_ta_cache_get`).
    let ta_regs = ta_cache_regs(proto, meter.is_some());
    let ta_read_stub = ops.new_dynamic_label();
    let ta_write_stub = ops.new_dynamic_label();
    if !ta_regs.is_empty() && crate::jitlog_enabled() {
        eprintln!("[jit] fn{func_id} Tier-C typed-array cache regs={ta_regs:?}");
    }
    if !class_read.is_empty() && crate::jitlog_enabled() {
        eprintln!("[jit] fn{func_id} Tier-C class-read lanes={}", class_read.len());
    }
    let block_sroa = if meter.is_none() && tierc_block_sroa_enabled() {
        plan_tierc_block_sroa(proto, &targeted, yield_heads)
    } else {
        TiercBlockSroaPlan::default()
    };
    if !block_sroa.is_empty() && crate::jitlog_enabled() {
        eprintln!(
            "[jit] fn{func_id} Tier-C block-SROA finalized={} arrays={} reads={}",
            block_sroa.finalized_sites, block_sroa.array_sites, block_sroa.reads
        );
    }
    let mut upval_forward: FxHashMap<usize, u16> = FxHashMap::default();
    if tierc_upval_forward_enabled() {
        for ip in 1..n {
            let Instr::UpvalGet { idx, .. } = proto.code[ip] else {
                continue;
            };
            if targeted[ip] {
                continue;
            }
            if let Instr::UpvalGet { dst, idx: previous }
            | Instr::UpvalSet {
                src: dst,
                idx: previous,
            } = proto.code[ip - 1]
            {
                if previous == idx {
                    upval_forward.insert(ip, dst);
                }
            }
        }
    }
    if !upval_forward.is_empty() && crate::jitlog_enabled() {
        eprintln!(
            "[jit] fn{func_id} Tier-C upval-forward sites={}",
            upval_forward.len()
        );
    }
    let mut upval_inc: FxHashMap<usize, TiercUpvalIncI32> = FxHashMap::default();
    let mut upval_inc_covered: Vec<bool> = Vec::new();
    if meter.is_none() && tierc_upval_inc_i32_enabled() {
        for ip in 0..n.saturating_sub(5) {
            if !matches!(proto.code[ip], Instr::UpvalGet { .. }) {
                continue;
            }
            if upval_inc_covered.get(ip).copied().unwrap_or(false)
                || targeted[ip + 1..ip + 6].iter().any(|&target| target)
            {
                continue;
            }
            let Some(plan) = tierc_upval_inc_i32_at(&proto.code, ip) else {
                continue;
            };
            upval_inc.insert(ip, plan);
            if upval_inc_covered.is_empty() {
                upval_inc_covered.resize(n, false);
            }
            upval_inc_covered[ip + 1..ip + 6].fill(true);
        }
    }
    if !upval_inc.is_empty() && crate::jitlog_enabled() {
        eprintln!(
            "[jit] fn{func_id} Tier-C upval-inc-i32 sites={}",
            upval_inc.len()
        );
    }
    let mut upval_xorshift: FxHashMap<usize, TiercUpvalXorShift> = FxHashMap::default();
    let mut upval_xorshift_covered: Vec<bool> = Vec::new();
    if meter.is_none() && tierc_upval_xorshift_enabled() {
        for ip in 0..n {
            if !matches!(proto.code[ip], Instr::UpvalGet { .. }) {
                continue;
            }
            if upval_xorshift_covered.get(ip).copied().unwrap_or(false) {
                continue;
            }
            let Some(plan) = tierc_upval_xorshift_at(&proto.code, &targeted, ip) else {
                continue;
            };
            let end = ip + usize::from(plan.count) * 6;
            upval_xorshift.insert(ip, plan);
            if upval_xorshift_covered.is_empty() {
                upval_xorshift_covered.resize(n, false);
            }
            upval_xorshift_covered[ip + 1..end].fill(true);
        }
    }
    if !upval_xorshift.is_empty() && crate::jitlog_enabled() {
        let n_upval_xorshift_steps: usize = upval_xorshift
            .values()
            .map(|plan| usize::from(plan.count))
            .sum();
        eprintln!(
            "[jit] fn{func_id} Tier-C upval-xorshift chains={} steps={n_upval_xorshift_steps}",
            upval_xorshift.len()
        );
    }
    let mut global_xorshift: FxHashMap<usize, TiercGlobalXorShift> = FxHashMap::default();
    let mut global_xorshift_covered: Vec<bool> = Vec::new();
    if meter.is_none() && tierc_global_xorshift_enabled() {
        for ip in 0..n {
            if !matches!(proto.code[ip], Instr::LoadGlobal { .. }) {
                continue;
            }
            if global_xorshift_covered.get(ip).copied().unwrap_or(false) {
                continue;
            }
            let Some(plan) = tierc_global_xorshift_at(&proto.code, &targeted, ip) else {
                continue;
            };
            let end = ip + usize::from(plan.count) * 6;
            global_xorshift.insert(ip, plan);
            if global_xorshift_covered.is_empty() {
                global_xorshift_covered.resize(n, false);
            }
            global_xorshift_covered[ip + 1..end].fill(true);
        }
    }
    // B205: mark the five ops after each fused random-scale window start as
    // covered — the fused arm materializes every destination in bytecode
    // order, and the plan builder required them untargeted.
    let mut random_fuse_covered: Vec<bool> = Vec::new();
    if meter.is_none() && !random_fuse.is_empty() {
        for (&ip, fp) in random_fuse.iter() {
            let span = if fp.upval_alph.is_some() { 7 } else { 6 };
            let overlaps_gx = !global_xorshift_covered.is_empty()
                && global_xorshift_covered[ip..ip + span].iter().any(|&c| c);
            if ip + span <= n
                && !targeted[ip + 1..ip + span].iter().any(|&t| t)
                && !overlaps_gx
            {
                if random_fuse_covered.is_empty() {
                    random_fuse_covered.resize(n, false);
                }
                random_fuse_covered[ip + 1..ip + span].fill(true);
            }
        }
    }
    let str_append_cursor =
        tierc_str_append_cursor_plan(proto, random_fuse, &random_fuse_covered, meter);
    if let Some(plan) = str_append_cursor {
        if crate::jitlog_enabled() {
            eprintln!(
                "[jit] fn{func_id} Tier-C str-append-cursor ip={} acc=r{} source=r{} key=r{}",
                plan.append_ip, plan.acc, plan.obj, plan.key
            );
        }
    }
    if !global_xorshift.is_empty() && crate::jitlog_enabled() {
        let n_global_xorshift_steps: usize = global_xorshift
            .values()
            .map(|plan| usize::from(plan.count))
            .sum();
        eprintln!(
            "[jit] fn{func_id} Tier-C global-xorshift chains={} steps={n_global_xorshift_steps}",
            global_xorshift.len()
        );
    }
    // A label per ip; `labels[n]` is the fall-off-the-end (ReturnUndefined). All
    // jump targets are in-function, so they resolve directly (no exit stubs).
    let labels: Vec<_> = (0..=n).map(|_| ops.new_dynamic_label()).collect();
    // Shared epilogue: every Return / bail records [rsi] then jumps here.
    let epilogue = ops.new_dynamic_label();
    // Every bail block after the code (`DeferredBails`).
    let deferred_bails = super::emit_misc::DeferredBails::begin();
    // Shared per-function out-of-line stubs and deferred property miss/slow
    // tails emitted after the epilogue, keeping the hot bytecode stream compact
    // in L1i (~3-5x higher hot-path code density) with direct 5-byte `call rel32`.
    let mut eq_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut truthy_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut loose_eq_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut cross3_dyn_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut fn_call_dyn_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut fn_apply_dyn_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut fn_apply_arr_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut spread_dyn_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut fn_get_call_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut fn_get_apply_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut is_array_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut iter_live_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut keyed_get_stub: Option<dynasmrt::DynamicLabel> = None;
    // The index sites compiled with the whole operation (`INDEX_FB_FULL`),
    // and where the others' bails go to be counted, per way out.
    let index_counted = meter.is_none() && !py;
    let index_full = |ip: usize| {
        index_counted
            && arith_fb
                .and_then(|fb| fb.get(ip))
                .is_some_and(|b| b & crate::codegen::INDEX_FB_FULL != 0)
    };
    let mut index_bails: Vec<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)> = Vec::new();
    let mut keyed_set_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut has_prop_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut mega_prop_stubs: Option<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)> = None;
    let mut mega_set_stubs: Option<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)> = None;
    #[cfg(not(feature = "safe-sandbox"))]
    let mut instanceof_pair_stub: Option<dynasmrt::DynamicLabel> = None;
    let mut deferred_prop_cold: Vec<DeferredPropCold> = Vec::new();
    let use_mega_prop = meter.is_none() && !crate::vm::icstats_enabled();
    let can_cross3_dyn = meter.is_none()
        && crate::codegen::cross3_enabled()
        && crate::codegen::cross3_dyn_enabled()
        && crate::codegen::cross3_inline_enabled()
        && crate::codegen::cross3_grow_enabled()
        && crate::codegen::cross3_sloppy_enabled();
    let rest_apply_reg = proto_rest_apply_only(proto).then(|| proto.rest_reg.unwrap());
    // ── Q4 leaf-call inlining (Tier C) ── inline a monomorphic plain-leaf callee
    // at a Call site over a scratch window carved above the whole-function frame.
    let do_leaf = !leaf_plan.is_empty();
    let do_method = !method_plan.is_empty();
    let method_needs_headroom = method_plan.values().any(|p| p.win_top > p.reg_window);
    let max_scratch_top: u64 = leaf_plan
        .values()
        .map(|p| p.reg_window as u64 + p.callee_reg_count as u64)
        .chain(method_plan.values().map(|p| p.win_top as u64))
        .max()
        .unwrap_or(0);
    // 32B shadow + 8B 5th-arg slot = 40; + the B189b/B193 64B emitted-call scratch
    // when a Call site carries a cross3 plan (region_mem's layout: prior
    // activation 24B @ c3, window base|flags @ c3+24, result @ c3+32, bail
    // slot @ c3+40); + a 16B leaf-headroom-flag slot when inlining (48 and 16
    // both keep the frame's 16-alignment after the 6 pushes).
    let self_tail_uninit = crate::codegen::cross_uninit_mask(proto);
    let self_tail_uses_act = !crate::codegen::activation_free(proto);
    let self_no_globals = !proto.code.iter().any(|i| {
        matches!(
            i,
            Instr::LoadGlobal { .. }
                | Instr::LoadGlobalOrUndefined { .. }
                | Instr::StoreGlobal { .. }
                | Instr::StoreGlobalStrict { .. }
                | Instr::StoreGlobalResolved { .. }
        )
    });
    let self_call_base_ok = meter.is_none()
        && !proto.is_generator
        && !proto.is_async
        && proto.rest_reg.is_none()
        && proto.arguments_reg.is_none()
        && !proto
            .code
            .iter()
            .any(|i| matches!(i, Instr::PushHandler { .. } | Instr::PushFinally { .. }))
        && yield_heads.is_empty()
        && (proto.is_strict || proto.lexical_this)
        && self_tail_uninit != u64::MAX;
    let is_self_cross_call_ip = |ip: usize| -> bool {
        if !self_call_base_ok
            || py
            || !crate::codegen::cross3_enabled()
            || proto.reg_count > 64
            || proto.param_count > 6
            || leaf_plan.contains_key(&ip)
        {
            return false;
        }
        let Instr::Call { callee, argc, .. } = proto.code[ip] else {
            return false;
        };
        if argc != proto.param_count {
            return false;
        }
        if cross_plan
            .get(&ip)
            .is_some_and(|site| site.cross3.iter().any(|a| a.fid == func_id))
        {
            return false;
        }
        // Only emit direct self-call when `callee` comes from a captured upvalue
        // (e.g. `(el) => a(el) || b(el)` OR chains) or the function's own name global.
        for j in (0..ip).rev() {
            if let Some(w) = crate::codegen::writes_reg(&proto.code[j]) {
                if w == callee {
                    return matches!(proto.code[j], Instr::UpvalGet { .. })
                        || matches!(
                            proto.code[j],
                            Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. }
                                if proto.name_global == Some(idx)
                        );
                }
            }
        }
        false
    };
    let has_self_cross = (0..n).any(is_self_cross_call_ip);
    let do_cross3 = meter.is_none()
        && (has_self_cross
            || cross_plan.iter().any(|(&ip, site)| {
                !site.cross3.is_empty()
                    || (site.cross3m.is_some() && tierc_cross3m_enabled())
                    || (can_cross3_dyn
                        && site.class_method
                        && (site.proto_read.is_some() || class_read.contains_key(&ip)))
            }));
    let cursor_off: i32 = 40;
    let c3_off: i32 = cursor_off
        + if str_append_cursor.is_some() {
            crate::vm::STR_APPEND_CURSOR_FRAME_BYTES
        } else {
            0
        };
    let frame_core: i32 =
        40 + if str_append_cursor.is_some() {
            crate::vm::STR_APPEND_CURSOR_FRAME_BYTES
        } else {
            0
        } + if do_cross3 { 64 } else { 0 }
            + if do_leaf || method_needs_headroom {
                16
            } else {
                0
            };
    // The float cache's callee-saved xmm registers are saved above the rest
    // of the frame (16 bytes each keeps the frame's alignment), and the
    // receiver cache's slots above them (rounded up to 16 bytes).
    let fc_save_off = frame_core;
    let rc_off = fc_save_off + 16 * fc_slots as i32;
    // The typed-array cache's records above the receiver cache, 48 bytes each
    // (40 used) so the frame keeps its alignment.
    let has_self_tail = self_call_base_ok
        && proto.param_count <= 4
        && proto.code.windows(2).any(|w| {
            matches!(
                (w[0], w[1]),
                (Instr::Call { dst, argc, .. }, Instr::Return { src })
                    if dst == src && argc == proto.param_count
            )
        });
    let ta_off = rc_off + (8 * rc_slots as i32 + 15) / 16 * 16;
    let tail_cnt_off = ta_off + TA_CACHE_STRIDE * ta_regs.len() as i32;
    let frame: i32 = tail_cnt_off + if has_self_tail { 16 } else { 0 };
    let ta_slot_of = |reg: u16| -> Option<i32> {
        ta_regs.iter().position(|&r| r == reg).map(|k| ta_off + TA_CACHE_STRIDE * k as i32)
    };
    let cursor_active_off = cursor_off + crate::vm::STR_APPEND_CURSOR_ACTIVE_OFF;
    let cursor_acc_bits_off = cursor_off + crate::vm::STR_APPEND_CURSOR_ACC_BITS_OFF;
    let cursor_source_bits_off = cursor_off + crate::vm::STR_APPEND_CURSOR_SOURCE_BITS_OFF;
    let cursor_source_version_off = cursor_off + crate::vm::STR_APPEND_CURSOR_SOURCE_VERSION_OFF;
    let cursor_source_ptr_off = cursor_off + crate::vm::STR_APPEND_CURSOR_SOURCE_PTR_OFF;
    let cursor_source_len_off = cursor_off + crate::vm::STR_APPEND_CURSOR_SOURCE_LEN_OFF;
    let cursor_out_ptr_off = cursor_off + crate::vm::STR_APPEND_CURSOR_OUT_PTR_OFF;
    let cursor_out_len_off = cursor_off + crate::vm::STR_APPEND_CURSOR_OUT_LEN_OFF;
    let cursor_out_capacity_off = cursor_off + crate::vm::STR_APPEND_CURSOR_OUT_CAPACITY_OFF;
    // Byte offset of the headroom flag (1 = the carved window fits → inline; 0 =
    // fall back to the per-call helper). MUST equal the prologue store offset.
    let leaf_flag_off = frame_core - 8;

    // r13 (heap versions base) and r14 (JIT IC table base) are READ by the GetProp
    // inline-cache probe and by exact-identity leaf guards. A same-prototype
    // guard calls its read-only VM helper instead, while a slot-generation guard
    // reads its own stable counter address; neither needs these two pins.
    // INVARIANT (the refetch obligation): r13 moves on EVERY heap allocation
    // (versions Vec push), r14 on a nested region compile (during user code); so
    // EVERY op that allocates or runs user code (Call, Add-concat, TypeOf,
    // ForInKeys, ForInLive, GetProp-slow) MUST `emit_refetch_pinned` after
    // committing its result. fn11/12/13 have GetIndex-but-no-GetProp (has_prop=
    // false), so folding do_leaf in is REQUIRED — else the leaf version guard
    // (`[r13+rcx*4]`) reads an unpinned r13.
    let has_prop = proto
        .code
        .iter()
        .any(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }));
    let precise_entry_pins = {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_TIERC_PRECISE_PINS").is_none())
    };
    let leaf_needs_version_pins = leaf_plan
        .values()
        .any(|p| (p.same_proto_fid.is_none() && p.slot_guard.is_none()) || !p.nested.is_empty());
    // EVERY `MathOp` whose op was baked takes the direct guard, which reads
    // the callee's (and, for the BARE form, the receiver's) heap generation
    // through r13; the captured form always carried a `GetProp` that pinned
    // r13 anyway, the bare form carries no other reader. The B205 random
    // fuse is NOT in this set on purpose: its window is a `CallMethod`, and
    // its version guards derive the base through the VM per access (a body
    // entered via the cross3 lane inherits the caller's r13, pinned or not).
    let has_direct_math_guard = heap.math_imul_guard.is_some()
        && (proto.code.iter().any(|i| matches!(i, Instr::MathOp { .. }))
            || leaf_plan
                .values()
                .any(|p| p.body.iter().any(|i| matches!(i, Instr::MathOp { .. }))));
    let refetch_pinned = has_prop
        || do_method
        || has_direct_math_guard
        || if precise_entry_pins {
            leaf_needs_version_pins
        } else {
            do_leaf
        };
    let refetch = refetch_pinned.then_some((heap.versions_base, heap.ic_base));

    // r12 is only read by direct global bytecodes, including a body spliced by
    // the leaf inliner. `globals` never reallocates, but obtaining its pointer
    // through an FFI helper on every whole-function entry is material for tiny
    // captureful callees. Keep the pre-change unconditional pin behind the
    // off-switch for a same-binary mechanism A/B.
    let direct_global = |i: &Instr| {
        matches!(
            i,
            Instr::LoadGlobal { .. }
                | Instr::LoadGlobalOrUndefined { .. }
                | Instr::StoreGlobal { .. }
                | Instr::StoreGlobalStrict { .. }
                | Instr::StoreGlobalResolved { .. }
                // A BARE MathOp reads the `Math` global slot in its guard.
                | Instr::MathOp {
                    callee: crate::bytecode::NO_REG,
                    ..
                }
        )
    };
    let needs_globals = !precise_entry_pins
        || proto.code.iter().any(direct_global)
        || leaf_plan.values().any(|p| p.body.iter().any(direct_global))
        || do_method;
    // The three pointers are already mirrored in VM-owned state and refreshed
    // at their sole growth sites. Loading them rdi-relative avoids three Win64
    // helper round-trips on every tiny Tier-C entry. The off-switch restores
    // the historical helper prologue for a same-binary process A/B.
    let direct_entry_bases = {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::env_var_os("ZIPP_NO_TIERC_DIRECT_BASES").is_none())
    };
    if precise_entry_pins && crate::jitlog_enabled() {
        eprintln!(
            "[jit] fn{func_id} Tier-C entry-pins globals={} version-ic={} headroom={} method-global={} bases={}",
            needs_globals as u8,
            refetch_pinned as u8,
            (do_leaf || method_needs_headroom) as u8,
            do_method as u8,
            if direct_entry_bases { "direct" } else { "helpers" },
        );
    }

    // ── prologue ── save callee-saved regs, stash inputs, pin r12 = globals base.
    // Mirrors `compile_region_mem` (6 pushes + frame) so the region emitters and
    // the shared epilogue work verbatim. r13/r14 are saved (win64 requires it)
    // and pinned only when the function reads them (has GetProp).
    let self_entry_lbl = ops.new_dynamic_label();
    dynasm!(ops
        ; => self_entry_lbl
        ; push rbx
        ; push rsi
        ; push rdi
        ; push r12
        ; push r13
        ; push r14
        ; sub rsp, frame
        ; mov rbx, rcx                    // regs base
        ; mov rsi, rdx                    // bail_ip out-pointer
        ; mov rdi, r8                     // vm
    );
    // Tier O's tier-up: the entry or back-edge that takes the scaled count to
    // <= 0 asks for it (`jit_opt_tier_up`) and runs on, here.
    if heap.opt_tier_up != 0 {
        let past = ops.new_dynamic_label();
        dynasm!(ops
            ; mov rax, QWORD heap.opt_tier_up as i64
            ; sub DWORD [rax], crate::codegen::opt::TIER_UP_SCALE as i32
            ; jg => past
            ; mov rcx, rdi
            ; mov edx, func_id as i32
            ; mov rax, QWORD crate::vm::jit_opt_tier_up as *const () as i64
            ; call rax
            ; => past
        );
    }
    for k in 0..fc_slots {
        let off = fc_save_off + 16 * k as i32;
        dynasm!(ops ; movdqu [rsp + off], Rx(FloatCache::FIRST_XMM + k as u8));
    }
    // Every typed-array record starts with epoch word 0, which matches no
    // epoch (they start at 1): whatever the other words hold, a read
    // through it either goes the general way (a count of 0) or fills.
    for k in 0..ta_regs.len() {
        let off = ta_off + TA_CACHE_STRIDE * k as i32;
        dynasm!(ops ; mov QWORD [rsp + off + 32], 0);
    }
    if has_self_tail {
        dynasm!(ops ; mov DWORD [rsp + tail_cnt_off], 0);
    }
    if str_append_cursor.is_some() {
        dynasm!(ops
            // `jit_str_append_cursor_begin` forms `&mut StrAppendCursor`
            // before replacing it with `empty()`. Initialize every field to a
            // valid value first; zeroing only `active` would leave the typed
            // reference containing uninitialized integers/pointers (UB).
            ; mov QWORD [rsp + cursor_active_off], 0
            ; mov QWORD [rsp + cursor_acc_bits_off], 0
            ; mov QWORD [rsp + cursor_source_bits_off], 0
            ; mov QWORD [rsp + cursor_source_version_off], 0
            ; mov QWORD [rsp + cursor_source_ptr_off], 0
            ; mov QWORD [rsp + cursor_source_len_off], 0
            ; mov QWORD [rsp + cursor_out_ptr_off], 0
            ; mov QWORD [rsp + cursor_out_len_off], 0
            ; mov QWORD [rsp + cursor_out_capacity_off], 0
        );
    }
    if needs_globals {
        if direct_entry_bases {
            dynasm!(ops
                ; mov r12, [rdi + crate::vm::host_api::JIT_GLOBALS_RAW_OFFSET as i32]
            );
        } else {
            dynasm!(ops
                ; mov rcx, rdi                    // arg0 = vm
                ; mov rax, QWORD globals_base_helper as i64
                ; call rax
                ; mov r12, rax                    // pinned globals base pointer
            );
        }
    }
    if refetch_pinned {
        // Pin the heap version-array base (r13) and the IC table base (r14) —
        // copied from the region prologue. Read by the GetProp IC probe and the
        // leaf-inline identity version guard. Later allocation/user-code ops
        // retain their helper refetches: this shortcut is entry-only.
        if direct_entry_bases {
            dynasm!(ops
                ; mov r13, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
            );
            if has_prop || do_method {
                dynasm!(ops
                    ; mov r14, [rdi + crate::vm::host_api::JIT_IC_TABLE_RAW_OFFSET as i32]
                );
            }
        } else {
            dynasm!(ops
                ; mov rcx, rdi
                ; mov rax, QWORD heap.versions_base as i64
                ; call rax
                ; mov r13, rax
                ; mov rcx, rdi
                ; mov rax, QWORD heap.ic_base as i64
                ; call rax
                ; mov r14, rax
            );
        }
    }
    // ── Q4 leaf-inline headroom check (once per entry) ── `jit_regs_fits` → 1 if
    // every carved scratch window lies inside the pinned register file. Each
    // inlined Call site reads the flag and falls back to the helper on 0. rbx is
    // callee-saved; rcx/rdx/r8 are volatile scratch here.
    if do_leaf || method_needs_headroom {
        emit_regs_fits_check(&mut ops, max_scratch_top, leaf_flag_off, heap.regs_fits);
    }

    // The k-th GetProp/SetProp uses inline-cache site `ic_site` (advanced in the
    // GetProp arm). Reserved contiguously by `Jit::compile` via reserve_ic_sites.
    let mut ic_site = heap.ic_base_idx;
    let int_hint = true; // v1 admits no double-constant feeds.
                         // Step metering (a metered VM only) — a Tier C body can loop just as a Tier
                         // A one can, so it needs the same charge. See codegen::meter.
    let blocks = crate::codegen::meter::block_map(meter, &proto.code, 0, n - 1);
    // B267: `(x + y) | 0` at a truncation-only site. `fuse_or[ip] = Some((z,
    // d2))` when ip is a wrapping `Add`/`AddInt`, ip+1 is `LoadInt {z, 0}` and
    // ip+2 is `Bitwise Or {d2, dst, z}` (either operand order), neither
    // follower is a jump or handler target, and no step meter charges blocks
    // (skipping two ips would skip a charge). The Int path then stores dst,
    // the boxed 0 into z and the result into d2, and jumps to ip+3; the f64
    // and concat paths fall into the unchanged ip+1 / ip+2 code.
    let fuse_or: FxHashMap<usize, (u16, u16)> = {
        let mut map = FxHashMap::default();
        if has_trunc_arith && crate::codegen::trunc_or_fuse_enabled() && blocks.is_none() {
            let mut targeted = vec![false; n];
            for instr in &proto.code {
                let t = match *instr {
                    Instr::Jump { target }
                    | Instr::JumpIfFalse { target, .. }
                    | Instr::JumpIfTrue { target, .. }
                    | Instr::JumpIfNotLt { target, .. }
                    | Instr::JumpIfNotLe { target, .. }
                    | Instr::PushFinally { target, .. }
                    | Instr::JumpFinally { target, .. } => Some(target as usize),
                    Instr::PushHandler { catch_target, .. } => Some(catch_target as usize),
                    _ => None,
                };
                if let Some(t) = t.filter(|&t| t < n) {
                    targeted[t] = true;
                }
                if let Some((slow, pt)) = py_op_edges(instr) {
                    for t in [Some(slow), pt].into_iter().flatten() {
                        if (t as usize) < n {
                            targeted[t as usize] = true;
                        }
                    }
                }
            }
            for ip in 0..n.saturating_sub(3) {
                if !trunc_arith[ip] {
                    continue;
                }
                let dst = match proto.code[ip] {
                    Instr::Add { dst, .. } | Instr::AddInt { dst, .. } => dst,
                    _ => continue,
                };
                let Instr::LoadInt { dst: z, val: 0 } = proto.code[ip + 1] else {
                    continue;
                };
                let Instr::Bitwise {
                    dst: d2,
                    a,
                    b,
                    op: crate::bytecode::BitwiseOp::Or,
                } = proto.code[ip + 2]
                else {
                    continue;
                };
                let pair = (a == dst && b == z) || (a == z && b == dst);
                if pair && z != dst && !targeted[ip + 1] && !targeted[ip + 2] {
                    map.insert(ip, (z, d2));
                }
            }
        }
        map
    };
    let mut meter_stubs: Vec<(dynasmrt::DynamicLabel, usize)> = Vec::new();
    // Each lazy `try`, the exit its body takes, and for each ip the one it is
    // in. The metered exits are out of line, on the real epilogue.
    // (A suspension leaves a body in a generator or an async function and comes
    // back into it, with the handler pushed and no pop to come.)
    let lazy_plan = if py || meter.is_some() || proto.is_generator || proto.is_async || !lazy_try_enabled() {
        LazyPlan::none(n)
    } else {
        lazy_tries_with(&proto.code, false, yield_heads)
    };
    let lazy_try = &lazy_plan.tries;
    // The jump completions (target, floor) each lazy `finally`'s `EndFinally`
    // can resume with: every routed `break`/`continue` that runs it.
    let mut jump_ends: FxHashMap<usize, Vec<(u32, u16)>> = FxHashMap::default();
    if !lazy_plan.brackets.is_empty() {
        for (ip, i) in proto.code.iter().enumerate() {
            let Instr::JumpFinally { target, floor } = *i else {
                continue;
            };
            let mut at = ip;
            for _ in 0..lazy_plan.brackets.len() {
                let JumpRoute::Finally(ft, _, _) = lazy_plan.jump_route(at, target as usize) else {
                    break;
                };
                let Some(end) = lazy_plan.finally_end(ft) else {
                    break;
                };
                let resumes = jump_ends.entry(end).or_default();
                if !resumes.contains(&(target, floor)) {
                    resumes.push((target, floor));
                }
                at = end;
            }
        }
    }
    if crate::jitlog_enabled() {
        let brackets = proto
            .code
            .iter()
            .filter(|i| matches!(i, Instr::PushHandler { .. } | Instr::PushFinally { .. }))
            .count();
        if brackets != 0 {
            eprintln!("[jit] fn{func_id} lazy brackets {}/{brackets}", lazy_try.len());
        }
    }
    let lazy_exit: Vec<dynasmrt::DynamicLabel> = lazy_try.iter().map(|_| ops.new_dynamic_label()).collect();
    let mut lazy_at: Vec<Option<dynasmrt::DynamicLabel>> = if lazy_try.is_empty() {
        Vec::new()
    } else {
        vec![None; n]
    };
    for (t, &exit) in lazy_try.iter().zip(&lazy_exit) {
        // A clean region exit can land on the matching pop. On entry to
        // that instruction the handler is still in scope. The lazy pop
        // itself emits no code.
        lazy_at[t.push + 1..=t.pop].fill(Some(exit));
    }
    // B118 fused compare→branch (the region rule, Tier-C shape): `cmp {dst} ;
    // JumpIfTrue/False{cond: dst}` at the very next ip fuses (see
    // `emit_fused_cmp_branch_head`). Detection only — the JumpIf stays emitted
    // (it is a jump target of chained `||`/`&&` arms). Declined under step
    // metering, exactly as the region path: the fused branch would skip the
    // JumpIf block's charge. All targets are in-function here, so the taken
    // edge is `labels[target]` and the fallthrough is `labels[ip + 2]` — no
    // exit stubs.
    let cmp_branch_pair = |ip: usize, dst: u16| -> Option<(bool, u32)> {
        if !mem_cmp_fuse_enabled() || blocks.is_some() || ip + 1 >= n {
            return None;
        }
        match proto.code[ip + 1] {
            Instr::JumpIfFalse { cond, target } if cond == dst => Some((true, target)),
            Instr::JumpIfTrue { cond, target } if cond == dst => Some((false, target)),
            _ => None,
        }
    };
    // Where control can arrive other than from the previous instruction:
    // every jump, `finally` and `catch` target (the entry, the loop heads
    // `run_at` enters at and the `finally` routings' landings are among
    // them, or ip 0).
    let mut jump_target = vec![false; n];
    for &rip in &gen_resume_ips {
        if let Some(slot) = jump_target.get_mut(rip as usize) {
            *slot = true;
        }
    }
    for i in &proto.code {
        if let Some(t) = crate::codegen::fn_int::bytecode_control_target(i) {
            if let Some(slot) = jump_target.get_mut(t as usize) {
                *slot = true;
            }
        }
    }
    // The Int constant register `reg` holds at `ip` because the instruction
    // before it, the only way to `ip`, was `LoadInt` into it.
    let prev_load_int = |ip: usize, reg: u16| -> Option<i32> {
        if ip == 0 || jump_target[ip] || !crate::codegen::emit_misc::const_cmp_enabled() {
            return None;
        }
        match proto.code[ip - 1] {
            Instr::LoadInt { dst, val } if dst == reg => Some(val),
            _ => None,
        }
    };
    let cmp_const_operand = |ip: usize, a, b, cmp| {
        if ip > 0 && !jump_target[ip] {
            fused_cmp_imm(proto, ip, a, b, cmp)
        } else {
            None
        }
    };
    // The loop heads the interpreter's back-edge may enter this body at
    // mid-call (`JitFn::run_at`, for a hot loop no region serves): the
    // targets of backward `Jump`s, which are jump targets, so both caches
    // start empty there. None under a meter or in a Python body, and none
    // that is a yield head (which exits at once).
    let osr_heads: Vec<u32> = if suspends {
        gen_resume_ips.clone()
    } else if meter.is_some() || has_py_ops(&proto.code) || !crate::codegen::tierc_osr_enabled() {
        Vec::new()
    } else {
        let mut v: Vec<u32> = proto
            .code
            .iter()
            .enumerate()
            .filter_map(|(ip, i)| match *i {
                Instr::Jump { target } if (target as usize) <= ip => Some(target),
                _ => None,
            })
            .filter(|t| !yield_heads.contains(t))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    // Where a `JumpFinally`'s or an `EndFinally`'s routing can land: every
    // `break`/`continue` target leaving `try` blocks and every `finally`
    // entry (`emit_ip_dispatch`). All are jump targets, so both caches start
    // empty there.
    let route_landings: Vec<u32> = {
        let mut v: Vec<u32> = proto
            .code
            .iter()
            .filter_map(|i| match *i {
                Instr::JumpFinally { target, .. } | Instr::PushFinally { target, .. } => Some(target),
                _ => None,
            })
            .filter(|&t| (t as usize) < n)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let str_case_chains = if blocks.is_none() && crate::codegen::str_case_bits_enabled() {
        str_case_chains(proto, const_strs, yield_heads)
    } else {
        FxHashMap::default()
    };
    let int_case_chains = if blocks.is_none() && meter.is_none() {
        int_case_chains(proto, yield_heads)
    } else {
        FxHashMap::default()
    };
    let enum_switches_active: FxHashMap<usize, &crate::codegen::EnumSwitchPlan> =
        if blocks.is_none() && meter.is_none() && !enum_switches.is_empty() {
            enum_switches
                .iter()
                .filter(|(&ip, plan)| {
                    let end = ip + 4 * plan.n_cases;
                    end < n
                        && !yield_heads.iter().any(|&yh| {
                            let y = yh as usize;
                            y > ip && y < end
                        })
                })
                .map(|(&ip, plan)| (ip, plan))
                .collect()
        } else {
            FxHashMap::default()
        };
    let mut pending_jtabs: Vec<(dynasmrt::DynamicLabel, Vec<dynasmrt::DynamicLabel>)> = Vec::new();
    // Where the caches (`FloatCache`, `RecvCache`) start empty: every jump
    // target and yield head, and every op a fused emission jumps to past the
    // ops between, whose effects on the caches it does not have (the `| 0`
    // fold, the fused compare-and-branch, the captured-Int increment and
    // xorshift chains, a leaf call's predicate pair). A new fusion that jumps
    // over ops must add its landing here.
    let cache_targeted: Vec<bool> = if fc_slots == 0 && rc_slots == 0 {
        Vec::new()
    } else {
        let mut t = vec![false; n + 1];
        let mut mark = |ip: usize| {
            if ip < t.len() {
                t[ip] = true;
            }
        };
        if has_self_tail {
            mark(0);
        }
        for (ip, instr) in proto.code.iter().enumerate() {
            let edges = bytecode_control_target(instr)
                .into_iter()
                .chain(py_op_edges(instr).into_iter().flat_map(|(slow, pt)| [Some(slow), pt]).flatten());
            for target in edges {
                mark(target as usize);
            }
            if yield_heads.contains(&(ip as u32)) {
                mark(ip);
            }
            if suspends && resumes_past(instr) {
                mark(ip + 1);
            }
            if fuse_or.contains_key(&ip) {
                mark(ip + 3);
            }
            if let Some(Instr::JumpIfFalse { .. } | Instr::JumpIfTrue { .. }) = proto.code.get(ip + 1) {
                mark(ip + 2);
            }
            if upval_inc.contains_key(&ip) {
                mark(ip + 6);
            }
            if let Some(plan) = upval_xorshift.get(&ip) {
                mark(ip + usize::from(plan.count) * 6);
            }
            if let Some(plan) = global_xorshift.get(&ip) {
                mark(ip + usize::from(plan.count) * 6);
            }
            if let Some(p) = leaf_plan.get(&ip).and_then(|lp| lp.span_code_unit_pred).and_then(|p| p.pair) {
                mark(p.resume_ip as usize);
            }
            if let Some((_, cases)) = str_case_chains.get(&ip) {
                mark(ip + 3 * cases.len());
            }
            if let Some(plan) = int_case_chains.get(&ip) {
                mark(ip + 3 * plan.n_cases);
            }
            if let Some(plan) = enum_switches_active.get(&ip) {
                mark(ip + 4 * plan.n_cases);
            }
        }
        t
    };
    // A mid-call entry (`JitFn::run_at`) finds its loop head in the bail
    // word, which every other entry leaves at `NO_BAIL`: past the whole
    // prologue, go to the head's label (and clear the word). A head this
    // body does not have resumes the interpreter there.
    if !osr_heads.is_empty() {
        dynasm!(ops
            ; mov eax, DWORD [rsi]
            ; cmp eax, NO_BAIL as i32
            ; je => labels[0]
            ; mov DWORD [rsi], NO_BAIL as i32
        );
        for &h in &osr_heads {
            dynasm!(ops
                ; cmp eax, h as i32
                ; je => labels[h as usize]
            );
        }
        dynasm!(ops
            ; mov DWORD [rsi], eax
            ; jmp => epilogue
        );
    }
    // B206 direct entry plans: yield head -> the exits it may continue at
    // (`yield_entry_exits`). Entering directly at `head` (after an inline
    // zero-trip Int guard for `JumpIfNotLt`/`JumpIfNotLe`) runs iteration 0
    // inside the reg-homed region and eliminates nested inner-loop region FFI
    // calls (`fn7202 affine`, `fn7164 scoreBlocks`, `fn7210 addBag`). A head
    // whose loop has no plain back-edge, or sits in a lazy `try`, keeps the
    // plain yield bail.
    let mut yield_entry: FxHashMap<usize, Vec<u32>> = FxHashMap::default();
    // A body that may run frame-free with handler ops (`lazy_frame_free`)
    // keeps the plain yield bail: a region's handler push writes the top
    // frame, which would be its caller's.
    let frame_free_body = meter.is_none() && lazy_frame_free(proto);
    if tierc_yield_entry_enabled() && !frame_free_body {
        for &h in yield_heads {
            let h = h as usize;
            if h >= n {
                continue;
            }
            let head_lazy = lazy_at.get(h).copied().flatten();
            let Some(exits) = yield_entry_exits(proto, h, &targeted) else {
                continue;
            };
            let backs: Vec<usize> = (h + 1..n)
                .filter(|&j| matches!(proto.code[j], Instr::Jump { target } if target as usize == h))
                .collect();
            if backs.is_empty()
                || backs
                    .iter()
                    .any(|&j| lazy_at.get(j).copied().flatten() != head_lazy)
                || exits
                    .iter()
                    .any(|&e| lazy_at.get(e as usize).copied().flatten() != head_lazy)
            {
                continue;
            }
            yield_entry.insert(h, exits);
        }
    }
    // A clean return, which leaves a lazy body with nothing to push.
    let clean_exit = epilogue;
    let loop_align = crate::codegen::emit_misc::jit_loop_align();
    let loop_heads = if loop_align != 0 && n != 0 {
        crate::codegen::emit_misc::loop_heads(&proto.code, 0, n - 1)
    } else {
        Vec::new()
    };
    for ip in 0..n {
        if loop_align != 0 && loop_heads[ip] {
            crate::codegen::emit_misc::align_loop_head(&mut ops, loop_align);
        }
        dynasm!(ops ; => labels[ip]);
        // Every way out of a lazy `try`'s body, for this op's arms below.
        let epilogue = lazy_at.get(ip).copied().flatten().unwrap_or(epilogue);
        if fc_slots != 0 {
            // What the previous op did to the registers the cache holds, then
            // this op's entry: a jump target starts with nothing cached.
            fc.apply(std::mem::replace(&mut fc_pending, FcEffect::None));
            if cache_targeted[ip] {
                fc.clear();
            }
            fc_pending = fc_effect(&proto.code[ip]);
        }
        if rc_slots != 0 {
            // As the float cache, but every op forgets every receiver unless
            // its arm says what it writes (`RecvCache`).
            rc.apply(std::mem::replace(&mut rc_pending, FcEffect::Clear));
            if cache_targeted[ip] {
                rc.clear();
            }
        }
        if let Some((m, bl)) = blocks.as_ref() {
            if let Some(&len) = bl.get(&ip) {
                let stub = ops.new_dynamic_label();
                crate::codegen::meter::emit_charge(&mut ops, m, len, stub);
                meter_stubs.push((stub, ip));
            }
        }
        // B206 yield-with-entry: this ip heads a loop a live REG-homed
        // region owns — exit to the interpreter here (its back-edge OSRs
        // straight into the region), so the whole-fn body serves calls and
        // the prologue while the region keeps the loop. Control falls into
        // the bail; the ops after it still emit (dead but label-linked).
        // Metered bodies never carry heads (the caller passes none): a
        // charge-then-bail would double-charge on replay.
        if !yield_heads.is_empty() && yield_heads.contains(&(ip as u32)) && !yield_entry.contains_key(&ip) {
            dynasm!(ops
                ; mov DWORD [rsi], ip as i32
                ; jmp => epilogue
            );
        }
        // B206 direct entry (`yield_entry`): hand the loop straight to its
        // compiled reg-homed region on entry (iteration 0) instead of running
        // iteration 0 (and any nested inner-loop regions) in slow Tier-C MEM
        // first. A zero-trip Int fast exit avoids calling the helper on empty
        // loops. `u32::MAX` or `head` (refused entry, no throw) falls through
        // into the Tier-C body at `head` without looping back to `labels[head]`;
        // a clean exit jumps directly to `labels[e]`; a throw (bit 31) or
        // mid-loop deopt leaves via `epilogue`.
        if let Some(exits) = yield_entry.get(&ip) {
            let head = ip;
            let not_run = ops.new_dynamic_label();
            match proto.code[head] {
                Instr::JumpIfNotLt { a, b, target } if (target as usize) < n => {
                    let do_run = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(a)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => do_run
                        ; mov rdx, [rbx + dreg(b)]
                        ; mov r10, rdx
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => do_run
                        ; cmp eax, edx
                        ; jge => labels[target as usize]
                        ; => do_run
                    );
                }
                Instr::JumpIfNotLe { a, b, target } if (target as usize) < n => {
                    let do_run = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(a)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => do_run
                        ; mov rdx, [rbx + dreg(b)]
                        ; mov r10, rdx
                        ; shr r10, 48
                        ; cmp r10d, INT_TAG_HI as i32
                        ; jne => do_run
                        ; cmp eax, edx
                        ; jg => labels[target as usize]
                        ; => do_run
                    );
                }
                _ => {}
            }
            let helper = crate::vm::jit_tierc_run_region as *const () as usize;
            let direct = direct_yield
                .get(&head)
                .copied()
                .filter(|dt| exits.iter().all(|&e| e < dt.start || e > dt.end));
            if let Some(dt) = direct {
                let slow_call = ops.new_dynamic_label();
                let after_helper = ops.new_dynamic_label();
                let bail_helper = crate::vm::jit_tierc_region_bail as *const () as usize;
                let region_has_globals = !tierc_yield_route_epoch_enabled()
                    || (dt.end as usize) >= proto.code.len()
                    || proto.code[dt.start as usize..=dt.end as usize].iter().any(|ins| {
                        matches!(
                            ins,
                            Instr::LoadGlobal { .. }
                                | Instr::LoadGlobalOrUndefined { .. }
                                | Instr::StoreGlobal { .. }
                                | Instr::StoreGlobalStrict { .. }
                                | Instr::StoreGlobalResolved { .. }
                        )
                    });
                dynasm!(ops
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_ENABLED_OFFSET as i32], 0
                    ; je => not_run
                    ; cmp DWORD [rdi + crate::vm::JIT_RECURSE_DEPTH_OFFSET as i32], 0
                    ; jne => not_run
                );
                if region_has_globals {
                    dynasm!(ops
                        ; cmp DWORD [rdi + crate::vm::host_api::JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], 0
                        ; jne => slow_call
                    );
                }
                dynasm!(ops
                    ; mov rax, QWORD dt.direct_ok as i64
                    ; cmp BYTE [rax], 1
                    ; jne => slow_call
                    ; mov rcx, rbx
                    ; mov rdx, rsi
                    ; mov r8, rdi
                    ; mov rax, QWORD dt.entry as i64
                    ;; crate::codegen::mark_body(&mut ops)
                    ; call rax
                    ; mov eax, DWORD [rsi]
                    ; mov DWORD [rsi], NO_BAIL as i32
                );
                for &e in exits.iter() {
                    dynasm!(ops
                        ; cmp eax, e as i32
                        ; je => labels[e as usize]
                    );
                }
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov edx, head as i32
                    ; mov r8d, func_id as i32
                    ; mov r9d, eax
                    ; mov rax, QWORD bail_helper as i64
                    ; call rax
                    ; jmp => after_helper
                    ; => slow_call
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, rbx                        // this activation's window
                    ; mov r8d, head as i32                // loop head
                    ; mov r9d, func_id as i32
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; => after_helper
                    ; cmp eax, -1
                    ; je => not_run
                );
            } else {
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, rbx                        // this activation's window
                    ; mov r8d, head as i32                // loop head
                    ; mov r9d, func_id as i32
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; cmp eax, -1
                    ; je => not_run
                );
            }
            // A region exit can run a materialization that allocates. The
            // resume ip waits in the bail slot across the refetch (a callee
            // may spill into its home space, so not on the stack); the slot
            // holds `NO_BAIL` again before the body goes on.
            if refetch_pinned {
                dynasm!(ops ; mov DWORD [rsi], eax);
                emit_refetch_pinned(&mut ops, heap.versions_base, None);
                dynasm!(ops
                    ; mov eax, DWORD [rsi]
                    ; mov DWORD [rsi], NO_BAIL as i32
                );
            }
            // Bit 31: a throw is pending; leave at the resume ip.
            // `eax == head` (with bit 31 clear): region refused entry — fall
            // through into Tier-C at `head` rather than jumping to `labels[head]`.
            let leave = ops.new_dynamic_label();
            dynasm!(ops
                ; test eax, eax
                ; js => leave
                ; cmp eax, head as i32
                ; je => not_run
            );
            for &e in exits.iter() {
                dynasm!(ops
                    ; cmp eax, e as i32
                    ; je => labels[e as usize]
                );
            }
            dynasm!(ops
                ; => leave
                ; and eax, 0x7FFF_FFFF
                ; mov DWORD [rsi], eax
                ; jmp => epilogue
                ; => not_run
            );
        }
        if lazy_try.iter().any(|t| t.push == ip || t.pops.contains(&ip)) {
            continue;
        }
        // These bytecodes were materialized exactly by the fused captured-int
        // helper at their only predecessor. No internal jump may target them
        // (the plan checked `targeted`), and metered compilation never creates
        // a plan, so sharing their labels with the next live op is safe.
        if upval_inc_covered.get(ip).copied().unwrap_or(false)
            || upval_xorshift_covered.get(ip).copied().unwrap_or(false)
            || global_xorshift_covered.get(ip).copied().unwrap_or(false)
        {
            continue;
        }
        if random_fuse_covered.get(ip).copied().unwrap_or(false) {
            continue;
        }
        // B205: the fused `Math.random()*k|0` window. Guards then commit;
        // any miss resumes the interpreter at this ip having changed
        // nothing. Doubles are materialized EXACTLY (u32 -> f64 is exact;
        // u/2^32 and its *k stay under 2^53), and the Int result is the
        // integer identity floor(u*k/2^32) via one 64-bit mul.
        if let Some(fp) = random_fuse.get(&ip).copied() {
            if meter.is_none() && random_fuse_covered.get(ip + 1) == Some(&true) {
                let fb = ops.new_dynamic_label();
                let inv = (1.0f64 / 4294967296.0).to_bits();
                let kf = (fp.k as f64).to_bits();
                let math_idx = (fp.math_bits & 0xFFFF_FFFF) as i32;
                let random_idx = (fp.random_bits & 0xFFFF_FFFF) as i32;
                dynasm!(ops
                    // B207 (review): the lane raw-accesses the CALLEE's
                    // state global, which the caller's entry revalidation
                    // never scans — the route-epoch guard is what declines
                    // after any globalThis own-property redefinition (the
                    // same guard the cross3 lane carries).
                    ; cmp DWORD [rdi + crate::vm::host_api::JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], 0
                    ; jne => fb
                    // Math binding by VALUE + heap VERSION (a recycled index
                    // bumps its version, so bits-equality can never match a
                    // different occupant — the review's ABA finding), its
                    // settled shape, then the random own-slot by VALUE +
                    // VERSION (the B193 shape->vals->value form, hardened).
                    //
                    // The version reads derive the versions base THROUGH the
                    // VM (`versions_raw`, re-cached at the table's sole growth
                    // site), exactly as the hot-mirror probe below derives
                    // its base. They must NOT read the pinned r13: this
                    // window is a `CallMethod` in bytecode, so nothing in
                    // `refetch_pinned` (GetProp/SetProp/method/leaf/MathOp)
                    // pins r13 for a body whose only version reader is the
                    // fuse — and a Tier-C body entered through the cross3
                    // lane inherits the CALLER's r13, which is 0 when the
                    // caller region pinned nothing (nanoid: `cmp DWORD
                    // [r13 + Math*4]` faulted at r13 = 0 under
                    // ZIPP_JIT_THRESHOLD=1). rcx is free until the shift
                    // chain below; nothing between the load and the two
                    // compares can grow the table.
                    ; mov rax, [r12 + (fp.math_slot as i32) * 8]
                    ; mov r10, QWORD fp.math_bits as i64
                    ; cmp rax, r10
                    ; jne => fb
                    ; mov rcx, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
                    ; cmp DWORD [rcx + math_idx * 4], fp.math_ver as i32
                    ; jne => fb
                    ; mov r10d, eax
                    ; mov r11, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
                    ; lea r11, [r11 + r10 * 8]
                    ; cmp DWORD [r11 + r10 * 8], fp.math_shape as i32
                    ; jne => fb
                    ; mov r11, [r11 + r10 * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32]
                    ; mov rax, [r11 + (fp.random_slot as i32) * 8]
                    ; mov r10, QWORD fp.random_bits as i64
                    ; cmp rax, r10
                    ; jne => fb
                    ; cmp DWORD [rcx + random_idx * 4], fp.random_ver as i32
                    ; jne => fb
                    // State slot: Int-tagged (the first call after the
                    // double-literal seed bails once and settles it).
                    ; mov rax, [r12 + (fp.state_slot as i32) * 8]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, 0x7FF9
                    ; jne => fb
                );
                // B205 stage 2: the captured alphabet's identity, through
                // the activation upvals and the cell-mirror authority; the
                // baked k is that immutable string's length.
                if let Some(ua) = fp.upval_alph {
                    let alph_idx = (ua.alph_bits & 0xFFFF_FFFF) as i32;
                    dynasm!(ops
                        ; mov rcx, [rdi + crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32]
                        ; test rcx, rcx
                        ; jz => fb
                    );
                    if proto.upvalues_are_vals() {
                        super::emit_misc::emit_load_upval_val(&mut ops, 1, ua.upval_idx, 1);
                    } else {
                        super::emit_misc::emit_load_upval_cell(
                            &mut ops,
                            1,
                            proto.upvalues.len(),
                            ua.upval_idx,
                            1,
                        );
                        dynasm!(ops
                            ; mov r11, [rdi + crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32]
                            ; mov rcx, [r11 + rcx * 8]
                        );
                    }
                    dynasm!(ops
                        ; mov r10, QWORD ua.alph_bits as i64
                        ; cmp rcx, r10
                        ; jne => fb
                        // B207: the alphabet string's version (ABA guard) —
                        // through the VM-mirrored base, never r13 (above).
                        ; mov r11, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
                        ; cmp DWORD [r11 + alph_idx * 4], ua.alph_ver as i32
                        ; jne => fb
                        ; mov [rbx + dreg(ua.dst_alph_b)], r10
                    );
                }
                for &(kind, amt) in fp.shifts.iter() {
                    dynasm!(ops ; mov ecx, eax);
                    match kind {
                        0 => dynasm!(ops ; shl ecx, amt as i8),
                        2 => dynasm!(ops ; shr ecx, amt as i8),
                        _ => dynasm!(ops ; sar ecx, amt as i8),
                    }
                    dynasm!(ops ; xor eax, ecx);
                }
                dynasm!(ops
                    // Commit the new state (int-box) — all guards passed.
                    ; mov ecx, eax
                    ; mov r10, QWORD INT_TAG as i64
                    ; or r10, rcx
                    ; mov [r12 + (fp.state_slot as i32) * 8], r10
                    // Result: floor(u * k / 2^32), u = state >>> 0.
                    ; mov ecx, eax
                    ; imul rcx, rcx, fp.k
                    ; shr rcx, 32
                    ; mov r10, QWORD INT_TAG as i64
                    ; or r10, rcx
                    ; mov [rbx + dreg(fp.dst_res)], r10
                    // Materialize the window's intermediates in order.
                    ; mov r10, QWORD fp.math_bits as i64
                    ; mov [rbx + dreg(fp.dst_math)], r10
                    ; mov ecx, eax
                    ; cvtsi2sd xmm0, rcx
                    ; mov r10, QWORD inv as i64
                    ; movq xmm1, r10
                    ; mulsd xmm0, xmm1
                    ; movq r10, xmm0
                    ; mov [rbx + dreg(fp.dst_random)], r10
                    ; mov r10, QWORD kf as i64
                    ; movq xmm1, r10
                    ; mulsd xmm0, xmm1
                    ; movq r10, xmm0
                    ; mov [rbx + dreg(fp.dst_prod)], r10
                    ; mov r10, QWORD (INT_TAG | (fp.k as u32 as u64)) as i64
                    ; mov [rbx + dreg(fp.dst_k)], r10
                    ; mov r10, QWORD INT_TAG as i64
                    ; mov [rbx + dreg(fp.dst_zero)], r10
                );
                emit_region_bail(&mut ops, ip, fb, epilogue);
                continue;
            }
        }
        if let Some(dst) = block_sroa.alloc_dst.get(ip).copied().flatten() {
            // Kill any stale heap root in the allocation register while
            // preserving the original instruction index and branch labels.
            dynasm!(ops
                ; mov rax, QWORD INT_TAG as i64
                ; mov [rbx + dreg(dst)], rax
            );
            continue;
        }
        if let Some(src) = block_sroa.read_src.get(ip).copied().flatten() {
            let (dst, prop_site) = match proto.code[ip] {
                Instr::GetProp { dst, .. } => (dst, true),
                Instr::GetIndex { dst, .. } => (dst, false),
                _ => return None,
            };
            dynasm!(ops
                ; mov rax, [rbx + dreg(src)]
                ; mov [rbx + dreg(dst)], rax
            );
            // Jit::compile reserved this original GetProp site even though the
            // projection no longer probes it. Keep every later site aligned.
            if prop_site {
                ic_site += 1;
            }
            continue;
        }
        if float_ops[ip] {
            let (dst, a, b, op) = match proto.code[ip] {
                Instr::Add { dst, a, b } => (dst, a, b, DOp::Add),
                Instr::Sub { dst, a, b } => (dst, a, b, DOp::Sub),
                Instr::Mul { dst, a, b } => (dst, a, b, DOp::Mul),
                Instr::Div { dst, a, b } => (dst, a, b, DOp::Div),
                _ => return None,
            };
            emit_float_binop(&mut ops, &mut fc, func_id, ip, epilogue, dst, a, b, op);
            fc_pending = FcEffect::None;
            rc_pending = FcEffect::Write(dst);
            continue;
        }
        // `Math.sqrt(x)` in a body with double-only ops: its argument from the
        // cache and its result into it, stored as a double.
        if let Instr::MathOp {
            dst,
            op: op @ crate::bytecode::MathFn::Sqrt,
            callee,
            this_v,
            arg_base,
            argc: 1,
        } = proto.code[ip]
        {
            if n_float_ops != 0 && crate::codegen::math_inline_enabled() {
                let bail = ops.new_dynamic_label();
                emit_math_identity_guard(&mut ops, op, callee, this_v, bail, heap.math_imul_guard);
                emit_float_unary_sqrt(&mut ops, &mut fc, dst, arg_base, bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
                fc_pending = FcEffect::None;
                rc_pending = FcEffect::Write(dst);
                continue;
            }
        }
        // Each op gets its OWN dedicated bail label (records THIS ip); a guard
        // miss resumes the interpreter exactly here, side-effect-free.
        let bail = ops.new_dynamic_label();
        match proto.code[ip] {
            // A Python body's counters are Python ints (BigInts): see
            // `codegen::py`. Ahead of the JavaScript arms below.
            Instr::AddInt { dst, a, imm, upd } if py => {
                emit_py_add_int(&mut ops, dst, a, imm, upd, bail, &mut |ops| {
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(ops, vb, Some(icb));
                    }
                });
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::JumpIfNotLt { a, b, target } | Instr::JumpIfNotLe { a, b, target } if py => {
                let le = matches!(proto.code[ip], Instr::JumpIfNotLe { .. });
                emit_py_jump_if_not(&mut ops, a, b, le, labels[target as usize], bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::LoadInt { dst, val } => {
                if let Some(plan) = int_case_chains.get(&ip) {
                    emit_int_case_jtab(
                        &mut ops,
                        plan,
                        |_, t| labels[t as usize],
                        labels[ip + 3 * plan.n_cases],
                        &mut pending_jtabs,
                    );
                }
                let boxed = INT_TAG | (val as u32 as u64);
                dynasm!(ops
                    ; mov rax, QWORD boxed as i64
                    ; mov [rbx + dreg(dst)], rax
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::LoadBool { dst, val } => {
                let bits = BOOL_TAG | (val as u64);
                dynasm!(ops
                    ; mov rax, QWORD bits as i64
                    ; mov [rbx + dreg(dst)], rax
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::LoadNull { dst } => {
                dynasm!(ops
                    ; mov rax, QWORD Value::NULL.bits() as i64
                    ; mov [rbx + dreg(dst)], rax
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::LoadUndefined { dst } => {
                dynasm!(ops
                    ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                    ; mov [rbx + dreg(dst)], rax
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::LoadConst { dst, idx } => {
                // Numeric / single-ASCII-char (interned slot) / pre-interned
                // multi-char string (bits rooted in jit_const_strings). Mirrors
                // the region LoadConst arm. mem_can_compile gated the kinds.
                if let Some((x, cases)) = str_case_chains.get(&ip) {
                    let all_atoms = cases.iter().all(|c| atoms.has(c.bits));
                    let after_label = labels.get(ip + 3 * cases.len()).copied();
                    emit_str_case_bits(&mut ops, *x, cases, &labels, all_atoms, after_label);
                }
                let c = proto.constants[idx as usize];
                let bits = single_char_const_bits(proto, c)
                    .or_else(|| const_strs.get(&idx).copied())
                    .unwrap_or_else(|| c.bits());
                dynasm!(ops
                    ; mov rax, QWORD bits as i64
                    ; mov [rbx + dreg(dst)], rax
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::Move { dst, src } => {
                dynasm!(ops
                    ; mov rax, [rbx + dreg(src)]
                    ; mov [rbx + dreg(dst)], rax
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::MakeFunc { dst, .. } => {
                // The helper re-reads this immutable site and validates the
                // active callable's exact function id before allocating.  A
                // decline is therefore a pure prefix and resumes MakeFunc;
                // any panic after allocation is fail-stop in the helper.
                let helper = crate::vm::jit_make_func as *const () as usize;
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                if let Some(&child) = callable_make.plain_makefunc.get(&ip) {
                    // B257 plain lane: with the realm and eval-scope side
                    // tables both empty (two VM bytes) the full helper's
                    // answer is fixed — realm 0, no EvalScope — so a
                    // poll-and-allocate helper with the child id baked
                    // replaces the activation lookup. Either path returns
                    // the callable's bits or the deopt sentinel, so the
                    // join shares one check and one store.
                    use crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET;
                    let plain = crate::vm::jit_make_func_plain as *const () as usize;
                    let full = ops.new_dynamic_label();
                    let join = ops.new_dynamic_label();
                    const FUNC_MASK: i8 =
                        (crate::heap::JIT_SLOW_OBJ_REALM | crate::heap::JIT_SLOW_EVAL_SCOPE) as i8;
                    dynasm!(ops
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], FUNC_MASK
                        ; jnz => full
                        ; mov rcx, rdi
                        ; mov rdx, QWORD child as i64
                        ; mov rax, QWORD plain as i64
                        ; call rax
                        ; jmp => join
                        ; => full
                        ; mov rcx, rdi
                        ; mov rdx, QWORD packed_fip as i64
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; => join
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                } else {
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, QWORD packed_fip as i64
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                // The allocation can move all backing Vec storage even though
                // heap indices themselves are stable.
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            op @ (Instr::MakeCell { reg }
            | Instr::MakeCellTdz { reg }
            | Instr::MakeCellFnName { reg }
            | Instr::MarkCellConst { reg }) => {
                // C3: inline `MakeCell` / `MakeCellTdz` via `Heap::ready_cells`
                // (zero FFI, zero refetch on hit); miss falls through to
                // `jit_make_cell` which polls GC and refills the pool.
                let ready_done = match op {
                    Instr::MakeCell { .. } => emit_ready_make_cell(&mut ops, reg, false),
                    Instr::MakeCellTdz { .. } => emit_ready_make_cell(&mut ops, reg, true),
                    _ => None,
                };
                // Capture-cell ops write their fresh cell back INTO the live
                // window through the validated pointer, so success needs no
                // destination store here. The helper re-reads the immutable
                // site and validates the activation before any effect.
                let helper = crate::vm::jit_make_cell as *const () as usize;
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                if let Some(done) = ready_done {
                    dynasm!(ops ; => done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::MakeClosure { dst, .. } | Instr::MakeArrow { dst, .. } => {
                // C3: inline `MakeClosure` / `MakeArrow` via `Heap::ready_closures`
                // for statically proven plain closures (`<= READY_CLOSURE_UPVALS`
                // upvalues, no brands/`super`/`eval`/`new.target`).
                let ready_done = callable_make
                    .plain_closures
                    .get(&ip)
                    .and_then(|plan| emit_ready_make_closure(&mut ops, plan, dst));
                // Real closures/arrows: the helper resolves capture cells from
                // the live window and the verified activation, and replicates
                // the interpreter's lexical this/home/new.target/EvalScope
                // inheritance before returning the fresh callable's bits.
                let helper = crate::vm::jit_make_closure as *const () as usize;
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                if let Some(done) = ready_done {
                    dynasm!(ops ; => done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::CellGet { dst, cell } => {
                // The region path's exact pure cell read; a TDZ read declines
                // to the interpreter's ReferenceError. No alloc → no refetch.
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(cell)]
                    ; mov rax, QWORD heap.cell_get as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::CellSet { cell, src } => {
                // The region path's unconditional cell store (its internal
                // nursery barrier is the single commit). No alloc.
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(cell)]
                    ; mov r8, [rbx + dreg(src)]
                    ; mov rax, QWORD heap.cell_set as i64
                    ; call rax
                );
            }
            Instr::CellSetChecked { cell, src } => {
                // TDZ-checked store: the decline precedes the write, so the
                // interpreter replays its exact ReferenceError.
                let helper = crate::vm::jit_cell_set_tdz_checked as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(cell)]
                    ; mov r8, [rbx + dreg(src)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::SetIndex { obj, key, val } => {
                // A present element of a dense Array overwritten through its
                // array mirror, no helper and no refetch (nothing moves).
                let set_done = ops.new_dynamic_label();
                if crate::codegen::arr_set_mirror_enabled() {
                    emit_arr_mirror_set(&mut ops, obj, key, val, heap.inline_store_lane_ok, set_done);
                }
                // Then a typed array this register held before.
                let after_call = ops.new_dynamic_label();
                if let Some(slot) = ta_slot_of(obj) {
                    emit_ta_cache_set(&mut ops, slot, obj, key, val, ta_write_stub, set_done, after_call, ta_note(ip));
                }
                // Generic element write: probe `keyed_slot_memo` inline in
                // x86-64 for existing writable own data slots (Symbol/String
                // keys on shaped/DICT JS objects) before tail-jumping to
                // `jit_set_index`. Fast hit returns `1` (no alloc / no refetch);
                // slow `jit_set_index` returns `0` (refetch) or `SELF_CALL_DEOPT`.
                let slow = ops.new_dynamic_label();
                let declined = if index_full(ip) { slow } else { bail };
                if meter.is_none() && !py && heap.inline_store_lane_ok {
                    let stub = *keyed_set_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(obj)]
                        ; mov r8, [rbx + dreg(key)]
                        ; mov r9, [rbx + dreg(val)]
                        ; call => stub
                        ; => after_call
                        ; cmp rax, 1
                        ; je => set_done
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => declined
                    );
                } else {
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(obj)]
                        ; mov r8, [rbx + dreg(key)]
                        ; mov r9, [rbx + dreg(val)]
                        ; mov rax, QWORD heap.set_index as i64
                        ; call rax
                        ; => after_call
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => declined
                    );
                }
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                if index_full(ip) {
                    let packed_fip = ((func_id as u64) << 32) | ip as u64;
                    let packed = obj as u64 | (key as u64) << 16 | (val as u64) << 32 | 1u64 << 56;
                    dynasm!(ops
                        ; jmp => set_done
                        ; => slow
                        ; mov rcx, rdi
                        ; mov rdx, rbx
                        ; mov r8, QWORD packed_fip as i64
                        ; mov r9, QWORD packed as i64
                        ; mov DWORD [rsp + 32], 0
                        ; mov rax, QWORD crate::vm::jit_opt_index_full as *const () as i64
                        ; call rax
                        ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                    );
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    let out = index_counted
                        .then(|| index_bail_exit(&mut ops, &mut index_bails, epilogue))
                        .unwrap_or(epilogue);
                    emit_region_bail(&mut ops, ip, bail, out);
                }
                dynasm!(ops ; => set_done);
            }
            Instr::CallMethodComputed {
                dst,
                obj,
                key,
                arg_base,
                argc,
            } => {
                // The region path's guarded dense `array[index](args…)`: only a
                // present own dense slot holding a plain Func/Closure frame-
                // calls; every miss is a pure prefix the interpreter replays.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
            }
            Instr::ArrayCtor {
                dst,
                callee,
                arg_base,
                argc,
                ..
            } => {
                // Dense `new Array(…)` subset; RangeError/sparse lengths and
                // malformed windows decline before any allocation.
                let helper = crate::vm::jit_array_ctor as *const () as usize;
                let mut packed = ((proto.reg_count.max(1) as u64) << 32)
                    | ((arg_base as u64) << 16)
                    | argc as u64;
                // Bit 63 says r9 is an observable captured callee. Never use a
                // JS Value as the sentinel: `Array = undefined` is a valid miss.
                if callee.is_some() {
                    packed |= 1u64 << 63;
                }
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed as i64
                );
                if let Some(callee) = callee {
                    dynasm!(ops ; mov r9, [rbx + dreg(callee)]);
                } else {
                    dynasm!(ops ; mov r9, QWORD Value::UNDEFINED.bits() as i64);
                }
                dynasm!(ops
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::GetIterator { dst, src } => {
                // Pristine dense-array identity only; every observable
                // protocol step declines. Pure → no refetch.
                let helper = crate::vm::jit_get_iterator as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(src)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::IterPrime { dst, iter } => {
                // Built-in iterables prime `undefined` with no observable get.
                let helper = crate::vm::jit_iter_prime as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(iter)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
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
                pair,
            } => {
                // The REGION path's `jit_iter_next` verbatim. The helper runs
                // the loop safe point, can allocate, and a user `next` runs
                // anything, so pinned tables re-derive afterwards.
                let step_helper = if pair { crate::vm::jit_iter_next_pair as *const () as usize as i64 } else { heap.iter_next as i64 };
                let packed = ((iter as u64) << 48)
                    | ((next as u64) << 32)
                    | ((value_dst as u64) << 16)
                    | done_dst as u64;
                // A dense Array's step through its mirror first, with no call.
                let step_done = ops.new_dynamic_label();
                let native_step = crate::codegen::iter_mirror_step_enabled();
                if native_step {
                    emit_arr_mirror_iter_step(&mut ops, value_dst, done_dst, iter, idx, step_done);
                    // Then a Map, a Set or a built-in iterator, by the shared stub.
                    if next != crate::bytecode::NO_REG && iter_live_step_ready() {
                        let stub = *iter_live_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        dynasm!(ops
                            ; mov rax, [rbx + dreg(iter)]
                            ; mov rcx, [rbx + dreg(next)]
                            ; mov rdx, QWORD iter_live_operands(value_dst, done_dst, idx)
                            ; mov r10d, i32::from(pair)
                            ; call => stub
                            ; jz => step_done
                        );
                    }
                }
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, rbx                        // frame register window
                    ; mov r8, QWORD packed as i64         // iter/next/value/done regs
                    ; mov r9d, (idx as u32 | (proto.reg_count.max(1) as u32) << 16) as i32 // cursor reg | window size << 16
                    ; mov rax, QWORD step_helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // non-intrinsic → redo in interp
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                          // threw → unwind, NOT redo
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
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
                // The region path's total handler-stack push. Tier-C bodies
                // with handler ops never receive cross entries, so the active
                // frame is always this activation's own.
                let packed = ((target as u64) << 32) | ((kind_reg as u64) << 16) | val_reg as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov rax, QWORD heap.push_finally as i64
                    ; call rax
                );
            }
            Instr::PopFinally => {
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.pop_finally as i64
                    ; call rax
                );
            }
            // ── Python bodies (see `codegen::py`) ── admitted only in a body
            // holding fused Python instructions; such a body has handler ops,
            // so it is entered frame-backed only.
            ref instr if py_op_edges(instr).is_some() => {
                let Some((slow, target)) = py_op_edges(instr) else {
                    return None;
                };
                let py_labels = PyLabels {
                    slow: labels[slow as usize],
                    target: target.map(|t| labels[t as usize]),
                    bail,
                };
                let mut did_fused_new = false;
                #[cfg(feature = "python")]
                if meter.is_none() && !crate::vm::prof_py::on() {
                    let n_ops = proto.code.len();
                    if let Instr::PyNew { dst, entry, this_f, cls, rt, n, .. } = *instr {
                        if n > 0 && ip + 2 < n_ops {
                            if let Some(&Instr::PyCall {
                                dst: init_dst,
                                f: call_f,
                                arg_base,
                                argc,
                                ..
                            }) = proto.code.get(ip + 1)
                            {
                                if call_f == this_f && arg_base == dst && argc == n + 1 {
                                    let mut after_ip = ip + 2;
                                    if ip + 4 < n_ops {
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
                                                && t < n_ops
                                            {
                                                after_ip = t;
                                            }
                                        }
                                    }
                                    emit_py_new_init(
                                        &mut ops,
                                        func_id,
                                        ip,
                                        dst,
                                        entry,
                                        this_f,
                                        init_dst,
                                        cls,
                                        rt,
                                        n,
                                        labels[after_ip],
                                        &py_labels,
                                        &mut |ops| {
                                            if let Some((vb, icb)) = refetch {
                                                emit_refetch_pinned(ops, vb, Some(icb));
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
                    emit_py_op(&mut ops, func_id, ip, instr, &py_labels, &mut |ops| {
                        if let Some((vb, icb)) = refetch {
                            emit_refetch_pinned(ops, vb, Some(icb));
                        }
                    });
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            // A JavaScript body's BigInt literal: an immediate, or the
            // value the VM rooted for it.
            Instr::LoadBigIntBig { dst, .. } | Instr::LoadBigInt { dst, .. } if !py => {
                let small = match proto.code[ip] {
                    Instr::LoadBigInt { value, .. } => Value::small_bigint(value.get()).map(Value::bits),
                    _ => None,
                };
                let bits = small
                    .or_else(|| const_strs.get(&(crate::codegen::BIG_LIT_BIT | ip as u32)).copied())
                    .expect("mem_can_compile");
                dynasm!(ops
                    ; mov rax, QWORD bits as i64
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            // A JavaScript `try`: the interpreter's handler push, on this
            // activation's own frame (handler-op bodies take only
            // frame-backed entries).
            Instr::PushHandler {
                catch_target,
                catch_reg,
            } if !py => {
                let packed = ((catch_target as u64) << 16) | catch_reg as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov rax, QWORD crate::vm::jit_push_catch as *const () as i64
                    ; call rax
                );
            }
            Instr::LoadBigInt { dst, value } => {
                let value = value.get();
                if let Some(bits) = small_bigint_bits(value) {
                    dynasm!(ops
                        ; mov rax, QWORD bits as i64
                        ; mov [rbx + dreg(dst)], rax
                    );
                } else {
                    emit_py_load_bigint(&mut ops, func_id, ip, dst, bail, &mut |ops| {
                        if let Some((vb, icb)) = refetch {
                            emit_refetch_pinned(ops, vb, Some(icb));
                        }
                    });
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::ArrayAppend {
                arr,
                val,
                spread: false,
            } if py => {
                emit_py_array_append(&mut ops, arr, val, bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            // `throw v` in a JavaScript body: `jit_throw` leaves the value
            // pending and the bail at this ip is a committed throw, which
            // every entry unwinds from without re-entering the interpreter.
            Instr::Throw { src } if !py => {
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(src)]          // the thrown value
                    ; mov rax, QWORD crate::vm::jit_throw as *const () as i64
                    ; call rax
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => epilogue
                );
            }
            Instr::PushHandler {
                catch_target,
                catch_reg,
            } => {
                emit_py_push_handler(&mut ops, catch_target, catch_reg);
            }
            Instr::PopHandler => {
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD heap.pop_finally as i64
                    ; call rax
                );
            }
            Instr::Pow { dst, a, b } if !py => {
                let pow_slow = ops.new_dynamic_label();
                let pow_done = ops.new_dynamic_label();
                let tag_int_2 = Value::int(2).bits() as i64;
                let tag_int_zero = Value::int(0).bits() as i64;
                let tag_int_hi = (Value::int(0).bits() >> 48) as i32;
                dynasm!(ops
                    ; mov rax, [rbx + dreg(a)]
                    ; mov rcx, QWORD tag_int_2
                    ; cmp rax, rcx
                    ; jne => pow_slow
                    ; mov rcx, [rbx + dreg(b)]
                    ; mov rax, rcx
                    ; shr rax, 48
                    ; cmp eax, tag_int_hi
                    ; jne => pow_slow
                    ; cmp ecx, BYTE 30
                    ; ja => pow_slow
                    ; mov eax, 1
                    ; shl eax, cl
                    ; mov rcx, QWORD tag_int_zero
                    ; or rax, rcx
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => pow_done
                    ; => pow_slow
                );
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    19,
                    dst,
                    refetch,
                    None,
                );
                dynasm!(ops ; => pow_done);
            }
            Instr::Throw { .. } | Instr::Pow { .. } => {
                // Cold bail-only op (or Python Throw/Pow): resume in the
                // interpreter at `ip` (after lazy-try pushes via `epilogue`).
                dynasm!(ops
                    ; mov DWORD [rsi], ip as i32
                    ; jmp => epilogue
                );
            }
            Instr::NewMap { dst, .. } => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    3,
                    dst,
                    refetch,
                    None,
                );
            }
            Instr::ThisCheck { src } if !py => {
                let tc_slow = ops.new_dynamic_label();
                let tc_done = ops.new_dynamic_label();
                let tdz_off = crate::vm::host_api::JIT_THIS_TDZ_LEN_OFFSET as i32;
                let st_off = crate::vm::host_api::JIT_SUPER_THIS_NE_OFFSET as i32;
                dynasm!(ops
                    ; cmp QWORD [rdi + tdz_off], 0
                    ; jne => tc_slow
                    ; cmp BYTE [rdi + st_off], 0
                    ; je => tc_done
                    ; => tc_slow
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(src)]
                    ; mov rax, QWORD crate::vm::jit_this_check_ic as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(src)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => tc_done);
            }
            Instr::ToPropKey { dst, obj, src } if !py => {
                let tpk_store = ops.new_dynamic_label();
                let tpk_slow = ops.new_dynamic_label();
                let tpk_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(obj)]
                    ; shr rax, 48
                    ; cmp eax, (INT_TAG_HI + 2) as i32     // 0x7FFB Null / SmallBigInt
                    ; je => tpk_slow
                    ; cmp eax, (INT_TAG_HI + 3) as i32     // 0x7FFC Undefined
                    ; je => tpk_slow
                    ; mov rax, [rbx + dreg(src)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, (INT_TAG_HI + 4) as i32    // 0x7FFD Heap
                    ; jne => tpk_store
                );
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    use crate::vm::host_api::{
                        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_LEN_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                    };
                    dynasm!(ops
                        ; mov r10d, eax
                        ; cmp r10d, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => tpk_slow
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; shl r10, 4
                        ; cmp DWORD [r11 + r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_STR as i32
                        ; jne => tpk_slow
                    );
                }
                #[cfg(feature = "safe-sandbox")]
                dynasm!(ops ; jmp => tpk_slow);
                dynasm!(ops
                    ; => tpk_store
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => tpk_done
                    ; => tpk_slow
                );
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    14,
                    dst,
                    refetch,
                    None,
                );
                dynasm!(ops ; => tpk_done);
            }
            Instr::ArrayFrom { dst, .. }
            | Instr::NewSet { dst, .. }
            | Instr::CallMethodSpread { dst, .. }
            | Instr::CallWithThisSpread { dst, .. }
            | Instr::NewSpread { dst, .. }
            | Instr::DeleteIndex { dst, .. }
            | Instr::JsonStringify { dst, .. }
            | Instr::JsonParse { dst, .. }
            | Instr::ArrayRest { dst, .. }
            | Instr::GetIndexConcat { dst, .. }
                if !py =>
            {
                let cold_op: u16 = match proto.code[ip] {
                    Instr::ArrayFrom { .. } => 2,
                    Instr::NewSet { .. } => 4,
                    Instr::CallMethodSpread { .. } => 5,
                    Instr::CallWithThisSpread { .. } => 6,
                    Instr::NewSpread { .. } => 7,
                    Instr::DeleteIndex { .. } => 8,
                    Instr::JsonStringify { .. } => 9,
                    Instr::JsonParse { .. } => 10,
                    Instr::ArrayRest { .. } => 16,
                    Instr::GetIndexConcat { .. } => 18,
                    _ => unreachable!(),
                };
                let done = match proto.code[ip] {
                    Instr::CallWithThisSpread { callee, this_v, args, .. }
                        if can_cross3_dyn && crate::codegen::spread_dyn_enabled() =>
                    {
                        let stub = *spread_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        let _ = cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        Some(emit_spread_dyn_lane(&mut ops, stub, callee, Some(this_v), args, dst, bail, |_| {}))
                    }
                    _ => None,
                };
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    cold_op,
                    dst,
                    refetch,
                    None,
                );
                if let Some(done) = done {
                    dynasm!(ops ; => done);
                }
            }
            Instr::SuperCtorFetch { dst, home_class_id } if !py => {
                let scf_done = ops.new_dynamic_label();
                let fixed = if meter.is_none() {
                    class_consts.1.get(&home_class_id).copied()
                } else {
                    None
                };
                if let Some((home_idx, parent_bits, stamp)) = fixed {
                    let scf_slow = ops.new_dynamic_label();
                    let scf_baked = ops.new_dynamic_label();
                    let scf_store = ops.new_dynamic_label();
                    let proto_len_off = crate::vm::host_api::JIT_PROTO_LEN_OFFSET as i32;
                    let proto_raw_off = crate::vm::host_api::JIT_PROTO_RAW_OFFSET as i32;
                    dynasm!(ops
                        ; cmp DWORD [rdi + stamp.off()], stamp.val as i32
                        ; jne => scf_slow
                        ; mov eax, home_idx as i32
                        ; cmp rax, QWORD [rdi + proto_len_off]
                        ; jae => scf_baked
                        ; mov r11, [rdi + proto_raw_off]
                        ; mov r10, [r11 + rax * 8]
                        ; test r10, r10
                        ; jz => scf_baked
                        ; mov rax, r10
                        ; jmp => scf_store
                        ; => scf_baked
                        ; mov rax, QWORD parent_bits as i64
                        ; => scf_store
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => scf_done
                        ; => scf_slow
                    );
                }
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov edx, home_class_id as i32
                    ; mov rax, QWORD crate::vm::jit_super_ctor_fetch as *const () as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax
                    ; => scf_done
                );
            }
            Instr::SuperCtor {
                ctor,
                home_class_id,
                arg_base,
                argc,
            } if !py => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed_args = ((home_class_id as u64) << 32)
                    | ((ctor as u64) << 16)
                    | (arg_base as u64);
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_super_ctor_ic as *const () as usize,
                    packed_fip,
                    packed_args,
                    argc,
                    0,
                    refetch,
                    None,
                );
            }
            Instr::SuperCtorSpread { .. } if !py => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    13,
                    0,
                    refetch,
                    None,
                );
            }
            Instr::SetIndexConcat {
                obj,
                name,
                key,
                val,
            } if !py => {
                let packed: u64 = ((func_id as u64) << 32) | (name as u64);
                let pure_done = heap.concat_pure_append.then(|| ops.new_dynamic_label());
                dynasm!(ops
                    ; mov rcx, rdi                       // vm
                    ; mov rdx, [rbx + dreg(obj)]         // receiver bits
                    ; mov r8, QWORD packed as i64        // (func_id << 32) | name
                    ; mov r9, [rbx + dreg(key)]          // key bits
                    ; mov rax, [rbx + dreg(val)]
                    ; mov [rsp + 32], rax                // 5th arg: value bits
                    ; mov rax, QWORD heap.set_index_concat as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                );
                if let Some(target) = pure_done {
                    dynasm!(ops
                        ; mov r10, QWORD crate::codegen::CONCAT_SET_PURE as i64
                        ; cmp rax, r10
                        ; je => target
                    );
                }
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                if let Some(target) = pure_done {
                    dynasm!(ops ; => target);
                }
            }
            Instr::ToConcatKey { dst, src } if !py => {
                // Primitives and flat strings pass straight through without
                // touching Rust; only other heap values invoke `jit_cold_op_ic`.
                let tck_store = ops.new_dynamic_label();
                let tck_slow = ops.new_dynamic_label();
                let tck_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(src)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, TAG_HEAP_HI as i32
                    ; jne => tck_store
                );
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    use crate::vm::host_api::{
                        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_LEN_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
                    };
                    dynasm!(ops
                        ; mov r10d, eax
                        ; cmp r10d, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
                        ; jae => tck_slow
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; shl r10, 4
                        ; cmp DWORD [r11 + r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_STR as i32
                        ; jne => tck_slow
                    );
                }
                #[cfg(feature = "safe-sandbox")]
                dynasm!(ops ; jmp => tck_slow);
                dynasm!(ops
                    ; => tck_store
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => tck_done
                    ; => tck_slow
                );
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    17,
                    dst,
                    refetch,
                    None,
                );
                dynasm!(ops ; => tck_done);
            }
            Instr::InitDataPropDyn { obj, key, val } if !py => {
                let idp_done = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(obj)]
                    ; mov r8, [rbx + dreg(key)]
                    ; mov r9, [rbx + dreg(val)]
                    ; mov rax, QWORD crate::vm::jit_init_data_prop_dyn as *const () as i64
                    ; call rax
                    ; test rax, rax
                    ; jz => idp_done
                );
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    15,
                    obj,
                    refetch,
                    None,
                );
                dynasm!(ops ; => idp_done);
            }
            Instr::StrConcat { dst, a, b } => {
                let done_sc = ops.new_dynamic_label();
                emit_concat_memo_fast(&mut ops, dst, a, b, done_sc);
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]
                    ; mov r8, [rbx + dreg(b)]
                    ; mov rax, QWORD heap.concat as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                dynasm!(ops ; => done_sc);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::EndFinally { kind_reg, val_reg } => {
                // A return resuming in a lazy body goes to that body's
                // `finally`, whose handler the frame does not hold; with none
                // and no handler on the frame either (`LazyPlan::pushed`), it
                // returns. Lazy brackets hold only lazy ones, so no pushed
                // `finally` comes first.
                let next_finally = lazy_finally(lazy_try, ip);
                let static_return = next_finally.is_some() || !lazy_plan.is_pushed(ip);
                let resumes = jump_ends.get(&ip);
                if static_return || resumes.is_some() {
                    // A normal completion goes on, a return as above, a routed
                    // `break`/`continue` this `finally` was entered for goes on
                    // statically (`LazyPlan::jump_route`); the rest (a throw)
                    // takes the helper below, or bails inside a lazy body,
                    // whose exit pushes the handlers the interpreter needs.
                    let routed = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(kind_reg)]
                        ; mov r10, QWORD Value::int(0).bits() as i64
                        ; cmp rax, r10
                        ; je => labels[ip + 1]
                    );
                    if static_return {
                        let not_return = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov r10, QWORD Value::int(1).bits() as i64
                            ; cmp rax, r10
                            ; jne => not_return
                            ; mov rax, [rbx + dreg(val_reg)]
                        );
                        if let Some((target, k, v)) = next_finally {
                            dynasm!(ops
                                ; mov [rbx + dreg(v)], rax
                                ; mov rax, QWORD Value::int(1).bits() as i64
                                ; mov [rbx + dreg(k)], rax
                                ; jmp => labels[target as usize]
                            );
                        } else {
                            dynasm!(ops
                                ; mov DWORD [rsi], NO_BAIL as i32
                                ; jmp => clean_exit
                            );
                        }
                        dynasm!(ops ; => not_return);
                    }
                    for &(target, floor) in resumes.into_iter().flatten() {
                        let other = ops.new_dynamic_label();
                        let kind = Value::int(3 | ((floor as i32) << 2)).bits();
                        dynasm!(ops
                            ; mov r10, QWORD kind as i64
                            ; cmp rax, r10
                            ; jne => other
                            ; mov r11, [rbx + dreg(val_reg)]
                            ; mov r10, QWORD Value::int(target as i32).bits() as i64
                            ; cmp r11, r10
                            ; jne => other
                        );
                        match lazy_plan.jump_route(ip, target as usize) {
                            JumpRoute::Target => {
                                dynasm!(ops ; jmp => labels[target as usize]);
                            }
                            JumpRoute::Finally(ft, k, v) => {
                                dynasm!(ops
                                    ; mov [rbx + dreg(k)], rax
                                    ; mov [rbx + dreg(v)], r11
                                    ; jmp => labels[ft as usize]
                                );
                            }
                            JumpRoute::Helper => {
                                dynasm!(ops ; jmp => routed);
                            }
                        }
                        dynasm!(ops ; => other);
                    }
                    // The helper reads the top frame, which a frame-free
                    // activation does not own.
                    if frame_free_body || lazy_try.iter().any(|t| t.push < ip && ip < t.pop) {
                        dynasm!(ops ; jmp => bail);
                    }
                    dynasm!(ops ; => routed);
                }
                // A normal completion goes on to the next op, a `break` or
                // `continue` jump and a return go on routing toward their
                // target (`jit_end_finally_route`, `jit_end_finally_returns`);
                // a throw declines into the interpreter's unwinding.
                let helper = if route_returns {
                    crate::vm::jit_end_finally_returns as *const () as usize
                } else {
                    crate::vm::jit_end_finally_route as *const () as usize
                };
                let returns = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(kind_reg)]
                    ; mov r8, [rbx + dreg(val_reg)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; cmp rax, -1                         // END_FINALLY_NEXT
                    ; je => labels[ip + 1]
                );
                if route_returns {
                    dynasm!(ops
                        ; cmp rax, -2                     // FINALLY_RETURN
                        ; je => returns
                    );
                }
                emit_ip_dispatch(&mut ops, &labels, &route_landings, epilogue);
                dynasm!(ops
                    ; => returns
                    ; mov DWORD [rsi], NO_BAIL as i32
                    ; mov rax, [rbx + dreg(val_reg)]
                    ; jmp => clean_exit
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::JumpFinally { target, floor } if !matches!(lazy_plan.jump_route(ip, target as usize), JumpRoute::Helper) => {
                // Out of lazy brackets only (`LazyPlan::jump_route`): straight
                // to the target, or into the first lazy `finally` on the way
                // with the jump completion the routing would deposit.
                match lazy_plan.jump_route(ip, target as usize) {
                    JumpRoute::Finally(ft, k, v) => {
                        let kind = Value::int(3 | ((floor as i32) << 2)).bits();
                        dynasm!(ops
                            ; mov rax, QWORD kind as i64
                            ; mov [rbx + dreg(k)], rax
                            ; mov rax, QWORD Value::int(target as i32).bits() as i64
                            ; mov [rbx + dreg(v)], rax
                            ; jmp => labels[ft as usize]
                        );
                    }
                    _ => {
                        dynasm!(ops ; jmp => labels[target as usize]);
                    }
                }
            }
            Instr::JumpFinally { target, floor } => {
                // The interpreter arm's routing (`jit_jump_finally`): the
                // target, or the first `finally` on the way, entered with a
                // jump completion.
                let helper = crate::vm::jit_jump_finally as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov edx, target as i32
                    ; mov r8d, floor as i32
                    ; mov rax, QWORD helper as i64
                    ; call rax
                );
                emit_ip_dispatch(&mut ops, &labels, &route_landings, epilogue);
            }
            Instr::IterCloseFinally { iter, kind_reg } => {
                // Normal/jump completions do not close; return/throw over
                // built-in iterables (`Array`/`Str`/`Cons`/`TypedArray`/
                // `Map`/`Set` without own `"return"`) are also a pure no-op;
                // user/generator iterators decline so IteratorClose runs in
                // the interpreter.
                let helper = crate::vm::jit_iter_close_finally_fast as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(kind_reg)]
                    ; mov r8, [rbx + dreg(iter)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::HasProp {
                dst,
                key,
                obj,
                brand: false,
            } => {
                // The region path's read-only `jit_has_property` helper (fronted
                // by `<stub:has_prop>` when unmetered): serves dense `i in arr`
                // and `keyed_slot_memo` hits/absences inline in x86-64 without
                // Rust FFI, and tail-jumps to `jit_has_property` on any miss.
                if meter.is_none() {
                    let stub = *has_prop_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(key)]         // key bits
                        ; mov r8, [rbx + dreg(obj)]          // obj bits
                        ; call => stub
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    let done = ops.new_dynamic_label();
                    if arr_mirror_has_enabled() {
                        emit_arr_mirror_has(&mut ops, dst, obj, key, done);
                    }
                    dynasm!(ops
                        ; mov rcx, rdi                       // vm
                        ; mov rdx, [rbx + dreg(key)]         // key bits
                        ; mov r8, [rbx + dreg(obj)]          // obj bits
                        ; mov rax, QWORD heap.has_property as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                    dynasm!(ops ; => done);
                }
            }
            Instr::HasProp {
                dst,
                key,
                obj,
                brand: true,
            } => {
                // `#x in obj` for the running callee: no user code, no
                // allocation; anything unresolved declines purely.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_private_in_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | (key as u64) << 16,
                    0,
                    dst,
                    refetch,
                    None,
                );
            }
            Instr::ObjectKeys {
                dst,
                obj,
                callee,
                this_v,
            } => {
                // Ordinary-object/array own-key snapshot (allocates; no user
                // code). Proxies and primitives decline purely.
                let helper = crate::vm::jit_object_keys as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(obj)]
                    ; mov r8, [rbx + dreg(callee)]
                    ; mov r9, [rbx + dreg(this_v)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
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
            } if !py => {
                // `Object.values(o)` / `Object.entries(o)`: the region's
                // `jit_obj_enum_ic`, with the call protocol.
                let op: u64 = if matches!(proto.code[ip], Instr::ObjectValues { .. }) { 1 } else { 2 };
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
            }
            Instr::NewObject { dst, hint } => {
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::NewPlannedObject { dst, plan } => {
                // The helper validates the unified FuncProto id and plan index
                // before its GC/allocation commit point. Packing uses the same
                // immutable-id convention as AppendDataProp.
                let helper = crate::vm::jit_new_planned_object as *const () as usize;
                let packed = ((func_id as u64) << 32) | plan as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, QWORD packed as i64
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::NewArray {
                dst,
                arg_base,
                argc,
            } => {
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::DefineField { obj, name, val } => {
                // As AppendDataProp's packing; the helper appends or declines
                // with nothing done (the interpreter then replays the full
                // CreateDataPropertyOrThrow). An append can move the
                // receiver's property storage and bumps its version, so
                // pinned bases are refreshed after it.
                let helper = crate::vm::jit_define_field as *const () as usize;
                let packed_name = ((func_id as u64) << 32) | name as u64;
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::AppendDataProp { obj, name, val } => {
                // Pack the immutable unified function id with its static
                // name slot. The helper verifies exact Object kind before
                // its barrier and interpreter-equivalent push_data.
                let helper = crate::vm::jit_append_data_prop as *const () as usize;
                let packed_name = ((func_id as u64) << 32) | name as u64;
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
            } => {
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
                        .and_then(|pl| {
                            let at = pl as *const crate::bytecode::StaticKeyPlan;
                            Some((at as u64, *lit_shapes.get(&(at as usize))?))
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
                    let packed_plan = ((func_id as u64) << 32) | plan as u64;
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                if let Some(done) = ready_done {
                    dynasm!(ops ; =>done);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::SetHomeObject { method, home } => {
                // The interpreter deliberately ignores a non-heap method.
                // The helper duplicates that no-op, validates heap indices
                // before mutation, then publishes the barrier-backed home
                // edge.  A post-commit panic aborts instead of replaying it.
                let helper = crate::vm::jit_set_home_object as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(method)]
                    ; mov r8, [rbx + dreg(home)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            op @ (Instr::LooseEq { dst, a, b } | Instr::LooseNe { dst, a, b }) => {
                let is_ne = matches!(op, Instr::LooseNe { .. });
                let helper = crate::vm::jit_loose_eq as *const () as usize;
                if crate::vm::tierc_loose_null_inline_enabled() {
                    let stub = *loose_eq_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(a)]
                        ; mov r8, [rbx + dreg(b)]
                        ; mov r9d, is_ne as i32
                        ; call => stub
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                } else {
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(a)]
                        ; mov r8, [rbx + dreg(b)]
                        ; mov r9d, is_ne as i32
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::DeleteProp { .. } => {
                // Intentional cold exit.  Do not even read the receiver here:
                // interpreter replay at this exact ip owns all observable
                // coercion/proxy/strict-delete behaviour and writes `dst`.
                dynasm!(ops ; jmp => bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::LoadGlobal { dst, idx } => {
                if slow_global_loads.contains(&idx) {
                    let helper = crate::vm::jit_load_global_slow as *const () as usize;
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov edx, idx as i32
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    if let Some(&plan) = enum_switches_active.get(&ip).filter(|p| p.upval_idx.is_none()) {
                        let route_miss = ops.new_dynamic_label();
                        emit_route_guard(&mut ops, route_miss);
                        emit_enum_case_jtab(
                            &mut ops,
                            plan,
                            proto.upvalues.len(),
                            proto.upvalues_are_vals(),
                            |_, t| labels[t as usize],
                            labels[ip + 4 * plan.n_cases],
                            &mut pending_jtabs,
                        );
                        dynasm!(ops ; => route_miss);
                    }
                    if let Some(&plan) = global_xorshift.get(&ip) {
                        // The normal Tier-C global route has already proved this
                        // is a live, direct slot. One Int guard at the first read
                        // replaces the twelve generic ToInt32 checks in a three-
                        // step chain. A miss is a pure exact-ip interpreter replay.
                        emit_route_guard(&mut ops, bail);
                        dynasm!(ops
                            ; mov rax, [r12 + (plan.idx as i32) * 8]
                            ; mov r10, rax
                            ; shr r10, 48
                            ; cmp r10d, INT_TAG_HI as i32
                            ; jne => bail
                        );
                        emit_tierc_xorshift_registers(&mut ops, &plan.steps[..usize::from(plan.count)]);
                        dynasm!(ops
                            ; mov [r12 + (plan.idx as i32) * 8], rax
                        );
                        emit_region_bail(&mut ops, ip, bail, epilogue);
                        let resume = ip + usize::from(plan.count) * 6;
                        dynasm!(ops ; jmp => labels[resume]);
                    } else {
                        emit_route_guard(&mut ops, bail);
                        dynasm!(ops
                            ; mov rax, [r12 + (idx as i32) * 8]
                            ; mov [rbx + dreg(dst)], rax
                        );
                        emit_region_bail(&mut ops, ip, bail, epilogue);
                    }
                }
            }
            Instr::LoadGlobalOrUndefined { dst, idx } => {
                if slow_global_loads.contains(&idx) {
                    let helper = crate::vm::jit_load_global_or_undef as *const () as usize;
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov edx, idx as i32
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    // `globals_ok` + `try_run_jit`'s route check guarantee the slot
                    // is live and directly routable (never UNINITIALIZED or own-prop
                    // shadowed), matching `LoadGlobal` verbatim.
                    emit_route_guard(&mut ops, bail);
                    dynasm!(ops
                        ; mov rax, [r12 + (idx as i32) * 8]
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::LoadCallee { dst } => {
                let helper = crate::vm::jit_load_callee as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::LoadNewTarget { dst } => {
                let helper = crate::vm::jit_load_new_target as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::UpvalGet { dst, idx } => {
                if let Some(&plan) = enum_switches_active.get(&ip).filter(|p| p.upval_idx.is_some()) {
                    emit_enum_case_jtab(
                        &mut ops,
                        plan,
                        proto.upvalues.len(),
                        proto.upvalues_are_vals(),
                        |_, t| labels[t as usize],
                        labels[ip + 4 * plan.n_cases],
                        &mut pending_jtabs,
                    );
                }
                if let Some(&plan) = upval_inc.get(&ip) {
                    // One cell resolution replaces the exact six-op captured
                    // counter sequence. Failure is a pure prefix and resumes at
                    // this UpvalGet. Success returns OLD Int bits; materialize
                    // every skipped destination in bytecode order so a later
                    // unrelated bail observes the same register file.
                    let add_overflow = ops.new_dynamic_label();
                    let add_done = ops.new_dynamic_label();
                    let inc_slow = ops.new_dynamic_label();
                    let inc_have_old = ops.new_dynamic_label();
                    let one = Value::int(1).bits();
                    let zero = Value::int(0).bits();
                    let overflow_sum = Value::num(i32::MAX as f64 + 1.0).bits();
                    // B201: the mirror is the cell authority, so the whole
                    // counter increment emits inline when the activation has
                    // an upvalue base, no const/fn-name cell exists, and the
                    // cell holds an Int — mirror load, low-32 wrap-inc,
                    // int-box, mirror store. Every other case takes the
                    // unchanged helper as a pure prefix. Both paths leave
                    // the OLD bits in rax for the shared materialization.
                    dynasm!(ops
                        ; mov rax, [rdi + crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32]
                        ; test rax, rax
                        ; jz => inc_slow
                    );
                    super::emit_misc::emit_load_upval_cell(
                        &mut ops,
                        0,
                        proto.upvalues.len(),
                        plan.idx,
                        1,
                    );
                    dynasm!(ops
                        ; cmp BYTE [rdi + crate::vm::host_api::JIT_CONST_CELLS_NE_OFFSET as i32], 0
                        ; jne => inc_slow
                        ; cmp BYTE [rdi + crate::vm::host_api::JIT_FN_NAME_CELLS_NE_OFFSET as i32], 0
                        ; jne => inc_slow
                        ; mov r11, [rdi + crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32]
                        ; mov rax, [r11 + rcx * 8]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, 0x7FF9
                        ; jne => inc_slow
                        ; lea edx, [eax + 1]
                        ; mov r10, QWORD Value::int(0).bits() as i64
                        ; or r10, rdx
                        ; mov [r11 + rcx * 8], r10
                        ; jmp => inc_have_old
                        ; => inc_slow
                        ; mov rcx, rdi
                        ; mov edx, plan.idx as i32
                        ; mov rax, QWORD heap.tierc_upval_inc_i32 as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; => inc_have_old
                        ; mov r11, rax
                        ; mov [rbx + dreg(plan.old_dst)], rax
                        ; mov rax, QWORD one as i64
                        ; mov [rbx + dreg(plan.one_dst)], rax
                        ; mov eax, r11d
                        ; cmp eax, i32::MAX
                        ; je => add_overflow
                        ; add eax, 1
                    );
                    box_eax(&mut ops, plan.add_dst);
                    dynasm!(ops
                        ; jmp => add_done
                        ; => add_overflow
                        ; mov rax, QWORD overflow_sum as i64
                        ; mov [rbx + dreg(plan.add_dst)], rax
                        ; => add_done
                        ; mov rax, QWORD zero as i64
                        ; mov [rbx + dreg(plan.zero_dst)], rax
                        ; mov eax, r11d
                        ; add eax, 1
                    );
                    box_eax(&mut ops, plan.new_dst);
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                    dynasm!(ops ; jmp => labels[ip + 6]);
                } else if let Some(&plan) = upval_xorshift.get(&ip) {
                    // Resolve the exact live cell once, require an Int before
                    // any mutation, and commit the bounded generic transform.
                    // The helper returns the old Int bits. The emitted straight
                    // line then reconstructs every skipped register write in
                    // bytecode order; no guard remains after the commit.
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov edx, plan.idx as i32
                        ; mov r8, QWORD plan.packed as i64
                        ; mov rax, QWORD crate::vm::jit_tierc_upval_xorshift_i32 as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                    );
                    emit_tierc_xorshift_registers(&mut ops, &plan.steps[..usize::from(plan.count)]);
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                    let resume = ip + usize::from(plan.count) * 6;
                    dynasm!(ops ; jmp => labels[resume]);
                } else if let Some(&src) = upval_forward.get(&ip) {
                    // The preceding helper successfully loaded/stored these
                    // exact bits. Guard the internal UNINITIALIZED sentinel so
                    // even malformed bytecode that stored it still replays this
                    // UpvalGet and throws instead of exposing the sentinel.
                    let uninit = Value::UNINITIALIZED.bits();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(src)]
                        ; mov r10, QWORD uninit as i64
                        ; cmp rax, r10
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else if tierc_upval_inline_enabled() {
                    // B189 / Sprint 14B / Sprint 14D inline captured read — no helper round-trip.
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
                } else {
                    // Tier-C's activation may be frame-free (native cross-call),
                    // so this helper resolves the explicitly installed closure
                    // rather than the interpreter frame stack. TDZ/malformed →
                    // exact-ip bail and interpreter replay.
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov edx, idx as i32
                        ; mov rax, QWORD heap.tierc_upval_get as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::UpvalSet { idx, src } => {
                // Pure-prefix failure for immutable/TDZ cells; the interpreter
                // resumes at this op and supplies the exact PutValue semantics.
                // B201 stage 3: a NON-HEAP source stores inline through the
                // cell-mirror authority — activation upvals → cell index, the
                // sticky const/fn-name nonempty bytes decline, the old value's
                // UNINITIALIZED check keeps TDZ exact, and a heap-tagged src
                // takes the helper (it owns the write barrier). Both paths
                // leave nothing in registers the tail needs.
                let us_slow = ops.new_dynamic_label();
                let us_done = ops.new_dynamic_label();
                let uninit = Value::UNINITIALIZED.bits();
                dynasm!(ops
                    ; mov rax, [rdi + crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32]
                    ; test rax, rax
                    ; jz => us_slow
                );
                super::emit_misc::emit_load_upval_cell(
                    &mut ops,
                    0,
                    proto.upvalues.len(),
                    idx,
                    1,
                );
                dynasm!(ops
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_CONST_CELLS_NE_OFFSET as i32], 0
                    ; jne => us_slow
                    ; cmp BYTE [rdi + crate::vm::host_api::JIT_FN_NAME_CELLS_NE_OFFSET as i32], 0
                    ; jne => us_slow
                    ; mov r8, [rbx + dreg(src)]
                    ; mov r10, r8
                    ; shr r10, 48
                    ; cmp r10d, 0x7FFD
                    ; je => us_slow
                    ; mov r11, [rdi + crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32]
                    ; mov rax, [r11 + rcx * 8]
                    ; mov r10, QWORD uninit as i64
                    ; cmp rax, r10
                    ; je => us_slow
                    ; mov [r11 + rcx * 8], r8
                    ; jmp => us_done
                    ; => us_slow
                    ; mov rcx, rdi
                    ; mov edx, idx as i32
                    ; mov r8, [rbx + dreg(src)]
                    ; mov rax, QWORD heap.tierc_upval_set as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; => us_done
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::StoreGlobal { idx, src }
            | Instr::StoreGlobalStrict { idx, src }
            | Instr::StoreGlobalResolved { idx, src } => {
                emit_route_guard(&mut ops, bail);
                dynasm!(ops
                    ; mov rax, [rbx + dreg(src)]
                    ; mov [r12 + (idx as i32) * 8], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::AddInt { dst, a, imm, upd } => {
                // Int fast path (the interpreter's `checked_add`), f64 fallback
                // on a non-Int operand or overflow. (Copied from the mem path.)
                // A truncation-only result wraps (see the `Add` arm).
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
                match fuse_or.get(&ip).copied() {
                    Some((z, d2)) => {
                        // B267: see the `Add` arm.
                        dynasm!(ops
                            ; mov r10, QWORD INT_TAG as i64
                            ; mov [rbx + dreg(z)], r10
                            ; mov [rbx + dreg(d2)], rax
                            ; jmp => labels[ip + 3]
                        );
                    }
                    None => dynasm!(ops ; jmp => done_ai),
                }
                dynasm!(ops ; => f64_path);
                load_tonum_xmm(&mut ops, a, 0, bail);
                emit_add_int_f64(&mut ops, imm, upd);
                store_xmm(&mut ops, dst);
                dynasm!(ops ; => done_ai);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Neg { dst, a } => {
                // JS unary minus flips the IEEE-754 sign bit. Subtracting from
                // +0 would incorrectly turn `-(+0)` into +0, so share the exact
                // region-memory sequence and bail before effects on non-number.
                load_tonum_xmm(&mut ops, a, 1, bail);
                dynasm!(ops
                    ; mov rax, QWORD (1u64 << 63) as i64
                    ; movq xmm0, rax
                    ; xorpd xmm0, xmm1
                );
                store_xmm(&mut ops, dst);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::BitNot { dst, a } => {
                // `~a`: fast inline ToInt32 + `not eax` + box; pure helper for
                // non-i32 doubles, null, undefined, bool, and string primitives;
                // bails cleanly for BigInt / Symbol / Object.
                let slow = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                let helper = crate::vm::jit_bit_not_slow as *const () as usize;
                load_toint32(&mut ops, a, slow);
                dynasm!(ops ; not eax);
                box_eax(&mut ops, dst);
                dynasm!(ops
                    ; jmp => done
                    ; => slow
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(a)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                    ; => done
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ToNum { dst, a } => {
                // `+a`: numbers (Int or Double — top16 outside 0x7FFA..=0x7FFD)
                // pass straight through unchanged; pure helper converts null,
                // undefined, bool, and string; bails cleanly for BigInt / Symbol
                // / Object.
                let slow = ops.new_dynamic_label();
                let done = ops.new_dynamic_label();
                let helper = crate::vm::jit_to_num_slow as *const () as usize;
                dynasm!(ops
                    ; mov rax, [rbx + dreg(a)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; sub r10d, (INT_TAG_HI + 1) as i32
                    ; cmp r10d, 3
                    ; jbe => slow
                    ; jmp => done
                    ; => slow
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(a)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; => done
                    ; mov [rbx + dreg(dst)], rax
                );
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
                // An operand off the inline path (a BigInt, NaN/±Inf, a double
                // past 2^63, a non-number) asks `jit_bitwise_slow`, which
                // answers two Numbers or two BigInts and declines the rest
                // into the bail. `decode`'s `big & 0xffffn` bailed once per
                // call and left the call's loop to the interpreter.
                let use_slow = tierc_bitwise_slow_enabled();
                let slow = if use_slow { ops.new_dynamic_label() } else { bail };
                let done_b = ops.new_dynamic_label();
                // An operand the previous `LoadInt` set is its constant, with
                // no load or conversion (`x | 0`, `i & 15`, `h >>> 0`).
                match (prev_load_int(ip, a).filter(|_| a != b), prev_load_int(ip, b).filter(|_| a != b)) {
                    (_, Some(cb)) => {
                        load_toint32(&mut ops, a, slow);
                        dynasm!(ops ; mov ecx, cb); // eax = a, ecx = b
                    }
                    (Some(ca), None) => {
                        load_toint32(&mut ops, b, slow);
                        dynasm!(ops ; mov ecx, eax ; mov eax, ca); // eax = a, ecx = b
                    }
                    (None, None) => {
                        load_toint32(&mut ops, a, slow);
                        dynasm!(ops ; mov r8d, eax); // stash a
                        load_toint32(&mut ops, b, slow);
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
                if use_slow {
                    let code = match op {
                        B::And => 0,
                        B::Or => 1,
                        B::Xor => 2,
                        B::Shl => 3,
                        B::Shr => 4,
                        B::Ushr => 5,
                    };
                    let helper = crate::vm::jit_bitwise_slow as *const () as usize;
                    dynasm!(ops
                        ; jmp => done_b
                        ; => slow
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(a)]
                        ; mov r8, [rbx + dreg(b)]
                        ; mov r9d, code
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                }
                dynasm!(ops ; => done_b);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Not { dst, a } => {
                // `!x`: inline Bool, Int, undefined, null; Heap/Double/SmallBigInt
                // delegate to the shared per-function `truthy_stub` (5-byte call).
                let stub = *truthy_stub.get_or_insert_with(|| ops.new_dynamic_label());
                let done_n = ops.new_dynamic_label();
                dynasm!(ops
                    ; mov rax, [rbx + dreg(a)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, (INT_TAG_HI + 1) as i32   // Bool tag 0x7FFA
                    ; jne > not_bool
                    ; xor rax, 1
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => done_n
                    ; not_bool:
                    ; cmp r10d, INT_TAG_HI as i32         // Int tag 0x7FF9
                    ; jne > not_int
                    ; test eax, eax
                    ; sete al
                    ; movzx eax, al
                    ; jmp > box_res
                    ; not_int:
                    ; cmp r10d, 0x7FFC                    // Undefined -> !false = true
                    ; je > ret_one
                    ; mov r8, QWORD crate::value::Value::NULL.bits() as i64
                    ; cmp rax, r8                         // Null -> !false = true
                    ; je > ret_one
                    ; call => stub                        // eax = 0/1 (truthy)
                    ; xor eax, 1
                    ; jmp > box_res
                    ; ret_one:
                    ; mov eax, 1
                    ; box_res:
                    ; mov r8, QWORD BOOL_TAG as i64
                    ; or rax, r8
                    ; mov [rbx + dreg(dst)], rax
                    ; => done_n
                );
            }
            // `dbinop` bails on an operand that is not a number rather than
            // coerce it: no user code, so the receiver cache holds across it.
            Instr::Sub { dst, a, b } => {
                dbinop(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    dst,
                    a,
                    b,
                    DOp::Sub,
                    int_hint,
                    trunc_arith[ip],
                    arith_fb_at(ip),
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::Mul { dst, a, b } => {
                // An Int product of two Ints is an Int (`dbinop`'s int path,
                // with its overflow and -0 checks); anything else is f64.
                dbinop(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    dst,
                    a,
                    b,
                    DOp::Mul,
                    int_hint,
                    false,
                    arith_fb_at(ip),
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::Div { dst, a, b } => {
                // Always f64 — JS `/` has no integer form (mirrors the region arm
                // and the interpreter).
                dbinop(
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
                );
                rc_pending = FcEffect::Write(dst);
            }
            Instr::Mod { dst, a, b } => {
                let fb = if arith_fb_base != 0 { arith_fb_base + ip as u64 } else { 0 };
                emit_mod(&mut ops, dst, a, b, prev_load_int(ip, b), Some(fb), bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::CheckCoercible { src } => {
                // RequireObjectCoercible is a no-op except for null/undefined.
                // Exit before effects for those two values; the interpreter
                // constructs the exact TypeError at this bytecode.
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
            // Exactly one argument, as admission requires: `String()` and
            // `String(a, b)` are admitted as generic global calls and take the
            // call-IC arm below. Matching them here read the argument
            // register of a zero-argument call, whatever stale value it held,
            // and returned that value once the helper accepted strings.
            Instr::GlobalFn {
                dst,
                op: crate::bytecode::GlobalFn::String,
                callee,
                arg_base,
                argc: 1,
            } => {
                // The helper implements ToString of a tagged Int, a double and
                // a primitive string. Any other value declines before effects and resumes the
                // interpreter at this GlobalFn bytecode, preserving Symbol and
                // observable object-coercion semantics.
                let helper = crate::vm::jit_int_string as *const () as usize;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(arg_base)]
                    ; mov r8, [rbx + dreg(callee)]
                    ; mov rax, QWORD helper as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    // 0..9 and 10..99 return permanently pinned single-char /
                    // pad2 strings without a safe point or allocation. Every
                    // allocated result has an index above the pinned prefix,
                    // so only that branch can have moved the version/IC bases.
                    let no_alloc = ops.new_dynamic_label();
                    dynasm!(ops
                        ; cmp eax, crate::heap::INTERN_PINNED_END as i32
                        ; jbe => no_alloc
                    );
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                    dynasm!(ops ; => no_alloc);
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Add { dst, a, b } => {
                // Int+Int fast path, then f64, then the `jit_concat` fallback
                // (string concat / coercion — the interpreter's `add_values`),
                // which may allocate / run user code ⇒ refetch r13/r14 when
                // has_prop. (Copied from the region Add arm.) A truncation-only
                // result (`trunc_arith`) wraps: no overflow branch, no double.
                let slow = ops.new_dynamic_label();
                let f64_path = ops.new_dynamic_label();
                let done_a = ops.new_dynamic_label();
                let fb = arith_fb_at(ip);
                // An overflow skips the feedback check (`dbinop`'s rule).
                let ovf = match fb {
                    ArithFb::None => None,
                    ArithFb::Notify { .. } => Some(ops.new_dynamic_label()),
                };
                let past_check = ops.new_dynamic_label();
                if int_hint {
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
                        dynasm!(ops ; jo => ovf.unwrap_or(f64_path));
                    }
                    box_eax(&mut ops, dst);
                    match fuse_or.get(&ip).copied() {
                        Some((z, d2)) => {
                            // B267: the `| 0` of a wrapped Int is the identity.
                            dynasm!(ops
                                ; mov r10, QWORD INT_TAG as i64
                                ; mov [rbx + dreg(z)], r10
                                ; mov [rbx + dreg(d2)], rax
                                ; jmp => labels[ip + 3]
                            );
                        }
                        None => dynasm!(ops ; jmp => done_a),
                    }
                    if let Some(ovf) = ovf {
                        dynasm!(ops ; => ovf);
                        load_num_xmm(&mut ops, a, 0, slow);
                        load_num_xmm(&mut ops, b, 1, slow);
                        dynasm!(ops ; jmp => past_check);
                    }
                }
                dynasm!(ops ; => f64_path);
                load_num_xmm(&mut ops, a, 0, slow);
                load_num_xmm(&mut ops, b, 1, slow);
                let first = emit_arith_fb_check(&mut ops, fb);
                if arith_fb_base != 0 && matches!(fb, ArithFb::None) {
                    let fb_addr = (arith_fb_base + ip as u64) as i64;
                    dynasm!(ops
                        ; mov r11, QWORD fb_addr
                        ; or BYTE [r11], crate::codegen::ARITH_FB_DOUBLE as i8
                    );
                }
                dynasm!(ops ; => past_check ; addsd xmm0, xmm1);
                store_xmm(&mut ops, dst);
                dynasm!(ops ; jmp => done_a);
                emit_arith_fb_stub(&mut ops, fb, first, f64_path);
                dynasm!(ops ; => slow);
                if arith_fb_base != 0 {
                    let fb_addr = (arith_fb_base + ip as u64) as i64;
                    dynasm!(ops
                        ; mov r11, QWORD fb_addr
                        ; or BYTE [r11], crate::codegen::ARITH_FB_OTHER as i8
                    );
                }
                emit_concat_memo_fast(&mut ops, dst, a, b, done_a);
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]
                    ; mov r8, [rbx + dreg(b)]
                    ; mov rax, QWORD heap.concat as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                dynasm!(ops ; => done_a);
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
                if matches!(cmp, Cmp::Eq | Cmp::Ne) && super::emit_misc::poly_eq_fast_enabled() {
                    let is_ne = matches!(cmp, Cmp::Ne);
                    let stub = *eq_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(a)]
                        ; mov rcx, [rbx + dreg(b)]
                        ; mov rdx, rax
                        ; shr rdx, 48
                        ; sub edx, TAG_LO as i32
                        ; cmp rax, rcx
                        ; jne > diff
                        ; cmp edx, (TAG_HI - TAG_LO) as i32
                        ; jbe > is_eq
                        ; call => stub
                        ; jmp > from_stub
                        ; diff:
                        ; cmp edx, (TAG_HI - TAG_LO) as i32
                        ; ja > do_stub
                        ; mov r8, rcx
                        ; shr r8, 48
                        ; sub r8d, TAG_LO as i32
                        ; cmp r8d, (TAG_HI - TAG_LO) as i32
                        ; ja > do_stub
                        ; and edx, r8d
                        ; test dl, 4                          // both == TAG_HEAP_HI - TAG_LO (4)?
                        ; jz > is_ne_lbl
                        ; do_stub:
                        ; call => stub
                        ; from_stub:
                    );
                    if is_ne {
                        dynasm!(ops ; xor eax, 1);
                    }
                    dynasm!(ops
                        ; jmp > box_res
                        ; is_eq:
                        ; mov eax, (!is_ne) as i32
                        ; jmp > box_res
                        ; is_ne_lbl:
                        ; mov eax, is_ne as i32
                        ; box_res:
                        ; mov r8, QWORD BOOL_TAG as i64
                        ; or rax, r8
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((iff, tgt)) = cmp_branch_pair(ip, dst) {
                        let t = labels[tgt as usize];
                        let ft = labels[ip + 2];
                        dynasm!(ops ; test al, 1);
                        if iff {
                            dynasm!(ops ; jz => t ; jmp => ft);
                        } else {
                            dynasm!(ops ; jnz => t ; jmp => ft);
                        }
                    }
                } else {
                    // B118: Int+Int compare feeding the NEXT ip's JumpIf branches on
                    // flags (bool still stored); non-Int falls through to the
                    // unchanged generic sequence below.
                    if let Some((iff, tgt)) = cmp_branch_pair(ip, dst) {
                        let t = labels[tgt as usize];
                        let ft = labels[ip + 2];
                        match cmp_const_operand(ip, a, b, cmp) {
                            Some((reg, imm, c)) => crate::codegen::emit_misc::emit_fused_cmp_imm_branch_head(
                                &mut ops, dst, reg, imm, c, iff, t, ft,
                            ),
                            None => emit_fused_cmp_branch_head(&mut ops, dst, a, b, cmp, iff, t, ft),
                        }
                    }
                    match cmp {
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
                        // The append cursor's proof is of a body with no helper call.
                        _ => dcmp(&mut ops, ip, bail, epilogue, dst, a, b, cmp, str_append_cursor.is_none()),
                    }
                }
            }
            Instr::Jump { target } => {
                // Count hot loop back-edges toward Tier O tier-up (scaled 1/64
                // of an entry so a single-entry hot loop tiers up after ~16K
                // iterations with warm ICs while cold loops stay unaffected).
                if (target as usize) <= ip && heap.opt_tier_up != 0 && str_append_cursor.is_none() {
                    let skip_tu = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, QWORD heap.opt_tier_up as i64
                        ; sub DWORD [rax], 1
                        ; jg => skip_tu
                        ; mov rcx, rdi
                        ; mov edx, func_id as i32
                        ; mov rax, QWORD crate::vm::jit_opt_tier_up as *const () as i64
                        ; call rax
                        ; => skip_tu
                    );
                }
                // A back-edge is the interpreter's GC safe point; here it is
                // one when a collection is requested (`jit_loop_gc_poll`), as
                // in a loop region. Not in a body whose string-append cursor
                // proof is of a loop with no helper call (nothing there
                // allocates, so nothing it does requests a collection).
                if (target as usize) <= ip
                    && str_append_cursor.is_none()
                    && crate::codegen::loop_gc_poll_enabled()
                    && crate::codegen::loop_needs_gc_poll(&proto.code, target as usize, ip)
                {
                    use crate::vm::host_api::JIT_LOOP_POLL_OFFSET;
                    let poll = ops.new_dynamic_label();
                    let t = labels[target as usize];
                    dynasm!(ops
                        ; cmp DWORD [rdi + JIT_LOOP_POLL_OFFSET as i32], 0
                        ; jne => poll
                        ; jmp => t
                        ; => poll
                        ; mov rcx, rdi
                        ; mov rax, QWORD crate::vm::jit_loop_gc_poll as *const () as i64
                        ; call rax
                    );
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                }
                dynasm!(ops ; jmp => labels[target as usize]);
            }
            Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
                // Int/Bool/undefined/null branch inline; Heap/Double/SmallBigInt
                // delegate to the shared per-function `truthy_stub` (5-byte call).
                let if_false = matches!(proto.code[ip], Instr::JumpIfFalse { .. });
                let t = labels[target as usize];
                let stub = *truthy_stub.get_or_insert_with(|| ops.new_dynamic_label());
                let done_j = ops.new_dynamic_label();
                let is_false = if if_false { t } else { done_j };
                dynasm!(ops
                    ; mov rax, [rbx + dreg(cond)]
                    ; mov r10, rax
                    ; shr r10, 48
                    ; cmp r10d, INT_TAG_HI as i32          // Int
                    ; je > testit
                    ; cmp r10d, (INT_TAG_HI + 1) as i32    // Bool
                    ; je > testit
                    ; cmp r10d, 0x7FFC                     // Undefined -> false
                    ; je => is_false
                    ; mov r8, QWORD crate::value::Value::NULL.bits() as i64
                    ; cmp rax, r8                          // Null -> false
                    ; je => is_false
                    ; call => stub                         // eax = 0/1
                    ; testit:
                    ; test eax, eax
                );
                if if_false {
                    dynasm!(ops ; jz => t);
                } else {
                    dynasm!(ops ; jnz => t);
                }
                dynasm!(ops ; => done_j);
            }
            Instr::JumpIfNotLt { a, b, target } => {
                djump_if_not_cmp(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    a,
                    b,
                    Cmp::Lt,
                    labels[target as usize],
                    str_append_cursor.is_none(),
                );
            }
            Instr::JumpIfNotLe { a, b, target } => {
                djump_if_not_cmp(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    a,
                    b,
                    Cmp::Le,
                    labels[target as usize],
                    str_append_cursor.is_none(),
                );
            }
            Instr::GetIndex { dst, obj, key } => {
                // A present dense element first, through the array mirror.
                let done = ops.new_dynamic_label();
                emit_arr_mirror_get(&mut ops, dst, obj, key, done);
                // Then a typed array this register held before.
                if let Some(slot) = ta_slot_of(obj) {
                    emit_ta_cache_get(&mut ops, slot, dst, obj, key, ta_read_stub, bail, done, ta_note(ip));
                }
                // Generic element read `a[i]`: probe `keyed_slot_memo` inline in
                // x86-64 for string-keyed plain objects before tail-jumping to
                // `jit_get_index`. No alloc / no user code → no re-fetch.
                if meter.is_none() {
                    let stub = *keyed_get_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    let slow = ops.new_dynamic_label();
                    let declined = if index_full(ip) { slow } else { bail };
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(obj)]          // array/object bits
                        ; mov r8, [rbx + dreg(key)]           // index/key bits
                        ; call => stub
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => declined
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if index_full(ip) {
                        dynasm!(ops ; jmp => done ; => slow);
                        emit_region_call_ic(
                            &mut ops,
                            ip,
                            bail,
                            epilogue,
                            crate::vm::jit_opt_index_full as *const () as usize,
                            ((func_id as u64) << 32) | ip as u64,
                            obj as u64 | (key as u64) << 16,
                            0,
                            dst,
                            refetch,
                            None,
                        );
                    }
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
                    );
                }
                if !index_full(ip) {
                    let out = index_counted
                        .then(|| index_bail_exit(&mut ops, &mut index_bails, epilogue))
                        .unwrap_or(epilogue);
                    emit_region_bail(&mut ops, ip, bail, out);
                }
                dynasm!(ops ; => done);
            }
            Instr::TypeOf { dst, a } => {
                // `typeof v` → a heap string (jit_typeof). Total (no deopt). The
                // downstream `=== "number"` compares by CONTENT (region_poly_eq
                // slow strict_eq), so a fresh alloc is correct. ALLOCATES ⇒
                // refetch r13/r14 after the store when has_prop.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]            // value bits
                    ; mov rax, QWORD heap.typeof_str as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
            }
            Instr::TypeOfIs { dst, a, code, neg } => {
                // Fused typeof compare — the region arm verbatim. PURE (no
                // alloc, no user code, total), so unlike `TypeOf` above it owes
                // no refetch. Non-heap tags answer inline; heap values call
                // `jit_typeof_is` (`emit_typeof_is`).
                emit_typeof_is(&mut ops, dst, a, code, neg, heap.typeof_is);
            }
            Instr::TypeOfSame { dst, a, b, neg } => {
                emit_typeof_same(&mut ops, dst, a, b, neg, heap.typeof_same);
            }
            Instr::IsArray {
                dst,
                a,
                callee,
                this_v,
            } => {
                // `Array.isArray(v)` → Bool bits via per-function inline
                // mirror stub (handles primitives, dense Arrays, shaped Objects,
                // Strings, Functions, Class instances with zero FFI call; falls
                // back to `heap.is_array` for Proxies / non-dense Arrays / DICT).
                let stub = *is_array_stub.get_or_insert_with(|| ops.new_dynamic_label());
                dynasm!(ops
                    ; mov rdx, [rbx + dreg(a)]            // value bits
                    ; mov r8, [rbx + dreg(callee)]        // captured callee bits
                    ; mov r9, [rbx + dreg(this_v)]        // captured receiver bits
                    ; call => stub
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; mov [rbx + dreg(dst)], rax
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ArgsObject { kind, f, .. } => {
                emit_args_list_check(&mut ops, kind, dreg(f), bail);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::LenOf { dst, obj } => {
                // For-in key-snapshot / array / string length. Pure, total — no
                // deopt, no alloc, no refetch.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(obj)]          // obj bits
                    ; mov rax, QWORD heap.len_of as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax
                );
            }
            Instr::ForInKeys { dst, obj } => {
                // Materialise the for-in key snapshot Array (jit_forin_keys).
                // ALLOCATES ⇒ refetch r13/r14 after the store when has_prop. A
                // Proxy trap / coercion throw → CALL_THREW → unwind (no redo).
                // Sentinel checks BEFORE the store (side-effect-free at bail).
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(obj)]          // obj bits
                    ; mov rax, QWORD heap.forin_keys as i64
                    ; call rax
                    ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ForInLive { dst, obj, key, recv } => {
                // Per-op for-in liveness (jit_forin_live → Vm::forin_live). Never
                // deopts. Can run a Proxy `has` trap (user code) ⇒ refetch r13/r14
                // after the store when has_prop. (Copied from the region arm.)
                // The list of the receiver's layout is answered in place.
                let (slow, yes, done) = (ops.new_dynamic_label(), ops.new_dynamic_label(), ops.new_dynamic_label());
                dynasm!(ops
                    ; mov ecx, [rbx + dreg(obj)]
                    ; cmp ecx, [rdi + crate::vm::host_api::JIT_ARR_MIRROR_LEN_OFFSET as i32]
                    ; jae => slow
                    ; shl rcx, 4
                    ; add rcx, [rdi + crate::vm::host_api::JIT_ARR_MIRROR_RAW_OFFSET as i32]
                    ; mov r9, [rcx]
                    ; test r9, r9
                    ; jz => slow
                );
                emit_forin_shared_live(&mut ops, recv, slow, yes, slow);
                dynasm!(ops
                    ; => yes
                    ; mov rax, QWORD Value::TRUE.bits() as i64
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => done
                    ; => slow
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(obj)]          // obj bits
                    ; mov r8, [rbx + dreg(key)]           // key bits
                    ; mov r9, [rbx + dreg(recv)]          // receiver bits
                    ; mov rax, QWORD heap.forin_live as i64
                    ; call rax
                    ; mov [rbx + dreg(dst)], rax          // Bool Value bits
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                dynasm!(ops ; => done);
            }
            Instr::GetProp { dst, obj, name } if !py && tierc_private_name(proto, name) => {
                // `o.#x`: the field where it lies (`PrivLane`), else
                // `jit_private_prop_ic` op 0 (no inline-cache way ever holds
                // a private name). The site stays reserved.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let lane_done = ops.new_dynamic_label();
                if let Some((lane, layout)) = heap
                    .priv_lanes
                    .filter(|_| meter.is_none())
                    .and_then(|p| p.field(ip).map(|l| (l, &p.layout)))
                {
                    let slow = ops.new_dynamic_label();
                    emit_priv_lane(&mut ops, lane, layout, obj, Some(dst), None, slow, lane_done);
                    dynasm!(ops ; => slow);
                }
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_private_prop_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | (name as u64) << 32,
                    0,
                    dst,
                    refetch,
                    None,
                );
                dynasm!(ops ; => lane_done);
                ic_site += 1;
            }
            Instr::SetProp { obj, name, val, .. } if !py && tierc_private_name(proto, name) => {
                // A private field initializer's add, or an update's write of
                // a field already there: op 2.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let lane_done = ops.new_dynamic_label();
                if let Some((lane, layout)) = heap
                    .priv_lanes
                    .filter(|_| meter.is_none())
                    .and_then(|p| p.field(ip).map(|l| (l, &p.layout)))
                {
                    let slow = ops.new_dynamic_label();
                    emit_priv_lane(&mut ops, lane, layout, obj, None, Some(val), slow, lane_done);
                    dynasm!(ops ; => slow);
                }
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_private_prop_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | (val as u64) << 16 | (name as u64) << 32 | 2u64 << 56,
                    0,
                    val,
                    refetch,
                    None,
                );
                dynasm!(ops ; => lane_done);
                ic_site += 1;
            }
            Instr::SetPrivate { obj, name, val } if !py => {
                // `o.#x = v`: the field written where it lies for a value
                // that is not a heap reference (`PrivLane`), else op 1.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let lane_done = ops.new_dynamic_label();
                if let Some((lane, layout)) = heap
                    .priv_lanes
                    .filter(|_| meter.is_none())
                    .and_then(|p| p.field(ip).map(|l| (l, &p.layout)))
                {
                    let slow = ops.new_dynamic_label();
                    emit_priv_lane(&mut ops, lane, layout, obj, None, Some(val), slow, lane_done);
                    dynasm!(ops ; => slow);
                }
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_private_prop_ic as *const () as usize,
                    packed_fip,
                    obj as u64 | (val as u64) << 16 | (name as u64) << 32 | 1u64 << 56,
                    0,
                    val,
                    refetch,
                    None,
                );
                dynasm!(ops ; => lane_done);
            }
            Instr::GetProp { dst, obj, name } => {
                // 8-way inline cache (call-free on hit), then the miss helper,
                // then the PROP_VIA_IC slow path (accessor / class receiver — may
                // frame-call a getter ⇒ refetch r13/r14 after). Copied from the
                // region GetProp arm, minus the method-inline prefix + TA refetch
                // (Tier C has neither). r13/r14 are pinned in the prologue
                // (has_prop ⇒ refetch_pinned). See `IcEntry` for the layout.
                let off = (ic_site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
                let packed = ((heap.func_id as u64) << 32) | name as u64;
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                // The probe owns its own internal labels (`probe`/`next`/`hit`/`hop`);
                // only the two shared with the miss path survive here. `miss` went
                // with them -- it was reached solely by a `jmp` to the instruction
                // after it.
                let cont = ops.new_dynamic_label();
                let miss_lbl = ops.new_dynamic_label();
                // B114: accessor-way dispatch target (as the region arm),
                // SITE-GATED exactly as there.
                let site_emit = ic_emit
                    .get((ic_site - heap.ic_base_idx) as usize)
                    .copied()
                    .unwrap_or_default();
                let acc = site_emit.acc.then(|| ops.new_dynamic_label());
                if let Some(lane) = class_read.get(&ip) {
                    emit_class_read_get(&mut ops, obj, dst, lane, cont);
                }
                if let Some(&(shape, slot)) = prop_shape.get(&ip) {
                    if let Some(k) = rc.find(obj, shape) {
                        emit_recv_cached_get(&mut ops, rc_off + 8 * k as i32, dst, slot, cont);
                    }
                    let est = rc.establish(obj, shape).map(|k| rc_off + 8 * k as i32);
                    let zero: Vec<i32> = rc.live().map(|k| rc_off + 8 * k as i32).collect();
                    emit_prop_shape_get(&mut ops, obj, dst, shape, slot, cont, est, &zero);
                    rc_pending = FcEffect::Write(dst);
                }
                // An accessor the site's cache keys by the receiver's shape
                // (`AccLane`): its guards inline, the getter through its helper.
                let acc_lane = heap
                    .acc_lanes
                    .and_then(|p| p.get(&ip))
                    .filter(|l| meter.is_none() && l.name == name);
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
                // A class getter (`q.size`): looked up by `jit_getter_callee`
                // and called natively by the arm that names its fid, with the
                // receiver as `this` and no arguments, as the class-method
                // lane calls a method. A lookup that declines and a getter no
                // arm names take the probe and the helpers below.
                if let Some(site) = cross_plan
                    .get(&ip)
                    .copied()
                    .filter(|site| do_cross3 && site.class_getter && !site.cross3.is_empty())
                {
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
                            refetch.is_some(),
                            None,
                        );
                    }
                    dynasm!(ops ; => lookup_miss);
                }
                // A dense Array's length through its array mirror, ahead of the
                // eight-way probe it always misses and the helper after it.
                let is_length = crate::codegen::quick_len_enabled()
                    && proto
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|s| s == "length");
                if is_length && crate::codegen::arr_len_mirror_enabled() {
                    emit_arr_mirror_len(&mut ops, obj, dst, cont);
                }
                if !is_length && meter.is_none() {
                    if let Some(prop_name) = proto.string_constants.get(name as usize) {
                        if prop_name == "charCodeAt" {
                            super::emit_misc::emit_inline_str_prop_char_code_at(
                                &mut ops, obj, dst, cont,
                            );
                        } else if !prop_shape.contains_key(&ip) && heap.str_proto_ver != u32::MAX {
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
                        // An Array receiver's method, as a string's above (a name
                        // both prototypes have gets both reads). A site that has
                        // seen shaped objects keeps its probe first and gets this
                        // read at the head of its miss block (`arr_proto` below).
                        if !prop_shape.contains_key(&ip) && heap.arr_proto_ver != u32::MAX {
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
                        if prop_name == "size" && !prop_shape.contains_key(&ip) {
                            super::inline::emit_coll_size_reg(&mut ops, &heap, obj, dst, cont);
                        }
                        if !prop_shape.contains_key(&ip) {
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
                }
                if !is_length && meter.is_none() {
                    if let Some(prop_name) = proto.string_constants.get(name as usize) {
                        let fn_stub = match prop_name.as_str() {
                            "call" => Some(
                                *fn_get_call_stub.get_or_insert_with(|| ops.new_dynamic_label()),
                            ),
                            "apply" => Some(
                                *fn_get_apply_stub.get_or_insert_with(|| ops.new_dynamic_label()),
                            ),
                            _ => None,
                        };
                        if let Some(stub) = fn_stub {
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; call => stub
                                ; .bytes crate::codegen::CMP_DEOPT
                                ; je > fn_call_get_miss
                                ; mov [rbx + dreg(dst)], rax
                                ; jmp => cont
                                ; fn_call_get_miss:
                            );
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
                // Outline the cold miss / slow / accessor / refetch tail to
                // the end of the function so hot IC hits never skip across
                // ~300 bytes of cold code in L1i.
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
                // An Array receiver's method (`emit_inline_arr_proto_prop`) at
                // a site that has seen shaped objects: the live slot of
                // `%Array.prototype%` this name is read from, at the head of
                // the miss block. (A site that has not got the read ahead of
                // its probe, above.)
                let arr_proto = (meter.is_none()
                    && heap.arr_proto_ver != u32::MAX
                    && prop_shape.contains_key(&ip))
                .then(|| proto.string_constants.get(name as usize))
                    .flatten()
                    .and_then(|n| super::emit_misc::arr_proto_fast_index(n))
                    .map(|k| heap.arr_proto_slot_ptrs[k])
                    .filter(|&slot_ptr| slot_ptr != 0);
                let kind_proto = (meter.is_none() && prop_shape.contains_key(&ip))
                    .then(|| proto.string_constants.get(name as usize))
                    .flatten()
                    .and_then(|n| super::emit_misc::kind_proto_fast_index(n))
                    .filter(|&k| {
                        super::emit_misc::kind_proto_has_arms(
                            k,
                            &heap.kind_proto_vers,
                            &heap.kind_proto_slot_ptrs,
                        )
                    });
                deferred_prop_cold.push(DeferredPropCold::Get {
                    miss_lbl,
                    cont,
                    bail,
                    acc,
                    acc_lane_join,
                    quick_len: is_length,
                    arr_proto,
                    kind_proto,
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
                // 8-way inline cache, CALL-FREE on hit. The region arm verbatim,
                // minus the setter-inline prefix and the TA refetch. Unlike
                // GetProp the helper only ever fills OWN ways here (identity +
                // receiver version fully guard an own writable data slot: any
                // redefinition / freeze / delete / proto change bumps the
                // version), so the probe has no hop chain to walk.
                let off = (ic_site as usize * JIT_IC_WAYS * JIT_IC_STRIDE) as i32;
                let packed = ((heap.func_id as u64) << 32) | name as u64;
                let packed_fip = ((heap.func_id as u64) << 32) | ip as u64;
                let cont = ops.new_dynamic_label();
                // B114: accessor-way dispatch target (as the region arm),
                // SITE-GATED exactly as there.
                let site_emit = ic_emit
                    .get((ic_site - heap.ic_base_idx) as usize)
                    .copied()
                    .unwrap_or_default();
                let acc = site_emit.acc.then(|| ops.new_dynamic_label());
                if let Some(&(shape, slot)) = prop_shape.get(&ip) {
                    if let Some(k) = rc.find(obj, shape) {
                        emit_recv_cached_set(
                            &mut ops,
                            rc_off + 8 * k as i32,
                            obj,
                            val,
                            slot,
                            heap.inline_store_lane_ok,
                            cont,
                        );
                    }
                    let est = rc.establish(obj, shape).map(|k| rc_off + 8 * k as i32);
                    let zero: Vec<i32> = rc.live().map(|k| rc_off + 8 * k as i32).collect();
                    emit_prop_shape_set(
                        &mut ops,
                        obj,
                        val,
                        shape,
                        slot,
                        heap.inline_store_lane_ok,
                        cont,
                        est,
                        &zero,
                    );
                    rc_pending = FcEffect::None;
                }
                // A setter the site's cache keys by the receiver's shape
                // (`AccLane`), as the GetProp arm's getter lane.
                let acc_lane = heap
                    .acc_lanes
                    .and_then(|p| p.get(&ip))
                    .filter(|l| meter.is_none() && l.name == name);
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
                    let (full_lbl, dict_lbl) = *mega_set_stubs
                        .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()));
                    if site_emit.direct_miss {
                        full_lbl
                    } else {
                        dict_lbl
                    }
                });
                let dyn_setter = (can_cross3_dyn && mega_target.is_some())
                    .then(|| *cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label()));
                deferred_prop_cold.push(DeferredPropCold::Set {
                    miss_lbl,
                    cont,
                    bail,
                    acc,
                    acc_lane_join,
                    mega_target,
                    dyn_setter,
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
            Instr::CallMethod {
                dst,
                obj,
                name,
                arg_base,
                argc,
            } => {
                // The intrinsic set (mem_can_compile gated) — the region path's
                // dedicated pure win64 helpers, minus its pin fast paths (Tier C
                // has no pins). Every helper here takes receiver + arg bits and
                // returns result bits or the deopt sentinel; none runs user code.
                // substring/slice does allocate its result and therefore
                // re-fetches the versions pointer explicitly below.
                let key = proto.string_constants[name as usize].as_str();
                let substring_arity_ok = argc == 2 || (argc == 1 && substring1_intrinsic_enabled());
                // A dedicated lane is chosen by the method's NAME, and a user
                // method may share it (a queue's `push`, a cache's `get`): its
                // helper declines before any effect and the call takes the
                // general route below (`general`), as the final arm's does,
                // rather than bailing the whole body to the interpreter on
                // every such call.
                let general = ops.new_dynamic_label();
                let mut lane = false;
                // `Math.random()`'s arm serves its call whole; every other
                // name goes on to the user-method lanes below.
                let mut user_lanes = true;
                if key == "random" && argc == 0 && tierc_random_method_enabled() {
                    user_lanes = false;
                    // Unlike arithmetic Math intrinsics, `Math.random()` must
                    // observe an own-property replacement. Route through the
                    // interpreter's live method IC and generic call protocol;
                    // a user function/native runs to completion, while an
                    // accessor/proxy/exotic receiver deopts before effects.
                    let packed_fip = ((func_id as u64) << 32) | ip as u64;
                    let packed_args =
                        ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64;
                    if let Some(plan) = method_plan.get(&ip) {
                        // Exact own-data receiver/callee guards precede a
                        // closed typed schedule. Global writes stay buffered
                        // until every live tag/range/route/depth guard passes;
                        // the terminal stores cannot deopt or call a helper.
                        emit_inline_method_call(
                            &mut ops,
                            ip,
                            epilogue,
                            leaf_flag_off,
                            plan,
                            obj,
                            arg_base,
                            argc,
                            dst,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            refetch,
                            None,
                            None,
                        );
                    } else {
                        emit_tierc_general_method(
                            &mut ops,
                            ip,
                            bail,
                            epilogue,
                            heap.call_method_ic,
                            packed_fip,
                            packed_args,
                            argc,
                            dst,
                            arg_base,
                            refetch,
                            method_own_slot_direct
                                && !cross_plan.get(&ip).is_some_and(|site| site.class_method),
                        );
                    }
                } else if matches!(key, "toUpperCase" | "toLowerCase")
                    && argc == 0
                    && tierc_string_upper_enabled()
                {
                    let helper = if key == "toUpperCase" {
                        heap.str_upper_case
                    } else {
                        heap.str_lower_case
                    };
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // primitive-string receiver bits
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general                          // live prototype/realm mismatch
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // Case mapping allocates the result and can grow the heap's
                    // parallel versions table. It cannot run user code or grow
                    // the IC table, so only r13 needs re-deriving.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, None);
                    }
                    lane = true;
                } else if tierc_coll_mutate_enabled()
                    && matches!(
                        (key, argc),
                        ("set", 2) | ("clear", 0) | ("add", 1) | ("delete", 1)
                    )
                {
                    // The region arm's ops: 0 = Map.set, 1 = Map.clear,
                    // 2 = Set.add, 3 = Map.delete, retried as 4 = Set.delete
                    // when the helper's kind proof rejects a Set.
                    let op: i32 = match key {
                        "set" => 0,
                        "clear" => 1,
                        "add" => 2,
                        _ => 3,
                    };
                    let load_args = |ops: &mut crate::codegen::X64Asm| match argc {
                        2 => dynasm!(ops
                            ; mov r8, [rbx + dreg(arg_base)]
                            ; mov r9, [rbx + dreg(arg_base + 1)]
                        ),
                        1 => dynasm!(ops
                            ; mov r8, [rbx + dreg(arg_base)]
                            ; xor r9d, r9d
                        ),
                        _ => dynasm!(ops
                            ; xor r8d, r8d
                            ; xor r9d, r9d
                        ),
                    };
                    let mutate_done = ops.new_dynamic_label();
                    emit_guard_hot_mirror_clear(&mut ops, dreg(obj), general);
                    load_args(&mut ops);
                    dynasm!(ops
                        ; mov QWORD [rsp + 32], op
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // collection receiver bits
                        ; mov rax, QWORD heap.coll_mutate as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; jne => mutate_done
                    );
                    if op == 3 {
                        load_args(&mut ops);
                        dynasm!(ops
                            ; mov QWORD [rsp + 32], 4
                            ; mov rcx, rdi
                            ; mov rdx, [rbx + dreg(obj)]
                            ; mov rax, QWORD heap.coll_mutate as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general                      // own/proto/realm override
                        );
                    } else {
                        dynasm!(ops ; jmp => general);           // own/proto/realm override
                    }
                    dynasm!(ops
                        ; => mutate_done
                        ; mov [rbx + dreg(dst)], rax
                    );
                    lane = true;
                } else if substring_arity_ok && matches!(key, "substring" | "slice") {
                    // substring/slice: args read from the contiguous window;
                    // mode bit 1 tells the helper the end argument is absent.
                    let mode = (key == "slice") as i32 | (((argc == 1) as i32) << 1);
                    // Whatever the String helper declines (an array's `slice`,
                    // a non-ASCII string) tries `jit_str_method` next.
                    let retry_packed = crate::vm::builtin_lane_packed(key, argc).filter(|_| meter.is_none());
                    let retry = ops.new_dynamic_label();
                    let decline = if retry_packed.is_some() { retry } else { general };
                    emit_guard_hot_mirror_clear_or_str(&mut ops, dreg(obj), general);
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                        ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
                        ; mov r9d, mode
                        ; mov rax, QWORD heap.str_substring as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => decline
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some(packed) = retry_packed {
                        let stored = ops.new_dynamic_label();
                        dynasm!(ops
                            ; jmp => stored
                            ; => retry
                            ; mov rcx, rdi                    // vm
                            ; mov rdx, [rbx + dreg(obj)]      // receiver bits
                            ; lea r8, [rbx + dreg(arg_base)]  // &args[0..argc]
                            ; mov r9d, packed as i32
                            ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                            ; mov [rbx + dreg(dst)], rax
                            ; => stored
                        );
                    }
                    // The result allocation can move the heap versions Vec.
                    // These helpers cannot run user code or compile nested
                    // code, so only r13 (not r14) needs re-deriving.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, None);
                    }
                    lane = true;
                } else if argc >= 1 && matches!(key, "get" | "has") {
                    // Map.get / WeakMap.get (op 0) or unified Map/WeakMap/Set/WeakSet.has (op 3).
                    // (With no argument the key is `undefined`, not what the window holds.)
                    // inline HotMirror::CLEAR guard skips Win64 FFI on JS Objects/class instances.
                    let opsel: i32 = if key == "get" { 0 } else { 3 };
                    emit_guard_hot_mirror_clear(&mut ops, dreg(obj), general);
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov r8, [rbx + dreg(arg_base)]      // key bits
                        ; mov r9d, opsel
                        ; mov rax, QWORD heap.coll_lookup as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    lane = true;
                } else if argc == 1
                    && (matches!(key, "charCodeAt" | "indexOf" | "push")
                        || crate::vm::str_unit_helper(key).is_some())
                {
                    // charCodeAt / indexOf / push / at / charAt — one-arg
                    // dedicated helpers.
                    let helper = match key {
                        "indexOf" => heap.str_index_of,
                        "push" => heap.array_push,
                        "charCodeAt" => heap.char_code_at,
                        _ => crate::vm::str_unit_helper(key).expect("matched above"),
                    };
                    // An array's `indexOf`/`at`, which the String helper
                    // declines, tries `jit_str_method`'s Array half next.
                    let arr_retry = crate::vm::builtin_lane_packed(key, argc)
                        .filter(|p| (p >> 16) & 0xff != 0xff && meter.is_none());
                    let retry = ops.new_dynamic_label();
                    let decline = if arr_retry.is_some() { retry } else { general };
                    let cca_done = (key == "charCodeAt" && meter.is_none())
                        .then(|| ops.new_dynamic_label());
                    if let Some(done_lbl) = cca_done {
                        emit_inline_ascii_char_code_at(&mut ops, dst, obj, arg_base, done_lbl);
                    }
                    if key == "push" {
                        emit_guard_hot_mirror_clear(&mut ops, dreg(obj), general);
                    } else {
                        emit_guard_hot_mirror_clear_or_str(&mut ops, dreg(obj), general);
                    }
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov r8, [rbx + dreg(arg_base)]      // arg0 bits
                        ; mov rax, QWORD helper as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => decline
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some(done_lbl) = cca_done {
                        dynasm!(ops ; => done_lbl);
                    }
                    if let Some(packed) = arr_retry {
                        let ok = ops.new_dynamic_label();
                        dynasm!(ops
                            ; jmp => ok
                            ; => retry
                            ; mov rcx, rdi                    // vm
                            ; mov rdx, [rbx + dreg(obj)]      // receiver bits
                            ; lea r8, [rbx + dreg(arg_base)]  // &args[0..argc]
                            ; mov r9d, packed as i32
                            ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                            ; mov [rbx + dreg(dst)], rax
                        );
                        if refetch_pinned {
                            emit_refetch_pinned(&mut ops, heap.versions_base, None);
                        }
                        dynasm!(ops ; => ok);
                    }
                    lane = true;
                } else if let Some(packed) = crate::vm::builtin_lane_packed(key, argc).filter(|_| meter.is_none()) {
                    // Any other String or Array method of `jit_str_method`'s
                    // sets, called directly past the builtin call chain
                    // (metered bodies keep the helper route for
                    // interpreter-parity charging).
                    emit_guard_hot_mirror_clear_or_str(&mut ops, dreg(obj), general);
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
                        ; mov r9d, packed as i32
                        ; mov rax, QWORD crate::vm::jit_str_method as *const () as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => general
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // A result allocates a Heap slot, whose versions Vec may
                    // move; no user code runs, so only r13 is re-derived.
                    if refetch_pinned {
                        emit_refetch_pinned(&mut ops, heap.versions_base, None);
                    }
                    lane = true;
                } else if key == "match" && argc == 1 && meter.is_none() {
                    emit_guard_hot_mirror_clear_or_str(&mut ops, dreg(obj), general);
                    dynasm!(ops
                        ; mov rcx, rdi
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
                    lane = true;
                }
                // A built-in's lane was chosen by the method's NAME alone, and
                // what it declines is, as often as not, a user method of that
                // name: a cache's `get`, a list's `add`, a queue's `push`. Its
                // decline lands here, on the same lanes a method of any other
                // name gets (the class and megamorphic lanes, the native
                // cross call), and only then on the helper route. It used to
                // go straight to that route, whose every call is a helper
                // call: `acc.add(v)` took 40 ns where `acc.bump(v)`, the same
                // body, took 6.
                let lane_done = lane.then(|| ops.new_dynamic_label());
                if let Some(done) = lane_done {
                    dynasm!(ops ; jmp => done ; => general);
                }
                if user_lanes {
                    // `arr.pop()` on a plain dense Array: `jit_array_pop`, as
                    // the region arm, which declines before any effect; the
                    // route below then serves the call as it always has.
                    let pop_done = (key == "pop" && argc == 0).then(|| {
                        let general = ops.new_dynamic_label();
                        let done = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rcx, rdi                        // vm
                            ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                            ; mov rax, QWORD crate::vm::jit_array_pop as *const () as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                            ; mov [rbx + dreg(dst)], rax
                            ; jmp => done
                            ; => general
                        );
                        done
                    });
                    // `arr.shift()`, `unshift(…)`, `splice(…)`, `reverse()` and
                    // `fill(…)` on a plain dense Array: `jit_array_mutate`, which runs the
                    // dense arm past the builtin call chain or declines, having
                    // done nothing, as `pop` above. Metered bodies keep the
                    // route below (interpreter-parity charging).
                    let mut_done = crate::vm::arr_mutate_op(key, argc).filter(|_| meter.is_none()).map(|op| {
                        let general = ops.new_dynamic_label();
                        let done = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rcx, rdi                        // vm
                            ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                            ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
                            ; mov r9d, (op as i32) | ((argc as i32) << 8)
                            ; mov rax, QWORD crate::vm::jit_array_mutate as *const () as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                            ; mov [rbx + dreg(dst)], rax
                        );
                        // `splice`'s result allocates a Heap slot, which can
                        // move the versions Vec; no user code runs.
                        if refetch_pinned {
                            emit_refetch_pinned(&mut ops, heap.versions_base, None);
                        }
                        dynasm!(ops
                            ; jmp => done
                            ; => general
                        );
                        done
                    });
                    // `view.getUint32(pos, le)` and the other DataView accessors
                    // on a pristine view: the interpreter's own lanes, run from
                    // here (`jit_dv_method_call`). The route below reached them
                    // only after the method cross-call prefixes and the live
                    // method IC had each declined. A decline (not a pristine
                    // DataView, an argument needing coercion, an error to
                    // throw) did nothing, and the route below redoes the call.
                    let fn_call_done = (key == "call" && can_cross3_dyn && argc <= 256).then(|| {
                        let stub =
                            *fn_call_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        let _ = cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        let general = ops.new_dynamic_label();
                        let done = ops.new_dynamic_label();
                        if argc == 0 {
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; xor ecx, ecx
                                ; call => stub
                            );
                        } else {
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; mov rdx, [rbx + dreg(arg_base)]
                                ; lea r8, [rbx + dreg(arg_base + 1)]
                                ; mov ecx, (0x100 | (argc - 1) as i32)
                                ; call => stub
                            );
                        }
                        dynasm!(ops
                            ;; crate::codegen::emit_call_exits(&mut ops, general, bail)
                            ; mov [rbx + dreg(dst)], rax
                            ; jmp => done
                            ; => general
                        );
                        done
                    });
                    let fn_apply_done = (key == "apply" && can_cross3_dyn).then(|| {
                        let guard_stub =
                            *fn_apply_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        let _ = cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                        let general = ops.new_dynamic_label();
                        let done = ops.new_dynamic_label();
                        if argc == 0 {
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; xor ecx, ecx
                                ; call => guard_stub
                            );
                        } else if argc == 1 {
                            dynasm!(ops
                                ; mov rax, [rbx + dreg(obj)]
                                ; mov rdx, [rbx + dreg(arg_base)]
                                ; mov ecx, 0x100
                                ; call => guard_stub
                            );
                        } else {
                            let arr_stub =
                                *fn_apply_arr_stub.get_or_insert_with(|| ops.new_dynamic_label());
                            let is_rest_apply_site =
                                rest_apply_reg.is_some_and(|rreg| rest_apply_site(&proto.code, ip, rreg));
                            if is_rest_apply_site {
                                let rreg = rest_apply_reg.unwrap();
                                let not_tok = ops.new_dynamic_label();
                                let rest_mat = ops.new_dynamic_label();
                                let check_res = ops.new_dynamic_label();
                                dynasm!(ops
                                    ; mov r8, [rbx + dreg(rreg)]
                                    ; mov [rbx + dreg(arg_base + 1)], r8
                                    ; mov r9, r8
                                    ; shr r9, 48
                                    ; cmp r9d, 0x7FF9
                                    ; jne => not_tok
                                    ; mov ecx, r8d
                                    ; and ecx, 0xFF
                                    ; or ecx, 0x100
                                    ; mov r9d, r8d
                                    ; shr r9d, 8
                                    ; mov r8, [rdi + crate::vm::host_api::JIT_REGS_PTR_OFFSET as i32]
                                    ; lea r8, [r8 + r9 * 8]
                                    ; mov rax, [rbx + dreg(obj)]
                                    ; mov rdx, [rbx + dreg(arg_base)]
                                    ; call => guard_stub
                                    ; .bytes crate::codegen::CMP_DEOPT
                                    ; je => rest_mat
                                    ; jmp => check_res
                                    ; => rest_mat
                                    ; mov rcx, rdi
                                    ; mov rdx, rbx
                                    ; mov r8d, rreg as i32
                                    ; mov r9d, (arg_base + 1) as i32
                                    ; mov rax, QWORD crate::vm::jit_materialize_rest_reg as *const () as i64
                                    ; call rax
                                );
                                if refetch_pinned {
                                    emit_refetch_pinned(&mut ops, heap.versions_base, None);
                                }
                                dynasm!(ops
                                    ; jmp => general
                                    ; => not_tok
                                    ; mov rax, [rbx + dreg(obj)]
                                    ; mov rdx, [rbx + dreg(arg_base)]
                                    ; call => arr_stub
                                    ; => check_res
                                );
                            } else {
                                dynasm!(ops
                                    ; mov rax, [rbx + dreg(obj)]
                                    ; mov rdx, [rbx + dreg(arg_base)]
                                    ; mov r8, [rbx + dreg(arg_base + 1)]
                                    ; call => arr_stub
                                );
                            }
                        }
                        dynasm!(ops
                            ;; crate::codegen::emit_call_exits(&mut ops, general, bail)
                            ; mov [rbx + dreg(dst)], rax
                            ; jmp => done
                            ; => general
                        );
                        done
                    });
                    let dv_slot = crate::vm::typedarray::dataview_proto_slot(key)
                        .filter(|_| (1..=3).contains(&argc) && tierc_dv_lane_enabled());
                    let dv_done = dv_slot.map(|slot| {
                        let general = ops.new_dynamic_label();
                        let done = ops.new_dynamic_label();
                        dynasm!(ops
                            ; mov rcx, rdi                        // vm
                            ; mov rdx, [rbx + dreg(obj)]          // receiver bits
                            ; lea r8, [rbx + dreg(arg_base)]      // &args[0..argc]
                            ; mov r9d, (slot as i32) | ((argc as i32) << 8)
                            ; mov rax, QWORD crate::vm::jit_dv_method_call as *const () as i64
                            ; call rax
                            ; .bytes crate::codegen::CMP_DEOPT
                            ; je => general
                            ; mov [rbx + dreg(dst)], rax
                        );
                        // A BigInt getter allocates its result, which can move
                        // the heap's versions Vec; no user code runs.
                        if refetch_pinned {
                            emit_refetch_pinned(&mut ops, heap.versions_base, None);
                        }
                        dynasm!(ops
                            ; jmp => done
                            ; => general
                        );
                        done
                    });
                    // Every remaining name/arity: the same live-IC route as
                    // `random` — a USER function/closure runs to completion
                    // through the method cross-call or generic helper; natives
                    // and accessor/exotic receivers deopt per call. Admission
                    // accepts these only under the closure-make latch: a hot
                    // application method (`getState`) is a user closure, and
                    // blacklisting the whole caller costs far more than a rare
                    // native-name bail.
                    let packed_fip = ((func_id as u64) << 32) | ip as u64;
                    let packed_args =
                        ((name as u64) << 32) | ((obj as u64) << 16) | arg_base as u64;
                    // A leaf class method (`dot(o) { return this.x * o.x … }`)
                    // inlined behind its class-method lane's guards; a receiver
                    // they do not hold for takes the route below, and a bail in
                    // the body re-runs the call in the interpreter.
                    let leaf_done = ops.new_dynamic_label();
                    let class_leaf = leaf_plan
                        .get(&ip)
                        .filter(|lp| lp.class_guard.is_some() || lp.own_method_guard.is_some());
                    if let Some(lp) = class_leaf {
                        let leaf_miss = ops.new_dynamic_label();
                        let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                            mega_prop_stubs
                                .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                                .0
                        });
                        let leaf_kget = (blocks.is_none()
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
                            refetch,
                            None,
                            None,
                            Some((leaf_miss, leaf_done)),
                            leaf_mega,
                            leaf_kget,
                            None,
                        );
                        dynasm!(ops ; => leaf_miss);
                    }
                    // An own data property holding a function (`this.cmp(a, b)`
                    // with `cmp` set in the constructor): the memory region's
                    // CROSS3M lane, the method read through the receiver's hot
                    // mirror at the planned shape and slot and called natively;
                    // any guard miss falls through to the lanes below. The
                    // general route ran the call through the windowed helper,
                    // ten times a plain closure call's instructions.
                    let own_lane = cross_plan
                        .get(&ip)
                        .and_then(|site| site.cross3m)
                        .filter(|_| do_cross3 && tierc_cross3m_enabled());
                    let own_done = ops.new_dynamic_label();
                    if let Some(mp) = own_lane {
                        emit_cross3_method_call(
                            &mut ops,
                            mp,
                            obj,
                            arg_base,
                            dst,
                            proto.reg_count.max(1),
                            c3_off,
                            &heap,
                            bail,
                            own_done,
                            refetch.is_some(),
                            None,
                        );
                    }
                    // A class-method or megamorphic object-method site: monomorphic
                    // `class_read` / `proto_read` guard first, then inline x86-64
                    // `mega_prop_full(r8d = -1)` across `shape_prop_memo` (2-way),
                    // `class_prop_memo`, `es5_proto_memo`, and `dict_prop_memo`,
                    // falling back to `jit_method_callee` only when static cross3
                    // arms exist. Resolved callees run through static cross3 arms
                    // or `cross3_dyn_stub` with ZERO Rust FFI.
                    let mega_method_key_id = if use_mega_prop
                        && can_cross3_dyn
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
                        do_cross3
                            && site.class_method
                            && (!site.cross3.is_empty()
                                || (can_cross3_dyn
                                    && argc <= 255
                                    && (class_read.contains_key(&ip)
                                        || site.proto_read.is_some())))
                    });
                    let has_method_lane = class_lane.is_some() || mega_method_key_id != 0;
                    let class_done = ops.new_dynamic_label();
                    if has_method_lane {
                        let lookup_miss = ops.new_dynamic_label();
                        let have_callee = ops.new_dynamic_label();
                        // Keep monomorphic 1-arm static cross3 inline; polymorphic
                        // 2+ arm sites route straight through per-function `cross3_dyn`
                        // to avoid ~800-1400B of inline arm bloat per site in L1i.
                        let static_arms = class_lane.is_some_and(|s| {
                            !s.cross3.is_empty()
                                && (!(can_cross3_dyn && argc <= 255) || s.cross3.len() <= 1)
                        });
                        let dyn_only = !static_arms;
                        let have_mega = mega_method_key_id != 0;
                        // The method the class-method or prototype-method lane's
                        // guards name (`ClassReadPlan` / `ProtoReadLane`) without
                        // an FFI lookup; a receiver they do not hold for tries
                        // `mega_prop_full` (if available), then `jit_method_callee`
                        // when static cross3 arms exist, or falls straight through
                        // to `emit_tierc_general_method` when `dyn_only`.
                        if let Some(lane) = class_lane.and_then(|_| class_read.get(&ip)) {
                            let guard_miss = if dyn_only && !have_mega {
                                lookup_miss
                            } else {
                                ops.new_dynamic_label()
                            };
                            emit_class_read_guard(&mut ops, obj, lane, guard_miss);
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
                            emit_proto_read_guard(&mut ops, obj, &plane, guard_miss);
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
                        } else {
                            dynasm!(ops ; => have_callee);
                        }
                        if !dyn_only {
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
                                        bail,
                                        class_done,
                                        refetch.is_some(),
                                        None,
                                    );
                                }
                            }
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
                                ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                                ; mov [rbx + dreg(dst)], rax
                                ; jmp => class_done
                                ; => dyn_fb
                            );
                        }
                        dynasm!(ops ; => lookup_miss);
                    }
                    emit_tierc_general_method(
                        &mut ops,
                        ip,
                        bail,
                        epilogue,
                        heap.call_method_ic,
                        packed_fip,
                        packed_args,
                        argc,
                        dst,
                        arg_base,
                        refetch,
                        method_own_slot_direct
                            && !cross_plan.get(&ip).is_some_and(|site| site.class_method),
                    );
                    if has_method_lane {
                        dynasm!(ops ; => class_done);
                    }
                    if own_lane.is_some() {
                        dynasm!(ops ; => own_done);
                    }
                    if class_leaf.is_some() {
                        dynasm!(ops ; => leaf_done);
                    }
                    if let Some(done) = pop_done {
                        dynasm!(ops ; => done);
                    }
                    if let Some(done) = mut_done {
                        dynasm!(ops ; => done);
                    }
                    if let Some(done) = dv_done {
                        dynasm!(ops ; => done);
                    }
                    if let Some(done) = fn_call_done {
                        dynasm!(ops ; => done);
                    }
                    if let Some(done) = fn_apply_done {
                        dynasm!(ops ; => done);
                    }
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
                // General `f(args…)` (`this = undefined`) via the interpreter-IC
                // call helper. Packing: r9 = (callee<<16) | arg_base; argc on the
                // stack. The callee runs user code + allocates + can trigger a
                // nested compile ⇒ refetch r13/r14 after, when refetch_pinned (else
                // the next GetProp probe / leaf version guard reads a moved table).
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed_args = ((callee as u64) << 16) | arg_base as u64;
                // ── B83 cross-call fast path ── a Call site whose live IC named
                // a plain user-function callee first tries the native→native
                // cross-call helper: it re-resolves the LIVE callee Value (read
                // from the register here, so a rebound global misses), and runs
                // a Tier-C-compiled callee directly over the contiguous window
                // above this frame — no `ic_call` probe, no `setup_call`, no
                // frame push, no nested `run_loop`. `SELF_CALL_DEOPT` (callee
                // not/never Tier-C, arrow, depth cap, stale global routes) falls
                // through to the unchanged `call_ic` helper — a pure prefix.
                // `CALL_THREW` bails so the interpreter unwinds (never re-runs).
                // Skipped when the site is leaf-inlined (strictly cheaper).
                let cross_site = cross_plan.get(&ip).copied();
                let cross = cross_site.is_some() && leaf_plan.get(&ip).is_none();
                let dyn_call = can_cross3_dyn && argc <= 255 && leaf_plan.get(&ip).is_none();
                let cross_done = ops.new_dynamic_label();
                if has_self_tail
                    && ip + 1 < n
                    && matches!(proto.code[ip + 1], Instr::Return { src } if src == dst)
                    && argc == proto.param_count
                {
                    use crate::vm::host_api::{
                        JIT_ACTIVATION_OFFSET, JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET,
                        JIT_SLOW_FLAGS_OFFSET, JIT_THIS_MIRROR_RAW_OFFSET,
                        JIT_UPVALS_MIRROR_RAW_OFFSET,
                    };
                    let tail_miss = ops.new_dynamic_label();
                    dynasm!(ops
                        ; cmp DWORD [rsp + tail_cnt_off], 64
                        ; jae => tail_miss
                        ; cmp WORD [rdi + JIT_ACTIVATION_OFFSET as i32], 0x0101
                        ; jne => tail_miss
                        ; mov rax, [rbx + dreg(callee)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, TAG_HEAP_HI as i32
                        ; jne => tail_miss
                        ; mov r10d, eax
                        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; lea r11, [r11 + r10 * 8]
                        ; cmp DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32], func_id as i32
                        ; jne => tail_miss
                        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
                        ; jnz => tail_miss
                        ; inc DWORD [rsp + tail_cnt_off]
                    );
                    // Copy up to 4 arguments into scratch regs first (safe even if arg_base overlaps 1..=argc).
                    let arg_regs: [u8; 4] = [8, 9, 1, 2]; // r8, r9, rcx, rdx
                    for i in 0..argc as usize {
                        let r = arg_regs[i];
                        dynasm!(ops ; mov Rq(r), [rbx + dreg(arg_base + i as u16)]);
                    }
                    for i in 0..argc as usize {
                        let r = arg_regs[i];
                        dynasm!(ops ; mov [rbx + dreg(1 + i as u16)], Rq(r));
                    }
                    if proto.lexical_this {
                        dynasm!(ops
                            ; mov rax, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
                            ; mov rax, [rax + r10 * 8]
                            ; mov [rbx], rax
                        );
                    } else {
                        dynasm!(ops
                            ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                            ; mov [rbx], rax
                        );
                    }
                    if self_tail_uses_act {
                        let act = JIT_ACTIVATION_OFFSET as i32;
                        dynasm!(ops
                            ; mov rax, r10
                            ; shl rax, 32
                            ; or rax, r10
                            ; mov [rdi + act + 8], rax
                            ; mov rax, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
                            ; mov rax, [rax + r10 * 8]
                            ; mov [rdi + act + 16], rax
                        );
                    }
                    let zero_mask = self_tail_uninit & !((1u64 << (argc as u32 + 1)) - 1);
                    if zero_mask != 0 {
                        dynasm!(ops ; mov rax, QWORD Value::UNDEFINED.bits() as i64);
                        let mut m = zero_mask;
                        while m != 0 {
                            let r = m.trailing_zeros() as u16;
                            dynasm!(ops ; mov [rbx + dreg(r)], rax);
                            m &= m - 1;
                        }
                    }
                    dynasm!(ops
                        ; jmp => labels[0]
                        ; => tail_miss
                    );
                }
                let self_cross = do_cross3 && is_self_cross_call_ip(ip);
                if self_cross {
                    super::region_mem::emit_cross3_self_call(
                        &mut ops,
                        func_id,
                        self_entry_lbl,
                        callee,
                        arg_base,
                        argc,
                        dst,
                        proto.reg_count.max(1),
                        self_tail_uninit,
                        proto.lexical_this,
                        !self_tail_uses_act,
                        self_no_globals,
                        c3_off,
                        &heap,
                        bail,
                        cross_done,
                        refetch.is_some(),
                    );
                }
                if cross {
                    let site = cross_site.expect("cross site disappeared during emission");
                    // B189b: the fully-emitted lane first; every guard miss
                    // falls through to the unchanged helper block below (a
                    // pure prefix). Whole-fn callers run under a frame-free
                    // activation when cross-called themselves; the enter
                    // helper's root-stack duplication handles exactly that.
                    if do_cross3 && (!dyn_call || site.cross3.len() <= 1) {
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
                                refetch.is_some(),
                                None,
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
                            ; mov ecx, (0x200 | argc as i32)
                            ; call => dyn_lbl
                            ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                            ; mov [rbx + dreg(dst)], rax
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
                    // The callee ran user code (alloc / nested compile possible):
                    // re-derive the pinned r13/r14, exactly as after call_ic.
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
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
                        ; mov ecx, (0x200 | argc as i32)
                        ; call => dyn_lbl
                        ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => cross_done
                        ; => dyn_fb
                    );
                }
                // Q4 leaf-call inlining: a monomorphic plain-leaf callee is inlined
                // with an identity guard; a guard miss / tight headroom falls through
                // to the SAME helper (a pure prefix). Tier C has no TA pins → no
                // ta_refetch.
                if let Some(lp) = leaf_plan.get(&ip) {
                    // Pair fusion skips caller bytecodes, so metered execution
                    // keeps the ordinary single-predicate path and its charges.
                    let span_pair_resume = if blocks.is_none() {
                        lp.span_code_unit_pred
                            .and_then(|p| p.pair)
                            .map(|p| labels[p.resume_ip as usize])
                    } else {
                        None
                    };
                    let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                        mega_prop_stubs
                            .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                            .0
                    });
                    let leaf_kget = (blocks.is_none()
                        && lp.body.iter().any(|i| matches!(i, Instr::GetIndex { .. })))
                        .then(|| *keyed_get_stub.get_or_insert_with(|| ops.new_dynamic_label()));
                    // The leaf's miss is a call like any other at a site
                    // with no leaf: through this body's native call stub.
                    // (A `CallWithThis` leaf's miss stays with its helper,
                    // which counts it towards the recompile that gives the
                    // site an arm per callee, `Jit::note_call_fallback`.)
                    let leaf_native = (can_cross3_dyn && argc <= 255)
                        .then(|| *cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label()));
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
                        refetch,
                        None,
                        span_pair_resume,
                        None,
                        leaf_mega,
                        leaf_kget,
                        leaf_native,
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
                        refetch,
                        None,
                    );
                }
                if cross || dyn_call || self_cross {
                    dynasm!(ops ; => cross_done);
                }
            }
            Instr::GlobalFn {
                dst,
                op,
                callee,
                arg_base,
                argc,
            } if !(op == crate::bytecode::GlobalFn::String && argc == 1) => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                // `Boolean(x)` of the boot `Boolean` (the captured callee's
                // bits, compared here: the opcode's own proof,
                // `Vm::global_fn_is_intrinsic`): ToBoolean of `x`, as `!x`
                // tests it (`Instr::Not`), with no call. Through the helper
                // below it was a call into the runtime for one comparison:
                // 12 ns where `!!x` is 6. Any other callee takes the helper,
                // which calls it.
                let bool_done = (op == crate::bytecode::GlobalFn::Boolean
                    && argc == 1
                    && heap.boolean_fn_bits != 0
                    && meter.is_none())
                .then(|| {
                    let stub = *truthy_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    let general = ops.new_dynamic_label();
                    let done = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(callee)]
                        ; mov r10, QWORD heap.boolean_fn_bits as i64
                        ; cmp rax, r10
                        ; jne => general
                        ; mov rax, [rbx + dreg(arg_base)]
                        ; mov r10, rax
                        ; shr r10, 48
                        ; cmp r10d, (INT_TAG_HI + 1) as i32   // a Bool is its own answer
                        ; je > store_res
                        ; cmp r10d, INT_TAG_HI as i32         // Int: nonzero
                        ; jne > not_int
                        ; test eax, eax
                        ; setne al
                        ; movzx eax, al
                        ; jmp > box_res
                        ; not_int:
                        ; cmp r10d, 0x7FFC                    // undefined
                        ; je > ret_zero
                        ; mov r8, QWORD crate::value::Value::NULL.bits() as i64
                        ; cmp rax, r8                         // null
                        ; je > ret_zero
                        ; call => stub                        // eax = 0/1 (truthy)
                        ; jmp > box_res
                        ; ret_zero:
                        ; xor eax, eax
                        ; box_res:
                        ; mov r8, QWORD BOOL_TAG as i64
                        ; or rax, r8
                        ; store_res:
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        ; => general
                    );
                    done
                });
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
                    refetch,
                    None,
                );
                if let Some(done) = bool_done {
                    dynasm!(ops ; => done);
                }
            }
            Instr::ArrayAppend { arr, val, spread: false } if !py => {
                // A literal's plain element cannot invoke an iterator. As in
                // the loop tier the helper only grows the backing buffer,
                // keeps the same array register and declines before mutation.
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, [rbx + dreg(arr)]
                    ; mov r8, [rbx + dreg(val)]
                    ; mov rax, QWORD crate::vm::jit_array_append_plain as *const () as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::ArrayAppend { arr, val, spread: true } if !py => {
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
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_array_append_ic as *const () as usize,
                    packed_fip,
                    arr as u64 | (val as u64) << 16 | 1u64 << 32,
                    0,
                    arr,
                    refetch,
                    None,
                );
                dynasm!(ops ; => plain_done);
            }
            Instr::ArrayAppend { arr, val, spread: true } => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_array_append_ic as *const () as usize,
                    packed_fip,
                    arr as u64 | (val as u64) << 16 | 1u64 << 32,
                    0,
                    arr,
                    refetch,
                    None,
                );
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
            Instr::ObjectRest {
                dst,
                src,
                exclude_start,
                exclude_count,
            } if !py => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed = src as u64 | (exclude_start as u64) << 16 | (exclude_count as u64) << 32;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    packed,
                    0,
                    dst,
                    refetch,
                    None,
                );
            }
            Instr::MathSpread {
                dst,
                op,
                callee,
                this_v,
                args,
            } if !py => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed = callee as u64 | (this_v as u64) << 16 | (args as u64) << 32 | (op as u64) << 48;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    packed,
                    1,
                    dst,
                    refetch,
                    None,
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
                    ; mov r8d, count as i32
                    ; mov rax, QWORD plain
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => general
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => plain_done
                    ; => general
                );
                // `[a, b] = v`: `jit_iter_to_array_ic`, as the region arm.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
                dynasm!(ops ; => plain_done);
            }
            Instr::IterClose { iter } | Instr::IterCloseQuiet { iter } if !py => {
                // `jit_iter_op_ic` op 2 (close) or 3 (quiet close), as the
                // region arm.
                let op: u64 = if matches!(proto.code[ip], Instr::IterClose { .. }) {
                    2
                } else {
                    3
                };
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
            }
            Instr::CallSpread { dst, callee, args } if !py => {
                // `f(...v)`: `jit_call_spread_ic`, as the region arm.
                let done = (can_cross3_dyn && crate::codegen::spread_dyn_enabled()).then(|| {
                    let stub = *spread_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    let _ = cross3_dyn_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    emit_spread_dyn_lane(&mut ops, stub, callee, None, args, dst, bail, |_| {})
                });
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
                if let Some(done) = done {
                    dynasm!(ops ; => done);
                }
            }
            Instr::NewRegExp { .. } | Instr::RegExpLitProbe { .. } | Instr::RegExpLitTest { .. }
                if !py =>
            {
                emit_regexp_op(
                    &mut ops, &proto.code[ip], func_id, ip, bail, epilogue, refetch, None,
                );
            }
            Instr::ObjectSpread { target, src } => {
                // `{ ...src }`: `jit_obj_init_ic` op 0, as the region arm.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
            }
            Instr::FinalizeObjectKeyed {
                dst, key_base, count, ..
            } => {
                // A literal whose first key is computed, made from its
                // staged block (`jit_obj_init_ic` op 2).
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_obj_init_ic as *const () as usize,
                    packed_fip,
                    key_base as u64 | (count as u64) << 16 | 2u64 << 56,
                    0,
                    dst,
                    refetch,
                    None,
                );
            }
            Instr::InitDataProp { obj, name, val } => {
                // A literal's named data property (`jit_obj_init_ic` op 1),
                // as the region arm.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
            }
            Instr::SuperGet {
                dst,
                home_class_id,
                name,
            } => {
                // `super.name` through `jit_super_get_ic`: the class id low,
                // the name's string constant high.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_super_get_ic as *const () as usize,
                    packed_fip,
                    home_class_id as u64 | (name as u64) << 32,
                    0,
                    dst,
                    refetch,
                    None,
                );
            }
            Instr::LoadClassValue { dst, class_id } => {
                // A class evaluated once (`Vm::class_value_fixed`): its value
                // until it is evaluated again. Otherwise, the helper below.
                let fixed = if meter.is_none() { class_consts.0.get(&class_id).copied() } else { None };
                let done = ops.new_dynamic_label();
                if let Some((bits, stamp)) = fixed {
                    let slow = ops.new_dynamic_label();
                    dynasm!(ops
                        ; cmp DWORD [rdi + stamp.off()], stamp.val as i32
                        ; jne => slow
                        ; mov rax, QWORD bits as i64
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        ; => slow
                    );
                }
                // The class binding through `jit_load_class_value_ic`; see
                // the region arm. The flag says the activation, not the top
                // frame, is the running code.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_load_class_value_ic as *const () as usize,
                    packed_fip,
                    class_id as u64 | crate::vm::LOAD_CLASS_FROM_TIER_C,
                    0,
                    dst,
                    refetch,
                    None,
                );
                dynasm!(ops ; => done);
            }
            Instr::ToStr { dst, a } => {
                // `${a}` through `jit_to_str_ic`; see the region arm.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
            }
            Instr::InstanceOfDyn { dst, val, ctor } => {
                // `v instanceof c`: probe `Vm::instanceof_pair_memo` inline via
                // the process-wide shared stub (zero FFI call on hit); fall
                // through to `jit_instanceof_ic` on miss (populates memo or
                // dispatches custom `@@hasInstance`).
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed_args = ((ctor as u64) << 16) | val as u64;
                #[cfg(not(feature = "safe-sandbox"))]
                if meter.is_none() && crate::vm::instanceof_memo_enabled() {
                    let io_done = ops.new_dynamic_label();
                    let stub = *instanceof_pair_stub.get_or_insert_with(|| ops.new_dynamic_label());
                    dynasm!(ops
                        ; mov rdx, [rbx + dreg(val)]
                        ; mov r8, [rbx + dreg(ctor)]
                        ; call => stub
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je > io_miss
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => io_done
                        ; io_miss:
                    );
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
                        refetch,
                        None,
                    );
                    dynasm!(ops ; => io_done);
                } else {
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
                        refetch,
                        None,
                    );
                }
                #[cfg(feature = "safe-sandbox")]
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
                    refetch,
                    None,
                );
            }
            Instr::StaticFn {
                dst,
                op,
                arg_base,
                argc,
                callee,
                this_v,
            } => {
                use crate::bytecode::StaticFn as S;
                let fast_code: Option<u32> = if argc == 1 && meter.is_none() {
                    match op {
                        S::NumberIsInteger => Some(1),
                        S::NumberIsNaN => Some(2),
                        S::NumberIsFinite => Some(3),
                        S::NumberIsSafeInteger => Some(4),
                        _ => None,
                    }
                } else {
                    None
                };
                let sf_done = fast_code.map(|_| ops.new_dynamic_label());
                if let (Some(code), Some(done)) = (fast_code, sf_done) {
                    let sf_slow = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov edx, code as i32
                        ; mov r8, [rbx + dreg(callee)]
                        ; mov r9, [rbx + dreg(this_v)]
                        ; mov rax, [rbx + dreg(arg_base)]
                        ; mov [rsp + 32], rax
                        ; mov rax, QWORD heap.static_fn as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => sf_slow
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        ; => sf_slow
                    );
                }
                // A static through `jit_static_fn_ic`, which reads the
                // instruction from the bytecode; see the region arm.
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
                );
                if let Some(done) = sf_done {
                    dynasm!(ops ; => done);
                }
            }
            Instr::New {
                dst,
                callee,
                arg_base,
                argc,
            } => {
                // `new F(args…)` through `jit_new_ic`, with the call
                // protocol; see the region arm.
                let lane_done = cross_plan
                    .get(&ip)
                    .and_then(|site| site.new_lane)
                    .map(|lane| emit_new_lane(&mut ops, lane, callee, arg_base, dst));
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed_args = ((callee as u64) << 16) | arg_base as u64;
                match leaf_plan.get(&ip) {
                    Some(lp) => {
                        let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                            mega_prop_stubs
                                .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                                .0
                        });
                        let leaf_kget = (blocks.is_none()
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
                            None,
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
                        None,
                    ),
                }
                if let Some(done) = lane_done {
                    dynasm!(ops ; =>done);
                }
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
                        ;; crate::codegen::emit_call_exits(&mut ops, slow, direct_bail)
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                    emit_region_bail(&mut ops, ip, direct_bail, epilogue);
                    dynasm!(ops
                        ; jmp => done
                        ; => slow
                    );
                }

                let packed_fip = ((func_id as u64) << 32) | ip as u64;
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
                    refetch,
                    None,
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
                // Exact captured-reference call. The helper reads both Value
                // operands from the rooted VM register window on every
                // execution; no name/shape-based target lookup is permitted.
                // Split builtin call: the captured-intrinsic lane first (a
                // bits-guarded direct helper; misses fall through) — see
                // `emit_captured_builtin_lane`. Tier C pins no arrays.
                let lane_done =
                    captured_builtin_lane(proto, ip, callee, argc, &heap).map(|lane| match lane {
                        CapturedLane::Direct { bits, helper, is_char_code_at, .. } => emit_captured_builtin_lane(
                            &mut ops, callee, this_v, arg_base, dst, bits, helper, is_char_code_at && meter.is_none(), None,
                        ),
                        CapturedLane::Proved { op } => emit_captured_method_lane(
                            &mut ops, callee, this_v, arg_base, argc, dst, op, refetch, &heap,
                        ),
                    });
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                let packed_args =
                    ((this_v as u64) << 32) | ((callee as u64) << 16) | arg_base as u64;
                // The general route (and a leaf inline's fallback) tries the
                // native cross call first only where the site has called a
                // user function (a leaf plan or emitted arms planned);
                // `p.then(f)`'s native callee keeps the IC helper, which the
                // cross call would only have declined.
                let call_with_this = if leaf_plan.get(&ip).is_some()
                    || cross_plan.get(&ip).is_some_and(|site| !site.cross3.is_empty())
                {
                    crate::vm::jit_call_with_this_cross as *const () as usize
                } else {
                    crate::vm::jit_call_with_this_ic as *const () as usize
                };
                // The emitted cross call of the one user function the site
                // has called, with the receiver as `this` (the plain call's
                // lane); every miss falls through to the paths below. Not
                // ahead of a leaf inline, which is cheaper still, and whose
                // fallback is not this op's helper block (the lanes' `bail`).
                // A builtin name can also denote a user method. On an intrinsic miss,
                // try the guarded plan with the original captured callee and receiver.
                let cwt_cross = (do_cross3 && leaf_plan.get(&ip).is_none())
                    .then(|| cross_plan.get(&ip).copied())
                    .flatten()
                    .filter(|site| !site.cross3.is_empty());
                let dyn_cwt = can_cross3_dyn
                    && argc <= 255
                    && lane_done.is_none()
                    && leaf_plan.get(&ip).is_none();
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
                            refetch.is_some(),
                            None,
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
                        ; mov ecx, (0x300 | argc as i32)
                        ; call => dyn_lbl
                        ;; crate::codegen::emit_call_exits(&mut ops, dyn_fb, bail)
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => cross_done
                        ; => dyn_fb
                    );
                }
                // A leaf callee that never reads `this`, or a strict one that
                // does (bound to the receiver), inlined under its guard; a
                // miss makes the call through the same helper.
                match leaf_plan.get(&ip).filter(|_| lane_done.is_none()) {
                    Some(lp) => {
                        let leaf_mega = (use_mega_prop && !lp.prop_key_ids.is_empty()).then(|| {
                            mega_prop_stubs
                                .get_or_insert_with(|| (ops.new_dynamic_label(), ops.new_dynamic_label()))
                                .0
                        });
                        let leaf_kget = (blocks.is_none()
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
                            call_with_this,
                            packed_fip,
                            packed_args,
                            refetch,
                            None,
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
                        call_with_this,
                        packed_fip,
                        packed_args,
                        argc,
                        dst,
                        refetch,
                        None,
                    ),
                }
                if let Some(done) = lane_done {
                    dynasm!(ops ; => done);
                }
                if cwt_cross.is_some() || dyn_cwt {
                    dynasm!(ops ; => cross_done);
                }
            }
            Instr::StrAppendInPlace { dst, a, b } => {
                // In-place `dst = a + b` (the linearity-proved accumulator
                // append). DEOPTS when the appended value needs real
                // ToPrimitive — the helper's purity gate runs BEFORE any
                // mutation, so the interpreter re-executes cleanly. Allocates
                // on the pure path ⇒ refetch r13/r14 when pinned.
                dynasm!(ops
                    ; mov rcx, rdi                        // vm
                    ; mov rdx, [rbx + dreg(a)]            // accumulator bits
                    ; mov r8, [rbx + dreg(b)]             // appended bits
                    ; mov r9, QWORD crate::vm::append_site(heap.func_id, dst, a) as i64
                    ; mov rax, QWORD heap.str_append as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail                          // needs ToPrimitive → interp
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::StrAppendIndex {
                dst, a, obj, key, ..
            } => {
                if str_append_cursor.is_some_and(|plan| plan.append_ip == ip) {
                    let begin = ops.new_dynamic_label();
                    let cursor_miss = ops.new_dynamic_label();
                    let done = ops.new_dynamic_label();
                    dynasm!(ops
                        // Once active, every field in the stack record is
                        // authoritative until the shared epilogue commits it.
                        ; cmp QWORD [rsp + cursor_active_off], 0
                        ; je => begin
                        // Builder identity: a surprising internal overwrite
                        // commits prior bytes, then replays this append.
                        ; mov rax, [rbx + dreg(a)]
                        ; cmp rax, [rsp + cursor_acc_bits_off]
                        ; jne => cursor_miss
                        // Immutable flat-ASCII source identity plus slot
                        // generation defeats heap-index reuse (ABA).
                        ; mov rax, [rbx + dreg(obj)]
                        ; cmp rax, [rsp + cursor_source_bits_off]
                        ; jne => cursor_miss
                        ; mov ecx, eax
                        ; mov r11, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
                        ; mov rdx, [rsp + cursor_source_version_off]
                        ; cmp DWORD [r11 + rcx * 4], edx
                        ; jne => cursor_miss
                        // The exact tagged-Int/in-range index proof the old
                        // helper repeated on every character.
                        ; mov rax, [rbx + dreg(key)]
                        ; mov rcx, rax
                        ; shr rcx, 48
                        ; cmp ecx, INT_TAG_HI as i32
                        ; jne => cursor_miss
                        ; test eax, eax
                        ; js => cursor_miss
                        ; mov ecx, eax
                        ; cmp rcx, [rsp + cursor_source_len_off]
                        ; jae => cursor_miss
                        ; mov r11, [rsp + cursor_source_ptr_off]
                        ; movzx r10d, BYTE [r11 + rcx]
                        // Never call Vec::push with deferred metadata: write
                        // one initialized byte only after the explicit spare-
                        // capacity guard, then advance the private cursor.
                        ; mov rax, [rsp + cursor_out_len_off]
                        ; cmp rax, [rsp + cursor_out_capacity_off]
                        ; jae => cursor_miss
                        ; mov r11, [rsp + cursor_out_ptr_off]
                        ; mov BYTE [r11 + rax], r10b
                        ; inc rax
                        ; mov [rsp + cursor_out_len_off], rax
                        ; mov rax, [rsp + cursor_acc_bits_off]
                        ; mov [rbx + dreg(dst)], rax
                        ; jmp => done
                        // First character: the helper performs the ordinary
                        // exact append, reserves, and publishes cursor fields.
                        ; => begin
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(a)]
                        ; mov r8, [rbx + dreg(obj)]
                        ; mov r9, [rbx + dreg(key)]
                        ; lea r10, [rsp + cursor_off]
                        ; mov [rsp + 32], r10
                        ; mov rax, QWORD crate::vm::jit_str_append_cursor_begin as *const () as usize as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // Begin may allocate the first builder. Preserve every
                    // existing Tier-C versions/IC pin obligation.
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                    dynasm!(ops
                        ; jmp => done
                        // Previous direct bytes are committed by epilogue;
                        // interpreter replay starts at this untouched append.
                        ; => cursor_miss
                        ; mov DWORD [rsi], ip as i32
                        ; jmp => epilogue
                        ; => done
                    );
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    // Pure ASCII prefix; the deopt sentinel means no mutation
                    // and re-executes the fused opcode's exact generic fallback.
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(a)]
                        ; mov r8, [rbx + dreg(obj)]
                        ; mov r9, [rbx + dreg(key)]
                        ; mov rax, QWORD heap.str_append_index as i64
                        ; call rax
                        ; .bytes crate::codegen::CMP_DEOPT
                        ; je => bail
                        ; mov [rbx + dreg(dst)], rax
                    );
                    // The first append may replace an interned seed with a
                    // freshly allocated mutable builder; preserve the usual
                    // post-allocation versions/IC pin invariant.
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::AddRightPair {
                dst,
                a,
                b,
                c,
                in_place,
            } => {
                // Exact right-associated pair through the same helper as the
                // interpreter and region MEM path. It may allocate or run user
                // coercion code, so always refetch pinned state after a served
                // call; CALL_THREW is a committed unwind, never a redo.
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
                    ; je => bail                          // defensive; helper never redoes
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail                          // pending_throw set
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Pad2Concat { dst, src, zero } => {
                // Mirror the MEM-region call-free tagged-Int hit. A miss is
                // still pristine and enters the shared exact helper; only the
                // miss path can allocate/run user code/throw and needs refetch.
                // ICSTATS deliberately uses the helper for exact counters.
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
                    );
                    if zero {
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
                    ; je => bail                          // pending_throw set
                    ; mov [rbx + dreg(dst)], rax
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => done);
            }
            Instr::Pad2Conditional { dst, src } => {
                // Whole pad2 conditional: direct canonical result for tagged
                // Int 0..99; pristine shared fallback otherwise. ICSTATS uses
                // the helper on hits so the mechanism census is exact.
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
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
                dynasm!(ops ; => done);
            }
            Instr::StrConcatChain { dst, a, b } => {
                if crate::codegen::chain_fast_enabled() {
                    // Fused chain link via the single-dispatch fast sibling
                    // `jit_concat_chain_fast` (value-identical to
                    // `Vm::add_values_chain`, the interpreter's own entry);
                    // r9d carries the first-link capacity hint (0 = none).
                    // `result == old acc bits && old acc heap-tagged` proves
                    // the in-place arm ran (no alloc, no user code) and
                    // licenses skipping the r13/r14 refetch — the heap-tag
                    // test is load-bearing: a numeric accumulator can get its
                    // own bits back from the generic tail AFTER user coercion
                    // code ran. A throw returns CALL_THREW (pending_throw
                    // materialized) → bail = UNWIND, never a redo;
                    // SELF_CALL_DEOPT is never returned, the check is kept
                    // for uniformity with the siblings.
                    let hint = super::region_mem::chain_capacity_hint(
                        &proto.code,
                        ip,
                        a,
                        proto.code.len() - 1,
                    );
                    let next_leaf = if crate::heap::concat_suffix_memo_enabled() {
                        super::region_mem::chain_next_leaf(&proto.code, ip, a)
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
                        ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)                          // threw → unwind, NOT redo
                        ; mov r10, [rbx + dreg(a)]            // pre-call acc bits (dst not yet stored)
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((vb, icb)) = refetch {
                        let refetch_lbl = ops.new_dynamic_label();
                        let skip = ops.new_dynamic_label();
                        dynasm!(ops
                            ; cmp rax, r10
                            ; jne => refetch_lbl
                            ; shr r10, 48
                            ; cmp r10d, TAG_HEAP_HI as i32
                            ; je => skip                      // in-place arm: no alloc, no user code
                            ; => refetch_lbl
                        );
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                        dynasm!(ops ; => skip);
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                } else {
                    // W11 (B124) fused chain link (`jit_concat_chain` →
                    // `Vm::add_values_chain`, the interpreter's own entry).
                    // Allocates ⇒ refetch r13/r14 when pinned. CAN run user code
                    // (object RHS ToPrimitive via the `add_values` fallback), so
                    // a throw returns CALL_THREW (pending_throw materialized) →
                    // bail = UNWIND, never a redo that would re-run the side
                    // effects. SELF_CALL_DEOPT is never returned by this helper;
                    // the check is kept for uniformity with its siblings.
                    dynasm!(ops
                        ; mov rcx, rdi                        // vm
                        ; mov rdx, [rbx + dreg(a)]            // acc bits
                        ; mov r8, [rbx + dreg(b)]             // leaf bits
                        ; mov rax, QWORD crate::vm::jit_concat_chain as *const () as usize as i64
                        ; call rax
                        ;; crate::codegen::emit_call_exits(&mut ops, bail, bail)                          // threw → unwind, NOT redo
                        ; mov [rbx + dreg(dst)], rax
                    );
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                    emit_region_bail(&mut ops, ip, bail, epilogue);
                }
            }
            Instr::Return { src } => {
                if let Some((target, kind_reg, val_reg)) = lazy_finally(&lazy_try, ip) {
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(src)]
                        ; mov [rbx + dreg(val_reg)], rax
                        ; mov rax, QWORD Value::int(1).bits() as i64
                        ; mov [rbx + dreg(kind_reg)], rax
                        ; jmp => labels[target as usize]
                    );
                } else if protected_returns.get(ip).copied().unwrap_or(false) && route_returns {
                    // A return completion must traverse every still-active
                    // for-of/user finally: `jit_return_finally` deposits it and
                    // answers the first one, or that none is left.
                    let returns = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, [rbx + dreg(src)]
                        ; mov rax, QWORD crate::vm::jit_return_finally as *const () as i64
                        ; call rax
                        ; cmp rax, -2                     // FINALLY_RETURN
                        ; je => returns
                    );
                    emit_ip_dispatch(&mut ops, &labels, &route_landings, epilogue);
                    dynasm!(ops
                        ; => returns
                        ; mov DWORD [rsi], NO_BAIL as i32
                        ; mov rax, [rbx + dreg(src)]
                        ; jmp => clean_exit
                    );
                } else if protected_returns.get(ip).copied().unwrap_or(false) {
                    // Resume on the untouched Return: a metered run's charges
                    // and a Python body's completions stay the interpreter's.
                    dynasm!(ops
                        ; mov DWORD [rsi], ip as i32
                        ; jmp => epilogue
                    );
                } else {
                    // Whole-function return: NO_BAIL + result Value (UNLIKE the region,
                    // which records the ip and lets the interpreter perform the return).
                    dynasm!(ops
                        ; mov DWORD [rsi], NO_BAIL as i32
                        ; mov rax, [rbx + dreg(src)]
                        ; jmp => clean_exit
                    );
                }
            }
            Instr::ReturnUndefined => {
                if let Some((target, kind_reg, val_reg)) = lazy_finally(&lazy_try, ip) {
                    dynasm!(ops
                        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                        ; mov [rbx + dreg(val_reg)], rax
                        ; mov rax, QWORD Value::int(1).bits() as i64
                        ; mov [rbx + dreg(kind_reg)], rax
                        ; jmp => labels[target as usize]
                    );
                } else if protected_returns.get(ip).copied().unwrap_or(false) && route_returns {
                    let returns = ops.new_dynamic_label();
                    dynasm!(ops
                        ; mov rcx, rdi
                        ; mov rdx, QWORD Value::UNDEFINED.bits() as i64
                        ; mov rax, QWORD crate::vm::jit_return_finally as *const () as i64
                        ; call rax
                        ; cmp rax, -2                     // FINALLY_RETURN
                        ; je => returns
                    );
                    emit_ip_dispatch(&mut ops, &labels, &route_landings, epilogue);
                    dynasm!(ops
                        ; => returns
                        ; mov DWORD [rsi], NO_BAIL as i32
                        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                        ; jmp => clean_exit
                    );
                } else if protected_returns.get(ip).copied().unwrap_or(false) {
                    dynasm!(ops
                        ; mov DWORD [rsi], ip as i32
                        ; jmp => epilogue
                    );
                } else {
                    dynasm!(ops
                        ; mov DWORD [rsi], NO_BAIL as i32
                        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                        ; jmp => clean_exit
                    );
                }
            }
            // Proper-tail-call prefix to the Call+Return the compiler emits
            // right after it. Emitting nothing would be value-sound, but it
            // loses the interpreter's constant-stack frame reuse: past the
            // cross-call depth cap every tail hop's Call bails at ITS ip, the
            // resumed interpreter pushes a real frame per hop, and a strict
            // tail chain that completes today dies at MAX_FRAMES (measured at
            // exactly the 100k boundary). So guard the DEPTH: at the cap,
            // bail at THIS ip — the interpreter executes the TailCall itself
            // and frame reuse resumes (streak-bounded, the same catchable
            // RangeError contract as before admission). Below the cap the
            // guard is one load + one not-taken branch and the following
            // Call runs native.
            Instr::GenStart if proto.is_generator => {
                // Suspend the generator at its GenStart marker (`alloc_generator`
                // runs the prologue natively once compiled and parks the window).
                let y_word = (ip as u32) | crate::codegen::GEN_YIELD_BIT;
                dynasm!(ops
                    ; mov DWORD [rsi], y_word as i32
                    ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                    ; jmp => clean_exit
                );
            }
            Instr::Await { dst, val } if proto.is_async => {
                // `jit_await` answers a settled operand in place, writing
                // `dst`; else it leaves the operand in `Vm::pending_await` and
                // the body suspends at `ip`, as at a `Yield`.
                let packed = ((dst as u64) << 48) | ((val as u64) << 32) | ip as u64;
                let go_on = ops.new_dynamic_label();
                let y_word = (ip as u32) | crate::codegen::GEN_YIELD_BIT;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed as i64
                    ; mov rax, QWORD crate::vm::jit_await as *const () as usize as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail
                    ; test rax, rax
                    ; je => go_on
                    ; mov DWORD [rsi], y_word as i32
                    ; mov rax, QWORD Value::UNDEFINED.bits() as i64
                    ; jmp => clean_exit
                    ; => go_on
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::GetAsyncIterator { .. }
            | Instr::ForAwaitNext { .. }
            | Instr::AsyncIterReturnStep { .. }
            | Instr::RequireObject { .. }
                if proto.is_async =>
            {
                let checked = ops.new_dynamic_label();
                if let Instr::RequireObject { val } = proto.code[ip] {
                    // An object with a shape is one.
                    dynasm!(ops
                        ; mov rax, [rbx + dreg(val)]
                        ; mov ecx, eax
                        ; shr rax, 48
                        ; cmp eax, 0x7FFD
                        ; jne >unknown
                        ; mov r8, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
                        ; shl rcx, 4
                        ; cmp DWORD [r8 + rcx], crate::shape::DICT as i32
                        ; jne => checked
                        ; unknown:
                    );
                }
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed_fip as i64
                    ; mov rax, QWORD crate::vm::jit_async_iter_op as *const () as usize as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail
                );
                if matches!(proto.code[ip], Instr::ForAwaitNext { .. }) && ip + 2 < n {
                    let go_on = ops.new_dynamic_label();
                    dynasm!(ops
                        ; test eax, eax
                        ; je => go_on
                    );
                    if let Some((vb, icb)) = refetch {
                        emit_refetch_pinned(&mut ops, vb, Some(icb));
                    }
                    dynasm!(ops
                        ; jmp => labels[ip + 2]
                        ; => go_on
                    );
                }
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                dynasm!(ops ; => checked);
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::GetIteratorObj { dst, .. } if proto.is_generator => {
                let packed_fip = ((func_id as u64) << 32) | ip as u64;
                emit_region_call_ic(
                    &mut ops,
                    ip,
                    bail,
                    epilogue,
                    crate::vm::jit_cold_op_ic as *const () as usize,
                    packed_fip,
                    0,
                    21,
                    dst,
                    refetch,
                    None,
                );
            }
            Instr::IterDelegate { value_dst, done_dst, ret_dst, iter, mode, sent } if proto.is_generator => {
                // A step of `yield*`, which may run any code (`jit_iter_delegate`
                // writes the three registers).
                let packed = ((value_dst as u64) << 48)
                    | ((done_dst as u64) << 32)
                    | ((ret_dst as u64) << 16)
                    | iter as u64;
                let packed_in = mode as u32 | (sent as u32) << 16;
                dynasm!(ops
                    ; mov rcx, rdi
                    ; mov rdx, rbx
                    ; mov r8, QWORD packed as i64
                    ; mov r9d, packed_in as i32
                    ; mov rax, QWORD crate::vm::jit_iter_delegate as *const () as usize as i64
                    ; call rax
                    ; .bytes crate::codegen::CMP_DEOPT
                    ; je => bail
                    ; .bytes crate::codegen::CMP_THREW
                    ; je => bail
                );
                if let Some((vb, icb)) = refetch {
                    emit_refetch_pinned(&mut ops, vb, Some(icb));
                }
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            Instr::Yield { val, .. } | Instr::YieldDelegate { val, .. } if proto.is_generator => {
                // Suspend the generator at `ip` with the yielded value in
                // `rax`; the resuming code (`gen_native_step`, or
                // `gen_resume_step` for Python) sees `GEN_YIELD_BIT` and parks
                // the register window and the frame's handlers. Every register
                // is in the window: Tier C homes them in memory.
                let y_word = (ip as u32) | crate::codegen::GEN_YIELD_BIT;
                dynasm!(ops
                    ; mov DWORD [rsi], y_word as i32
                    ; mov rax, [rbx + dreg(val)]
                    ; jmp => clean_exit
                );
            }
            Instr::TailCall { .. } => {
                let depth_off = crate::vm::host_api::JIT_CALL_DEPTH_OFFSET as i32;
                dynasm!(ops
                    ; mov eax, [rdi + depth_off]
                    ; cmp eax, crate::vm::native_call_cap() as i32
                    ; jae => bail
                );
                emit_region_bail(&mut ops, ip, bail, epilogue);
            }
            _ => return None, // mem_can_compile already filtered; defensive
        }
    }

    // Falling off the end behaves like ReturnUndefined.
    dynasm!(ops
        ; => labels[n]
        ; mov DWORD [rsi], NO_BAIL as i32
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; jmp => epilogue
    );

    // ── metering exits ── out of line, so the hot path is `sub` plus a
    // not-taken `jle`. Resuming at this ip is an ordinary bail.
    for (stub, ip) in meter_stubs {
        dynasm!(ops
            ; => stub
            ; mov DWORD [rsi], ip as i32
            ; xor rax, rax
            ; jmp => epilogue
        );
    }

    // ── lazy `try` exits ── the pushes the body skipped, the enclosing lazy
    // brackets' first, for whoever reads the frame next: the interpreter
    // resuming inside the body, or unwinding from it.
    for (t, &exit) in lazy_try.iter().zip(&lazy_exit) {
        dynasm!(ops
            ; => exit
            ; sub rsp, 48
            ; mov [rsp + 32], rax
        );
        for &(packed, finally) in &t.chain {
            // On this activation's frame, or deferred for the frame a
            // frame-free one's bail or throw materializes (`jit_lazy_push`).
            let packed = if finally {
                packed | crate::vm::LAZY_PUSH_FINALLY
            } else {
                packed
            };
            dynasm!(ops
                ; mov rcx, rdi
                ; mov rdx, QWORD packed as i64
                ; mov r8, rbx
                ; mov r9d, func_id as i32
                ; mov rax, QWORD crate::vm::jit_lazy_push as *const () as i64
                ; call rax
            );
        }
        dynasm!(ops
            ; mov rax, [rsp + 32]
            ; add rsp, 48
            ; jmp => epilogue
        );
    }

    // ── epilogue ── restore and return; rax = result (or garbage on bail), [rsi]
    // = NO_BAIL or the resume ip. Mirrors `compile_region_mem`'s 6-pop epilogue.
    dynasm!(ops ; => epilogue);
    if str_append_cursor.is_some() {
        dynasm!(ops
            // Preserve a clean whole-function result across the commit call;
            // on a bail rax is ignored, but the same sequence covers both.
            ; mov rcx, rdi
            ; lea rdx, [rsp + cursor_off]
            ; mov r8, rax
            ; mov r11, QWORD crate::vm::jit_str_append_cursor_commit as *const () as usize as i64
            // `call r11`, marked as a call to Rust for the A64 back end
            ;; if cfg!(target_arch = "aarch64") { ops.extend(&[0x49u8, 0xff, 0xd3]) } else { dynasm!(ops ; call r11) }
        );
    }
    for k in 0..fc_slots {
        let off = fc_save_off + 16 * k as i32;
        dynasm!(ops ; movdqu Rx(FloatCache::FIRST_XMM + k as u8), [rsp + off]);
    }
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
    // Tier C already calls local labels. Tail-jump from those labels to
    // the same helpers as Tier O, leaving all registers and the original
    // return address intact. Only allocate the shared code on first use.
    let mut link = |label: Option<dynasmrt::DynamicLabel>, addr: fn(&SharedStubAddrs) -> usize| {
        if let Some(label) = label {
            let target = addr(&shared.get(&heap)?);
            dynasm!(ops ; =>label ; jmp QWORD [rip + 0] ; .u64 target as u64);
        }
        Some(())
    };
    if !ta_regs.is_empty() {
        link(Some(ta_read_stub), |s| s.ta_read)?;
        link(Some(ta_write_stub), |s| s.ta_write)?;
    }
    link(eq_stub, |s| s.strict_eq)?;
    link(truthy_stub, |s| s.truthy)?;
    link(loose_eq_stub, |s| s.loose_eq)?;
    link(is_array_stub, |s| s.is_array)?;
    link(iter_live_stub, |s| s.iter_live)?;
    link(has_prop_stub, |s| s.has_prop)?;
    #[cfg(not(feature = "safe-sandbox"))]
    link(instanceof_pair_stub, |s| s.instanceof_pair)?;
    link(fn_get_call_stub, |s| s.fn_get_call)?;
    link(fn_get_apply_stub, |s| s.fn_get_apply)?;
    emit_mem_property_stubs(
        &mut ops, shared, &heap, keyed_get_stub, keyed_set_stub, mega_prop_stubs, mega_set_stubs, true,
    )?;
    for (out, lbl) in index_bails {
        // The site's ip is in the bail slot already.
        dynasm!(ops
            ; => lbl
            ; mov rcx, rdi
            ; mov edx, func_id as i32
            ; mov r8d, [rsi]
            ; mov r9, rbx
            ; mov rax, QWORD crate::vm::jit_index_bail as *const () as i64
            ; call rax
            ; jmp => out
        );
    }
    if let Some(lbl) = fn_call_dyn_stub {
        let dyn_target = cross3_dyn_stub.expect("fn_call_dyn_stub requires cross3_dyn_stub");
        emit_fn_call_dyn_stub(&mut ops, lbl, dyn_target, false);
    }
    if let Some(lbl) = fn_apply_arr_stub {
        let guard_target = fn_apply_dyn_stub.expect("fn_apply_arr_stub requires fn_apply_dyn_stub");
        emit_fn_apply_arr_stub(&mut ops, lbl, guard_target, false);
    }
    if let Some(lbl) = fn_apply_dyn_stub {
        let dyn_target = cross3_dyn_stub.expect("fn_apply_dyn_stub requires cross3_dyn_stub");
        emit_fn_call_dyn_stub(&mut ops, lbl, dyn_target, true);
    }
    if let Some(lbl) = spread_dyn_stub {
        let dyn_target = cross3_dyn_stub.expect("spread_dyn_stub requires cross3_dyn_stub");
        emit_spread_dyn_stub(&mut ops, lbl, dyn_target, false);
    }
    if let Some(lbl) = cross3_dyn_stub {
        emit_mem_cross3_dyn(&mut ops, lbl, shared, &heap, proto, refetch)?;
    }
    for cold in deferred_prop_cold {
        emit_deferred_prop_cold(&mut ops, cold, &heap);
    }
    for (jtab, slot_labels) in pending_jtabs {
        dynasm!(ops ; => jtab);
        for tgt in slot_labels {
            let start = ops.offset().0;
            dynasm!(ops ; jmp => tgt);
            let used = ops.offset().0 - start;
            assert!(used <= 8, "switch jump-table entry exceeded 8-byte stride ({used})");
            for _ in used..8 {
                dynasm!(ops ; nop);
            }
        }
    }

    // The IC-site cursor must have consumed exactly the sites `Jit::compile`
    // reserved (one per GetProp/SetProp). A mismatch ⇒ a GetProp's `[r14+off]`
    // probe reads past the reserved table (OOB / cross-site corruption).
    debug_assert_eq!(
        (ic_site - heap.ic_base_idx) as usize,
        proto
            .code
            .iter()
            .filter(|i| matches!(i, Instr::GetProp { .. } | Instr::SetProp { .. }))
            .count(),
        "Tier C ic_site cursor desynced from reserved sites"
    );

    // `ZIPP_PERF_MAP=ops` (Linux): where each op's code begins, so a profile
    // of this body can be laid over its bytecode.
    let op_offsets: Vec<(usize, usize)> = if perf_map_ops() {
        (0..n)
            .filter_map(|ip| ops.labels().resolve_dynamic(labels[ip]).ok().map(|o| (ip, o.0)))
            .collect()
    } else {
        Vec::new()
    };
    deferred_bails.flush(&mut ops);
    Some(MemCode {
        code: crate::codegen::take_code(ops)?,
        osr_heads: osr_heads.into_boxed_slice(),
        op_offsets,
    })
}

/// A finished Tier C body, not yet in executable memory.
#[cfg(jit_native)]
pub(crate) struct MemCode {
    code: crate::codegen::Code,
    osr_heads: Box<[u32]>,
    op_offsets: Vec<(usize, usize)>,
}

#[cfg(jit_native)]
impl MemCode {
    /// Copy the body to executable memory, on the VM's thread.
    pub(crate) fn publish(self, func_id: u32, proto: &FuncProto) -> Option<JitFn> {
        let buf = crate::codegen::CodeBuf::from_code(self.code, &|bytes, _| bytes.len())?;
        let entry = buf.ptr(dynasmrt::AssemblyOffset(0));
        if !self.op_offsets.is_empty() {
            write_op_offsets(func_id, entry as u64, &proto.code, &self.op_offsets);
        }
        Some(JitFn {
            _buf: buf,
            entry,
            self_binding: None,
            int_tier: false,
            osr_heads: self.osr_heads,
        })
    }
}

/// What a Tier C compile knows of the running VM besides the function's plans
/// (`CompilePlans`) and the shared stubs. With those it is all a compile
/// reads, so it may be made on another thread (`opt::worker`).
#[cfg(jit_native)]
pub(crate) struct MemEnv {
    pub(crate) proto: *const FuncProto,
    pub(crate) func_id: u32,
    pub(crate) globals_base_helper: usize,
    pub(crate) heap: HeapHelpers,
    pub(crate) ic_emit: Vec<IcSiteEmit>,
    pub(crate) meter: Option<crate::codegen::meter::Meter>,
    /// The plans' `yield_heads`, where the body may use them.
    pub(crate) yield_heads: Vec<u32>,
    pub(crate) direct_yield: FxHashMap<usize, crate::codegen::DirectYieldTarget>,
    pub(crate) arith_fb: Option<Vec<u8>>,
    pub(crate) arith_fb_base: u64,
}

/// Tier C's code for `env.proto`.
#[cfg(jit_native)]
pub(crate) fn make(
    env: &MemEnv,
    plans: &crate::codegen::CompilePlans,
    shared: &mut StubSource,
) -> Option<MemCode> {
    compile_proto_mem(
        // SAFETY: a function's bytecode outlives the VM.
        unsafe { &*env.proto },
        env.func_id,
        env.globals_base_helper,
        env.heap,
        shared,
        &plans.const_strs,
        &plans.leaf_plan,
        &plans.method_plan,
        &plans.cross_plan,
        &env.ic_emit,
        env.meter,
        &env.yield_heads,
        &env.direct_yield,
        &plans.random_fuse,
        &plans.callable_make,
        env.arith_fb.as_deref(),
        env.arith_fb_base,
        &plans.prop_shape,
        &plans.class_read,
        &plans.atoms,
        &plans.lit_shapes,
        (
            &plans.opt_callees.class_values,
            &plans.opt_callees.super_parents,
        ),
        &plans.prop_key_ids,
        &plans.enum_switches,
        &plans.slow_global_loads,
    )
}

/// Tier C's double-operand cache: which VM registers' numeric values the
/// callee-saved xmm8.. hold. An operand loaded by a double-only op
/// (`float_op_plan`) and every such op's result are kept there, so the next
/// double-only op reading them takes neither the register file's load nor
/// its tag test, nor the Int attempt the generic arithmetic makes first.
///
/// The register file stays exact: every result is still stored as before, so
/// a bail, a call and every op that reads a boxed operand see nothing
/// different, and only double-only ops read the cache. What it may hold is
/// bookkept op by op in emission order (`fc_effect`): an op that writes only
/// its `dst` forgets that register, any other op forgets everything, and so
/// does every jump target, so a value is cached only along a straight run
/// from where it was loaded. Callee-saved registers survive the helper calls
/// in that run; the body saves the ones it uses in its prologue. Nothing
/// outside a body's own ops can write its registers once a direct eval,
/// `with`, an eval scope and a mapped `arguments` are excluded
/// (`float_op_plan`).
pub(crate) struct FloatCache {
    /// Slot k (xmm `FIRST_XMM + k`): the VM register it holds.
    held: Vec<Option<u16>>,
    /// Slot k's last use, for replacing the least recently used.
    used: Vec<u32>,
    clock: u32,
}

impl FloatCache {
    pub(crate) const FIRST_XMM: u8 = 8;
    pub(crate) const MAX_SLOTS: usize = 8;
    /// Double-only ops a body needs before it keeps the cache at all.
    pub(crate) const MIN_OPS: usize = 4;

    fn new(slots: usize) -> FloatCache {
        FloatCache {
            held: vec![None; slots],
            used: vec![0; slots],
            clock: 0,
        }
    }

    fn clear(&mut self) {
        self.held.iter_mut().for_each(|h| *h = None);
    }

    fn forget(&mut self, reg: u16) {
        for h in self.held.iter_mut() {
            if *h == Some(reg) {
                *h = None;
            }
        }
    }

    fn apply(&mut self, effect: FcEffect) {
        match effect {
            FcEffect::None => {}
            FcEffect::Write(reg) => self.forget(reg),
            FcEffect::Clear => self.clear(),
        }
    }

    /// The xmm register holding `reg`, if one does.
    fn find(&mut self, reg: u16) -> Option<u8> {
        let k = self.held.iter().position(|&h| h == Some(reg))?;
        self.clock += 1;
        self.used[k] = self.clock;
        Some(Self::FIRST_XMM + k as u8)
    }

    /// A slot for `reg`'s new value: an empty one, else the least recently
    /// used other than `keep` (an operand the op still reads); none in a
    /// body without the cache.
    fn claim(&mut self, reg: u16, keep: Option<u8>) -> Option<u8> {
        self.forget(reg);
        let k = match self.held.iter().position(Option::is_none) {
            Some(k) => k,
            None => (0..self.held.len())
                .filter(|&k| Some(Self::FIRST_XMM + k as u8) != keep)
                .min_by_key(|&k| self.used[k])?,
        };
        self.clock += 1;
        self.used[k] = self.clock;
        self.held[k] = Some(reg);
        Some(Self::FIRST_XMM + k as u8)
    }
}

env_off_switch! {
    /// `ZIPP_NO_TIERC_TA_CACHE=1`: every Tier C typed-array read calls
    /// `jit_get_index`, as before the receiver cache (`emit_ta_cache_get`).
    #[inline]
    fn tierc_ta_cache_enabled() = "ZIPP_NO_TIERC_TA_CACHE"
}

/// Bytes of one typed-array cache record in a Tier C frame (40 used).
const TA_CACHE_STRIDE: i32 = 48;

/// The registers whose typed arrays a Tier C body keeps (`emit_ta_cache_get`):
/// the receivers of its element reads, the most read first, at most four.
fn ta_cache_regs(proto: &FuncProto, metered: bool) -> Vec<u16> {
    if metered || !tierc_ta_cache_enabled() {
        return Vec::new();
    }
    // Collect backward-jump intervals `[target, jump_ip]` so we only allocate
    // a per-call stack TypedArray cache slot when a register can actually be
    // read more than once in a single invocation (either >= 2 static sites or
    // inside a loop). A single non-loop read starts at epoch 0 and can never
    // hit.
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for (ip, instr) in proto.code.iter().enumerate() {
        let target = match *instr {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => Some(target as usize),
            _ => None,
        };
        if let Some(t) = target {
            if t <= ip {
                loops.push((t, ip));
            }
        }
    }
    let mut counts: Vec<(u16, u32, bool)> = Vec::new();
    for (ip, instr) in proto.code.iter().enumerate() {
        if let Instr::GetIndex { obj, .. } | Instr::SetIndex { obj, .. } = *instr {
            let in_loop = loops.iter().any(|&(s, e)| s <= ip && ip <= e);
            match counts.iter_mut().find(|(r, _, _)| *r == obj) {
                Some((_, n, lp)) => {
                    *n += 1;
                    *lp |= in_loop;
                }
                None => counts.push((obj, 1, in_loop)),
            }
        }
    }
    counts.retain(|&(_, n, lp)| n >= 2 || lp);
    crate::cold_sort::sort_by(&mut counts, |a, b| (b.2, b.1).cmp(&(a.2, a.1)));
    counts.into_iter().take(12).map(|(r, _, _)| r).collect()
}

/// `dst = obj[key]` through the typed array `obj`'s register held when this
/// body last read through it, with no call: the record at `[rsp + slot]`
/// (`jit_get_index_ta_fill`) is trusted while the register holds the same
/// object (bits, then its slot version, as a freed slot's reuse bumps it) and
/// no buffer has moved since (`TA_DATA_EPOCH`); then an Int key below the
/// recorded count reads its element through `stub` (`emit_ta_read_stub`).
/// A record that does not match is filled again by the helper, which does
/// the read; a key that is no Int, an index past the count and a receiver
/// the helper declined (count 0) fall through to the caller's `jit_get_index`
/// call. Clobbers rax, rcx, rdx, r8-r11, xmm0, xmm1, as that call does.
#[allow(clippy::too_many_arguments)]
fn emit_ta_cache_get(
    ops: &mut crate::codegen::X64Asm,
    slot: i32,
    dst: u16,
    obj: u16,
    key: u16,
    stub: dynasmrt::DynamicLabel,
    bail: dynasmrt::DynamicLabel,
    done: dynasmrt::DynamicLabel,
    note: u64,
) {
    let fill = ops.new_dynamic_label();
    let general = ops.new_dynamic_label();
    let past = if note != 0 { ops.new_dynamic_label() } else { general };
    let epoch = &crate::heap::TA_DATA_EPOCH as *const _ as i64;
    let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
    let has_ta = crate::vm::host_api::JIT_HAS_TYPED_ARRAY_OFFSET as i32;
    let helper = crate::vm::jit_get_index_ta_fill as *const () as i64;
    dynasm!(ops
        // Fast reject non-Int keys (string/symbol `o[k]`) and VMs with no
        // TypedArrays before touching the cache slot or calling `ta_fill`.
        ; mov rdx, [rbx + dreg(key)]
        ; mov r10, rdx
        ; shr r10, 48
        ; cmp r10d, INT_TAG_HI as i32
        ; jne => general
        ; cmp BYTE [rdi + has_ta], 0
        ; je => general
        ; mov rax, [rbx + dreg(obj)]
        ; cmp rax, [rsp + slot]
        ; jne => fill
        // A receiver the helper declined (count 0) goes straight on, before
        // the guards that license the base: the general path is right for
        // any receiver, and most that reach here (strings, dense Arrays the
        // mirror missed) are such.
        ; mov r11, [rsp + slot + 16]
        ; test r11, r11
        ; jz => general
        ; mov r10, QWORD epoch
        ; mov r10, [r10]
        ; cmp r10, [rsp + slot + 32]
        ; jne => fill
        ; mov r10, [rdi + versions]
        ; mov ecx, eax
        ; mov r10d, [r10 + rcx * 4]
        ; cmp r10d, [rsp + slot + 28]
        ; jne => fill
        ; mov edx, edx                         // a negative index is huge
        ; cmp rdx, r11
        ; jae => past
        ; mov r9, [rsp + slot + 8]
        ; movzx ecx, BYTE [rsp + slot + 24]
        ; call => stub
        ; mov [rbx + dreg(dst)], rax
        ; jmp => done
        ; => fill
        ; mov rcx, rdi
        ; mov r8, rdx                          // key_bits (already loaded)
        ; mov rdx, rax                         // obj_bits
        ; lea r9, [rsp + slot]
        ; mov rax, QWORD helper
        ; call rax
        ; .bytes crate::codegen::CMP_DEOPT
        ; je => bail
        ; mov [rbx + dreg(dst)], rax
    );
    emit_ta_note(ops, slot, note);
    dynasm!(ops ; jmp => done);
    if note != 0 {
        // Compiled for the kind, the read could not answer `undefined`.
        dynasm!(ops
            ; => past
            ; mov r11, QWORD note as i64
            ; mov BYTE [r11], TA_FB_MIXED as i8
        );
    }
    dynasm!(ops ; => general);
}

/// The typed array just recorded at `[rsp + slot]` is what the site whose
/// byte is at `note` met (`Jit::arith_table`). Clobbers rcx and r11.
fn emit_ta_note(ops: &mut crate::codegen::X64Asm, slot: i32, note: u64) {
    if note == 0 {
        return;
    }
    let (seen, end) = (ops.new_dynamic_label(), ops.new_dynamic_label());
    dynasm!(ops
        // Nothing recorded, or an empty array.
        ; cmp QWORD [rsp + slot + 16], 0
        ; je => end
        ; movzx ecx, BYTE [rsp + slot + 24]
        ; inc ecx
        ; mov r11, QWORD note as i64
        ; cmp BYTE [r11], cl
        ; je => end
        ; cmp BYTE [r11], 0
        ; jne => seen
        ; mov BYTE [r11], cl
        ; jmp => end
        ; => seen
        ; mov BYTE [r11], TA_FB_MIXED as i8
        ; => end
    );
}

/// `obj[key] = val` through the typed array `obj`'s register held when this
/// body last went through it, as [`emit_ta_cache_get`] reads: the same
/// record and guards, a writable buffer (the record's byte 25), an Int key
/// below the count, and a Number `stub` (`emit_ta_write_stub`) can store
/// without ToNumber or a modular conversion. A record that does not match is
/// filled again by `jit_set_index_ta_fill`, which makes the write, and the
/// code continues at `after_call`, the caller's handling of its own
/// `jit_set_index` call's result; everything the stub declines falls through
/// to that call.
#[allow(clippy::too_many_arguments)]
fn emit_ta_cache_set(
    ops: &mut crate::codegen::X64Asm,
    slot: i32,
    obj: u16,
    key: u16,
    val: u16,
    stub: dynasmrt::DynamicLabel,
    done: dynasmrt::DynamicLabel,
    after_call: dynasmrt::DynamicLabel,
    note: u64,
) {
    let fill = ops.new_dynamic_label();
    let general = ops.new_dynamic_label();
    let epoch = &crate::heap::TA_DATA_EPOCH as *const _ as i64;
    let versions = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
    let has_ta = crate::vm::host_api::JIT_HAS_TYPED_ARRAY_OFFSET as i32;
    let helper = crate::vm::jit_set_index_ta_fill as *const () as i64;
    dynasm!(ops
        ; mov rdx, [rbx + dreg(key)]
        ; mov r10, rdx
        ; shr r10, 48
        ; cmp r10d, INT_TAG_HI as i32
        ; jne => general
        ; cmp BYTE [rdi + has_ta], 0
        ; je => general
        ; mov rax, [rbx + dreg(obj)]
        ; cmp rax, [rsp + slot]
        ; jne => fill
        ; mov r11, [rsp + slot + 16]
        ; test r11, r11
        ; jz => general
        ; mov r10, QWORD epoch
        ; mov r10, [r10]
        ; cmp r10, [rsp + slot + 32]
        ; jne => fill
        ; mov r10, [rdi + versions]
        ; mov ecx, eax
        ; mov r10d, [r10 + rcx * 4]
        ; cmp r10d, [rsp + slot + 28]
        ; jne => fill
        ; cmp BYTE [rsp + slot + 25], 0
        ; je => general
        ; mov edx, edx
        ; cmp rdx, r11
        ; jae => general
        ; mov r9, [rsp + slot + 8]
        ; movzx ecx, BYTE [rsp + slot + 24]
        ; mov r8, [rbx + dreg(val)]
        ; call => stub
        ; test eax, eax
        ; jnz => done
        ; jmp => general
        ; => fill
        ; lea r10, [rsp + slot]
        ; mov [rsp + 32], r10                   // 5th arg: the record
        ; mov rcx, rdi
        ; mov r8, rdx                           // key_bits (already loaded)
        ; mov rdx, rax                          // obj_bits
        ; mov r9, [rbx + dreg(val)]
        ; mov rax, QWORD helper
        ; call rax
    );
    emit_ta_note(ops, slot, note);
    dynasm!(ops
        ; jmp => after_call
        ; => general
    );
}

/// The element write `emit_ta_cache_set` calls: `ecx` the kind, `r9` the
/// element base, `rdx` the index, in bounds, `r8` the Value. Stores what
/// `ta_element_set` stores for an Int into any kind (its low bits, clamped
/// for Uint8Clamped, converted for the float kinds) and for a double into
/// a float kind, and returns 1 in `eax`; anything else (a double into an
/// integer kind, a non-Number) stores nothing and returns 0. Clobbers r10,
/// xmm0.
pub(crate) fn emit_ta_write_stub(ops: &mut crate::codegen::X64Asm, stub: dynasmrt::DynamicLabel) {
    let (int, dbl, fail, ok) = (
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
    );
    let (i8_, i16_, i32_, clamp, f32i, f64i, f32d) = (
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
    );
    dynasm!(ops
        ; => stub
        ; mov r10, r8
        ; shr r10, 48
        ; cmp r10d, INT_TAG_HI as i32
        ; je => int
        ; sub r10d, (INT_TAG_HI + 1) as i32
        ; cmp r10d, 3                           // Bool/Null/Undefined/Heap
        ; jbe => fail
        // A double: only into a float kind (fall through directly from tag check).
        ; => dbl
        ; cmp ecx, 7 ; je => f32d
        ; cmp ecx, 8 ; jne => fail
        ; mov QWORD [r9 + rdx * 8], r8
        ; jmp => ok
        ; => f32d
        ; movq xmm0, r8
        ; cvtsd2ss xmm0, xmm0
        ; movss DWORD [r9 + rdx * 4], xmm0
        ; => ok
        ; mov eax, 1
        ; ret
        // An Int: its low bits for the integer kinds (ToInt8 and the rest of
        // an int32 are its truncation), clamped for Uint8Clamped.
        ; => int
        ; cmp ecx, 1 ; je => i8_
        ; cmp ecx, 5 ; je => i32_
        ; cmp ecx, 7 ; je => f32i
        ; cmp ecx, 8 ; je => f64i
        ; cmp ecx, 2 ; je => clamp
        ; cmp ecx, 6 ; je => i32_
        ; cmp ecx, 0 ; je => i8_
        ; cmp ecx, 3 ; je => i16_
        ; cmp ecx, 4 ; je => i16_
        ; jmp => fail
        ; => i8_
        ; mov BYTE [r9 + rdx], r8b
        ; jmp => ok
        ; => i16_
        ; mov WORD [r9 + rdx * 2], r8w
        ; jmp => ok
        ; => i32_
        ; mov DWORD [r9 + rdx * 4], r8d
        ; jmp => ok
        ; => clamp
        ; mov r10d, r8d
        ; test r10d, r10d
        ; jns >nonneg
        ; xor r10d, r10d
        ; nonneg:
        ; cmp r10d, 255
        ; jle >store
        ; mov r10d, 255
        ; store:
        ; mov BYTE [r9 + rdx], r10b
        ; jmp => ok
        ; => f32i
        ; cvtsi2ss xmm0, r8d
        ; movss DWORD [r9 + rdx * 4], xmm0
        ; jmp => ok
        ; => f64i
        ; cvtsi2sd xmm0, r8d
        ; movsd QWORD [r9 + rdx * 8], xmm0
        ; jmp => ok
        ; => fail
        ; xor eax, eax
        ; ret
    );
}

enum DeferredPropCold {
    Get {
        miss_lbl: dynasmrt::DynamicLabel,
        cont: dynasmrt::DynamicLabel,
        bail: dynasmrt::DynamicLabel,
        acc: Option<dynasmrt::DynamicLabel>,
        acc_lane_join: Option<dynasmrt::DynamicLabel>,
        quick_len: bool,
        /// The `%Array.prototype%` slot an Array receiver's read of this
        /// name loads (`emit_inline_arr_proto_prop`), if it is one of
        /// `ARR_PROTO_FAST_NAMES`.
        arr_proto: Option<u64>,
        kind_proto: Option<usize>,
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
        miss_lbl: dynasmrt::DynamicLabel,
        cont: dynasmrt::DynamicLabel,
        bail: dynasmrt::DynamicLabel,
        acc: Option<dynasmrt::DynamicLabel>,
        acc_lane_join: Option<dynasmrt::DynamicLabel>,
        mega_target: Option<dynasmrt::DynamicLabel>,
        dyn_setter: Option<dynasmrt::DynamicLabel>,
        key_id: u32,
        obj: u16,
        val: u16,
        name: u32,
        ic_site: u32,
        packed: u64,
        packed_fip: u64,
    },
}

/// Inline guard that accepts heap values with `HotMirror::CLEAR` (`Array` and
/// collections with `arr_props`) or a collection kind tag (`Map`, `Set`,
/// `WeakMap`, `WeakSet`), rejecting plain/shaped/class/dict JS objects,
/// strings, functions, RegExps, and primitives before a Win64 FFI call.
/// Leaves `rdx = [rbx + obj_off]` on fallthrough.
pub(crate) fn emit_guard_hot_mirror_clear(
    ops: &mut crate::codegen::X64Asm,
    obj_off: i32,
    decline: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF};
    const _: () = assert!(JIT_HOT_FID_OFF == 4 && JIT_HOT_VALS_OFF == 8);
    let ok = ops.new_dynamic_label();
    dynasm!(ops
        ; mov rdx, [rbx + obj_off]
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline
        ; mov eax, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r10, [r10 + rax * 8]
        ; cmp DWORD [r10 + rax * 8], crate::shape::DICT as i32
        ; jne => decline
        ; cmp QWORD [r10 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => decline
        ; mov r11d, DWORD [r10 + rax * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp r11d, crate::heap::FID_MIRROR_NONE as i32
        ; je => ok
        ; sub r11d, crate::heap::FID_MIRROR_WEAKSET as i32
        ; cmp r11d, (crate::heap::FID_MIRROR_MAP - crate::heap::FID_MIRROR_WEAKSET) as i32
        ; ja => decline
        ; => ok
    );
}

/// Inline guard accepting `HotMirror::STR` or `HotMirror::CLEAR` (strings and
/// arrays), rejecting shaped/class/non-empty-dict JS objects, functions, and
/// primitives before a String/Array builtin Win64 FFI call.
/// Leaves `rdx = [rbx + obj_off]` on fallthrough.
pub(crate) fn emit_guard_hot_mirror_clear_or_str(
    ops: &mut crate::codegen::X64Asm,
    obj_off: i32,
    decline: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF};
    const _: () = assert!(JIT_HOT_FID_OFF == 4 && JIT_HOT_VALS_OFF == 8);
    let clear_lo_hi: u64 =
        ((crate::heap::FID_MIRROR_NONE as u64) << 32) | (crate::shape::DICT as u64);
    let str_lo_hi: u64 =
        ((crate::heap::FID_MIRROR_STR as u64) << 32) | (crate::shape::DICT as u64);
    let ok = ops.new_dynamic_label();
    dynasm!(ops
        ; mov rdx, [rbx + obj_off]
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline
        ; mov eax, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r10, [r10 + rax * 8]
        ; mov rax, [r10 + rax * 8]
        ; mov r11, QWORD str_lo_hi as i64
        ; cmp rax, r11
        ; je => ok
        ; mov r11, QWORD clear_lo_hi as i64
        ; cmp rax, r11
        ; jne => decline
        ; mov eax, edx
        ; cmp QWORD [r10 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => decline
        ; => ok
    );
}

/// Shared per-function inline `Vm::instanceof_pair_memo` probe for `Instr::InstanceOfDyn`.
/// Input: `rdx = val_bits`, `r8 = ctor_bits`, `rdi = vm`.
/// Output: `rax = Value::bool(...).bits()` on memo hit, or `SELF_CALL_DEOPT` on miss.
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) fn emit_instanceof_pair_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_PROTO_IDX_OFFSET,
        JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET, JIT_FN_PROPS_GEN_OFFSET,
        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_LEN_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET,
        JIT_INSTANCEOF_PAIR_MEMO_RAW_OFFSET, JIT_OBJ_PROTO_IDX_OFFSET, JIT_PROTO_LEN_OFFSET,
        JIT_PROTO_RAW_OFFSET,
    };
    const _: () = assert!(crate::vm::INSTANCEOF_PAIR_SLOTS == 4096);
    let v_is_heap = ops.new_dynamic_label();
    let not_str = ops.new_dynamic_label();
    let proto_loaded = ops.new_dynamic_label();
    let check_shaped = ops.new_dynamic_label();
    let check_arr = ops.new_dynamic_label();
    let use_proto_bits = ops.new_dynamic_label();
    let probe = ops.new_dynamic_label();
    let miss = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        // 1. Check rhs (`c` in r8) is TAG_HEAP; ci in r9d.
        ; mov r9, r8
        ; shr r9, 48
        ; cmp r9d, TAG_HEAP_HI as i32
        ; jne => miss
        ; mov r9d, r8d
        // 2. Compute `v_key` in ecx matching `Vm::instanceof_v_key(v)`.
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; je => v_is_heap
        ; mov ecx, crate::heap::FID_MIRROR_STR as i32
        ; jmp => probe
        ; => v_is_heap
        ; mov r10d, edx
        ; cmp r10d, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
        ; jae => miss
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + r10 * 8]
        ; mov eax, DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp eax, crate::heap::FID_MIRROR_STR as i32
        ; jne => not_str
        ; mov ecx, eax
        ; jmp => probe
        ; => not_str
        ; mov r8d, DWORD [r11 + r10 * 8]
        // Load p_bits = proto_of[vi] into r11 (0 if absent / OOB).
        ; xor r11d, r11d
        ; cmp r10, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => proto_loaded
        ; mov rcx, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r11, [rcx + r10 * 8]
        ; => proto_loaded
        // Case A: class instance (fid >= FID_MIRROR_CLASS && fid != FID_MIRROR_NONE).
        ; cmp eax, crate::heap::FID_MIRROR_CLASS as i32
        ; jb => check_shaped
        ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
        ; je => check_shaped
        ; test r11, r11
        ; jnz => use_proto_bits
        ; mov ecx, eax
        ; jmp => probe
        // Case B: shaped plain object (shape != 0 && fid == FID_MIRROR_NONE).
        ; => check_shaped
        ; test r8d, r8d
        ; jz => check_arr
        ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
        ; jne => miss
        ; test r11, r11
        ; jnz => use_proto_bits
        ; mov ecx, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; jmp => probe
        // Case C: dense Array (`arr_mirror_live(vi)`).
        ; => check_arr
        ; cmp r10d, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => miss
        ; mov rcx, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; shl r10, 4
        ; cmp QWORD [rcx + r10], 0
        ; je => miss
        ; test r11, r11
        ; jnz => use_proto_bits
        ; mov ecx, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
        ; jmp => probe
        ; => use_proto_bits
        ; mov rax, r11
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => miss
        ; mov ecx, r11d
        // 3. Direct-mapped 4096-slot `instanceof_pair_memo` probe (32B stride).
        ; => probe
        ; test ecx, ecx
        ; jz => miss
        ; mov eax, ecx
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; mov r10d, r9d
        ; imul r10d, r10d, 0x85EB_CA77u32 as i32
        ; xor eax, r10d
        ; imul eax, eax, 0x27D4_EB2Fu32 as i32
        ; shr eax, 20
        ; shl rax, 5
        ; add rax, [rdi + JIT_INSTANCEOF_PAIR_MEMO_RAW_OFFSET as i32]
        ; cmp DWORD [rax], ecx
        ; jne => miss
        ; cmp DWORD [rax + 4], r9d
        ; jne => miss
        ; mov r10d, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp DWORD [rax + 8], r10d
        ; jne => miss
        ; mov r10d, DWORD [rdi + JIT_FN_PROPS_GEN_OFFSET as i32]
        ; cmp DWORD [rax + 12], r10d
        ; jne => miss
        ; mov r10d, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
        ; cmp DWORD [rax + 16], r10d
        ; jne => miss
        ; movzx eax, BYTE [rax + 20]
        ; mov rcx, QWORD BOOL_TAG as i64
        ; or rax, rcx
        ; ret
        ; => miss
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Shared per-function `===` slow stub (called via near `call` from `Instr::Eq`
/// and `Instr::Ne` when either operand is a double or both are distinct Heap
/// values). Input: `rax = a_bits`, `rcx = b_bits`, `rdi = vm`. Output: `eax = 1`
/// iff `a === b`, `0` otherwise. Preserves callee-saved registers.
pub(crate) fn emit_strict_eq_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    strict_eq_helper: usize,
) {
    let a_dbl = ops.new_dynamic_label();
    let b_dbl = ops.new_dynamic_label();
    let both_dbl = ops.new_dynamic_label();
    let check_atoms = ops.new_dynamic_label();
    let check_obj_id = ops.new_dynamic_label();
    let check_b_obj = ops.new_dynamic_label();
    let check_b_str = ops.new_dynamic_label();
    let both_str = ops.new_dynamic_label();
    let both_packed = ops.new_dynamic_label();
    let a_packed_b_heap = ops.new_dynamic_label();
    let mix_loop = ops.new_dynamic_label();
    let both_heap_chk = ops.new_dynamic_label();
    let cmp8_loop = ops.new_dynamic_label();
    let cmp4_chk = ops.new_dynamic_label();
    let cmp1_loop = ops.new_dynamic_label();
    let ret_true = ops.new_dynamic_label();
    let ret_false = ops.new_dynamic_label();
    let call_helper = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; mov rdx, rax
        ; shr rdx, 48
        ; sub edx, TAG_LO as i32
        ; cmp edx, (TAG_HI - TAG_LO) as i32
        ; ja => a_dbl
        ; mov r8, rcx
        ; shr r8, 48
        ; sub r8d, TAG_LO as i32
        ; cmp r8d, (TAG_HI - TAG_LO) as i32
        ; ja => b_dbl
        // Both distinct Heap values: interned prefix or Heap::atoms inequality.
        ; mov edx, eax
        ; mov r10d, ecx
        ; cmp edx, USER_OBJ_START as i32
        ; jae => check_atoms
        ; cmp r10d, USER_OBJ_START as i32
        ; jb => ret_false
        ; => check_atoms
        ; mov r11, [rdi + crate::vm::host_api::JIT_ATOMS_WORDS_OFFSET as i32]
        ; mov r8, rdx
        ; shr r8, 6
        ; cmp r8, r11
        ; jae => check_obj_id
        ; mov r9, r10
        ; shr r9, 6
        ; cmp r9, r11
        ; jae => check_obj_id
        ; mov r11, [rdi + crate::vm::host_api::JIT_ATOMS_RAW_OFFSET as i32]
        ; mov r8, [r11 + r8 * 8]
        ; bt r8, rdx
        ; jnc => check_obj_id
        ; mov r9, [r11 + r9 * 8]
        ; bt r9, r10
        ; jc => ret_false
        // Distinct heap values where either side is an Object / Func / Closure /
        // Class instance / Ctor are always `!==` (identity equality only).
        ; => check_obj_id
        ; mov r11, [rdi + crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r8, [r11 + rdx * 8]
    );
    if crate::codegen::opt::opt_strict_eq_fid_first_enabled() {
        dynasm!(ops
            ; mov r9d, DWORD [r8 + rdx * 8 + crate::vm::host_api::JIT_HOT_FID_OFF as i32]
            ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
            ; je => check_b_str
            ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
            ; jne => ret_false
            ; cmp DWORD [r8 + rdx * 8], 0
            ; jne => ret_false
            ; cmp QWORD [r8 + rdx * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32], 0
            ; jne => ret_false
            ; => check_b_obj
            ; lea r8, [r11 + r10 * 8]
            ; mov r9d, DWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_FID_OFF as i32]
            ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
            ; je => call_helper
            ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
            ; jne => ret_false
            ; cmp DWORD [r8 + r10 * 8], 0
            ; jne => ret_false
            ; cmp QWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32], 0
            ; jne => ret_false
            ; jmp => call_helper
            ; => check_b_str
            ; lea r8, [r11 + r10 * 8]
            ; mov r9d, DWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_FID_OFF as i32]
            ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
            ; je => both_str
            ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
            ; jne => ret_false
            ; cmp DWORD [r8 + r10 * 8], 0
            ; jne => ret_false
            ; cmp QWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32], 0
            ; jne => ret_false
            ; jmp => call_helper
        );
    } else {
        dynasm!(ops
            ; cmp DWORD [r8 + rdx * 8], 0
            ; jne => ret_false
            ; cmp QWORD [r8 + rdx * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32], 0
            ; jne => ret_false
            ; mov r9d, DWORD [r8 + rdx * 8 + crate::vm::host_api::JIT_HOT_FID_OFF as i32]
            ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
            ; je => check_b_str
            ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
            ; jne => ret_false
            ; => check_b_obj
            ; lea r8, [r11 + r10 * 8]
            ; cmp DWORD [r8 + r10 * 8], 0
            ; jne => ret_false
            ; cmp QWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32], 0
            ; jne => ret_false
            ; mov r9d, DWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_FID_OFF as i32]
            ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
            ; je => call_helper
            ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
            ; je => call_helper
            ; jmp => ret_false
            ; => check_b_str
            ; lea r8, [r11 + r10 * 8]
            ; cmp DWORD [r8 + r10 * 8], 0
            ; jne => ret_false
            ; cmp QWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_VALS_OFF as i32], 0
            ; jne => ret_false
            ; mov r9d, DWORD [r8 + r10 * 8 + crate::vm::host_api::JIT_HOT_FID_OFF as i32]
            ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
            ; je => both_str
            ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
            ; je => call_helper
            ; jmp => ret_false
        );
    }
    dynasm!(ops
        // Both sides are non-empty flat `HeapObj::Str`: check inline-packed
        // 8-byte ASCII `upvals_mirror` FIRST so short-string mismatches avoid
        // loading `this_mirror` completely; only load `this_mirror` on a packed
        // bit-match (to distinguish trailing NULs) or for heap-backed strings.
        ; => both_str
        ; mov r11, [rdi + crate::vm::host_api::JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
        ; mov r8, [r11 + rdx * 8]
        ; test r8, r8
        ; jz => call_helper
        ; mov r9, [r11 + r10 * 8]
        ; test r9, r9
        ; jz => call_helper
        ; mov r11, r8
        ; and r11, r9
        ; js => both_packed
        ; mov r11, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
        ; mov rdx, [r11 + rdx * 8]
        ; cmp rdx, [r11 + r10 * 8]
        ; jne => ret_false
        ; test r8, r8
        ; js => a_packed_b_heap
        ; test r9, r9
        ; jns => both_heap_chk
        ; xchg r8, r9
        ; => a_packed_b_heap
        ; cmp r9, 1
        ; jle => call_helper
        // r8 = STR_MIRROR_INLINE_BIT | bytes_le(a), r9 = heap ptr(b), rdx = len (1..=8).
        ; mov r11, r8
        ; btr r11, 63
        ; xor r10d, r10d
        ; => mix_loop
        ; movzx eax, BYTE [r9 + r10]
        ; cmp al, r11b
        ; jne => ret_false
        ; shr r11, 8
        ; inc r10
        ; cmp r10, rdx
        ; jb => mix_loop
        ; jmp => ret_true
        ; => both_heap_chk
        ; cmp r8, 1
        ; jle => call_helper
        ; cmp r9, 1
        ; jle => call_helper
        ; xor r10d, r10d
        ; => cmp8_loop
        ; lea r11, [r10 + 8]
        ; cmp r11, rdx
        ; ja => cmp4_chk
        ; mov rax, [r8 + r10]
        ; cmp rax, [r9 + r10]
        ; jne => ret_false
        ; mov r10, r11
        ; jmp => cmp8_loop
        ; => cmp4_chk
        ; lea r11, [r10 + 4]
        ; cmp r11, rdx
        ; ja => cmp1_loop
        ; mov eax, DWORD [r8 + r10]
        ; cmp eax, DWORD [r9 + r10]
        ; jne => ret_false
        ; mov r10, r11
        ; => cmp1_loop
        ; cmp r10, rdx
        ; jae => ret_true
        ; movzx eax, BYTE [r8 + r10]
        ; cmp al, BYTE [r9 + r10]
        ; jne => ret_false
        ; inc r10
        ; jmp => cmp1_loop
        ; => both_packed
        ; cmp r8, r9
        ; jne => ret_false
        ; mov r11, [rdi + crate::vm::host_api::JIT_THIS_MIRROR_RAW_OFFSET as i32]
        ; mov rdx, [r11 + rdx * 8]
        ; cmp rdx, [r11 + r10 * 8]
        ; sete al
        ; movzx eax, al
        ; ret
        ; => ret_true
        ; mov eax, 1
        ; ret
        ; => ret_false
        ; xor eax, eax
        ; ret
        ; => a_dbl
        ; mov r8, rcx
        ; shr r8, 48
        ; sub r8d, TAG_LO as i32
        ; cmp r8d, (TAG_HI - TAG_LO) as i32
        ; ja => both_dbl
        ; test r8d, r8d                       // b is Int iff r8d == 0
        ; jnz => ret_false
        ; movq xmm0, rax
        ; cvtsi2sd xmm1, ecx
        ; ucomisd xmm0, xmm1
        ; sete al
        ; setnp cl
        ; and al, cl
        ; movzx eax, al
        ; ret
        ; => b_dbl
        ; test edx, edx                       // a is Int iff edx == 0
        ; jnz => ret_false
        ; cvtsi2sd xmm0, eax
        ; movq xmm1, rcx
        ; ucomisd xmm0, xmm1
        ; sete al
        ; setnp cl
        ; and al, cl
        ; movzx eax, al
        ; ret
        ; => both_dbl
        ; movq xmm0, rax
        ; movq xmm1, rcx
        ; ucomisd xmm0, xmm1
        ; sete al
        ; setnp cl
        ; and al, cl
        ; movzx eax, al
        ; ret
        ; => call_helper
        ; sub rsp, 40                         // 32B shadow + 8B alignment
        ; mov rdx, rax
        ; mov r8, rcx
        ; mov rcx, rdi
        ; mov rax, QWORD strict_eq_helper as i64
        ; call rax
        ; add rsp, 40
        ; ret
    );
}

/// Shared per-function truthiness stub for Heap / Double / SmallBigInt values.
/// Input: `rax = val_bits`, `r10d = (rax >> 48) as u32`, `rdi = vm`.
/// Output: `eax = 0` or `1`. Preserves callee-saved registers.
pub(crate) fn emit_truthy_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    truthy_helper: usize,
) {
    use crate::vm::host_api::{
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_HAS_NON_INTERNED_FALSY_OFFSET,
        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_HTMLDDA_IDX_OFFSET,
        JIT_HTMLDDA_SCALAR_ENABLED_OFFSET,
    };
    let call_helper = ops.new_dynamic_label();
    let ret_true = ops.new_dynamic_label();
    let ret_false = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; cmp r10d, 0x7FFD
        ; jne => call_helper
        ; cmp BYTE [rdi + JIT_HTMLDDA_SCALAR_ENABLED_OFFSET as i32], 0
        ; je => call_helper
        ; mov r10d, eax                       // zero-extended heap idx
        ; cmp r10d, DWORD [rdi + JIT_HTMLDDA_IDX_OFFSET as i32]
        ; je => ret_false                     // IsHTMLDDA is falsy
        ; cmp r10d, crate::heap::INTERN_EMPTY as i32
        ; je => ret_false                     // interned "" is falsy
        ; cmp BYTE [rdi + JIT_HAS_NON_INTERNED_FALSY_OFFSET as i32], 0
        ; je => ret_true                      // zero-DRAM proof: every other heap value is truthy
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + r10 * 8]
        ; cmp DWORD [r11 + r10 * 8], 0        // settled non-DICT object
        ; jne => ret_true
        ; cmp DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_NONE as i32
        ; jne => ret_true                     // non-empty Str, Func/Closure, Class instance, Ctor
        ; cmp QWORD [r11 + r10 * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => ret_true                     // settled DICT HeapObj::Object is truthy
        ; cmp r10d, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => call_helper
        ; mov r11, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; shl r10, 4
        ; cmp QWORD [r11 + r10], 0            // live dense Array is truthy
        ; jne => ret_true
        ; => call_helper
        ; sub rsp, 40                         // 32B shadow + 8B alignment
        ; mov rcx, rdi
        ; mov rdx, rax
        ; mov rax, QWORD truthy_helper as i64
        ; call rax
        ; add rsp, 40
        ; ret
        ; => ret_true
        ; mov eax, 1
        ; ret
        ; => ret_false
        ; xor eax, eax
        ; ret
    );
}

/// Shared per-function `==` / `!=` stub.
/// Input: `rdx = a_bits`, `r8 = b_bits`, `r9d = is_ne` (0/1), `rdi = vm`.
/// Output: `rax = Value::bool(...).bits()` or `SELF_CALL_DEOPT`.
/// Leaves `rdx`, `r8`, `r9` untouched so the slow path calls `jit_loose_eq` directly.
pub(crate) fn emit_loose_eq_stub(ops: &mut crate::codegen::X64Asm, stub: dynasmrt::DynamicLabel) {
    use crate::vm::host_api::{JIT_HTMLDDA_IDX_OFFSET, JIT_HTMLDDA_SCALAR_ENABLED_OFFSET};
    let helper = crate::vm::jit_loose_eq as *const () as usize;
    let not_both_int = ops.new_dynamic_label();
    let a_nullish = ops.new_dynamic_label();
    let b_nullish = ops.new_dynamic_label();
    let check_other = ops.new_dynamic_label();
    let equal = ops.new_dynamic_label();
    let not_equal = ops.new_dynamic_label();
    let slow_call = ops.new_dynamic_label();
    let (a_int, a_num) = (ops.new_dynamic_label(), ops.new_dynamic_label());
    let (b_int, b_num) = (ops.new_dynamic_label(), ops.new_dynamic_label());
    dynasm!(ops
        ; => stub
        ; mov rcx, rdx
        ; shr rcx, 48
        ; cmp ecx, INT_TAG_HI as i32
        ; jne => not_both_int
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, INT_TAG_HI as i32
        ; jne => not_both_int
        ; cmp edx, r8d
        ; je => equal
        ; jmp => not_equal
        ; => not_both_int
        ; mov r11, QWORD Value::NULL.bits() as i64
        ; mov r10, QWORD Value::UNDEFINED.bits() as i64
        ; cmp rdx, r11
        ; je => a_nullish
        ; cmp rdx, r10
        ; je => a_nullish
        ; cmp r8, r11
        ; je => b_nullish
        ; cmp r8, r10
        ; je => b_nullish
        // Numbers and booleans compare as Numbers.
        ; mov rax, rdx
        ; shr rax, 48
        ; sub eax, INT_TAG_HI as i32
        ; cmp eax, 1
        ; jbe => a_int
        ; cmp eax, 4
        ; jbe => slow_call
        ; movq xmm0, rdx
        ; jmp => a_num
        ; => a_int
        ; xorps xmm0, xmm0
        ; cvtsi2sd xmm0, edx
        ; => a_num
        ; mov rax, r8
        ; shr rax, 48
        ; sub eax, INT_TAG_HI as i32
        ; cmp eax, 1
        ; jbe => b_int
        ; cmp eax, 4
        ; jbe => slow_call
        ; movq xmm1, r8
        ; jmp => b_num
        ; => b_int
        ; xorps xmm1, xmm1
        ; cvtsi2sd xmm1, r8d
        ; => b_num
        ; ucomisd xmm0, xmm1
        ; jp => not_equal
        ; je => equal
        ; jmp => not_equal
        ; => a_nullish
        ; mov rax, r8
        ; jmp => check_other
        ; => b_nullish
        ; mov rax, rdx
        ; => check_other
        ; cmp rax, r11
        ; je => equal
        ; cmp rax, r10
        ; je => equal
        ; mov rcx, rax
        ; shr rcx, 48
        ; cmp ecx, TAG_HEAP_HI as i32
        ; jne => not_equal
        ; cmp BYTE [rdi + JIT_HTMLDDA_SCALAR_ENABLED_OFFSET as i32], 0
        ; je => slow_call
        ; cmp eax, DWORD [rdi + JIT_HTMLDDA_IDX_OFFSET as i32]
        ; je => equal
        ; => not_equal
        ; mov rax, QWORD BOOL_TAG as i64
        ; xor rax, r9
        ; ret
        ; => equal
        ; mov rax, QWORD (BOOL_TAG | 1) as i64
        ; xor rax, r9
        ; ret
        ; => slow_call
        ; sub rsp, 40                         // 32B shadow + 8B alignment
        ; mov rcx, rdi
        ; mov rax, QWORD helper as i64
        ; call rax
        ; add rsp, 40
        ; ret
    );
}

/// Shared per-function `Array.isArray(v)` stub.
/// Input: `rdx = v_bits`, `r8 = callee_bits`, `r9 = this_v_bits`, `rdi = vm`.
/// Output: `rax = Value::bool(...).bits()` or `SELF_CALL_DEOPT`.
pub(crate) fn emit_is_array_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    is_array_helper: usize,
) {
    use crate::vm::host_api::{
        JIT_ARRAY_CTOR_BITS_OFFSET, JIT_ARRAY_IS_ARRAY_BITS_OFFSET, JIT_ARR_MIRROR_LEN_OFFSET,
        JIT_ARR_MIRROR_RAW_OFFSET, JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET,
        JIT_OBJ_REALM_NONEMPTY_OFFSET,
    };
    let check_hot = ops.new_dynamic_label();
    let slow_call = ops.new_dynamic_label();
    let ret_true = ops.new_dynamic_label();
    let ret_false = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; cmp BYTE [rdi + JIT_OBJ_REALM_NONEMPTY_OFFSET as i32], 0
        ; jne => slow_call
        ; cmp r8, [rdi + JIT_ARRAY_IS_ARRAY_BITS_OFFSET as i32]
        ; jne => slow_call
        ; cmp r9, [rdi + JIT_ARRAY_CTOR_BITS_OFFSET as i32]
        ; jne => slow_call
        ; mov r10, rdx
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => ret_false
        ; mov ecx, edx
        ; cmp ecx, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => check_hot
        ; mov r11, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r10, rcx
        ; shl r10, 4
        ; cmp QWORD [r11 + r10], 0
        ; jne => ret_true
        ; => check_hot
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rcx * 8]
        ; cmp DWORD [r11 + rcx * 8], 0
        ; jne => ret_false
        ; cmp DWORD [r11 + rcx * 8 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_NONE as i32
        ; jne => ret_false
        ; => slow_call
        ; sub rsp, 40                         // 32B shadow + 8B alignment
        ; mov rcx, rdi
        ; mov rax, QWORD is_array_helper as i64
        ; call rax
        ; add rsp, 40
        ; ret
        ; => ret_true
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret
        ; => ret_false
        ; mov rax, QWORD Value::FALSE.bits() as i64
        ; ret
    );
}

/// Where an index operation that leaves its body by `out` goes first, to be
/// counted (`jit_index_bail`): one stub per way out of the body.
fn index_bail_exit(
    ops: &mut crate::codegen::X64Asm,
    stubs: &mut Vec<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)>,
    out: dynasmrt::DynamicLabel,
) -> dynasmrt::DynamicLabel {
    if let Some(&(_, lbl)) = stubs.iter().find(|&&(o, _)| o == out) {
        return lbl;
    }
    let lbl = ops.new_dynamic_label();
    stubs.push((out, lbl));
    lbl
}

/// Shared per-function inline `Vm::keyed_slot_memo` probe for `Instr::GetIndex`
/// (`o[k]` with a string key on a shaped or DICT plain object, plus zero-FFI
/// `Vm::ta_read_cache` lookup for non-negative Int keys on fixed-length
/// TypedArrays when `ta_read_lbl` is provided). Tail-jumps to `jit_get_index`
/// (or returns `SELF_CALL_DEOPT` when `get_index_helper == 0`) on any miss
/// without allocating an extra stack frame. With `by_id`, the entry of
/// `<stub:mega_prop_probe>`, a string the memo has no answer for is looked up
/// by its property key id first (`Vm::keyed_id_memo`), as `o.k` would be.
/// Input: `rdx = obj_bits`, `r8 = key_bits`, `rdi = vm`. Output: `rax = val_bits`.
pub(crate) fn emit_keyed_memo_get_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    get_index_helper: usize,
    ta_read_lbl: Option<dynasmrt::DynamicLabel>,
    by_id: Option<dynasmrt::DynamicLabel>,
) {
    use crate::vm::host_api::{
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_PROTO_IDX_OFFSET,
        JIT_ARR_PROTO_ITER_SLOT_PTR_OFFSET, JIT_ARR_PROTO_ITER_VER_OFFSET,
        JIT_DEFAULT_ARRAY_ITER_BITS_OFFSET, JIT_GLOBAL_THIS_IDX_OFFSET, JIT_HOT_FID_OFF,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_KEYED_MEMO_RAW_OFFSET,
        JIT_OBJ_PROTO_IDX_OFFSET, JIT_PROTO_BLOOM_RAW_OFFSET, JIT_PROTO_LEN_OFFSET,
        JIT_PROTO_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_SYM_ITERATOR_BITS_OFFSET,
        JIT_VERSIONS_RAW_OFFSET,
    };
    use crate::vm::{KSM_ABSENT_MASK, KSM_ABSENT_NULL_PROTO, KSM_IMMUTABLE_KEY, KSM_PURE_SHAPE};
    let proto_bloom_on =
        crate::vm::gc_trace_side_bloom_enabled() && crate::vm::proto_bloom_guard_enabled();
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    let ta_read_target = ta_read_lbl.filter(|_| crate::codegen::ta_read_cache_jit_enabled());
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    let ta_read_target: Option<dynasmrt::DynamicLabel> = {
        let _ = ta_read_lbl;
        None
    };
    let try_int_ta = ops.new_dynamic_label();
    let arr_sym_iter = ops.new_dynamic_label();
    let arr_iter_proto_ok = ops.new_dynamic_label();
    let dict_path = ops.new_dynamic_label();
    let shaped_absent = ops.new_dynamic_label();
    let dict_absent = ops.new_dynamic_label();
    let absent_default_proto = ops.new_dynamic_label();
    let check_oidx_proto_default = ops.new_dynamic_label();
    let absent_null_proto = ops.new_dynamic_label();
    let ret_undef = ops.new_dynamic_label();
    let no_entry = ops.new_dynamic_label();
    // Everything a heap receiver and a heap key can miss on goes by way of
    // the key's id.
    let slow = ops.new_dynamic_label();
    let non_heap_key_target = if ta_read_target.is_some() { try_int_ta } else { no_entry };
    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => no_entry
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => non_heap_key_target
        ; cmp r8, [rdi + JIT_SYM_ITERATOR_BITS_OFFSET as i32]
        ; je => arr_sym_iter
        ; mov r9, [rdi + JIT_KEYED_MEMO_RAW_OFFSET as i32]
        ; test r9, r9
        ; jz => slow
        ; cmp edx, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
        ; je => slow
        // Exotic receivers (`global_this`, `arr_proto`, `realm_global`,
        // `module_namespaces`, `deferred_ns_state`) are all `pin_dict` +
        // `pin_mirror_dict` so their `HotMirror.fid` has bit 31 clear (`0` or
        // `FID_MIRROR_CTOR`); the `0x8000_0000` check below rejects them in one
        // instruction without global `mod_ns_nonempty` / `deferred_ns_nonempty`
        // bail-outs that would otherwise disable the stub across all ES modules.
        ; mov eax, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; shl rax, 4
        ; add r10, rax
        ; test DWORD [r10 + JIT_HOT_FID_OFF as i32], 0x8000_0000u32 as i32
        ; jz => slow
        ; mov eax, DWORD [r10]
        ; test eax, eax
        ; jz => dict_path
        // Compare the adjacent (shape, kidx) fields in a single load.
        ; imul r11d, r8d, 0x85EB_CA77u32 as i32
        ; mov ecx, r8d
        ; shl rcx, 32
        ; or rcx, rax
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; xor eax, r11d
        ; shr eax, 20
        ; shl rax, 5
        ; add r9, rax
        ; cmp QWORD [r9], rcx
        ; jne => slow
        ; cmp BYTE [r9 + 20], 0
        ; jne => slow
        ; movzx ecx, BYTE [r9 + 21]
        ; test ecx, KSM_PURE_SHAPE as i32
        ; jz => slow
        ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, r8d
        ; mov eax, DWORD [r11 + rax * 4]
        ; cmp eax, DWORD [r9 + 12]
        ; jne => slow
        ; test ecx, KSM_ABSENT_MASK as i32
        ; jnz => shaped_absent
        ; mov r11, [r10 + JIT_HOT_VALS_OFF as i32]
        ; mov ecx, DWORD [r9 + 8]
        ; mov rax, [r11 + rcx * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; ret

        ; => shaped_absent
        ; cmp DWORD [r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_NONE as i32
        ; jne => slow
    );
    if !crate::vm::empty_shape_absent_enabled() {
        dynasm!(ops
            ; cmp DWORD [r10], crate::shape::EMPTY as i32
            ; je => slow
        );
    }
    dynasm!(ops
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => slow
        ; test ecx, KSM_ABSENT_NULL_PROTO as i32
        ; jnz => absent_null_proto

        ; => absent_default_proto
        ; mov eax, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; test eax, eax
        ; jz => slow
        ; mov ecx, DWORD [r11 + rax * 4]
        ; cmp ecx, DWORD [r9 + 8]
        ; jne => slow
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => check_oidx_proto_default
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r10 + rax * 8], 0
        ; jne => slow
        ; => check_oidx_proto_default
        ; mov eax, edx
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => ret_undef
    );
    if proto_bloom_on {
        dynasm!(ops
            ; mov r10, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
            ; mov r11d, eax
            ; shr r11d, 10
            ; mov r10, [r10 + r11 * 8]
            ; mov r11d, eax
            ; shr r11d, 4
            ; bt r10, r11
            ; jnc => ret_undef
        );
    }
    dynasm!(ops
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r10 + rax * 8], 0
        ; jne => slow
        ; => ret_undef
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; ret

        ; => absent_null_proto
        ; mov eax, edx
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r10, [r10 + rax * 8]
        ; test r10, r10
        ; jz => slow
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; je => slow
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; ret

        ; => dict_path
        ; mov r11, [r10 + JIT_HOT_VALS_OFF as i32]
        ; test r11, r11
        ; jz => slow
        ; mov eax, edx
        ; mov ecx, r8d
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; imul ecx, ecx, 0x85EB_CA77u32 as i32
        ; xor eax, ecx
        ; shr eax, 20
        ; shl rax, 5
        ; add r9, rax
        ; cmp DWORD [r9], edx
        ; jne => slow
        ; cmp DWORD [r9 + 4], r8d
        ; jne => slow
        ; cmp BYTE [r9 + 20], 1
        ; jne => slow
        ; movzx ecx, BYTE [r9 + 21]
        ; test ecx, KSM_IMMUTABLE_KEY as i32
        ; jz => slow
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, r8d
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp eax, DWORD [r9 + 12]
        ; jne => slow
        ; mov eax, edx
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp eax, DWORD [r9 + 16]
        ; jne => slow
        ; test ecx, KSM_ABSENT_MASK as i32
        ; jnz => dict_absent
        ; mov ecx, DWORD [r9 + 8]
        ; mov rax, [r11 + rcx * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; ret

        ; => dict_absent
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => slow
        ; mov r11, r10
        ; test ecx, KSM_ABSENT_NULL_PROTO as i32
        ; jnz => absent_null_proto
        ; jmp => absent_default_proto

        // Dense `arr[Symbol.iterator]` -> pristine `%Array.prototype%.values`.
        ; => arr_sym_iter
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => slow
        ; mov r9, [rdi + JIT_ARR_PROTO_ITER_SLOT_PTR_OFFSET as i32]
        ; test r9, r9
        ; jz => slow
        ; mov eax, edx
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; shl rax, 4
        ; cmp QWORD [r10 + rax], 0
        ; je => slow
        ; mov eax, edx
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => arr_iter_proto_ok
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r10 + rax * 8], 0
        ; jne => slow
        ; => arr_iter_proto_ok
        ; mov eax, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp eax, DWORD [rdi + JIT_ARR_PROTO_ITER_VER_OFFSET as i32]
        ; jne => slow
        ; mov rax, [rdi + JIT_DEFAULT_ARRAY_ITER_BITS_OFFSET as i32]
        ; cmp rax, [r9]
        ; jne => slow
        ; ret
    );
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    if let Some(ta_read_lbl) = ta_read_target {
        use crate::vm::host_api::{JIT_AB_DETACH_EPOCH_OFFSET, JIT_TA_READ_CACHE_RAW_OFFSET};
        dynasm!(ops
            // Fixed-length non-resizable TypedArray element read via `Vm::ta_read_cache`.
            // Input: `edx = aidx` (proven heap), `r8 = key_bits` (`eax = r8 >> 48`).
            ; => try_int_ta
            ; cmp eax, INT_TAG_HI as i32
            ; jne => no_entry
            ; test r8d, r8d
            ; js => no_entry
            ; mov r9, [rdi + JIT_TA_READ_CACHE_RAW_OFFSET as i32]
            ; mov eax, edx
            ; shr eax, 7
            ; xor eax, edx
            ; and eax, (crate::vm::TA_READ_CACHE_LEN - 1) as i32
            ; shl rax, 5
            ; add r9, rax
            ; cmp DWORD [r9 + 16], edx
            ; jne => no_entry
            ; mov eax, DWORD [rdi + JIT_AB_DETACH_EPOCH_OFFSET as i32]
            ; cmp DWORD [r9 + 20], eax
            ; jne => no_entry
            ; mov edx, r8d
            ; cmp rdx, [r9 + 8]
            ; jae => ret_undef
            ; movzx ecx, BYTE [r9 + 24]
            ; mov r9, [r9]
            ; jmp => ta_read_lbl
        );
    }
    dynasm!(ops
        ; => slow
    );
    if let Some(by_id) = by_id.filter(|_| crate::vm::keyed_by_id_enabled()) {
        dynasm!(ops
            ; mov r9, [rdi + crate::vm::host_api::JIT_KEYED_ID_MEMO_RAW_OFFSET as i32]
            ; test r9, r9
            ; jz => no_entry
            ; mov eax, r8d
            ; and eax, (crate::vm::KEYED_ID_MEMO_SLOTS - 1) as i32
            ; shl eax, 4
            ; add r9, rax
            ; cmp DWORD [r9], r8d
            ; jne => no_entry
            ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov eax, r8d
            ; mov eax, DWORD [r11 + rax * 4]
            ; cmp eax, DWORD [r9 + 4]
            ; jne => no_entry
            ; mov ecx, DWORD [r9 + 8]
            ; test ecx, ecx
            ; jz => no_entry
            // Keeps rdx and r8. ZF: the value is in rax.
            ; call => by_id
            ; jnz => no_entry
            ; ret
        );
    }
    dynasm!(ops
        ; => no_entry
    );
    if get_index_helper != 0 {
        dynasm!(ops
            ; mov rcx, rdi
            ; mov rax, QWORD get_index_helper as i64
            ; jmp rax
        );
    } else {
        dynasm!(ops
            ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
            ; ret
        );
    }
}

/// Shared inline `Vm::keyed_slot_memo` + dense-array `arr_mirror` probe for
/// `Instr::HasProp { brand: false }` (`key in obj`). Tail-jumps directly to
/// `jit_has_property` on any miss without allocating a stack frame.
/// Input: `rdx = key_bits`, `r8 = obj_bits`, `rdi = vm`.
/// Output: `rax = Value::bool(...).bits()` or `SELF_CALL_DEOPT`.
pub(crate) fn emit_keyed_memo_has_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    has_property_helper: usize,
) {
    use crate::vm::host_api::{
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_PROTO_IDX_OFFSET,
        JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET, JIT_DEFERRED_NS_NONEMPTY_OFFSET,
        JIT_ES5_PROTO_MEMO_RAW_OFFSET, JIT_GLOBAL_THIS_IDX_OFFSET, JIT_HOT_FID_OFF,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_KEYED_MEMO_RAW_OFFSET,
        JIT_OBJ_PROTO_IDX_OFFSET, JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
        JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    use crate::vm::{
        KSM_ABSENT_MASK, KSM_ABSENT_NULL_PROTO, KSM_CLASS_MASK, KSM_CLASS_PRESENT, KSM_ES5_PROTO,
        KSM_IMMUTABLE_KEY, KSM_PURE_SHAPE,
    };
    let check_int_key = ops.new_dynamic_label();
    let dict_path = ops.new_dynamic_label();
    let shaped_absent = ops.new_dynamic_label();
    let shaped_class_has = ops.new_dynamic_label();
    let shaped_es5_has = ops.new_dynamic_label();
    let class_has_proto_ok = ops.new_dynamic_label();
    let dict_absent = ops.new_dynamic_label();
    let absent_default_proto = ops.new_dynamic_label();
    let check_oidx_proto_default = ops.new_dynamic_label();
    let absent_null_proto = ops.new_dynamic_label();
    let ret_false = ops.new_dynamic_label();
    let slow = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => check_int_key
        ; mov r9, [rdi + JIT_KEYED_MEMO_RAW_OFFSET as i32]
        ; test r9, r9
        ; jz => slow
        ; cmp r8d, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
        ; je => slow
        ; cmp r8d, DWORD [rdi + JIT_ARR_PROTO_IDX_OFFSET as i32]
        ; je => slow
        ; mov eax, r8d
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; shl rax, 4
        ; add r10, rax
        ; test DWORD [r10 + JIT_HOT_FID_OFF as i32], 0x8000_0000u32 as i32
        ; jz => slow
        ; mov eax, DWORD [r10]
        ; test eax, eax
        ; jz => dict_path
        // Compare the adjacent (shape, kidx) fields in a single load.
        ; imul r11d, edx, 0x85EB_CA77u32 as i32
        ; mov ecx, edx
        ; shl rcx, 32
        ; or rcx, rax
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; xor eax, r11d
        ; shr eax, 20
        ; shl rax, 5
        ; add r9, rax
        ; cmp QWORD [r9], rcx
        ; jne => slow
        ; cmp BYTE [r9 + 20], 0
        ; jne => slow
        ; movzx ecx, BYTE [r9 + 21]
        ; test ecx, KSM_PURE_SHAPE as i32
        ; jz => shaped_class_has
        ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, edx
        ; mov eax, DWORD [r11 + rax * 4]
        ; cmp eax, DWORD [r9 + 12]
        ; jne => slow
        ; test ecx, KSM_ABSENT_MASK as i32
        ; jnz => shaped_absent
        ; mov r11, [r10 + JIT_HOT_VALS_OFF as i32]
        ; mov ecx, DWORD [r9 + 8]
        ; mov rax, [r11 + rcx * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret

        ; => shaped_class_has
        ; test ecx, KSM_CLASS_MASK as i32
        ; jz => shaped_es5_has
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], (crate::heap::JIT_SLOW_REALM_GLOBALS | crate::heap::JIT_SLOW_DEFERRED_NS) as i8
        ; jnz => slow
        ; mov eax, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; cmp eax, DWORD [r9 + 24]
        ; jne => slow
        ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, edx
        ; mov eax, DWORD [r11 + rax * 4]
        ; cmp eax, DWORD [r9 + 12]
        ; jne => slow
        ; mov eax, DWORD [r9 + 24]
        ; and eax, 0x7FFF_FFFF
        ; mov eax, DWORD [r11 + rax * 4]
        ; cmp eax, DWORD [r9 + 8]
        ; jne => slow
        ; mov eax, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
        ; cmp eax, DWORD [r9 + 16]
        ; jne => slow
        ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp eax, DWORD [r9 + 28]
        ; jne => slow
    );
    if crate::vm::class_reproto_latch_enabled() {
        dynasm!(ops
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CLASS_REPROTO as i8
            ; jz => class_has_proto_ok
        );
    }
    dynasm!(ops
        ; mov eax, r8d
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => class_has_proto_ok
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r10 + rax * 8], 0
        ; jne => slow
        ; => class_has_proto_ok
        ; test ecx, KSM_CLASS_PRESENT as i32
        ; jz => ret_false
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret

        ; => shaped_es5_has
        ; test ecx, KSM_ES5_PROTO as i32
        ; jz => slow
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], (crate::heap::JIT_SLOW_REALM_GLOBALS | crate::heap::JIT_SLOW_DEFERRED_NS) as i8
        ; jnz => slow
        ; cmp DWORD [r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_NONE as i32
        ; jne => slow
        ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, edx
        ; mov eax, DWORD [r11 + rax * 4]
        ; cmp eax, DWORD [r9 + 12]
        ; jne => slow
        ; mov eax, r8d
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r10, [r10 + rax * 8]
        ; mov rax, r10
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; mov r10d, r10d
        ; mov ecx, DWORD [r9 + 24]
        ; imul eax, r10d, 0x9E37_79B1u32 as i32
        ; imul r11d, ecx, 0xC2B2_AE35u32 as i32
        ; xor eax, r11d
        ; shr eax, 20
        ; shl rax, 5
        ; mov r11, [rdi + JIT_ES5_PROTO_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => slow
        ; add r11, rax
        ; mov eax, ecx
        ; shl rax, 32
        ; or rax, r10
        ; cmp QWORD [r11], rax
        ; jne => slow
        ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 8], eax
        ; jne => slow
        ; mov eax, DWORD [r11 + 12]
        ; cmp eax, -1
        ; je => ret_false
        ; cmp QWORD [r11 + 24], 0
        ; jne > es5_has_true
        ; mov r10, [r11 + 16]
        ; mov rax, [r10 + rax * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; es5_has_true:
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret

        ; => shaped_absent
        ; cmp DWORD [r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_NONE as i32
        ; jne => slow
    );
    if !crate::vm::empty_shape_absent_enabled() {
        dynasm!(ops
            ; cmp DWORD [r10], crate::shape::EMPTY as i32
            ; je => slow
        );
    }
    dynasm!(ops
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => slow
        ; test ecx, KSM_ABSENT_NULL_PROTO as i32
        ; jnz => absent_null_proto

        ; => absent_default_proto
        ; mov eax, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; test eax, eax
        ; jz => slow
        ; mov ecx, DWORD [r11 + rax * 4]
        ; cmp ecx, DWORD [r9 + 8]
        ; jne => slow
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => check_oidx_proto_default
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r10 + rax * 8], 0
        ; jne => slow
        ; => check_oidx_proto_default
        ; mov eax, r8d
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => ret_false
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r10 + rax * 8], 0
        ; jne => slow
        ; => ret_false
        ; mov rax, QWORD Value::FALSE.bits() as i64
        ; ret

        ; => absent_null_proto
        ; mov eax, r8d
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r10, [r10 + rax * 8]
        ; test r10, r10
        ; jz => slow
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; je => slow
        ; mov rax, QWORD Value::FALSE.bits() as i64
        ; ret

        ; => dict_path
        ; mov r11, [r10 + JIT_HOT_VALS_OFF as i32]
        ; test r11, r11
        ; jz => slow
        ; mov eax, r8d
        ; mov ecx, edx
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; imul ecx, ecx, 0x85EB_CA77u32 as i32
        ; xor eax, ecx
        ; shr eax, 20
        ; shl rax, 5
        ; add r9, rax
        ; cmp DWORD [r9], r8d
        ; jne => slow
        ; cmp DWORD [r9 + 4], edx
        ; jne => slow
        ; cmp BYTE [r9 + 20], 1
        ; jne => slow
        ; movzx ecx, BYTE [r9 + 21]
        ; test ecx, KSM_IMMUTABLE_KEY as i32
        ; jz => slow
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, edx
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp eax, DWORD [r9 + 12]
        ; jne => slow
        ; mov eax, r8d
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp eax, DWORD [r9 + 16]
        ; jne => slow
        ; test ecx, KSM_ABSENT_MASK as i32
        ; jnz => dict_absent
        ; mov ecx, DWORD [r9 + 8]
        ; mov rax, [r11 + rcx * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret

        ; => dict_absent
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => slow
        ; mov r11, r10
        ; test ecx, KSM_ABSENT_NULL_PROTO as i32
        ; jnz => absent_null_proto
        ; jmp => absent_default_proto

        // Dense-array `i in arr` present-element fast path via `arr_mirror`.
        ; => check_int_key
        ; cmp eax, INT_TAG_HI as i32
        ; jne => slow
        ; test edx, edx
        ; js => slow
        ; mov eax, r8d
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; shl rax, 4
        ; mov r9, [r10 + rax]
        ; test r9, r9
        ; jz => slow
        ; mov ecx, edx
        ; cmp rcx, [r10 + rax + 8]
        ; jae => slow
        ; mov r11, QWORD Value::HOLE.bits() as i64
        ; cmp [r9 + rcx * 8], r11
        ; je => slow
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret

        ; => slow
        ; mov rcx, rdi
        ; mov rax, QWORD has_property_helper as i64
        ; jmp rax
    );
}

/// Shared per-function `keyed_slot_memo` inline write stub for `SetIndex`
/// (`o[k] = v` overwriting an existing writable own data slot with a Symbol or
/// flat String key on a shaped or settled-DICT JS Object).
/// Input: `rdx = obj_bits`, `r8 = key_bits`, `r9 = val_bits`, `rdi = vm`.
/// Output: `rax = 1` on fast inline hit (no alloc / no refetch needed), or
/// tail-jumps to `jit_set_index` on any miss (returning `0` or `SELF_CALL_DEOPT`).
pub(crate) fn emit_keyed_memo_set_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    gen_lane: bool,
    set_index_helper: usize,
) {
    use crate::vm::host_api::{
        JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET, JIT_DEFERRED_NS_NONEMPTY_OFFSET,
        JIT_GLOBAL_THIS_IDX_OFFSET, JIT_HOT_FID_OFF,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_KEYED_MEMO_RAW_OFFSET,
        JIT_OBJ_PROTO_IDX_OFFSET, JIT_OBJS_RAW_OFFSET, JIT_PROTO_LEN_OFFSET,
        JIT_PROTO_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_SYM_ADD_MEMO_RAW_OFFSET,
        JIT_VERSIONS_RAW_OFFSET,
    };
    use crate::vm::{KSM_ABSENT_MASK, KSM_IMMUTABLE_KEY, KSM_PURE_SHAPE, KSM_WRITABLE_DATA};
    let rl = crate::heap::ready_layout();
    let dict_path = ops.new_dynamic_label();
    let sym_add_try = ops.new_dynamic_label();
    let barrier = ops.new_dynamic_label();
    let ret_hit = ops.new_dynamic_label();
    let slow = ops.new_dynamic_label();
    let shaped_mask = (KSM_PURE_SHAPE | KSM_WRITABLE_DATA | KSM_ABSENT_MASK) as i32;
    let shaped_want = (KSM_PURE_SHAPE | KSM_WRITABLE_DATA) as i32;
    let dict_mask = (KSM_IMMUTABLE_KEY | KSM_WRITABLE_DATA | KSM_ABSENT_MASK) as i32;
    let dict_want = (KSM_IMMUTABLE_KEY | KSM_WRITABLE_DATA) as i32;
    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; mov r11, [rdi + JIT_KEYED_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => slow
        ; cmp edx, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
        ; je => slow
        ; mov eax, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; shl rax, 4
        ; add r10, rax
        ; test DWORD [r10 + JIT_HOT_FID_OFF as i32], 0x8000_0000u32 as i32
        ; jz => slow
        ; mov eax, DWORD [r10]
        ; test eax, eax
        ; jz => dict_path
        // Shaped JS object: hash (shape, kidx)
        ; mov ecx, r8d
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; imul ecx, ecx, 0x85EB_CA77u32 as i32
        ; xor eax, ecx
        ; shr eax, 20
        ; shl rax, 5
        ; add r11, rax
        ; mov eax, DWORD [r10]
        ; cmp DWORD [r11], eax
        ; jne => sym_add_try
        ; cmp DWORD [r11 + 4], r8d
        ; jne => sym_add_try
        ; cmp BYTE [r11 + 20], 0
        ; jne => sym_add_try
        ; movzx ecx, BYTE [r11 + 21]
        ; and ecx, shaped_mask
        ; cmp ecx, shaped_want
        ; jne => sym_add_try
        ; mov rax, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov ecx, r8d
        ; mov eax, DWORD [rax + rcx * 4]
        ; cmp eax, DWORD [r11 + 12]
        ; jne => sym_add_try
        ; mov r10, [r10 + JIT_HOT_VALS_OFF as i32]
        ; test r10, r10
        ; jz => slow
        ; mov ecx, DWORD [r11 + 8]
        ; mov rax, [r10 + rcx * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; mov [r10 + rcx * 8], r9
        ; jmp => barrier

        // Zero-FFI inline Symbol append for shaped class instances via
        // `sym_add_memo` (4096 × 64B). Preserves `rdi, rdx, r8, r9` on bail.
        ; => sym_add_try
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], (crate::heap::JIT_SLOW_DEFERRED_NS | crate::heap::JIT_SLOW_REALM_GLOBALS) as i8
        ; jnz => slow
        ; cmp edx, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; je => slow
        ; cmp QWORD [rdi + JIT_SYM_ADD_MEMO_RAW_OFFSET as i32], 0
        ; je => slow
        ; mov ecx, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; cmp ecx, crate::heap::FID_MIRROR_NONE as i32
        ; je => slow
        ; and ecx, 0x7FFF_FFFF
    );
    if crate::vm::class_reproto_latch_enabled() {
        dynasm!(ops
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CLASS_REPROTO as i8
            ; jz > sym_proto_ok
        );
    }
    dynasm!(ops
        ; mov eax, edx
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae > sym_proto_ok
        ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r11 + rax * 8], 0
        ; jne => slow
        ; sym_proto_ok:
        ; mov eax, DWORD [r10]
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; imul r11d, ecx, 0x85EB_CA77u32 as i32
        ; xor eax, r11d
        ; imul r11d, r8d, 0xC2B2_AE35u32 as i32
        ; xor eax, r11d
        ; imul eax, eax, 0x27D4_EB2Fu32 as i32
        ; shr eax, 20
        ; shl rax, 6
        ; mov r11, [rdi + JIT_SYM_ADD_MEMO_RAW_OFFSET as i32]
        ; add r11, rax
        ; mov eax, DWORD [r10]
        ; cmp DWORD [r11], eax
        ; jne => slow
        ; cmp DWORD [r11 + 4], ecx
        ; jne => slow
        ; cmp DWORD [r11 + 8], r8d
        ; jne => slow
        ; cmp QWORD [r11 + 32], 0
        ; je => slow
        ; mov eax, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 24], eax
        ; jne => slow
        ; test BYTE [r11 + 44], 1
        ; jz > sym_chain_ok
        ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 28], eax
        ; jne => slow
        ; sym_chain_ok:
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, r8d
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp DWORD [r11 + 12], eax
        ; jne => slow
        ; mov eax, ecx
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp DWORD [r11 + 20], eax
        ; jne => slow
        ; mov eax, edx
        ; cmp DWORD [r10 + rax * 4], 0x7FFF_FFFEu32 as i32
        ; ja => slow
    );
    if rl.obj_stride > 0 && (rl.obj_stride as u32).is_power_of_two() {
        let sh = rl.obj_stride.trailing_zeros() as i8;
        dynasm!(ops ; shl rax, sh);
    } else if rl.obj_stride == 80 {
        dynasm!(ops
            ; lea rax, [rax + rax * 4]
            ; shl rax, 4
        );
    } else {
        dynasm!(ops
            ; imul rax, rax, rl.obj_stride
        );
    }
    dynasm!(ops
        ; add rax, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov r10, [rax + rl.obj_box_off]
        ; mov eax, DWORD [r10 + rl.is_ctor]
        ; and eax, crate::heap::INLINE_ADD_FLAGS_MASK as i32
        ; cmp eax, crate::heap::INLINE_ADD_FLAGS_WANT as i32
        ; jne => slow
        ; mov eax, DWORD [r11]
        ; cmp DWORD [r10 + rl.shape], eax
        ; jne => slow
        ; mov rax, [r10 + rl.vals_owner_len]
        ; mov ecx, eax
        ; and ecx, crate::heap::VAL_SLAB_OWNER_LEN_MASK as i32
        ; cmp ecx, DWORD [r11 + 40]
        ; jne => slow
        ; and rax, !(crate::heap::VAL_SLAB_OWNER_LEN_MASK as i32)
        ; cmp rcx, [rax + rl.val_slab_cap_off]
        ; jae => slow
        // Commit in-place slab append + shape transition + mirror + version bump.
        ; mov rax, [r10 + rl.vals_base]
        ; mov [rax + rcx * 8], r9
        ; inc QWORD [r10 + rl.vals_owner_len]
        ; mov rax, [r11 + 32]
        ; mov [r10 + rl.keys_all], rax
        ; inc ecx
        ; mov [r10 + rl.keys_len], rcx
        ; mov DWORD [r10 + rl.attrs_len], ecx
        ; mov eax, DWORD [r11 + 16]
        ; mov DWORD [r10 + rl.shape], eax
        ; mov ecx, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; shl rcx, 4
        ; mov DWORD [r10 + rcx], eax
        ; mov ecx, edx
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; inc DWORD [r10 + rcx * 4]
        ; jmp => barrier

        ; => dict_path
        ; mov r10, [r10 + JIT_HOT_VALS_OFF as i32]
        ; test r10, r10
        ; jz => slow
        ; mov eax, edx
        ; mov ecx, r8d
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; imul ecx, ecx, 0x85EB_CA77u32 as i32
        ; xor eax, ecx
        ; shr eax, 20
        ; shl rax, 5
        ; add r11, rax
        ; cmp DWORD [r11], edx
        ; jne => slow
        ; cmp DWORD [r11 + 4], r8d
        ; jne => slow
        ; cmp BYTE [r11 + 20], 1
        ; jne => slow
        ; movzx ecx, BYTE [r11 + 21]
        ; and ecx, dict_mask
        ; cmp ecx, dict_want
        ; jne => slow
        ; mov rax, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov ecx, r8d
        ; mov ecx, DWORD [rax + rcx * 4]
        ; cmp ecx, DWORD [r11 + 12]
        ; jne => slow
        ; mov ecx, edx
        ; mov eax, DWORD [rax + rcx * 4]
        ; cmp eax, DWORD [r11 + 16]
        ; jne => slow
        ; mov ecx, DWORD [r11 + 8]
        ; mov rax, [r10 + rcx * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
        ; mov [r10 + rcx * 8], r9

        // Write barrier (mirrors emit_mega_set_prop_stub): store already committed.
        ; => barrier
        ; mov rax, r9
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => ret_hit
        ; mov edx, edx
    );
    super::emit_misc::emit_store_barrier_filter(ops, gen_lane, 9, ret_hit);
    dynasm!(ops
        ; sub rsp, 40
        ; mov rcx, rdi
        ; mov r8, r9
        ; mov rax, QWORD crate::vm::jit_shape_set_barrier as *const () as i64
        ; call rax
        ; add rsp, 40
        ; => ret_hit
        ; mov eax, 1
        ; ret

        ; => slow
        ; mov rcx, rdi
        ; mov rax, QWORD set_index_helper as i64
        ; jmp rax
    );
}

/// Shared per-function megamorphic `GetProp` miss stub with two entry points:
/// - `full_lbl` (`direct_miss == true` sites): probes canonical `(shape, key_id)`
///   `shape_prop_memo` (16384 × 16B: own data, proved absent, or ES5 prototype
///   chain via 4096 × 32B `es5_proto_memo`) and 4096 × 32B `dict_prop_memo` for
///   DICT objects, then tail-jumps to `jit_get_prop_miss`.
/// - `dict_lbl` (`direct_miss == false` sites): probes `dict_prop_memo` only
///   for settled DICT objects (leaving shaped misses untouched for
///   `direct_miss_gate`), then tail-jumps to `jit_get_prop_miss`.
/// Input: `rdx = obj_bits`, `r8d = site_idx`, `r9 = (func_id<<32)|name_idx`,
/// `ecx = key_id`, `rdi = vm`.
pub(crate) fn emit_mega_get_prop_stub(
    ops: &mut crate::codegen::X64Asm,
    full_lbl: dynasmrt::DynamicLabel,
    dict_lbl: dynasmrt::DynamicLabel,
    get_prop_miss_helper: usize,
) {
    dynasm!(ops ; => full_lbl);
    emit_mega_get_prop_body(ops, Some((dict_lbl, get_prop_miss_helper)));
}

/// Shared two-way (shape, key) lookup for megamorphic reads and writes.
/// On a hit r10 points to the receiver mirror and [r11 + rax] to the
/// selected way. The hit code must return or jump. The miss after packing
/// has the key in the high half of rcx. All earlier exits retain ecx.
/// A dictionary receiver can reuse the full key hash in r11d.
fn emit_mega_shape_probe(
    ops: &mut crate::codegen::X64Asm,
    shape_shift: i8,
    slow: dynasmrt::DynamicLabel,
    check_fn_dict: dynasmrt::DynamicLabel,
    dict_hashed: dynasmrt::DynamicLabel,
    packed_miss: dynasmrt::DynamicLabel,
    hit: impl FnOnce(&mut crate::codegen::X64Asm),
) {
    use crate::vm::host_api::{
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_SHAPE_PROP_MEMO_RAW_OFFSET,
        JIT_SLOW_FLAGS_OFFSET,
    };
    const _: () = assert!(JIT_HOT_VALS_OFF <= i8::MAX as usize);
    let mask = (1i32 << (32 - shape_shift)) - 1;
    let first_hit = ops.new_dynamic_label();
    let second_way = ops.new_dynamic_label();
    dynasm!(ops
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_DEFERRED_NS as i8
        ; jnz => slow
        // Start the independent key hash before loading the receiver.
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; imul r11d, ecx, 0xC2B2_AE35u32 as i32
        ; mov eax, edx
        ; shl rax, 4
        ; add r10, rax
        // The mirror packs shape below fid.
        ; mov rax, [r10]
        ; test rax, rax
        ; jns => check_fn_dict
        ; and eax, eax
        ; jz => dict_hashed
        ; shr r11d, shape_shift
        ; shl rcx, 32
        ; or rcx, rax
        ; xor eax, r11d
        ; and eax, mask
        ; shl eax, 5
        ; mov r11, [rdi + JIT_SHAPE_PROP_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => packed_miss
        // Fold the bucket offset into the compare and slot loads. Keep the
        // common first-way hit straight-line and share its checks with way 2.
        ; cmp QWORD [r11 + rax], rcx
        ; jne BYTE => second_way
        ; => first_hit
    );
    hit(ops);
    dynasm!(ops
        ; => second_way
        ; add eax, BYTE 16
        ; cmp QWORD [r11 + rax], rcx
        ; je BYTE => first_hit
        ; jmp => packed_miss
    );
}

/// Shared dictionary probe. Keep r10 on the receiver's hot mirror so special
/// loads and function stores can use its kind without reloading the base.
/// On a hit r11 points at the memo. Both exits preserve the key in ecx.
fn emit_mega_dict_probe(
    ops: &mut crate::codegen::X64Asm,
    dict_shift: i8,
    slow: dynasmrt::DynamicLabel,
    dict_hashed: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{JIT_DICT_PROP_MEMO_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET};
    dynasm!(ops
        // Function guards and dictionary-only stores can enter without a hash.
        ; imul r11d, ecx, 0xC2B2_AE35u32 as i32
        ; => dict_hashed
        ; imul eax, edx, 0x9E37_79B1u32 as i32
        ; xor eax, r11d
        ; shr eax, dict_shift
        ; shl eax, 5
        ; mov r11, [rdi + JIT_DICT_PROP_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => slow
        ; add r11, rax
        ; cmp DWORD [r11], edx
        ; jne => slow
        ; cmp DWORD [BYTE r11 + 4], ecx
        ; jne => slow
        // The identity check proves the stored key can restore ecx even
        // on a version miss. No guest code runs during the probe.
        ; mov rax, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov ecx, edx
        ; mov eax, DWORD [rax + rcx * 4]
        ; mov ecx, DWORD [BYTE r11 + 4]
        ; cmp DWORD [BYTE r11 + 8], eax
        ; jne => slow
    );
}

fn emit_mega_get_prop_body(
    ops: &mut crate::codegen::X64Asm,
    fallback: Option<(dynasmrt::DynamicLabel, usize)>,
) {
    use crate::vm::host_api::{
        JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROP_MEMO_RAW_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET,
        JIT_DEFERRED_NS_NONEMPTY_OFFSET,
        JIT_ES5_PROTO_MEMO_RAW_OFFSET, JIT_FN_PROTO_IDX_OFFSET, JIT_GLOBAL_THIS_IDX_OFFSET,
        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_OBJ_PROTO_IDX_OFFSET,
        JIT_OBJ_PROTO_SETUP_VER_OFFSET, JIT_PROTO_BLOOM_RAW_OFFSET, JIT_PROTO_LEN_OFFSET,
        JIT_PROTO_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
        JIT_VERSIONS_RAW_OFFSET,
    };
    let check_fn_dict = ops.new_dynamic_label();
    let fn_check_absent = ops.new_dynamic_label();
    let fn_proto_ok = ops.new_dynamic_label();
    let dict_body = ops.new_dynamic_label();
    let dict_hashed = ops.new_dynamic_label();
    let getter = ops.new_dynamic_label();
    let shape_special = ops.new_dynamic_label();
    let shape_special_raw = ops.new_dynamic_label();
    let class_prop = ops.new_dynamic_label();
    let class_hit = ops.new_dynamic_label();
    let es5_proto = ops.new_dynamic_label();
    let es5_proto_probe = ops.new_dynamic_label();
    let ret_undef = ops.new_dynamic_label();
    let ret_deopt = ops.new_dynamic_label();
    let slow_hi = ops.new_dynamic_label();
    let slow = ops.new_dynamic_label();
    let fn_absent_on = crate::vm::fn_absent_memo_enabled();
    let proto_bloom_on =
        crate::vm::gc_trace_side_bloom_enabled() && crate::vm::proto_bloom_guard_enabled();
    let pass_key_id = crate::vm::mega_pass_key_id_enabled();
    let compact_memo = crate::vm::mega_memo_compact_enabled();
    let shape_shift: i8 = if compact_memo { 21 } else { 19 };
    let dict_shift: i8 = if compact_memo { 22 } else { 20 };
    let class_shift: i8 = if crate::vm::class_memo_compact_enabled() { 22 } else { 20 };
    // Tier O pure probes preserve r8/r9 and return status in SF/ZF.
    // Legacy sites use sentinels and can tail-call the Rust miss helper.
    let probe = fallback.is_none();
    let data_hit = |ops: &mut crate::codegen::X64Asm| {
        if probe {
            dynasm!(ops ; xor ecx, ecx); // ZF=1, SF=0
        }
        dynasm!(ops ; ret);
    };
    let shaped = |ops: &mut crate::codegen::X64Asm, own: bool| {
        emit_mega_shape_probe(ops, shape_shift, slow, check_fn_dict, dict_hashed, slow_hi, |ops| {
            dynasm!(ops
                ; mov eax, DWORD [BYTE r11 + rax + 8]
                ; test eax, eax
                ; js => shape_special
            );
            if own {
                dynasm!(ops
                    ; mov r11, [BYTE r10 + JIT_HOT_VALS_OFF as i8]
                    ; mov rax, [r11 + rax * 8]
                );
                data_hit(ops);
            } else {
                // Identity sites must still warm their own-data ways on a miss.
                dynasm!(ops ; jmp => slow_hi);
            }
        });
    };
    shaped(ops, true);
    dynasm!(ops
        ; => shape_special
        ; shr rcx, 32
        ; => shape_special_raw
        ; mov r10d, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; cmp r10d, BYTE -1
        ; jne => class_prop
        ; cmp eax, crate::vm::SHAPE_PROP_ES5_PROTO as i32
        ; je => es5_proto
        ; cmp eax, crate::vm::SHAPE_PROP_ABSENT as i32
        ; jne => slow
        // Proved absent on default or null prototype plain object.
        ; mov eax, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, DWORD [r11 + rax * 4]
        ; cmp eax, DWORD [rdi + JIT_OBJ_PROTO_SETUP_VER_OFFSET as i32]
        ; jne => slow
        ; mov eax, edx
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => ret_undef
    );
    if proto_bloom_on {
        dynasm!(ops
            ; mov r10, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
            ; mov r11d, eax
            ; shr r11d, 10
            ; mov r10, [r10 + r11 * 8]
            ; mov r11d, eax
            ; shr r11d, 4
            ; bt r10, r11
            ; jnc => ret_undef
        );
    }
    dynasm!(ops
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r10, [r10 + rax * 8]
        ; test r10, r10
        ; jz => ret_undef
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; je => slow
        ; => ret_undef
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
    );
    data_hit(ops);
    dynasm!(ops
        // Class instance with proved-absent own key (`SHAPE_PROP_*` sentinel):
        // probe 2-way canonical `(class_id, key_id)` `class_prop_memo` (4096 × 64B = 1 cache line).
        ; => class_prop
        ; and r10d, 0x7FFF_FFFF
        ; imul eax, r10d, 0x9E37_79B1u32 as i32
        ; imul r11d, ecx, 0xC2B2_AE35u32 as i32
        ; xor eax, r11d
        ; shr eax, class_shift
        ; shl rax, 6
        ; mov r11, [rdi + JIT_CLASS_PROP_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => slow
        ; add r11, rax
        ; mov eax, ecx
        ; shl rax, 32
        ; or rax, r10
        ; cmp QWORD [r11], rax
        ; je > class_way_hit
        ; add r11, 32
        ; cmp QWORD [r11], rax
        ; jne => slow
        ; class_way_hit:
        ; mov eax, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 16], eax
        ; jne => slow
        ; mov rax, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, DWORD [rax + r10 * 4]
        ; cmp DWORD [r11 + 8], eax
        ; jne => slow
        ; mov eax, DWORD [r11 + 20]
        ; test eax, eax
        ; jz => class_hit
        ; cmp eax, crate::vm::CLASS_PROP_GETTER as i32
        ; je > class_getter
        ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 12], eax
        ; jne => slow
        ; => class_hit
        ; mov rax, [r11 + 24]
    );
    data_hit(ops);
    dynasm!(ops
        ; class_getter:
        ; mov eax, DWORD [r11 + 12]
        ; test eax, eax
        ; jz > class_getter_ok
        ; cmp eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; jne => slow
        ; class_getter_ok:
        ; mov r11, [r11 + 24]
        ; jmp => getter

        ; => es5_proto
        ; cmp edx, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
        ; je => slow
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_REALM_GLOBALS as i8
        ; jnz => slow
        ; mov eax, edx
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r10, [r10 + rax * 8]
        ; mov rax, r10
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; mov r10d, r10d
        ; => es5_proto_probe
        ; imul eax, r10d, 0x9E37_79B1u32 as i32
        ; imul r11d, ecx, 0xC2B2_AE35u32 as i32
        ; xor eax, r11d
        ; shr eax, 20
        ; shl rax, 5
        ; mov r11, [rdi + JIT_ES5_PROTO_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => slow
        ; add r11, rax
        ; mov eax, ecx
        ; shl rax, 32
        ; or rax, r10
        ; cmp QWORD [r11], rax
        ; jne => slow
        ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 8], eax
        ; jne => slow
        ; mov eax, DWORD [r11 + 12]
        ; cmp eax, -1
        ; je => ret_undef
        ; mov r10, [r11 + 16]
        ; mov rax, [r10 + rax * 8]
        ; cmp QWORD [r11 + 24], 0
        ; jne > es5_getter
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
    );
    data_hit(ops);
    dynasm!(ops
        ; es5_getter:
        ; mov r11, rax
        ; => getter
    );
    if let Some((dict_lbl, _)) = fallback {
        dynasm!(ops
            ; cmp r8d, -1
            ; je => ret_deopt
            ; mov rax, QWORD crate::codegen::PROP_CLASS_GETTER as i64
            ; ret
            ; => dict_lbl
        );
        shaped(ops, false);
    } else {
        dynasm!(ops ; xor ecx, ecx ; inc ecx ; ret); // ZF=0, SF=0, getter in r11
    }
    dynasm!(ops
        ; => check_fn_dict
        ; mov eax, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; cmp eax, crate::heap::FID_MIRROR_FUNC_MAX as i32
        ; jb => fn_check_absent
        ; cmp eax, crate::heap::FID_MIRROR_CTOR as i32
        ; jne => slow
        ; jmp => dict_body

        ; => fn_check_absent
    );
    if fn_absent_on {
        dynasm!(ops
            ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov eax, edx
            ; test DWORD [r11 + rax * 4], crate::heap::VERSION_FN_PROPS as i32
            ; jnz => dict_body
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_REALM_GLOBALS as i8
            ; jnz => slow
            ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
            ; jae => fn_proto_ok
        );
        if proto_bloom_on {
            dynasm!(ops
                ; mov r10, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
                ; mov r11d, eax
                ; shr r11d, 10
                ; mov r10, [r10 + r11 * 8]
                ; mov r11d, eax
                ; shr r11d, 4
                ; bt r10, r11
                ; jnc => fn_proto_ok
            );
        }
        dynasm!(ops
            ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
            ; cmp QWORD [r10 + rax * 8], 0
            ; jne => slow
            ; => fn_proto_ok
            ; mov r10d, DWORD [rdi + JIT_FN_PROTO_IDX_OFFSET as i32]
            ; or r10d, 0x8000_0000u32 as i32
            ; jmp => es5_proto_probe
        );
    }
    dynasm!(ops
        ; => dict_body
    );
    emit_mega_dict_probe(ops, dict_shift, slow, dict_hashed);
    dynasm!(ops
        ; mov eax, DWORD [r11 + 12]
        ; test eax, eax
        ; js => shape_special_raw
        ; mov r10, [r11 + 16]
        ; mov rax, [r10 + rax * 8]
        ; mov r11, QWORD Value::UNINITIALIZED.bits() as i64
        ; cmp rax, r11
        ; je => slow
    );
    data_hit(ops);
    dynasm!(ops
        ; => slow_hi
    );
    let Some((_, get_prop_miss_helper)) = fallback else {
        dynasm!(ops ; => slow ; or ecx, -1 ; ret); // ZF=0, SF=1
        return;
    };
    dynasm!(ops
        ; shr rcx, 32
        ; => slow
        ; test r8d, r8d
        ; js => ret_deopt
    );
    if pass_key_id {
        dynasm!(ops
            ; shl rcx, 32
            ; mov r8d, r8d
            ; or r8, rcx
        );
    }
    // `jit_get_prop_miss_acc`: a getter to call is in `Vm::jit_accessor_bits`,
    // wanted in r11 with the answer `PROP_CLASS_GETTER`.
    dynasm!(ops
        ; mov rcx, rdi
        ; mov rax, QWORD get_prop_miss_helper as i64
        ; sub rsp, 40
        ; call rax
        ; add rsp, 40
        ; mov r11, [rdi + crate::vm::host_api::JIT_ACCESSOR_BITS_OFFSET as i32]
        ; ret

        ; => ret_deopt
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Shared per-function megamorphic `SetProp` miss stub with two entry points:
/// - `full_lbl` (`direct_miss == true` sites): probes canonical `(shape, key_id)`
///   `shape_prop_memo` (writable own data) and `(idx, key_id)` `dict_prop_memo`
///   (writable own data), commits the store + nursery barrier inline, returning
///   `rax = 0`; otherwise tail-jumps to `jit_set_prop_miss`.
/// - `dict_lbl` (`direct_miss == false` sites): probes `dict_prop_memo` only
///   for settled DICT objects, then tail-jumps to `jit_set_prop_miss`.
/// Both, for a class instance whose class chain is known to answer the store
/// with a setter (`Vm::class_set_memo`), return `PROP_CLASS_GETTER` with the
/// setter in `r11`, nothing done: the caller calls it, or takes its general
/// path.
/// Input: `rdx = obj_bits`, `r8 = val_bits`, `r9 = (func_id<<32)|name_idx`,
/// `ecx = key_id`, `[rsp + 40] = ic_site` (5th Win64 arg placed by caller at
/// `[rsp + 32]` before `call => stub`), `rdi = vm`.
pub(crate) fn emit_mega_set_prop_stub(
    ops: &mut crate::codegen::X64Asm,
    full_lbl: dynasmrt::DynamicLabel,
    dict_lbl: dynasmrt::DynamicLabel,
    gen_lane: bool,
    set_prop_miss_helper: usize,
) {
    use crate::vm::host_api::{
        JIT_ADD_MEMO_RAW_OFFSET, JIT_CHAIN_EPOCH_OFFSET, JIT_CLASS_PROTO_EPOCH_OFFSET,
        JIT_CLASS_SET_MEMO_RAW_OFFSET, JIT_GLOBAL_THIS_IDX_OFFSET, JIT_HOT_FID_OFF,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_OBJ_PROTO_IDX_OFFSET, JIT_OBJS_RAW_OFFSET,
        JIT_PROTO_BLOOM_RAW_OFFSET,
        JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    let rl = crate::heap::ready_layout();
    let proto_bloom_on =
        crate::vm::gc_trace_side_bloom_enabled() && crate::vm::proto_bloom_guard_enabled();
    let check_fn_dict = ops.new_dynamic_label();
    let dict_body = ops.new_dynamic_label();
    let dict_hashed = ops.new_dynamic_label();
    let add_way_packed = ops.new_dynamic_label();
    let add_way_try = ops.new_dynamic_label();
    let add_slow = ops.new_dynamic_label();
    let barrier = ops.new_dynamic_label();
    let ret_ok = ops.new_dynamic_label();
    let slow = ops.new_dynamic_label();
    let setter = ops.new_dynamic_label();
    let pass_key_id = crate::vm::mega_pass_key_id_enabled();
    let compact_memo = crate::vm::mega_memo_compact_enabled();
    let shape_shift: i8 = if compact_memo { 21 } else { 19 };
    let dict_shift: i8 = if compact_memo { 22 } else { 20 };
    dynasm!(ops ; => full_lbl);
    emit_mega_shape_probe(ops, shape_shift, slow, check_fn_dict, dict_hashed, add_way_packed, |ops| {
        dynasm!(ops
            ; cmp DWORD [BYTE r11 + rax + 12], 1
            ; jne => add_way_packed
            ; mov eax, DWORD [BYTE r11 + rax + 8]
            ; mov r10, [BYTE r10 + JIT_HOT_VALS_OFF as i8]
            ; mov [r10 + rax * 8], r8
            ; jmp => barrier
        );
    });
    dynasm!(ops
        ; => dict_lbl
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => slow
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_DEFERRED_NS as i8
        ; jnz => slow
        ; mov eax, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; add rax, rax
        ; lea r10, [r10 + rax * 8]
        ; test DWORD [r10 + JIT_HOT_FID_OFF as i32], 0x8000_0000u32 as i32
        ; jz => check_fn_dict
        ; cmp DWORD [r10], 0
        ; jz BYTE => dict_body
        ; jmp => add_way_try

        ; => check_fn_dict
        ; cmp DWORD [r10 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_FUNC_MAX as i32
        ; jae => slow
    );
    if crate::vm::mega_set_fn_guard_enabled() {
        // Fresh closures without any `fn_props` side table (`VERSION_FN_PROPS`
        // unset) cannot hit `dict_prop_memo`; jump straight to `slow` before
        // probing the memo table.
        dynasm!(ops
            ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov eax, edx
            ; test DWORD [r11 + rax * 4], crate::heap::VERSION_FN_PROPS as i32
            ; jz => slow
        );
    }
    dynasm!(ops
        ; => dict_body
    );
    emit_mega_dict_probe(ops, dict_shift, slow, dict_hashed);
    dynasm!(ops
        ; cmp QWORD [BYTE r11 + 24], 1
        ; jne => slow
        // Function keys that affect `instanceof` (`prototype`/`@@hasInstance`)
        // are never stored as writable in `dict_prop_memo`, so inline stores
        // never need to bump `fn_props_gen`.
        ; mov r10, [BYTE r11 + 16]
        ; mov ecx, DWORD [BYTE r11 + 12]
        ; mov [r10 + rcx * 8], r8
        ; jmp => barrier

        // Zero-FFI inline property append (`AddWay`) via 1024 × 64B `jit_add_memo`.
        // Reached from shaped misses on both `full_lbl` and `dict_lbl` (including
        // constructor `this.x = v` sites). Uses caller's Win64 shadow slots
        // `[rsp + 8]`/`[rsp + 24]` and preserves `rdi, rdx, r8, r9` on bail.
        ; => add_way_packed
        ; shr rcx, 32
        ; => add_way_try
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_REALM_GLOBALS as i8
        ; jnz => slow
        ; cmp edx, DWORD [rdi + JIT_GLOBAL_THIS_IDX_OFFSET as i32]
        ; je => slow
        ; cmp edx, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; je => slow
        ; cmp QWORD [rdi + JIT_ADD_MEMO_RAW_OFFSET as i32], 0
        ; je => setter
        // Check `HotMirror.fid` before `proto_of`: class instances skip
        // `proto_of` completely while `JIT_SLOW_CLASS_REPROTO == 0`, and plain
        // objects pre-filter via the L1D-resident `proto_of` bloom bitmap.
        ; mov r11d, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; cmp r11d, crate::heap::FID_MIRROR_NONE as i32
        ; je > add_plain_owner
        // Class instance: require no own `proto_of` override.
    );
    if crate::vm::class_reproto_latch_enabled() {
        dynasm!(ops
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CLASS_REPROTO as i8
            ; jz > add_class_proto_ok
        );
    }
    dynasm!(ops
        ; mov r11d, edx
        ; cmp r11, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae > add_class_proto_reload
        ; mov rax, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [rax + r11 * 8], 0
        ; jne => slow
        ; add_class_proto_reload:
        ; mov r11d, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; add_class_proto_ok:
        ; and r11d, 0x7FFF_FFFF
        ; jmp > add_probe
        ; add_plain_owner:
        ; mov r11d, edx
        ; cmp r11, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae > add_plain_default
    );
    if proto_bloom_on {
        dynasm!(ops
            ; mov rax, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
            ; shr r11d, 10
            ; mov rax, [rax + r11 * 8]
            ; mov r11d, edx
            ; shr r11d, 4
            ; bt rax, r11
            ; jnc > add_plain_default
            ; mov r11d, edx
        );
    }
    dynasm!(ops
        ; mov rax, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov rax, [rax + r11 * 8]
        ; test rax, rax
        ; jz > add_plain_default
        ; mov r11d, eax
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; je > add_probe
        ; mov r11d, -1
        ; jmp > add_probe
        ; add_plain_default:
        ; mov r11d, DWORD [rdi + JIT_OBJ_PROTO_IDX_OFFSET as i32]
        ; test r11d, r11d
        ; jnz > add_probe
        ; mov r11d, -1
        ; add_probe:
        ; mov DWORD [rsp + 8], r11d
        ; mov eax, DWORD [r10]
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; imul r11d, r11d, 0x85EB_CA77u32 as i32
        ; xor eax, r11d
        ; imul r11d, ecx, 0xC2B2_AE35u32 as i32
        ; xor eax, r11d
        ; imul eax, eax, 0x27D4_EB2Fu32 as i32
        ; shr eax, 20
        ; shl rax, 6
        ; mov r11, [rdi + JIT_ADD_MEMO_RAW_OFFSET as i32]
        ; add r11, rax
        ; mov eax, DWORD [r10]
        ; cmp DWORD [r11], eax
        ; jne => setter
        ; mov eax, DWORD [rsp + 8]
        ; cmp DWORD [r11 + 4], eax
        ; jne => setter
        ; cmp DWORD [r11 + 8], ecx
        ; jne => setter
        ; cmp QWORD [r11 + 32], 0
        ; je => slow
        ; mov DWORD [rsp + 24], ecx
        ; movzx ecx, BYTE [r11 + 40]
        // The receiver mirror still carries the class bit. Compare it
        // here instead of storing a separate flag in the caller's frame.
        ; cmp DWORD [BYTE r10 + JIT_HOT_FID_OFF as i8], BYTE -1
        ; setne al
        ; xor al, cl
        ; test al, 1
        ; jnz => add_slow
        ; test cl, 1
        ; jz BYTE > add_chk_chain
        ; mov eax, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 20], eax
        ; jne => add_slow
        ; mov eax, DWORD [rsp + 8]
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp DWORD [r11 + 16], eax
        ; jne => add_slow
        ; add_chk_chain:
        ; test cl, 2
        ; jz BYTE > add_chk_ver
        ; mov eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 24], eax
        ; jne => add_slow
        ; add_chk_ver:
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, edx
        ; cmp DWORD [r10 + rax * 4], 0x7FFF_FFFEu32 as i32
        ; ja => add_slow
    );
    if rl.obj_stride > 0 && (rl.obj_stride as u32).is_power_of_two() {
        let sh = rl.obj_stride.trailing_zeros() as i8;
        dynasm!(ops ; shl rax, sh);
    } else if rl.obj_stride == 80 {
        dynasm!(ops
            ; lea rax, [rax + rax * 4]
            ; shl rax, 4
        );
    } else {
        dynasm!(ops
            ; imul rax, rax, rl.obj_stride
        );
    }
    dynasm!(ops
        ; add rax, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov r10, [rax + rl.obj_box_off]
        ; mov eax, DWORD [r10 + rl.is_ctor]
        ; and eax, crate::heap::INLINE_ADD_FLAGS_MASK as i32
        ; cmp eax, crate::heap::INLINE_ADD_FLAGS_WANT as i32
        ; jne => add_slow
        ; mov eax, DWORD [r11]
        ; cmp DWORD [r10 + rl.shape], eax
        ; jne => add_slow
        ; mov rax, [r10 + rl.vals_owner_len]
        ; mov ecx, eax
        ; and ecx, crate::heap::VAL_SLAB_OWNER_LEN_MASK as i32
        ; cmp ecx, DWORD [r11 + 28]
        ; jne => add_slow
        ; and rax, !(crate::heap::VAL_SLAB_OWNER_LEN_MASK as i32)
        ; cmp rcx, [rax + rl.val_slab_cap_off]
        ; jae => add_slow
        // Commit in-place slab append + shape transition + mirror + version bump.
        ; mov rax, [r10 + rl.vals_base]
        ; mov [rax + rcx * 8], r8
        ; inc QWORD [r10 + rl.vals_owner_len]
        ; mov rax, [r11 + 32]
        ; mov [r10 + rl.keys_all], rax
        ; inc ecx
        ; mov [r10 + rl.keys_len], rcx
        ; mov DWORD [r10 + rl.attrs_len], ecx
        ; mov eax, DWORD [r11 + 12]
        ; mov DWORD [r10 + rl.shape], eax
        ; mov ecx, edx
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [rcx + rcx]
        ; mov DWORD [r10 + r11 * 8], eax
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; inc DWORD [r10 + rcx * 4]

        ; => barrier
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => ret_ok
        ; mov edx, edx
    );
    super::emit_misc::emit_store_barrier_filter(ops, gen_lane, 8, ret_ok);
    dynasm!(ops
        // The caller already provided Win64 shadow space. The barrier
        // returns the same success code as the fast no-barrier path.
        ; mov rcx, rdi
        ; mov rax, QWORD crate::vm::jit_shape_set_barrier as *const () as i64
        ; jmp rax
        ; => ret_ok
        ; xor eax, eax
        ; ret

        // No append is known for this layout, class and key: the setter that
        // is (`Vm::class_set_memo`, `class_set_memo_slot`). r10 is the
        // receiver's mirror, whose shape and class the entry begins with.
        ; => setter
        ; mov r11, [rdi + JIT_CLASS_SET_MEMO_RAW_OFFSET as i32]
        ; test r11, r11
        ; jz => slow
        ; mov eax, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; add eax, DWORD [r10]
        ; imul eax, eax, 0x9E37_79B1u32 as i32
        ; mov DWORD [rsp + 24], ecx
        ; imul ecx, ecx, 0xC2B2_AE35u32 as i32
        ; xor eax, ecx
        ; mov ecx, DWORD [rsp + 24]
        ; shr eax, (32 - crate::vm::CLASS_SET_MEMO_SLOTS.ilog2()) as i8
        ; shl rax, 5
        ; add r11, rax
        ; mov rax, [r10]
        ; cmp [r11], rax
        ; jne => slow
        ; cmp DWORD [r11 + 8], ecx
        ; jne => slow
        ; mov eax, DWORD [rdi + JIT_CLASS_PROTO_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 16], eax
        ; jne => slow
        ; mov eax, DWORD [r10 + JIT_HOT_FID_OFF as i32]
        ; and eax, 0x7FFF_FFFF
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, DWORD [r10 + rax * 4]
        ; cmp DWORD [r11 + 12], eax
        ; jne => slow
        ; mov r11, [r11 + 24]
        ; test r11, r11
        ; jz => slow
        ; mov rax, QWORD crate::codegen::PROP_CLASS_GETTER as i64
        ; ret

        ; => add_slow
        ; mov ecx, DWORD [rsp + 24]
        ; => slow
    );
    if pass_key_id {
        dynasm!(ops
            ; mov DWORD [rsp + 44], ecx
        );
    }
    dynasm!(ops
        ; mov rcx, rdi
        ; mov rax, QWORD set_prop_miss_helper as i64
        ; jmp rax
    );
}

/// After `emit_mega_set_prop_stub`: the call of the setter it answered with
/// (`PROP_CLASS_GETTER`), through the direct-call stub `dyn_setter`, to
/// `done`; to `via_ic` without one, and when the setter cannot be entered so.
/// Any other answer falls through.
pub(crate) fn emit_setter_answer(
    ops: &mut crate::codegen::X64Asm,
    dyn_setter: Option<dynasmrt::DynamicLabel>,
    obj: u16,
    val: u16,
    via_ic: dynasmrt::DynamicLabel,
    bail: dynasmrt::DynamicLabel,
    done: dynasmrt::DynamicLabel,
) {
    dynasm!(ops
        ; mov r10, QWORD crate::codegen::PROP_CLASS_GETTER as i64
        ; cmp rax, r10
    );
    let Some(call) = dyn_setter else {
        dynasm!(ops ; je => via_ic);
        return;
    };
    dynasm!(ops
        ; jne > other
        ; mov rax, r11
        ; mov rdx, [rbx + dreg(obj)]
        ; lea r8, [rbx + dreg(val)]
        ; mov ecx, 0x101
        ; call => call
        ;; crate::codegen::emit_call_exits(ops, via_ic, bail)
        ; jmp => done
        ; other:
    );
}

/// Shared per-function `GetProp("call")` fast stub for `Func`/`Closure`
/// receivers: proves `fn` is a JS function with no own `"call"` property and
/// default `%Function.prototype%` holding pristine `FN_CALL`, returning
/// `fn_call_native_bits` in `rax` (or `SELF_CALL_DEOPT` on miss).
/// Clobbers only `rax, r9, r10, r11`.
pub(crate) fn emit_fn_get_call_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    is_apply: bool,
) {
    use crate::vm::host_api::{
        JIT_FN_APPLY_NATIVE_BITS_OFFSET, JIT_FN_CALL_NATIVE_BITS_OFFSET,
        JIT_FN_PROPS_HAS_APPLY_OFFSET, JIT_FN_PROPS_HAS_CALL_OFFSET,
        JIT_FN_PROTO_APPLY_SLOT_OFFSET, JIT_FN_PROTO_CALL_SLOT_OFFSET, JIT_FN_PROTO_IDX_OFFSET,
        JIT_FN_PROTO_SHAPE_OFFSET, JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF,
        JIT_PROTO_HAS_OWN_BITS_OFFSET, JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
        JIT_PROTO_TO_STRING_BITS_OFFSET,
    };
    let (has_off, slot_off, bits_off) = if is_apply {
        (
            JIT_FN_PROPS_HAS_APPLY_OFFSET,
            JIT_FN_PROTO_APPLY_SLOT_OFFSET,
            JIT_FN_APPLY_NATIVE_BITS_OFFSET,
        )
    } else {
        (
            JIT_FN_PROPS_HAS_CALL_OFFSET,
            JIT_FN_PROTO_CALL_SLOT_OFFSET,
            JIT_FN_CALL_NATIVE_BITS_OFFSET,
        )
    };
    let proto_ok = ops.new_dynamic_label();
    let decline = ops.new_dynamic_label();
    let func = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; cmp BYTE [rdi + has_off as i32], 0
        ; jne => decline
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], (crate::heap::JIT_SLOW_OBJ_REALM | crate::heap::JIT_SLOW_REALM_GLOBALS) as i8
        ; jnz => decline
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => decline
        ; mov r10d, eax
        ; mov r9, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r9 + r10 * 8]
        ; cmp DWORD [r11 + r10 * 8 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_FUNC_MAX as i32
        ; jb => func
        // No fid says a builtin: the two that `call` is mostly read of.
        ; cmp rax, [rdi + JIT_PROTO_HAS_OWN_BITS_OFFSET as i32]
        ; je => func
        ; cmp rax, [rdi + JIT_PROTO_TO_STRING_BITS_OFFSET as i32]
        ; jne => decline
        ; => func
        ; cmp r10, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => proto_ok
        ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r11 + r10 * 8], 0
        ; jne => decline
        ; => proto_ok
        ; mov r10d, DWORD [rdi + JIT_FN_PROTO_IDX_OFFSET as i32]
        ; lea r9, [r9 + r10 * 8]
        ; mov r11d, DWORD [r9 + r10 * 8]
        ; test r11d, r11d
        ; jz => decline
        ; cmp r11d, DWORD [rdi + JIT_FN_PROTO_SHAPE_OFFSET as i32]
        ; jne => decline
        ; mov r9, [r9 + r10 * 8 + JIT_HOT_VALS_OFF as i32]
        ; mov r10d, DWORD [rdi + slot_off as i32]
        ; mov rax, [r9 + r10 * 8]
        ; cmp rax, [rdi + bits_off as i32]
        ; jne => decline
        ; ret
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Unpack `Function.prototype.apply`'s `argArray` argument in `r8` into
/// `(r8 = data_ptr, ecx = 0x100 | len)` for `cross3_dyn_stub`: accepts
/// `null`/`undefined` (0 args) or a settled plain dense Array (`arr_mirror`
/// live, `len <= 8`, no `Value::HOLE` element), jumping to `target`; anything
/// else jumps to `decline` without side effects. Preserves `rax`, `rdx`, `rdi`,
/// `rbx`; clobbers `rcx`, `r8`, `r9`, `r10`.
fn emit_apply_argarray_unpack(
    ops: &mut crate::codegen::X64Asm,
    target: dynasmrt::DynamicLabel,
    decline: dynasmrt::DynamicLabel,
    preserve_hi_ecx: bool,
) {
    use crate::vm::host_api::{JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET};
    let zero_args = ops.new_dynamic_label();
    let hole_loop = ops.new_dynamic_label();
    if preserve_hi_ecx {
        dynasm!(ops
            ; mov r11d, ecx
            ; and r11d, -65536
        );
    }
    dynasm!(ops
        ; mov r9, QWORD Value::UNDEFINED.bits() as i64
        ; cmp r8, r9
        ; je => zero_args
        ; mov r9, QWORD Value::NULL.bits() as i64
        ; cmp r8, r9
        ; je => zero_args
        ; mov r9, r8
        ; shr r9, 48
        ; cmp r9d, TAG_HEAP_HI as i32
        ; jne => decline
        ; mov r9d, r8d
        ; cmp r9d, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => decline
        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; shl r9, 4
        ; mov r8, [r10 + r9]
        ; test r8, r8
        ; jz => decline
        ; mov rcx, [r10 + r9 + 8]
        ; cmp rcx, 8
        ; ja => decline
        ; test ecx, ecx
        ; jz => zero_args
        ; mov r9, QWORD Value::HOLE.bits() as i64
        ; xor r10d, r10d
        ; => hole_loop
        ; cmp [r8 + r10 * 8], r9
        ; je => decline
        ; inc r10d
        ; cmp r10d, ecx
        ; jb => hole_loop
        ; or ecx, 0x100
    );
    if preserve_hi_ecx {
        dynasm!(ops ; or ecx, r11d);
    }
    dynasm!(ops
        ; jmp => target
        ; => zero_args
        ; mov ecx, 0x100
    );
    if preserve_hi_ecx {
        dynasm!(ops ; or ecx, r11d);
    }
    dynasm!(ops ; jmp => target);
}

/// Shared per-function `fn.apply(thisArg, argArray)` argument-unpacking stub.
/// Input: `rax = fn`, `rdx = thisArg`, `r8 = argArray` (and upper 16 bits of
/// `ecx` = `caller_regs` when `preserve_hi_ecx` is true). Unpacks `argArray`
/// and tail-jumps to `guard_target` (`emit_fn_call_dyn_stub(..., true)`).
pub(crate) fn emit_fn_apply_arr_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    guard_target: dynasmrt::DynamicLabel,
    preserve_hi_ecx: bool,
) {
    let decline = ops.new_dynamic_label();
    dynasm!(ops ; => stub);
    emit_apply_argarray_unpack(ops, guard_target, decline, preserve_hi_ecx);
    dynasm!(ops
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// `f(...list)` / `o.m(...list)` native to native. Input: `rax` = callee,
/// `rdx` = `this`, `r8` = the argument list, the upper 16 bits of `ecx` =
/// `caller_regs`. The list of a plain dense Array goes to `cross3_dyn_stub` as
/// an ordinary call's arguments; anything else, and a collection that is due,
/// answers `SELF_CALL_DEOPT` with nothing done.
pub(crate) fn emit_spread_dyn_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    dyn_target: dynasmrt::DynamicLabel,
    preserve_hi_ecx: bool,
) {
    emit_fn_apply_arr_stub(ops, stub, dyn_target, preserve_hi_ecx);
}

/// `super(...list)`: `<stub:super_ctor>` (`target`) with the elements of the
/// list in `r8`, that of a short dense Array, for the arguments.
fn emit_super_spread_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    target: dynasmrt::DynamicLabel,
) {
    emit_fn_apply_arr_stub(ops, stub, target, true);
}

/// A spread call's way through `stub` ([`emit_spread_dyn_stub`]) in a body
/// with its registers in the window: the result goes to `dst` and `hit`'s
/// code runs, then to the returned label, which the caller binds after its
/// helper call. A decline falls through to that.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_spread_dyn_lane(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    callee: u16,
    this_v: Option<u16>,
    args: u16,
    dst: u16,
    bail: dynasmrt::DynamicLabel,
    hit: impl FnOnce(&mut crate::codegen::X64Asm),
) -> dynasmrt::DynamicLabel {
    let (general, done) = (ops.new_dynamic_label(), ops.new_dynamic_label());
    dynasm!(ops ; mov rax, [rbx + dreg(callee)]);
    match this_v {
        Some(t) => dynasm!(ops ; mov rdx, [rbx + dreg(t)]),
        None => dynasm!(ops ; mov rdx, QWORD Value::UNDEFINED.bits() as i64),
    }
    dynasm!(ops
        ; mov r8, [rbx + dreg(args)]
        ; call => stub
        ;; crate::codegen::emit_call_exits(ops, general, bail)
        ; mov [rbx + dreg(dst)], rax
        ;; hit(ops)
        ; jmp => done
        ; => general
    );
    done
}

/// Shared per-function `fn.call` / `fn.apply` pristine-guard prefix stub.
/// Proves `%Function.prototype%.call` (or `.apply`) is pristine, `fn` has no
/// own `"call"` / `"apply"` property in `fn_props`, and `fn` has no `proto_of`
/// override, then tail-jumps directly into `cross3_dyn_stub` to execute the
/// callee natively. Preserves `rax`, `rdx`, `r8`, `ecx`.
pub(crate) fn emit_fn_call_dyn_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    dyn_target: dynasmrt::DynamicLabel,
    is_apply: bool,
) {
    use crate::vm::host_api::{
        JIT_FN_APPLY_NATIVE_BITS_OFFSET, JIT_FN_CALL_NATIVE_BITS_OFFSET,
        JIT_FN_PROPS_HAS_APPLY_OFFSET, JIT_FN_PROPS_HAS_CALL_OFFSET,
        JIT_FN_PROTO_APPLY_SLOT_OFFSET, JIT_FN_PROTO_CALL_SLOT_OFFSET, JIT_FN_PROTO_IDX_OFFSET,
        JIT_FN_PROTO_SHAPE_OFFSET, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF,
        JIT_OBJ_REALM_NONEMPTY_OFFSET, JIT_PROTO_HAS_OWN_BITS_OFFSET, JIT_PROTO_LEN_OFFSET,
        JIT_PROTO_RAW_OFFSET,
    };
    let (has_off, slot_off, bits_off) = if is_apply {
        (
            JIT_FN_PROPS_HAS_APPLY_OFFSET,
            JIT_FN_PROTO_APPLY_SLOT_OFFSET,
            JIT_FN_APPLY_NATIVE_BITS_OFFSET,
        )
    } else {
        (
            JIT_FN_PROPS_HAS_CALL_OFFSET,
            JIT_FN_PROTO_CALL_SLOT_OFFSET,
            JIT_FN_CALL_NATIVE_BITS_OFFSET,
        )
    };
    let proto_ok = ops.new_dynamic_label();
    let decline = ops.new_dynamic_label();
    let has_own_fast = (!is_apply).then(|| ops.new_dynamic_label());
    dynasm!(ops
        ; => stub
        ; cmp BYTE [rdi + has_off as i32], 0
        ; jne => decline
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => decline
        ; mov r10d, eax
        ; cmp r10, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => proto_ok
        ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; cmp QWORD [r11 + r10 * 8], 0
        ; jne => decline
        ; => proto_ok
        ; mov r10d, DWORD [rdi + JIT_FN_PROTO_IDX_OFFSET as i32]
        ; mov r9, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r9, [r9 + r10 * 8]
        ; mov r11d, DWORD [r9 + r10 * 8]
        ; test r11d, r11d
        ; jz => decline
        ; cmp r11d, DWORD [rdi + JIT_FN_PROTO_SHAPE_OFFSET as i32]
        ; jne => decline
        ; mov r9, [r9 + r10 * 8 + JIT_HOT_VALS_OFF as i32]
        ; mov r10d, DWORD [rdi + slot_off as i32]
        ; mov r11, [r9 + r10 * 8]
        ; cmp r11, [rdi + bits_off as i32]
        ; jne => decline
    );
    if let Some(ho) = has_own_fast {
        dynasm!(ops
            ; cmp rax, [rdi + JIT_PROTO_HAS_OWN_BITS_OFFSET as i32]
            ; je => ho
            ; jmp => dyn_target
            ; => ho
            ; cmp BYTE [rdi + JIT_OBJ_REALM_NONEMPTY_OFFSET as i32], 0
            ; jne => decline
            ; mov eax, ecx
            ; and eax, 0x1FF
            ; cmp eax, 0x101
            ; jne => decline
            ; sub rsp, 40
            ; mov rcx, rdi
            ; mov r8, [r8]
            ; mov rax, QWORD crate::vm::jit_has_own_call_proven as *const () as i64
            ; call rax
            ; add rsp, 40
            ; ret
        );
    } else {
        dynasm!(ops ; jmp => dyn_target);
    }
    dynasm!(ops
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

struct CrossDynFill {
    slow: dynasmrt::DynamicLabel,
    missing: Option<dynasmrt::DynamicLabel>,
    done: dynasmrt::DynamicLabel,
}

/// Copy min(argc, param_count) arguments from r8 into the callee window
/// at r9 after `this`. Preserve rax's fresh-window flag for the slow path.
fn emit_cross_dyn_args(
    ops: &mut crate::codegen::X64Asm,
    fast_fill: bool,
) -> CrossDynFill {
    use crate::codegen::CROSS_DYN_EXTRA_INIT;
    let copy_loop = ops.new_dynamic_label();
    let copy_done = ops.new_dynamic_label();
    let slow = ops.new_dynamic_label();
    let done = ops.new_dynamic_label();
    dynasm!(ops
        ; movzx edx, WORD [BYTE r11 + 26]
        ; cmp ecx, edx
        ; cmova ecx, edx
        // The first copy leaves flags intact for the one-argument exit.
        ; cmp ecx, BYTE 1
        ; jb BYTE => copy_done
        // Preserve edx (parameter count) through the common 0..=3
        // copies. Only the wide loop needs both scratch registers.
        ; mov r10, [r8]
        ; mov [r9 + 8], r10
        ; je BYTE => copy_done
        ; mov r10, [r8 + 8]
        ; mov [r9 + 16], r10
        ; cmp ecx, BYTE 2
        ; je BYTE => copy_done
        ; mov r10, [r8 + 16]
        ; mov [r9 + 24], r10
        ; cmp ecx, BYTE 3
        ; je BYTE => copy_done
        ; mov r10d, 3
        ; => copy_loop
        ; mov rdx, [r8 + r10 * 8]
        ; mov [r9 + r10 * 8 + 8], rdx
        ; inc r10d
        ; cmp r10d, ecx
        ; jb BYTE => copy_loop
    );
    if fast_fill {
        dynasm!(ops ; movzx edx, WORD [BYTE r11 + 26]);
    }
    dynasm!(ops ; => copy_done);
    let missing = fast_fill.then(|| ops.new_dynamic_label());
    if let Some(missing) = missing {
        // All arguments supplied, no live uninitialized locals and no rest
        // parameter: both fresh and reused windows can go straight to the call.
        dynasm!(ops
            ; test BYTE [BYTE r11 + 12], CROSS_DYN_EXTRA_INIT as i8
            ; jnz => slow
            ; cmp ecx, edx
            ; jb => missing
        );
    } else {
        dynasm!(ops ; jmp => slow);
    }
    dynasm!(ops ; => done);
    CrossDynFill { slow, missing, done }
}

/// Out-of-line undefined fills for cross3_dyn, super_ctor and new_class.
/// Preserves the window (r9) and CrossEntryRec (r11). On entry ecx holds
/// the number of arguments copied, at most param_count and at most 62.
/// `rest` is where the rest parameter of a callee with one is set up, and
/// whether bit 0 of rax says that the window is fresh.
fn emit_cross_dyn_fill(
    ops: &mut crate::codegen::X64Asm,
    fill: CrossDynFill,
    fast: bool,
    rest: Option<(dynasmrt::DynamicLabel, bool)>,
) {
    use crate::codegen::{CROSS_DYN_REST_APPLY, CROSS_DYN_REST_ARRAY, CROSS_DYN_WIDE_ZERO};
    let CrossDynFill { slow, missing, done } = fill;
    if let Some(missing) = missing {
        // With EXTRA_INIT clear the only work is the contiguous suffix
        // of missing parameters. Copying left ecx < edx = param_count,
        // so write slots edx down through ecx + 1 without building a mask.
        let again = ops.new_dynamic_label();
        dynasm!(ops
            ; => missing
            ; mov r10, QWORD Value::UNDEFINED.bits() as i64
            ; => again
            ; mov [r9 + rdx * 8], r10
            ; dec edx
            ; cmp edx, ecx
            ; ja BYTE => again
            ; jmp => done
        );
    }
    let wide_zero = ops.new_dynamic_label();
    let zero_loop = ops.new_dynamic_label();
    // Only cross3_dyn can grow a fresh, already initialized window. A fresh
    // window skips undefined fills but still needs its rest.
    let zero_done = if let Some((rest, fresh)) = rest {
        let finish = ops.new_dynamic_label();
        dynasm!(ops
            ; => finish
            ; test DWORD [BYTE r11 + 12], (CROSS_DYN_REST_APPLY | CROSS_DYN_REST_ARRAY) as i32
            ; jnz => rest
            ; jmp => done
            ; => slow
        );
        if fresh {
            dynasm!(ops
                ; test al, 1
                ; jnz BYTE => finish
            );
        }
        finish
    } else {
        dynasm!(ops ; => slow);
        done
    };
    dynasm!(ops
        // A wide entry may encode a full fill with a null mask pointer.
        ; test BYTE [BYTE r11 + 12], CROSS_DYN_WIDE_ZERO as i8
        ; jnz => wide_zero
        // (uninit_mask | param_all_mask) & !written_mask
        ; mov r8, -2
        ; shl r8, cl
        ; movzx ecx, WORD [r11 + 26]
        ; mov r10, -2
        ; shl r10, cl
        ; not r10
        ; or r10, [r11 + 16]
        ; and r10, r8
        ; jz => zero_done
        ; mov rdx, QWORD Value::UNDEFINED.bits() as i64
        ; => zero_loop
        ; bsf rcx, r10
        ; mov [r9 + rcx * 8], rdx
        ; lea r8, [r10 - 1]
        ; and r10, r8
        ; jnz => zero_loop
        ; jmp => zero_done
    );
    if !fast {
        let wide_zero_loop = ops.new_dynamic_label();
        dynasm!(ops
            ; => wide_zero
            ; movzx edx, WORD [r11 + 24]
            ; inc ecx
            ; cmp ecx, edx
            ; jae => zero_done
            ; mov r8, QWORD Value::UNDEFINED.bits() as i64
            ; => wide_zero_loop
            ; mov [r9 + rcx * 8], r8
            ; inc ecx
            ; cmp ecx, edx
            ; jb => wide_zero_loop
            ; jmp => zero_done
        );
        return;
    }
    dynasm!(ops
        ; => wide_zero
        ; mov rdx, [r11 + 16]
        ; test rdx, rdx
        ; jz > full_fill
        // Sparse `cross_wide_uninit` walk: word 0 includes omitted params
        // `(copy_n + 1)..=param_count`, words 1..n_words skip zero 64-reg blocks.
        ; mov r8, -2
        ; shl r8, cl
        ; movzx ecx, WORD [r11 + 26]
        ; mov r10, -2
        ; shl r10, cl
        ; not r10
        ; or r10, [rdx]
        ; and r10, r8
        ; mov r8, QWORD Value::UNDEFINED.bits() as i64
        ; test r10, r10
        ; jz > w0_done
        ; w0_loop:
        ; bsf rcx, r10
        ; mov [r9 + rcx * 8], r8
        ; lea rax, [r10 - 1]
        ; and r10, rax
        ; jnz < w0_loop
        ; w0_done:
        ; movq xmm0, r8
        ; movzx eax, WORD [r11 + 24]
        ; mov r8d, 64
        ; cmp r8d, eax
        ; jae => zero_done
        ; word_loop:
        ; add rdx, 8
        ; mov r10, [rdx]
        ; test r10, r10
        ; jz > word_next
        ; bit_loop:
        ; bsf rcx, r10
        ; add ecx, r8d
        ; movq [r9 + rcx * 8], xmm0
        ; lea rcx, [r10 - 1]
        ; and r10, rcx
        ; jnz < bit_loop
        ; word_next:
        ; add r8d, 64
        ; cmp r8d, eax
        ; jb < word_loop
        ; jmp => zero_done
        // Fallback full fill (`cross_wide_uninit == None`): 64B/iter SSE2 stores.
        ; full_fill:
        ; movzx edx, WORD [r11 + 24]
        ; inc ecx
        ; cmp ecx, edx
        ; jae => zero_done
        ; mov r8, QWORD Value::UNDEFINED.bits() as i64
        ; movq xmm0, r8
        ; punpcklqdq xmm0, xmm0
        ; lea r10, [r9 + rcx * 8]
        ; sub edx, ecx
        ; cmp edx, 8
        ; jb > simd2_check
        ; simd8_loop:
        ; movdqu [r10], xmm0
        ; movdqu [r10 + 16], xmm0
        ; movdqu [r10 + 32], xmm0
        ; movdqu [r10 + 48], xmm0
        ; add r10, 64
        ; sub edx, 8
        ; cmp edx, 8
        ; jae < simd8_loop
        ; simd2_check:
        ; cmp edx, 2
        ; jb > simd1_check
        ; simd2_loop:
        ; movdqu [r10], xmm0
        ; add r10, 16
        ; sub edx, 2
        ; cmp edx, 2
        ; jae < simd2_loop
        ; simd1_check:
        ; test edx, edx
        ; jz => zero_done
        ; mov [r10], r8
        ; jmp => zero_done
    );
}

/// The rest Array of a callee entered by one of the call stubs: at `lbl`, the
/// `eax` arguments from `r8` on go into an Array in the callee's register
/// `param_count + 1`, then on to `done`. `r9` is the callee's window, which
/// the stub's frame keeps at `win_off` (its low bits may be flags), and `r11`
/// the callee's record. A short one is a ready Array filled here; else the
/// runtime makes it. Clobbers rax, rcx, rdx, r8, r10.
fn emit_rest_array(
    ops: &mut crate::codegen::X64Asm,
    lbl: dynasmrt::DynamicLabel,
    win_off: i32,
    done: dynasmrt::DynamicLabel,
) {
    dynasm!(ops ; => lbl);
    #[cfg(not(feature = "safe-sandbox"))]
    if let Some(al) = crate::heap::array_layout().filter(|_| crate::heap::ready_objects_enabled()) {
        use crate::vm::host_api::{
            JIT_ARR_MIRROR_RAW_OFFSET, JIT_OBJS_RAW_OFFSET, JIT_READY_ARRAYS_OFFSET,
            JIT_SLOW_FLAGS_OFFSET,
        };
        dynasm!(ops
            ; cmp eax, crate::heap::READY_ARRAY_CAP as i32
            ; ja >made
            ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], (crate::heap::JIT_SLOW_GC_STRESS | crate::heap::JIT_SLOW_OBJ_REALM) as i8
            ; jnz >made
            ; mov rcx, [rdi + JIT_READY_ARRAYS_OFFSET as i32]
            ; cmp rcx, [rdi + JIT_READY_ARRAYS_OFFSET as i32 + 8]
            ; je >made
            ; mov r10d, DWORD [rcx]
            ; add rcx, 4
            ; mov [rdi + JIT_READY_ARRAYS_OFFSET as i32], rcx
            ; mov rcx, r10
            ; shl rcx, 6
            ; mov rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
            ; mov [rdx + rcx + al.len_off], rax
            ; shr rcx, 2
            ; mov rdx, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
            ; mov [rdx + rcx + 8], rax
            ; mov rdx, [rdx + rcx]
            ; test eax, eax
            ; jz >filled
            ; copy:
            ; mov rcx, [r8 + rax * 8 - 8]
            ; mov [rdx + rax * 8 - 8], rcx
            ; dec eax
            ; jnz <copy
            ; filled:
            ; mov rax, QWORD Value::heap(0).bits() as i64
            ; or rax, r10
            ; movzx ecx, WORD [r11 + 26]
            ; mov [r9 + rcx * 8 + 8], rax
            ; jmp => done
            ; made:
        );
    }
    dynasm!(ops
        ; mov rcx, rdi
        ; mov rdx, r8
        ; mov r8d, eax
        // The entry record is kept across the call below the stub's own
        // slots, over a shadow space of its own.
        ; sub rsp, 16
        ; mov [rsp + 32], r11
        ; mov rax, QWORD crate::vm::jit_alloc_rest_from_ptr as *const () as i64
        ; call rax
        ; mov r11, [rsp + 32]
        ; add rsp, 16
        ; mov r9, [rsp + win_off]
        ; and r9, -8
        ; movzx ecx, WORD [r11 + 26]
        ; mov [r9 + rcx * 8 + 8], rax
        ; jmp => done
    );
}

/// [`emit_rest_array`] for a constructor stub, with the number of arguments
/// in the byte at `argc_off` of its frame and their address at `args_off`.
fn emit_ctor_rest_array(
    ops: &mut crate::codegen::X64Asm,
    lbl: dynasmrt::DynamicLabel,
    argc_off: i32,
    args_off: i32,
    win_off: i32,
    done: dynasmrt::DynamicLabel,
) {
    let make = ops.new_dynamic_label();
    dynasm!(ops
        ; => lbl
        ; movzx eax, BYTE [rsp + argc_off]
        ; mov r8, [rsp + args_off]
        ; test DWORD [BYTE r11 + 12], crate::codegen::CROSS_DYN_REST_ALL as i32
        ; jnz => make
        ; movzx ecx, WORD [r11 + 26]
        ; lea r8, [r8 + rcx * 8]
        ; sub eax, ecx
        ; jae => make
        ; xor eax, eax
    );
    emit_rest_array(ops, make, win_off, done);
}

env_off_switch! {
    fn cross3_direct_root_enabled() = "ZIPP_NO_CROSS3_DIRECT_ROOT"
}

env_off_switch! {
    fn cross3_root_reuse_enabled() = "ZIPP_NO_CROSS3_ROOT_REUSE"
}

env_off_switch! {
    fn cross3_single_arg_enabled() = "ZIPP_NO_CROSS3_SINGLE_ARG"
}

/// Shared per-function dynamic native-to-native `CROSS3` trampoline for
/// polymorphic `Call`, `CallWithThis`, and `CallMethod` sites.
///
/// Entry contract (`call => stub` from a 16-byte-aligned Tier-C body):
/// - `rax` = callee Value bits
/// - `rdx` = explicit `this` Value bits (only read when `ecx & 0x100 != 0`)
/// - `r8`  = `&regs[arg_base]`
/// - `ecx` = `(has_this << 8) | argc` (`argc <= 255`)
/// - `rdi` = `vm: *mut Vm`, `rbx` = caller register window base
///
/// Returns in `rax`: return Value bits, `SELF_CALL_DEOPT` (pure-prefix
/// decline, nothing mutated), or `CALL_THREW` (callee threw; caller bails).
/// Refetches `r13`/`r14` when `refetch.is_some()` on every non-decline return.
pub(crate) fn emit_cross3_dyn_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    caller_regs: u16,
    heap: &HeapHelpers,
    refetch: Option<(usize, usize)>,
    allow_rest_slice: bool,
) {
    use crate::codegen::{
        CROSS_DYN_ACT_FREE, CROSS_DYN_ARGC, CROSS_DYN_ARROW, CROSS_DYN_D3_SWITCH, CROSS_DYN_EPOCH_OK,
        CROSS_DYN_NO_GLOBALS, CROSS_DYN_OK, CROSS_DYN_REST_ARRAY, CROSS_DYN_ROUTE_SHIFT,
        CROSS_DYN_STRICT,
    };
    use crate::vm::host_api::{
        JIT_ACTIVATION_OFFSET, JIT_BOOLEAN_CTOR_IDX_OFFSET, JIT_CALL_DEPTH_OFFSET,
        JIT_CROSS_TABLE_LEN_OFFSET, JIT_CROSS_TABLE_RAW_OFFSET, JIT_EVAL_SCOPE_NONEMPTY_OFFSET,
        JIT_FN_APPLY_NATIVE_BITS_OFFSET, JIT_FN_CALL_NATIVE_BITS_OFFSET, JIT_GC_REQUESTED_OFFSET,
        JIT_GC_STRESS_OFFSET, JIT_GLOBAL_ROUTE_EPOCH_OFFSET, JIT_GLOBAL_THIS_BITS_OFFSET,
        JIT_HOT_FID_OFF, JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_NUMBER_CTOR_IDX_OFFSET,
        JIT_OBJ_REALM_NONEMPTY_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_REGS_HW_OFFSET,
        JIT_REGS_LEN_OFFSET, JIT_REGS_PTR_OFFSET, JIT_ROOT_DEPTH_OFFSET, JIT_ROOT_SLOTS_OFFSET,
        JIT_STRING_CTOR_IDX_OFFSET, JIT_THIS_MIRROR_RAW_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET,
    };
    let fast_decline = ops.new_dynamic_label();
    let (counts_args, entry_ok) = (ops.new_dynamic_label(), ops.new_dynamic_label());
    let not_direct_fn = ops.new_dynamic_label();
    let check_builtin_plain = ops.new_dynamic_label();
    let direct_fn_ok = ops.new_dynamic_label();
    let stub_direct_only = ops.new_dynamic_label();
    let check_fn_apply = ops.new_dynamic_label();
    let fn_call_no_args = ops.new_dynamic_label();
    let fn_apply_one_arg = ops.new_dynamic_label();
    let decline_pop = ops.new_dynamic_label();
    let this_arrow = ops.new_dynamic_label();
    let this_sloppy = ops.new_dynamic_label();
    let this_sloppy_plain = ops.new_dynamic_label();
    let this_ready = ops.new_dynamic_label();
    let inline_noroot = ops.new_dynamic_label();
    let inline_act_free = ops.new_dynamic_label();
    let act_free_rooted = ops.new_dynamic_label();
    let pop_if_rooted = ops.new_dynamic_label();
    let inline_fill_done = ops.new_dynamic_label();
    let grow = ops.new_dynamic_label();
    let entered_fast = ops.new_dynamic_label();
    let fast_fill = crate::vm::cross3_dyn_fast_fill_enabled();
    let noroot = ops.new_dynamic_label();
    let slow_finish = ops.new_dynamic_label();
    let dyn_route_ok = ops.new_dynamic_label();

    let fill_counter = crate::vm::crossstats::stats_enabled()
        .then(|| crate::vm::crossstats::fill_fast_counter_addr());
    let root_counter = crate::vm::activationrootstats::stats_enabled()
        .then(|| crate::vm::activationrootstats::nested_counter_addr());

    let act = JIT_ACTIVATION_OFFSET as i32;
    let depth = JIT_CALL_DEPTH_OFFSET as i32;
    // With the return address, 88 bytes keeps the stack 16-byte aligned.
    // [0..32] Win64 shadow space
    // [32]    argument pointer, already in place as finish's fifth arg
    // [40..64] saved prior activation, or act-free callee index if not using its root
    // [64]    this during growth, then window | flags (fresh=1, rooted=2, act-free=4)
    // [72]    caller's register length for a clean return
    // [80]    finish's packed fid (24 bits), argc (8 bits) and bail ip (32 bits)
    const STUB_FRAME: i32 = 88;

    // The two dynamic entry points use a signed byte displacement.
    const _: () = assert!(JIT_HOT_FID_OFF <= i8::MAX as usize);
    dynasm!(ops
        ; => stub
        // 1. Pre-frame fast guards (builtins/natives/uncompiled decline in ~8 ops).
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => fast_decline
        ; mov r10d, eax
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        // Form the 16-byte record index while the mirror base loads.
        // r10 still holds the original index for activation setup.
        ; lea r9, [r10 + r10]
        ; mov r9d, DWORD [BYTE r11 + r9 * 8 + JIT_HOT_FID_OFF as i8]
        ; cmp r9d, DWORD [rdi + JIT_CROSS_TABLE_LEN_OFFSET as i32]
        ; jae => not_direct_fn
        ; => direct_fn_ok
        // Single packed byte check covering all five rare call-gate flags (shared by D3 and windowed paths).
        ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
        ; jnz => fast_decline
        ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
        ; jae => fast_decline
    );
    if crate::codegen::opt::opt_d3_enabled() {
        use crate::vm::host_api::{
            JIT_D3_LAST_DEOPT_TAINTED_OFFSET, JIT_D3_TABLE_LEN_OFFSET, JIT_D3_TABLE_RAW_OFFSET,
            JIT_D3_TAIL_BUDGET_OFFSET, JIT_D3_TAINTED_ANY_OFFSET, JIT_D3_TAINTED_OFFSET,
        };
        let d3_skip = ops.new_dynamic_label();
        let d3_args_zero = ops.new_dynamic_label();
        let d3_args_one = ops.new_dynamic_label();
        let d3_args_two = ops.new_dynamic_label();
        let d3_args_ready = ops.new_dynamic_label();
        let d3_missed = ops.new_dynamic_label();
        let d3_no_taint = ops.new_dynamic_label();
        // Fast D3 probe BEFORE loading `cross_table[fid]` or allocating the windowed frame.
        dynasm!(ops
            ; test ecx, 0x4FC
            ; jnz => d3_skip
            ; cmp r9d, DWORD [rdi + JIT_D3_TABLE_LEN_OFFSET as i32]
            ; jae => d3_skip
            ; mov r11, [rdi + JIT_D3_TABLE_RAW_OFFSET as i32]
            ; mov r11, [r11 + r9 * 8]
            ; test r11, r11
            ; jz => d3_skip
            ; cmp BYTE [rdi + JIT_D3_TAINTED_ANY_OFFSET as i32], 0
            ; je BYTE > d3_stub_untainted
            ; movzx eax, r10b
            ; cmp DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], r10d
            ; je => d3_skip
            ; d3_stub_untainted:
            // 40B = 8 mod 16: with the 8B return address from `call => stub`,
            // `rsp` is 16-byte aligned for the D3 callee.
            ; sub rsp, 40
            ; mov [rsp + 0], rdx
            ; mov [rsp + 8], rcx
            ; mov [rsp + 16], r8
            ; mov DWORD [rsp + 24], r10d
            ; mov DWORD [rsp + 28], r9d
            ; and r11, BYTE -2
            ; mov rax, QWORD Value::UNDEFINED.bits() as i64
            ; test ch, 1
            ; cmovz rdx, rax
            ; mov r9, rax
            ; movzx eax, cl
        );
        if fast_fill {
            dynasm!(ops
                ; mov ecx, r10d
                ; mov r10, r9
            );
        } else {
            dynasm!(ops ; mov r10, r9);
        }
        dynasm!(ops
            ; cmp al, 1
            ; jb BYTE => d3_args_zero
            ; je BYTE => d3_args_one
            ; cmp al, 2
            ; je BYTE => d3_args_two
            ; mov r10, [r8 + 16]
            ; => d3_args_two
            ; mov r9, [r8 + 8]
            ; => d3_args_one
            ; mov r8, [r8]
            ; jmp BYTE => d3_args_ready
            ; => d3_args_zero
            ; mov r8, r9
            ; => d3_args_ready
        );
        if !fast_fill {
            dynasm!(ops ; mov ecx, DWORD [rsp + 24]);
        }
        dynasm!(ops
            ; mov WORD [rdi + JIT_D3_TAIL_BUDGET_OFFSET as i32], crate::vm::host_api::D3_TAIL_HOPS as i16
            ; call r11
            ; .bytes crate::codegen::CMP_DEOPT
            ; je => d3_missed
            ; add rsp, 40
            ; ret
            ; => d3_missed
            ; mov rdx, [rsp + 0]
            ; mov rcx, [rsp + 8]
            ; mov r8, [rsp + 16]
            ; mov r10d, DWORD [rsp + 24]
            ; mov r9d, DWORD [rsp + 28]
            ; add rsp, 40
            ; cmp BYTE [rdi + JIT_D3_LAST_DEOPT_TAINTED_OFFSET as i32], 0
            ; je => d3_no_taint
            ; mov r11, [rdi + JIT_CROSS_TABLE_RAW_OFFSET as i32]
            ; mov eax, r9d
            ; shl rax, 5
            ; test DWORD [r11 + rax + 12], CROSS_DYN_D3_SWITCH as i32
            ; jnz => d3_no_taint
            ; movzx eax, r10b
            ; mov DWORD [rdi + JIT_D3_TAINTED_OFFSET as i32 + rax * 4], r10d
            ; mov BYTE [rdi + JIT_D3_TAINTED_ANY_OFFSET as i32], 1
            ; => d3_no_taint
            ; => d3_skip
        );
    }
    dynasm!(ops
        // Keep the validated fid live in r9d through the final entry
        // guard. It is already the low 24 bits needed by the bail record.
        ; mov r11, [rdi + JIT_CROSS_TABLE_RAW_OFFSET as i32]
        ; mov eax, r9d
        ; shl rax, 5
        ; add r11, rax
        ; mov eax, DWORD [BYTE r11 + 12]
        ; test al, CROSS_DYN_OK as i8
        ; jz => counts_args
        ; => entry_ok

        // 2. Allocate stub frame and resolve `this` before mutating VM state.
        ; sub rsp, STUB_FRAME
        ; mov [rsp + 32], r8
        // CROSS_DYN_OK limits fid to 24 bits. Only a bail needs to
        // read the combined word. The growth and rest paths read argc.
        ; mov DWORD [rsp + 80], r9d
        ; mov BYTE [rsp + 83], cl
        // Keep dyn_flags in eax for the receiver checks below.
        ; test al, CROSS_DYN_NO_GLOBALS as i8
        ; jnz BYTE => dyn_route_ok
        ; test al, CROSS_DYN_EPOCH_OK as i8
        ; jz => decline_pop
        ; mov r9d, eax
        ; shr r9d, CROSS_DYN_ROUTE_SHIFT as i8
        ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], r9d
        ; jne => decline_pop
        ; => dyn_route_ok

        ; test al, CROSS_DYN_ARROW as i8
        ; jnz BYTE => this_arrow
        ; test al, CROSS_DYN_STRICT as i8
        ; jz => this_sloppy
        // A strict call needs the explicit receiver verbatim or undefined
        // when absent. Avoid branching on plain vs method at this shared site.
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; test ch, 1
        ; cmovz rdx, rax
        ; jmp BYTE => this_ready

        ; => this_arrow
        ; mov rdx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
        ; mov rdx, [rdx + r10 * 8]

        ; => this_ready
        // Keep this (rdx) and the callee index (r10d) live until all
        // guards pass. Only a growing window needs a call before the fill.
        ; mov rax, [rdi + JIT_REGS_PTR_OFFSET as i32]
        ; mov r8, [rdi + JIT_REGS_LEN_OFFSET as i32]
        ; mov [rsp + 72], r8
        ; lea r9, [rax + r8 * 8]
    );
    // Leave argc and the caller's rooting permission live in ecx until
    // argument copy. Only the cold growth helper needs to reload argc.
    if caller_regs == 0 {
        dynasm!(ops ; mov eax, ecx ; shr eax, 16 ; lea rax, [rbx + rax * 8]);
    } else {
        dynasm!(ops ; lea rax, [rbx + dreg(caller_regs)]);
    }
    dynasm!(ops
        ; cmp r9, rax
        ; jne => decline_pop
        ; movzx eax, WORD [BYTE r11 + 24]
        ; add r8, rax
        ; cmp r8, [rdi + JIT_REGS_HW_OFFSET as i32]
        ; ja => grow
        ; test BYTE [r11 + 12], CROSS_DYN_ACT_FREE as i8
        ; jnz => inline_act_free

        // Both install and restore write the same 16-byte payload. Nested
        // calls can forward that store directly to the save below. The low
        // two words are the closure and callee indices, also the GC root.
        ; mov rax, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
        ; movd xmm1, r10d
        ; pshufd xmm1, xmm1, 0
        ; movhps xmm1, [rax + r10 * 8]
        ; mov rax, [rdi + act]
        ; mov [rsp + 40], rax
        ; movdqu xmm0, [rdi + act + 8]
        ; movdqu [rsp + 48], xmm0
        // Tag only the saved window. Keep r9 ready for argument stores.
        ; mov r10, r9
        ; cmp ax, 0x0101
        ; jne BYTE => inline_noroot
        ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; cmp eax, crate::vm::native_call_cap() as i32 - 2
        ; jae => decline_pop
        // Commit after the last guard.
        ; lea r10, [r9 + 2]
        ; movq [rdi + rax * 8 + JIT_ROOT_SLOTS_OFFSET as i32], xmm0
        ; inc eax
        ; mov DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32], eax
    );
    if let Some(addr) = root_counter {
        dynasm!(ops
            ; mov rax, QWORD addr as i64
            ; lock inc QWORD [rax]
        );
    }
    dynasm!(ops
        ; => inline_noroot
        ; mov [rsp + 64], r10
        ; mov QWORD [rdi + act], 0x0101
        ; movdqu [rdi + act + 8], xmm1
        ; jmp BYTE => inline_fill_done

        // An activation-free callee never consumes the upvalue pointer or
        // current function metadata. Leave the caller installed (bit 2).
        // A resolved method can be detached during the call: unless the
        // caller already roots it in its window, push the callee itself
        // as the closure/callee pair (bit 1), including for a nested call.
        ; => inline_act_free
    );
    let direct_root = cross3_direct_root_enabled();
    let save_caller_root = (direct_root && cross3_root_reuse_enabled())
        .then(|| ops.new_dynamic_label());
    if let Some(save) = save_caller_root {
        // Only a bail needs the callee index. The push below already
        // saves it. Keep a separate copy only for caller-rooted calls.
        dynasm!(ops
            ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
            ; test ch, 2
            ; jnz => save
        );
    } else {
        dynasm!(ops ; mov DWORD [rsp + 40], r10d);
        if direct_root {
            dynasm!(ops ; lea rax, [r9 + 4]);
        }
        dynasm!(ops
            ; test ch, 2
            ; jnz BYTE => act_free_rooted
            ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        );
    }
    dynasm!(ops
        ; cmp eax, crate::vm::native_call_cap() as i32 - 2
        ; jae => decline_pop
    );
    if direct_root {
        // Both indices are the same. Write them from the live GPR before
        // publishing the new root depth, with no intervening safepoint.
        let slots = JIT_ROOT_SLOTS_OFFSET as i32;
        dynasm!(ops
            ; mov DWORD [rdi + rax * 8 + slots], r10d
            ; mov DWORD [rdi + rax * 8 + slots + 4], r10d
        );
    } else {
        dynasm!(ops
            ; movd xmm0, r10d
            ; punpckldq xmm0, xmm0
            ; movq [rdi + rax * 8 + JIT_ROOT_SLOTS_OFFSET as i32], xmm0
        );
    }
    dynasm!(ops
        ; inc eax
        ; mov DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32], eax
    );
    if let Some(addr) = root_counter {
        dynasm!(ops
            ; mov rax, QWORD addr as i64
            ; lock inc QWORD [rax]
        );
    }
    dynasm!(ops ; lea rax, [r9 + 6]);
    if direct_root {
        dynasm!(ops ; => act_free_rooted);
    } else {
        dynasm!(ops
            ; jmp BYTE >save_free
            ; => act_free_rooted
            ; lea rax, [r9 + 4]
            ; save_free:
        );
    }
    dynasm!(ops
        ; mov [rsp + 64], rax
        ; => inline_fill_done
        ; mov [rdi + JIT_REGS_LEN_OFFSET as i32], r8
    );
    if let Some(addr) = fill_counter {
        dynasm!(ops
            ; mov rax, QWORD addr as i64
            ; lock inc QWORD [rax]
        );
    }
    dynasm!(ops
        ; xor eax, eax
        // 4. Populate callee registers: `this`, unrolled 0..=3 args (loop for 4+),
        //    and `(uninit_mask | param_all_mask) & !written_mask` undefined fill.
        ; => entered_fast
        ; mov [r9], rdx
    );
    // A one-argument callback with exactly one formal can copy straight
    // into the window. EXTRA_INIT excludes rest, wide fills and any live
    // uninitialized locals. Leave rax's fresh-window flag intact on misses.
    let single = (fast_fill && cross3_single_arg_enabled()).then(|| ops.new_dynamic_label());
    if let Some(ready) = single {
        dynasm!(ops
            ; mov r8, [rsp + 32]
            ; cmp cl, 1
            ; jne BYTE >general_args
            ; cmp WORD [BYTE r11 + 26], 1
            ; jne BYTE >general_args
            ; test BYTE [BYTE r11 + 12], crate::codegen::CROSS_DYN_EXTRA_INIT as i8
            ; jnz BYTE >general_args
            ; mov r10, [r8]
            ; mov [r9 + 8], r10
            ; jmp => ready
            ; general_args:
            ; movzx ecx, cl
        );
    } else {
        dynasm!(ops
            ; movzx ecx, cl
            ; mov r8, [rsp + 32]
        );
    }
    let fill = emit_cross_dyn_args(ops, fast_fill);
    if let Some(ready) = single {
        dynasm!(ops ; => ready);
    }
    let rest_apply_cold = ops.new_dynamic_label();
    let rest_empty = ops.new_dynamic_label();
    let rest_alloc = ops.new_dynamic_label();
    let rest_done = fill.done;
    let (put_argc, argc_put) = (ops.new_dynamic_label(), ops.new_dynamic_label());
    dynasm!(ops
        ; test DWORD [BYTE r11 + 12], CROSS_DYN_ARGC as i32
        ; jnz => put_argc
        ; => argc_put
        // 5. Direct native call, activation restore, window close / mid-body finish.
        ; inc DWORD [rdi + depth]
        ; mov DWORD [rsp + 84], crate::codegen::NO_BAIL as i32
        ; mov rax, [r11]
        ; mov rcx, r9
        ; lea rdx, [rsp + 84]
        ; mov r8, rdi
        ;; crate::codegen::mark_body(ops)
        ; call rax

        ; mov rdx, [rsp + 64]
        ; cmp DWORD [rsp + 84], crate::codegen::NO_BAIL as i32
        ; jne BYTE => slow_finish
        ; test dl, 4
        ; jnz BYTE => pop_if_rooted
        ; mov r11, [rsp + 40]
        ; mov [rdi + act], r11
        ; movdqu xmm0, [rsp + 48]
        ; movdqu [rdi + act + 8], xmm0
        ; => pop_if_rooted
        ; test dl, 2
        ; jz BYTE => noroot
        ; dec DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; => noroot

        // Clean native return restores the checked caller top directly.
        // Avoid chaining read/modify/write operations on regs.len as
        // nested calls unwind. The finish helper owns the bail path.
        ; dec DWORD [rdi + depth]
        ; mov r11, [rsp + 72]
        ; mov [rdi + JIT_REGS_LEN_OFFSET as i32], r11
    );
    // The normal exit and a completed mid-body bail return a Value in rax.
    // Only the compatibility path that calls helpers needs to spill it.
    let return_value = ops.new_dynamic_label();
    dynasm!(ops ; => return_value);
    if let Some((vb, icb)) = refetch {
        let spill = !direct_refetch_bases_enabled();
        if spill {
            dynasm!(ops ; mov [rsp + 64], rax);
        }
        emit_refetch_pinned(ops, vb, Some(icb));
        if spill {
            dynasm!(ops ; mov rax, [rsp + 64]);
        }
    }
    let slow_act_done = ops.new_dynamic_label();
    let slow_pop_if_rooted = ops.new_dynamic_label();
    dynasm!(ops
        ; add rsp, STUB_FRAME
        ; ret

        // Mid-body bail: capture live callee (may differ after a self-tail
        // call), restore caller activation, then complete through `jit_cross3_finish`.
        ; => slow_finish
    );
    if save_caller_root.is_some() {
        // Flags 4|2 uniquely identify our act-free callee push. Nested
        // calls have unwound their roots, so read ours before popping.
        // Growth always installs an activation and never sets bit 2.
        let top_callee = JIT_ROOT_SLOTS_OFFSET as i32 - 8 + 4;
        dynasm!(ops
            ; test dl, 4
            ; jz BYTE >restore_activation
            ; test dl, 2
            ; jz BYTE >from_caller
            ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
            ; mov r9d, DWORD [rdi + rax * 8 + top_callee]
            ; jmp BYTE => slow_pop_if_rooted
            ; from_caller:
            ; mov r9d, DWORD [rsp + 40]
            ; jmp BYTE => slow_act_done
            ; restore_activation:
        );
    } else {
        dynasm!(ops
            ; mov r9d, DWORD [rsp + 40]
            ; test dl, 4
            ; jnz => slow_pop_if_rooted
        );
    }
    dynasm!(ops
        ; mov r9d, DWORD [rdi + act + 12]
        ; mov r11, [rsp + 40]
        ; mov [rdi + act], r11
        ; movdqu xmm0, [rsp + 48]
        ; movdqu [rdi + act + 8], xmm0
        ; => slow_pop_if_rooted
        ; test dl, 2
        ; jz => slow_act_done
        ; dec DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; => slow_act_done
        ; mov rcx, rdi
        ; mov rdx, [rsp + 64]
        ; and rdx, -8
        ; mov r8, [rsp + 80]
        ; mov r11, QWORD (0x7FFDu64 << 48) as i64
        ; or r9, r11
        ; mov rax, QWORD heap.cross3_finish as i64
        ; call rax
        ; jmp => return_value
    );
    if let Some(save) = save_caller_root {
        dynasm!(ops
            ; => save
            ; mov DWORD [rsp + 40], r10d
            ; lea rax, [r9 + 4]
            ; jmp => act_free_rooted
        );
    }
    dynasm!(ops
        // A callee that counts its arguments (`Jit::cross_areg`): the number
        // goes into its register once the window is filled.
        // One with a rest parameter gets its Array then (`rest_apply_cold`).
        ; => counts_args
        ; test eax, (CROSS_DYN_ARGC | CROSS_DYN_REST_ARRAY) as i32
        ; jz => fast_decline
        ; jmp => entry_ok
        ; => put_argc
        ; mov rax, [rdi + crate::vm::host_api::JIT_CROSS_AREG_RAW_OFFSET as i32]
        ; mov ecx, DWORD [r11 + 28]
        ; movzx eax, WORD [rax + rcx * 2]
        ; movzx ecx, BYTE [rsp + 83]
        ; mov r10, QWORD Value::int(0).bits() as i64
        ; or rcx, r10
        ; mov [r9 + rax * 8], rcx
        ; jmp => argc_put

        ; => decline_pop
        ; add rsp, STUB_FRAME
        ; jmp => fast_decline

        ; => this_sloppy_plain
        ; mov rdx, [rdi + JIT_GLOBAL_THIS_BITS_OFFSET as i32]
        ; jmp => this_ready
        ; => this_sloppy
        ; test ch, 1
        ; jz BYTE => this_sloppy_plain
        // Sloppy method / `fn.call(thisArg, ...)`: substitute `globalThis` for
        // `null`/`undefined` (OrdinaryCallBindThis), and accept heap JS objects
        // (shaped Object, class instance, or dense Array) verbatim without
        // ToObject boxing.
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; cmp rdx, rax
        ; je => this_sloppy_plain
        ; mov rax, QWORD Value::NULL.bits() as i64
        ; cmp rdx, rax
        ; je => this_sloppy_plain
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline_pop
        ; mov eax, edx
        ; mov r8, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r8, [r8 + rax * 8]
        ; cmp DWORD [r8 + rax * 8], 0
        ; jne => this_ready
        ; cmp QWORD [r8 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => this_ready
        ; mov r9d, DWORD [r8 + rax * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp r9d, crate::heap::FID_MIRROR_STR as i32
        ; je => decline_pop
        ; cmp r9d, crate::heap::FID_MIRROR_NONE as i32
        ; jne => this_ready
        // What a sloppy function called on nothing passes on as its `this`.
        ; cmp rdx, [rdi + JIT_GLOBAL_THIS_BITS_OFFSET as i32]
        ; je => this_ready
    );
    // A cleared mirror: an object in dictionary mode (one with a deleted
    // key, or a constant table whose methods compiled code reads as
    // constants), an array, or a string, Symbol or BigInt. The slot's own
    // tag tells them apart (`object_tags`: 64-byte slots).
    if let Some(tags) = crate::heap::object_tags() {
        dynasm!(ops
            ; shl rax, 6
            ; add rax, [rdi + crate::vm::host_api::JIT_OBJS_RAW_OFFSET as i32]
            ; movzx eax, BYTE [rax]
        );
        for tag in tags {
            dynasm!(ops
                ; cmp eax, i32::from(tag)
                ; je => this_ready
            );
        }
    } else {
        dynasm!(ops
            ; cmp eax, DWORD [rdi + crate::vm::host_api::JIT_ARR_MIRROR_LEN_OFFSET as i32]
            ; jae => decline_pop
            ; mov r8, [rdi + crate::vm::host_api::JIT_ARR_MIRROR_RAW_OFFSET as i32]
            ; shl rax, 4
            ; cmp QWORD [r8 + rax], 0
            ; jne => this_ready
        );
    }
    dynasm!(ops
        ; jmp => decline_pop

        ; => not_direct_fn
        // Split `fn.call(thisArg, ...args)` and `fn.apply(thisArg, argArray)`
        // (`CallWithThis` where `callee` is the pristine `%Function.prototype%`
        // native): unwrap `this` as the target function and re-enter via
        // `stub_direct_only` (single unwrap: prevents self-apply cycles).
        ; test ecx, 0x100
        ; jz => check_builtin_plain
        ; cmp rax, [rdi + JIT_FN_CALL_NATIVE_BITS_OFFSET as i32]
        ; jne => check_fn_apply
        ; mov rax, rdx
        ; test cl, cl
        ; jz => fn_call_no_args
        ; mov rdx, [r8]
        ; add r8, 8
        ; dec ecx
        ; and ecx, if caller_regs == 0 { 0xFFFF_01FFu32 as i32 } else { 0x1FF }
        ; jmp => stub_direct_only
        ; => check_fn_apply
        ; cmp rax, [rdi + JIT_FN_APPLY_NATIVE_BITS_OFFSET as i32]
        ; jne => fast_decline
        ; mov rax, rdx
        ; test cl, cl
        ; jz => fn_call_no_args
        ; mov rdx, [r8]
        ; cmp cl, 1
        ; je => fn_apply_one_arg
        ; mov r8, [r8 + 8]
    );
    emit_apply_argarray_unpack(ops, stub_direct_only, fast_decline, caller_regs == 0);
    dynasm!(ops
        ; => fn_apply_one_arg
    );
    if caller_regs == 0 {
        dynasm!(ops
            ; and ecx, -65536
            ; or ecx, 0x100
        );
    } else {
        dynasm!(ops ; mov ecx, 0x100);
    }
    dynasm!(ops
        ; jmp => stub_direct_only
        ; => fn_call_no_args
    );
    if caller_regs == 0 {
        dynasm!(ops ; and ecx, -65536);
    } else {
        dynasm!(ops ; xor ecx, ecx);
    }
    dynasm!(ops
        ; => stub_direct_only
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => fast_decline
        ; mov r10d, eax
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r9, [r10 + r10]
        ; mov r9d, DWORD [BYTE r11 + r9 * 8 + JIT_HOT_FID_OFF as i8]
        ; cmp r9d, DWORD [rdi + JIT_CROSS_TABLE_LEN_OFFSET as i32]
        ; jae => fast_decline
        ; jmp => direct_fn_ok
    );
    if crate::vm::cross_builtin_fast_enabled() {
        let check_num_ctor = ops.new_dynamic_label();
        let check_bool_ctor = ops.new_dynamic_label();
        let ret_str_empty = ops.new_dynamic_label();
        let ret_num_zero = ops.new_dynamic_label();
        let ret_bool_false = ops.new_dynamic_label();
        let ret_arg0 = ops.new_dynamic_label();
        dynasm!(ops
            // Zero-FFI identity fast path for plain `String(s)`, `Number(n)`,
            // `Boolean(b)` calls (including captured aliases like `const $String = String`).
            // Only reached when `callee` is NOT a compiled JS function and `!has_this`.
            ; => check_builtin_plain
            ; test r10d, r10d
            ; jz => fast_decline
            ; cmp r10d, DWORD [rdi + JIT_STRING_CTOR_IDX_OFFSET as i32]
            ; jne => check_num_ctor
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
            ; jnz => fast_decline
            ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
            ; jae => fast_decline
            ; test cl, cl
            ; jz => ret_str_empty
            ; mov rax, [r8]
            ; mov r9, rax
            ; shr r9, 48
            ; cmp r9d, TAG_HEAP_HI as i32
            ; jne => fast_decline
            ; mov r9d, eax
            ; cmp r9d, crate::heap::INTERN_EMPTY as i32
            ; je => ret_arg0
            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; lea r11, [r11 + r9 * 8]
            ; cmp DWORD [r11 + r9 * 8 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_STR as i32
            ; jne => fast_decline
            ; => ret_arg0
            ; ret
            ; => ret_str_empty
            ; mov rax, QWORD crate::value::Value::heap(crate::heap::INTERN_EMPTY).bits() as i64
            ; ret

            ; => check_num_ctor
            ; cmp r10d, DWORD [rdi + JIT_NUMBER_CTOR_IDX_OFFSET as i32]
            ; jne => check_bool_ctor
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
            ; jnz => fast_decline
            ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
            ; jae => fast_decline
            ; test cl, cl
            ; jz => ret_num_zero
            ; mov rax, [r8]
            ; mov r9, rax
            ; shr r9, 48
            ; sub r9d, 0x7FFA
            ; cmp r9d, 5
            ; jbe => fast_decline
            ; ret
            ; => ret_num_zero
            ; mov rax, QWORD crate::value::Value::int(0).bits() as i64
            ; ret

            ; => check_bool_ctor
            ; cmp r10d, DWORD [rdi + JIT_BOOLEAN_CTOR_IDX_OFFSET as i32]
            ; jne => fast_decline
            ; test BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32], crate::heap::JIT_SLOW_CALL_MASK as i8
            ; jnz => fast_decline
            ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
            ; jae => fast_decline
            ; test cl, cl
            ; jz => ret_bool_false
            ; mov rax, [r8]
            ; mov r9, rax
            ; shr r9, 48
            ; cmp r9d, 0x7FFA
            ; jne => fast_decline
            ; ret
            ; => ret_bool_false
            ; mov rax, QWORD crate::value::Value::bool(false).bits() as i64
            ; ret
        );
    } else {
        dynasm!(ops
            ; => check_builtin_plain
        );
    }
    // Keep the entry pointer only across the cold helper call, which takes
    // four arguments. Temporarily extending the frame by 16 bytes leaves its
    // full shadow space below the saved pointer.
    let call_preserve_entry = |ops: &mut crate::codegen::X64Asm, target: i64| {
        dynasm!(ops
            ; sub rsp, 16
            ; mov [rsp + 32], r11
            ; mov rax, QWORD target
            ; call rax
            ; mov r11, [rsp + 32]
            ; add rsp, 16
        );
    };
    dynasm!(ops
        ; => fast_decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret

        // High-water grow cold path through `jit_cross3_enter`.
        ; => grow
        ; mov rax, [rdi + act]
        ; mov [rsp + 40], rax
        ; mov rax, [rdi + act + 8]
        ; mov [rsp + 48], rax
        ; mov rax, [rdi + act + 16]
        ; mov [rsp + 56], rax
        ; mov [rsp + 64], rdx
        ; mov rcx, rdi
        ; mov rdx, r9
        ; movzx r8d, WORD [r11 + 24]
        ; mov r9d, r10d
        ;; call_preserve_entry(ops, heap.cross3_enter as i64)
        ; test rax, rax
        ; jz => decline_pop
        ; mov rdx, [rsp + 64]
        ; mov [rsp + 64], rax
        ; mov r9, rax
        ; and r9, -8
        ; movzx ecx, BYTE [rsp + 83]
        ; jmp => entered_fast

        ; => rest_apply_cold
        ; movzx eax, BYTE [rsp + 83]
        ; movzx ecx, WORD [r11 + 26]
        ; mov r8, [rsp + 32]
        ; test DWORD [BYTE r11 + 12], crate::codegen::CROSS_DYN_REST_ALL as i32
        ; jnz >all
        ; sub eax, ecx
        ; jbe => rest_empty
        ; lea r8, [r8 + rcx * 8]
        ; jmp BYTE >some
        ; all:
        ; test eax, eax
        ; jz => rest_empty
        ; some:
        ; test DWORD [BYTE r11 + 12], CROSS_DYN_REST_ARRAY as i32
        ; jnz => rest_alloc
    );
    if allow_rest_slice {
        dynasm!(ops
            ; mov rdx, [rdi + JIT_REGS_PTR_OFFSET as i32]
            ; mov r10, r8
            ; sub r10, rdx
            ; jb => rest_alloc
            ; cmp r10, (1i32 << 26)
            ; jae => rest_alloc
            ; test r10d, 7
            ; jnz => rest_alloc
            ; mov rdx, r9
            ; sub rdx, [rdi + JIT_REGS_PTR_OFFSET as i32]
            ; lea rcx, [r10 + rax * 8]
            ; cmp rcx, rdx
            ; ja => rest_alloc
            ; shl r10d, 5
            ; or eax, r10d
            ; mov rdx, QWORD (0x7FF9u64 << 48) as i64
            ; or rax, rdx
            ; movzx ecx, WORD [r11 + 26]
            ; mov [r9 + rcx * 8 + 8], rax
            ; jmp => rest_done
        );
    } else {
        dynasm!(ops ; jmp => rest_alloc);
    }
    dynasm!(ops
        ; => rest_empty
        ; test DWORD [BYTE r11 + 12], CROSS_DYN_REST_ARRAY as i32
        ; jnz >empty_array
        ; mov rax, QWORD (0x7FF9u64 << 48) as i64
        ; mov [r9 + rcx * 8 + 8], rax
        ; jmp => rest_done
        ; empty_array:
        ; xor eax, eax
    );
    emit_rest_array(ops, rest_alloc, 64, rest_done);
    emit_cross_dyn_fill(ops, fill, fast_fill && caller_regs == 0, Some((rest_apply_cold, true)));
}

/// Flush one deferred `GetProp` / `SetProp` cold miss + slow + accessor + refetch
/// block after the function epilogue, keeping the hot IC probe stream dense in L1i.
fn emit_deferred_prop_cold(
    ops: &mut crate::codegen::X64Asm,
    cold: DeferredPropCold,
    heap: &HeapHelpers,
) {
    match cold {
        DeferredPropCold::Get {
            miss_lbl,
            cont,
            bail,
            acc,
            acc_lane_join,
            quick_len,
            arr_proto,
            kind_proto,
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
            // An Array's method, read where it lies (the probe holds objects
            // by shape or identity, and misses an Array it has not seen).
            // A decline restores the receiver the block below expects.
            if let Some(slot_ptr) = arr_proto {
                super::emit_misc::emit_inline_arr_proto_prop(
                    ops,
                    obj,
                    dst,
                    heap.arr_proto_ver,
                    slot_ptr,
                    cont,
                );
                dynasm!(ops ; mov rax, [rbx + dreg(obj)]);
            }
            if let Some(name_idx) = kind_proto {
                super::emit_misc::emit_inline_kind_proto_prop(
                    ops,
                    obj,
                    dst,
                    name_idx,
                    &heap.kind_proto_vers,
                    &heap.kind_proto_slot_ptrs,
                    cont,
                );
                dynasm!(ops ; mov rax, [rbx + dreg(obj)]);
            }
            if quick_len {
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
                dynasm!(ops
                    ; mov r10, QWORD PROP_CLASS_GETTER as i64
                    ; cmp rax, r10
                    ; jne > not_class_getter
                    ; mov rax, r11
                    ; mov rdx, [rbx + dreg(obj)]
                    ; lea r8, [rbx + dreg(obj)]
                    ; mov ecx, 0x100
                    ; call => dyn_lbl
                    ;; crate::codegen::emit_call_exits(ops, via_ic, bail)
                    ; mov [rbx + dreg(dst)], rax
                    ; jmp => cont
                    ; not_class_getter:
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
            dynasm!(ops ; jmp => cont);
        }
        DeferredPropCold::Set {
            miss_lbl,
            cont,
            bail,
            acc,
            acc_lane_join,
            mega_target,
            dyn_setter,
            key_id,
            obj,
            val,
            name,
            ic_site,
            packed,
            packed_fip,
        } => {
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
            let via_ic = ops.new_dynamic_label();
            if mega_target.is_some() {
                emit_setter_answer(ops, dyn_setter, obj, val, via_ic, bail, cont);
            }
            dynasm!(ops
                ; .bytes crate::codegen::CMP_DEOPT
                ; je => bail
                ; mov r10, QWORD PROP_VIA_IC as i64
                ; cmp rax, r10
                ; jne => cont
                ; => via_ic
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
            emit_refetch_pinned(ops, heap.versions_base, Some(heap.ic_base));
            dynasm!(ops ; jmp => cont);
        }
    }
}

env_off_switch! {
    /// Compare body-local dynamic calls and region property probes against
    /// shared trampolines without adding a switch to emitted code.
    fn shared_mem_stubs_enabled() = "ZIPP_NO_SHARED_MEM_STUBS"
}

/// Both whole functions and OSR regions use the same register ABI. A local
/// tail jump preserves the return address and the caller's Win64 shadow slots.
pub(crate) fn emit_mem_property_stubs(
    ops: &mut X64Asm,
    shared: &mut StubSource<'_>,
    heap: &HeapHelpers,
    get: Option<dynasmrt::DynamicLabel>,
    set: Option<dynasmrt::DynamicLabel>,
    read: Option<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)>,
    write: Option<(dynasmrt::DynamicLabel, dynasmrt::DynamicLabel)>,
    share: bool,
) -> Option<()> {
    if get.is_none() && set.is_none() && read.is_none() && write.is_none() {
        return Some(());
    }
    if share {
        let a = shared.get(heap)?;
        let mut link = |label, target: usize| {
            dynasm!(ops ; =>label ; jmp QWORD [rip + 0] ; .u64 target as u64);
        };
        if let Some(l) = get {
            link(l, a.keyed_get);
        }
        if let Some(l) = set {
            link(l, a.keyed_set);
        }
        if let Some((full, dict)) = read {
            link(full, a.mega_prop_full);
            link(dict, a.mega_prop_dict);
        }
        if let Some((full, dict)) = write {
            link(full, a.mega_set_full);
            link(dict, a.mega_set_dict);
        }
    } else {
        if let Some(l) = get {
            emit_keyed_memo_get_stub(ops, l, heap.get_index, None, None);
        }
        if let Some(l) = set {
            emit_keyed_memo_set_stub(ops, l, heap.inline_store_lane_ok, heap.set_index);
        }
        if let Some((full, dict)) = read {
            emit_mega_get_prop_stub(ops, full, dict, crate::vm::jit_get_prop_miss_acc as *const () as usize);
        }
        if let Some((full, dict)) = write {
            emit_mega_set_prop_stub(ops, full, dict, heap.inline_store_lane_ok, heap.set_prop_miss);
        }
    }
    Some(())
}

pub(crate) fn emit_mem_cross3_dyn(
    ops: &mut X64Asm,
    label: dynasmrt::DynamicLabel,
    shared: &mut StubSource<'_>,
    heap: &HeapHelpers,
    proto: &FuncProto,
    refetch: Option<(usize, usize)>,
) -> Option<()> {
    let regs = proto.reg_count.max(1);
    // A mapped arguments object can alias the argument window. Its private
    // trampoline must still materialize rest arguments before a nested call.
    let rest_slice = !(proto.arguments_reg.is_some()
        && !proto.is_strict
        && proto.simple_params
        && !proto.args_count_only);
    if !rest_slice || !shared_mem_stubs_enabled() {
        emit_cross3_dyn_stub(ops, label, regs, heap, refetch, rest_slice);
        return Some(());
    }
    let addrs = shared.get(heap)?;
    let target = if refetch.is_some() {
        addrs.cross3_pinned?
    } else {
        addrs.cross3_dyn
    };
    // The shared ABI takes the caller window size in the upper half of ecx,
    // leaving argc, explicit-this and activation flags in the low half.
    dynasm!(ops
        ; => label
        ; movzx ecx, cx
        ; or ecx, ((regs as u32) << 16) as i32
        ; jmp QWORD [rip + 0]
        ; .u64 target as u64
    );
    Some(())
}

/// VM-wide shared native helper stubs compiled once per `Jit` instance so
/// Tier C and Tier O bodies call the exact same hot L1i stub pages instead of
/// duplicating ~4–6 KB of identical stub code per function.
#[derive(Clone, Copy)]
pub(crate) struct SharedStubAddrs {
    pub(crate) ta_read: usize,
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) ta_fill_cache: usize,
    pub(crate) ta_write: usize,
    pub(crate) strict_eq: usize,
    pub(crate) truthy: usize,
    pub(crate) loose_eq: usize,
    pub(crate) is_array: usize,
    keyed_get: usize,
    pub(crate) keyed_get_pure: usize,
    pub(crate) keyed_set: usize,
    pub(crate) has_prop: usize,
    pub(crate) mega_prop_probe: usize,
    pub(crate) mega_prop_full: usize,
    pub(crate) mega_prop_dict: usize,
    pub(crate) mega_set_full: usize,
    pub(crate) mega_set_dict: usize,
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) instanceof_pair: usize,
    pub(crate) fn_get_call: usize,
    pub(crate) fn_get_apply: usize,
    pub(crate) cross3_dyn: usize,
    cross3_pinned: Option<usize>,
    pub(crate) fn_call_dyn: usize,
    pub(crate) fn_apply_dyn: usize,
    pub(crate) fn_apply_arr: usize,
    pub(crate) spread_dyn: usize,
    pub(crate) super_ctor: usize,
    pub(crate) super_spread: usize,
    pub(crate) new_class: usize,
    pub(crate) d3_call_bridge: usize,
    pub(crate) arr_search: usize,
    pub(crate) arr_push: usize,
    pub(crate) arr_push_plain: usize,
    pub(crate) arr_pop: usize,
    pub(crate) arr_at: usize,
    pub(crate) coll_lookup: usize,
    /// 0 without [`crate::heap::iter_layout`].
    pub(crate) iter_live: usize,
}

pub(crate) struct SharedStubs {
    _buf: crate::codegen::CodeBuf,
    pub(crate) addrs: SharedStubAddrs,
}

/// Where a compile finds the shared stubs: made on first use by the VM's
/// thread, already made for a compile on another.
pub(crate) enum StubSource<'a> {
    Slot(&'a mut Option<SharedStubs>),
    Made(SharedStubAddrs),
}

impl StubSource<'_> {
    fn get(&mut self, heap: &HeapHelpers) -> Option<SharedStubAddrs> {
        match self {
            StubSource::Slot(slot) => SharedStubs::ensure(slot, heap),
            StubSource::Made(addrs) => Some(*addrs),
        }
    }
}

impl SharedStubs {
    /// Keep each barrier mode alive for as long as any compiled caller.
    pub(crate) fn ensure(slot: &mut Option<Self>, heap: &HeapHelpers) -> Option<SharedStubAddrs> {
        if slot.is_none() {
            *slot = Self::compile(heap, heap.inline_store_lane_ok);
        }
        slot.as_ref().map(|s| s.addrs)
    }

    fn compile(heap: &HeapHelpers, gen_lane: bool) -> Option<Self> {
        let mut ops = crate::codegen::new_x64_asm();
        let l_ta_read = ops.new_dynamic_label();
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        let l_ta_fill_cache = ops.new_dynamic_label();
        let l_ta_write = ops.new_dynamic_label();
        let l_strict_eq = ops.new_dynamic_label();
        let l_truthy = ops.new_dynamic_label();
        let l_loose_eq = ops.new_dynamic_label();
        let l_is_array = ops.new_dynamic_label();
        let l_keyed_get = ops.new_dynamic_label();
        let l_keyed_get_pure = ops.new_dynamic_label();
        let l_keyed_set = ops.new_dynamic_label();
        let l_has_prop = ops.new_dynamic_label();
        let l_mega_prop_full = ops.new_dynamic_label();
        let l_mega_prop_dict = ops.new_dynamic_label();
        let l_mega_set_full = ops.new_dynamic_label();
        let l_mega_set_dict = ops.new_dynamic_label();
        #[cfg(not(feature = "safe-sandbox"))]
        let l_instanceof_pair = ops.new_dynamic_label();
        let l_fn_get_call = ops.new_dynamic_label();
        let l_fn_get_apply = ops.new_dynamic_label();
        let l_cross3_dyn = ops.new_dynamic_label();
        let l_fn_call_dyn = ops.new_dynamic_label();
        let l_fn_apply_dyn = ops.new_dynamic_label();
        let l_fn_apply_arr = ops.new_dynamic_label();
        let l_spread_dyn = ops.new_dynamic_label();
        let l_super_ctor = ops.new_dynamic_label();
        let l_super_spread = ops.new_dynamic_label();
        let l_new_class = ops.new_dynamic_label();
        let l_mega_prop_probe = ops.new_dynamic_label();
        let l_d3_call_bridge = ops.new_dynamic_label();
        let l_arr_search = ops.new_dynamic_label();
        let l_arr_push = ops.new_dynamic_label();
        let l_arr_pop = ops.new_dynamic_label();
        let l_arr_at = ops.new_dynamic_label();
        let l_coll_lookup = ops.new_dynamic_label();
        let l_iter_live = ops.new_dynamic_label();

        let o_ta_read = ops.offset();
        emit_ta_read_stub(&mut ops, l_ta_read);
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        let o_ta_fill_cache = {
            let o = ops.offset();
            emit_ta_fill_cache_stub(&mut ops, l_ta_fill_cache, l_ta_read);
            o
        };
        let o_ta_write = ops.offset();
        emit_ta_write_stub(&mut ops, l_ta_write);
        let o_strict_eq = ops.offset();
        emit_strict_eq_stub(&mut ops, l_strict_eq, heap.strict_eq);
        let o_truthy = ops.offset();
        emit_truthy_stub(&mut ops, l_truthy, heap.truthy);
        let o_loose_eq = ops.offset();
        emit_loose_eq_stub(&mut ops, l_loose_eq);
        let o_is_array = ops.offset();
        emit_is_array_stub(&mut ops, l_is_array, heap.is_array);
        let o_keyed_get = ops.offset();
        emit_keyed_memo_get_stub(&mut ops, l_keyed_get, heap.get_index, None, Some(l_mega_prop_probe));
        let o_keyed_get_pure = ops.offset();
        emit_keyed_memo_get_stub(&mut ops, l_keyed_get_pure, 0, Some(l_ta_read), Some(l_mega_prop_probe));
        let o_keyed_set = ops.offset();
        emit_keyed_memo_set_stub(&mut ops, l_keyed_set, gen_lane, heap.set_index);
        let o_has_prop = ops.offset();
        emit_keyed_memo_has_stub(&mut ops, l_has_prop, heap.has_property);
        let o_mega_prop_dict = ops.offset();
        dynasm!(ops ; jmp => l_mega_prop_dict);
        let o_mega_prop_full = ops.offset();
        emit_mega_get_prop_stub(&mut ops, l_mega_prop_full, l_mega_prop_dict, crate::vm::jit_get_prop_miss_acc as *const () as usize);
        let o_mega_prop_probe = ops.offset();
        dynasm!(ops ; => l_mega_prop_probe);
        emit_mega_get_prop_body(&mut ops, None);
        let o_mega_set_dict = ops.offset();
        dynasm!(ops ; jmp => l_mega_set_dict);
        let o_mega_set_full = ops.offset();
        emit_mega_set_prop_stub(&mut ops, l_mega_set_full, l_mega_set_dict, gen_lane, heap.set_prop_miss);
        #[cfg(not(feature = "safe-sandbox"))]
        let o_instanceof_pair = {
            let o = ops.offset();
            emit_instanceof_pair_stub(&mut ops, l_instanceof_pair);
            o
        };
        let o_fn_get_call = ops.offset();
        emit_fn_get_call_stub(&mut ops, l_fn_get_call, false);
        let o_fn_get_apply = ops.offset();
        emit_fn_get_call_stub(&mut ops, l_fn_get_apply, true);
        let o_fn_call_dyn = ops.offset();
        emit_fn_call_dyn_stub(&mut ops, l_fn_call_dyn, l_cross3_dyn, false);
        let o_fn_apply_arr = ops.offset();
        emit_fn_apply_arr_stub(&mut ops, l_fn_apply_arr, l_fn_apply_dyn, true);
        let o_spread_dyn = ops.offset();
        emit_spread_dyn_stub(&mut ops, l_spread_dyn, l_cross3_dyn, true);
        let o_fn_apply_dyn = ops.offset();
        emit_fn_call_dyn_stub(&mut ops, l_fn_apply_dyn, l_cross3_dyn, true);
        let o_cross3_dyn = ops.offset();
        emit_cross3_dyn_stub(&mut ops, l_cross3_dyn, 0, heap, None, true);
        let o_cross3_pinned = ops.offset();
        if shared_mem_stubs_enabled() {
            let pinned = ops.new_dynamic_label();
            let refetch = Some((heap.versions_base, heap.ic_base));
            emit_cross3_dyn_stub(&mut ops, pinned, 0, heap, refetch, true);
        }
        let o_super_ctor = ops.offset();
        emit_super_ctor_stub(&mut ops, l_super_ctor);
        let o_super_spread = ops.offset();
        emit_super_spread_stub(&mut ops, l_super_spread, l_super_ctor);
        let o_new_class = ops.offset();
        emit_new_class_stub(&mut ops, l_new_class);
        let o_d3_call_bridge = ops.offset();
        // Win64-to-D3 direct register-call bridge for Rust HOF loops (`array.map`,
        // `some`, `filter`, `forEach`, `find`, `findIndex`, `every`, `reduce`):
        // Win64 args: rcx = d3_entry (bit 0 cleared), rdx = vm, r8 = this_bits,
        // r9d = callee_idx, [rsp+40] = arg0, [rsp+48] = arg1, [rsp+56] = arg2.
        // D3 ABI: rdi = vm, rdx = this_bits, ecx = callee_idx, r8/r9/r10 = arg0..2.
        dynasm!(ops
            ; => l_d3_call_bridge
            ; push rdi
            ; mov rdi, rdx
            ; mov rax, rcx
            ; mov rdx, r8
            ; mov ecx, r9d
            ; mov r8, [rsp + 48]
            ; mov r9, [rsp + 56]
            ; mov r10, [rsp + 64]
            ; mov WORD [rdi + crate::vm::host_api::JIT_D3_TAIL_BUDGET_OFFSET as i32], crate::vm::host_api::D3_TAIL_HOPS as i16
            ;; crate::codegen::mark_body(&mut ops)
            ; call rax
            ; pop rdi
            ; ret
        );
        let o_arr_search = ops.offset();
        emit_arr_search_stub(&mut ops, l_arr_search);
        let o_arr_push = ops.offset();
        let o_arr_push_plain = emit_arr_push_stub(&mut ops, l_arr_push, gen_lane);
        let o_arr_pop = ops.offset();
        emit_arr_pop_stub(&mut ops, l_arr_pop);
        let o_arr_at = ops.offset();
        emit_arr_at_stub(&mut ops, l_arr_at);
        let o_coll_lookup = ops.offset();
        emit_coll_lookup_stub(&mut ops, l_coll_lookup, heap.coll_lookup_direct);
        let o_iter_live = ops.offset();
        let iter_live = emit_iter_live_stub(&mut ops, l_iter_live);

        let buf = crate::codegen::finalize_code(ops)?;
        let base = buf.ptr(dynasmrt::AssemblyOffset(0)) as u64;
        let mut stub_spans: Vec<(&str, usize)> = Vec::with_capacity(28);
        stub_spans.push(("<stub:ta_read>", o_ta_read.0));
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        stub_spans.push(("<stub:ta_fill_cache>", o_ta_fill_cache.0));
        stub_spans.extend_from_slice(&[
            ("<stub:ta_write>", o_ta_write.0),
            ("<stub:strict_eq>", o_strict_eq.0),
            ("<stub:truthy>", o_truthy.0),
            ("<stub:loose_eq>", o_loose_eq.0),
            ("<stub:is_array>", o_is_array.0),
            ("<stub:keyed_get>", o_keyed_get.0),
            ("<stub:keyed_set>", o_keyed_set.0),
            ("<stub:has_prop>", o_has_prop.0),
            ("<stub:mega_prop>", o_mega_prop_dict.0),
            ("<stub:mega_prop_probe>", o_mega_prop_probe.0),
            ("<stub:mega_set>", o_mega_set_dict.0),
        ]);
        #[cfg(not(feature = "safe-sandbox"))]
        stub_spans.push(("<stub:instanceof_pair>", o_instanceof_pair.0));
        stub_spans.extend_from_slice(&[
            ("<stub:fn_get_call>", o_fn_get_call.0),
            ("<stub:fn_get_apply>", o_fn_get_apply.0),
            ("<stub:fn_call_dyn>", o_fn_call_dyn.0),
            ("<stub:fn_apply_arr>", o_fn_apply_arr.0),
            ("<stub:spread_dyn>", o_spread_dyn.0),
            ("<stub:fn_apply_dyn>", o_fn_apply_dyn.0),
            ("<stub:cross3_dyn>", o_cross3_dyn.0),
            ("<stub:cross3_pinned>", o_cross3_pinned.0),
            ("<stub:super_ctor>", o_super_ctor.0),
            ("<stub:super_spread>", o_super_spread.0),
            ("<stub:new_class>", o_new_class.0),
            ("<stub:d3_call_bridge>", o_d3_call_bridge.0),
            ("<stub:arr_search>", o_arr_search.0),
            ("<stub:arr_push>", o_arr_push.0),
            ("<stub:arr_push_plain>", o_arr_push_plain.0),
            ("<stub:arr_pop>", o_arr_pop.0),
            ("<stub:arr_at>", o_arr_at.0),
            ("<stub:coll_lookup>", o_coll_lookup.0),
            ("<stub:iter_live>", o_iter_live.0),
        ]);
        for i in 0..stub_spans.len() {
            let (name, start) = stub_spans[i];
            let end = if i + 1 < stub_spans.len() {
                stub_spans[i + 1].1
            } else {
                buf.len()
            };
            if end > start {
                crate::vm::prof::pc::register(base + start as u64, end - start, || name.to_string());
            }
        }
        let addrs = SharedStubAddrs {
            ta_read: buf.ptr(o_ta_read) as usize,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            ta_fill_cache: buf.ptr(o_ta_fill_cache) as usize,
            ta_write: buf.ptr(o_ta_write) as usize,
            strict_eq: buf.ptr(o_strict_eq) as usize,
            truthy: buf.ptr(o_truthy) as usize,
            loose_eq: buf.ptr(o_loose_eq) as usize,
            is_array: buf.ptr(o_is_array) as usize,
            keyed_get: buf.ptr(o_keyed_get) as usize,
            keyed_get_pure: buf.ptr(o_keyed_get_pure) as usize,
            keyed_set: buf.ptr(o_keyed_set) as usize,
            has_prop: buf.ptr(o_has_prop) as usize,
            mega_prop_probe: buf.ptr(o_mega_prop_probe) as usize,
            mega_prop_full: buf.ptr(o_mega_prop_full) as usize,
            mega_prop_dict: buf.ptr(o_mega_prop_dict) as usize,
            mega_set_full: buf.ptr(o_mega_set_full) as usize,
            mega_set_dict: buf.ptr(o_mega_set_dict) as usize,
            #[cfg(not(feature = "safe-sandbox"))]
            instanceof_pair: buf.ptr(o_instanceof_pair) as usize,
            fn_get_call: buf.ptr(o_fn_get_call) as usize,
            fn_get_apply: buf.ptr(o_fn_get_apply) as usize,
            cross3_dyn: buf.ptr(o_cross3_dyn) as usize,
            cross3_pinned: (o_cross3_pinned.0 != o_super_ctor.0)
                .then(|| buf.ptr(o_cross3_pinned) as usize),
            fn_call_dyn: buf.ptr(o_fn_call_dyn) as usize,
            fn_apply_dyn: buf.ptr(o_fn_apply_dyn) as usize,
            fn_apply_arr: buf.ptr(o_fn_apply_arr) as usize,
            spread_dyn: buf.ptr(o_spread_dyn) as usize,
            super_ctor: buf.ptr(o_super_ctor) as usize,
            super_spread: buf.ptr(o_super_spread) as usize,
            new_class: buf.ptr(o_new_class) as usize,
            d3_call_bridge: buf.ptr(o_d3_call_bridge) as usize,
            arr_search: buf.ptr(o_arr_search) as usize,
            arr_push: buf.ptr(o_arr_push) as usize,
            arr_push_plain: buf.ptr(o_arr_push_plain) as usize,
            arr_pop: buf.ptr(o_arr_pop) as usize,
            arr_at: buf.ptr(o_arr_at) as usize,
            coll_lookup: buf.ptr(o_coll_lookup) as usize,
            iter_live: if iter_live { buf.ptr(o_iter_live) as usize } else { 0 },
        };
        Some(Self { _buf: buf, addrs })
    }
}

/// Whether there is an `<stub:iter_live>`.
pub(crate) fn iter_live_step_ready() -> bool {
    crate::codegen::iter_live_step_enabled() && crate::heap::iter_layout().is_some()
}

/// The operands of `<stub:iter_live>` in one word.
pub(crate) fn iter_live_operands(value_dst: u16, done_dst: u16, idx: u16) -> i64 {
    i64::from(value_dst) | i64::from(done_dst) << 16 | i64::from(idx) << 32
}

/// `<stub:iter_live>`: `Vm::coll_loop_step` and `Vm::iter_live_step` for what
/// needs neither a collection nor an allocation, i.e. one step over a Map or a
/// Set (`idx` holds the position), or of a built-in iterator over an Array, a
/// Map or a Set, to an entry that is there or to the end.
///
/// In: rax = the `iter` register's bits, rcx = the `next` register's, rdx =
/// [`iter_live_operands`], r10d = `Instr::IterNext`'s `pair`; rbx the window,
/// rdi the VM. Out: ZF for a step made, its registers written; else nothing
/// has been done. Clobbers rax, rcx, rdx, r10 and r11 alone. `false`, with no
/// code emitted, without the layout.
fn emit_iter_live_stub(ops: &mut crate::codegen::X64Asm, stub: dynasmrt::DynamicLabel) -> bool {
    use crate::heap::{FID_MIRROR_ITER, FID_MIRROR_MAP, FID_MIRROR_SET};
    use crate::vm::host_api::{
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_COLL_NUMBERS_NONEMPTY_OFFSET, JIT_HOT_FID_OFF,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_ITER_NEXT_BITS_OFFSET, JIT_ITER_PAIR_OFFSET, JIT_OBJS_RAW_OFFSET,
        JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_SLOW_FLAGS_OFFSET,
    };
    let Some(l) = crate::heap::iter_layout().filter(|_| crate::codegen::iter_live_step_enabled()) else {
        return false;
    };
    const GC_MASK: i8 = (crate::heap::JIT_SLOW_GC_REQUESTED | crate::heap::JIT_SLOW_GC_STRESS) as i8;
    const PAIR: i32 = JIT_ITER_PAIR_OFFSET as i32;
    const NEXT: i32 = JIT_ITER_NEXT_BITS_OFFSET as i32;
    // The last position with an int after it.
    const LAST: i32 = i32::MAX - 1;
    let [miss, miss_pop, iterator, ours, unpaired, map, set, raw_set, end, raw_end, pick, entry, value] =
        std::array::from_fn(|_| ops.new_dynamic_label());
    dynasm!(ops
        ; => stub
        ; mov r11, rax
        ; shr r11, 48
        ; cmp r11d, TAG_HEAP_HI as i32
        ; jne => miss
        ; test BYTE [rdi + JIT_SLOW_FLAGS_OFFSET as i32], GC_MASK
        ; jnz => miss
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => miss
        ; cmp BYTE [rdi + JIT_COLL_NUMBERS_NONEMPTY_OFFSET as i32], 0
        ; jne => miss
        ; push r8
        ; push r9
        ; mov eax, eax
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r8, [rax + rax]
        ; mov r9d, DWORD [r11 + r8 * 8 + JIT_HOT_FID_OFF as i32]
        ; mov r11, rax
        ; shl r11, 6
        ; add r11, [rdi + JIT_OBJS_RAW_OFFSET as i32]    // the slot
        ; cmp r9d, FID_MIRROR_ITER as i32
        ; je => iterator

        // ── a Map or a Set itself ── rcx the position, r8 its register
        ; mov r8, rdx
        ; shr r8, 32
        ; mov rcx, [rbx + r8 * 8]
        ; mov rax, rcx
        ; shr rax, 48
        ; cmp eax, INT_TAG_HI as i32
        ; jne => miss_pop
        ; mov ecx, ecx
        ; cmp ecx, LAST
        ; ja => miss_pop
        ; cmp r9d, FID_MIRROR_SET as i32
        ; je => raw_set
        ; cmp r9d, FID_MIRROR_MAP as i32
        ; jne => miss_pop
        ; test r10d, r10d
        ; jz => miss_pop
        ; cmp QWORD [rdi + PAIR], 0
        ; je => miss_pop
        ; cmp rcx, [r11 + l.keys_len]
        ; jae => raw_end
        ; mov r9, [r11 + l.keys_ptr]
        ; mov r9, [r9 + rcx * 8]
        ; mov r10, QWORD Value::HOLE.bits() as i64
        ; cmp r9, r10
        ; je => miss_pop
        ; mov r10, [r11 + l.vals_ptr]
        ; mov r10, [r10 + rcx * 8]
        ; inc ecx
        ; mov r11, QWORD INT_TAG as i64
        ; or rcx, r11
        ; mov [rbx + r8 * 8], rcx
        ; jmp => entry
        ; => raw_set
        ; cmp rcx, [r11 + l.set_len]
        ; jae => raw_end
        ; mov rax, [r11 + l.set_ptr]
        ; mov rax, [rax + rcx * 8]
        ; mov r10, QWORD Value::HOLE.bits() as i64
        ; cmp rax, r10
        ; je => miss_pop
        ; inc ecx
        ; mov r11, QWORD INT_TAG as i64
        ; or rcx, r11
        ; mov [rbx + r8 * 8], rcx
        ; jmp => value

        // ── an iterator ── r11 its slot, r8 the collection, rcx the position, eax the kind
        ; => iterator
        ; cmp rcx, [rdi + NEXT]
        ; je => ours
        ; cmp rcx, [rdi + NEXT + 8]
        ; je => ours
        ; cmp rcx, [rdi + NEXT + 16]
        ; jne => miss_pop
        ; => ours
        ; movzx eax, BYTE [r11 + l.kind]
        ; cmp eax, 2
        ; jne => unpaired
        ; test r10d, r10d
        ; jz => miss_pop
        ; cmp QWORD [rdi + PAIR], 0
        ; je => miss_pop
        ; => unpaired
        ; mov r8d, DWORD [r11 + l.coll]
        ; mov rcx, [r11 + l.index]
        ; mov r9, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r10, [r8 + r8]
        ; mov r9d, DWORD [r9 + r10 * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp r9d, FID_MIRROR_MAP as i32
        ; je => map
        ; cmp r9d, FID_MIRROR_SET as i32
        ; je => set
        // An Array whose store answers alone (`emit_arr_mirror_iter_step`).
        ; cmp r8d, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => miss_pop
        ; shl r8, 4
        ; add r8, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r10, [r8]
        ; test r10, r10
        ; jz => miss_pop
        ; cmp rcx, [r8 + 8]
        ; jae => end
        ; cmp rcx, LAST
        ; ja => miss_pop
        ; mov r10, [r10 + rcx * 8]
        ; mov r9, QWORD Value::HOLE.bits() as i64
        ; cmp r10, r9
        ; je => miss_pop
        ; lea r9, [rcx + 1]
        ; mov [r11 + l.index], r9
        ; mov r9, QWORD INT_TAG as i64
        ; or r9, rcx
        ; jmp => pick
        ; => map
        ; shl r8, 6
        ; add r8, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; cmp rcx, [r8 + l.keys_len]
        ; jae => end
        ; mov r9, [r8 + l.keys_ptr]
        ; mov r9, [r9 + rcx * 8]
        ; mov r10, QWORD Value::HOLE.bits() as i64
        ; cmp r9, r10
        ; je => miss_pop
        ; mov r10, [r8 + l.vals_ptr]
        ; mov r10, [r10 + rcx * 8]
        ; inc rcx
        ; mov [r11 + l.index], rcx
        ; jmp => pick
        ; => set
        ; shl r8, 6
        ; add r8, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; cmp rcx, [r8 + l.set_len]
        ; jae => end
        ; mov r9, [r8 + l.set_ptr]
        ; mov r9, [r9 + rcx * 8]
        ; mov r10, QWORD Value::HOLE.bits() as i64
        ; cmp r9, r10
        ; je => miss_pop
        ; mov r10, r9
        ; inc rcx
        ; mov [r11 + l.index], rcx

        // ── the answer ── r9 the key, r10 the value
        ; => pick
        ; cmp eax, 2
        ; je => entry
        ; test eax, eax
        ; mov rax, r10
        ; jnz => value
        ; mov rax, r9
        ; jmp => value
        ; => entry
        ; mov rcx, [rdi + PAIR + 8]
        ; mov [rcx], r9
        ; mov [rcx + 8], r10
        ; mov rax, [rdi + PAIR]
        ; => value
        ; movzx ecx, dx
        ; mov [rbx + rcx * 8], rax
        ; mov r9, QWORD Value::FALSE.bits() as i64
        ; shr edx, 16
        ; mov [rbx + rdx * 8], r9
        ; pop r9
        ; pop r8
        ; xor eax, eax
        ; ret
        // (The end stays the end, whatever is added later.)
        ; => end
        ; mov QWORD [r11 + l.index], -1
        ; => raw_end
        ; mov r9, QWORD Value::TRUE.bits() as i64
        ; shr edx, 16
        ; mov [rbx + rdx * 8], r9
        ; pop r9
        ; pop r8
        ; xor eax, eax
        ; ret
        ; => miss_pop
        ; pop r9
        ; pop r8
        ; => miss
        ; or eax, -1
        ; ret
    );
    true
}

/// Shared zero-FFI dense `Array.prototype.includes` / `Array.prototype.indexOf`
/// stub (`<stub:arr_search>`).
///
/// Calling convention:
/// - `rdi`: `*mut Vm` (preserved)
/// - `rdx`: `recv` Value bits (clobbered)
/// - `r8`:  `needle` Value bits (clobbered)
/// - `ecx`: `is_includes` (`1` = `includes` -> Bool, `0` = `indexOf` -> Int)
/// - Preserves all callee-saved registers (`rbx`, `rbp`, `rsi`, `rdi`, `r12..r15`).
/// - Caller MUST have already verified the method resolves to the boot
///   `%Array.prototype%.includes` or `%Array.prototype%.indexOf` native.
/// - Returns result Value bits, or `SELF_CALL_DEOPT` on decline (non-dense
///   receiver, prototype override, `array_proto_has_index`, cross-realm,
///   double/Int(0)/unpinned-string/rope/BigInt needle, or unpinned-string element).
pub(crate) fn emit_arr_search_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{
        JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET, JIT_ARRAY_PROTO_HAS_INDEX_OFFSET,
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_SUB_PROTO_BITS_OFFSET,
        JIT_ARR_SUB_PROTO_EPOCH_OFFSET, JIT_ARR_SUB_PROTO_VER_OFFSET, JIT_ATOMS_RAW_OFFSET,
        JIT_ATOMS_WORDS_OFFSET, JIT_CHAIN_EPOCH_OFFSET, JIT_HOT_FID_OFF,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_PROTO_BLOOM_RAW_OFFSET,
        JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
        JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_THIS_MIRROR_RAW_OFFSET,
        JIT_UPVALS_MIRROR_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    let proto_ok = ops.new_dynamic_label();
    let bit_loop_init = ops.new_dynamic_label();
    let bit_loop = ops.new_dynamic_label();
    let needle_undef = ops.new_dynamic_label();
    let undef_loop = ops.new_dynamic_label();
    let needle_heap = ops.new_dynamic_label();
    let needle_str = ops.new_dynamic_label();
    let needle_str_non_atom = ops.new_dynamic_label();
    let atom_loop = ops.new_dynamic_label();
    let atom_chk_non_str = ops.new_dynamic_label();
    let atom_next = ops.new_dynamic_label();
    let packed_loop = ops.new_dynamic_label();
    let packed_chk_len = ops.new_dynamic_label();
    let packed_chk_zero = ops.new_dynamic_label();
    let packed_next = ops.new_dynamic_label();
    let heap_str_loop = ops.new_dynamic_label();
    let heap_str_chk_packed = ops.new_dynamic_label();
    let heap_str_chk_zero = ops.new_dynamic_label();
    let heap_str_cmp8 = ops.new_dynamic_label();
    let heap_str_cmp1 = ops.new_dynamic_label();
    let heap_str_eq = ops.new_dynamic_label();
    let heap_str_ne = ops.new_dynamic_label();
    let heap_str_next = ops.new_dynamic_label();
    let found_pop_rcx = ops.new_dynamic_label();
    let found_pop = ops.new_dynamic_label();
    let found_pop2 = ops.new_dynamic_label();
    let found_zero = ops.new_dynamic_label();
    let found = ops.new_dynamic_label();
    let ret_true = ops.new_dynamic_label();
    let not_found_pop_rcx = ops.new_dynamic_label();
    let not_found_pop = ops.new_dynamic_label();
    let not_found_pop2 = ops.new_dynamic_label();
    let not_found = ops.new_dynamic_label();
    let ret_false = ops.new_dynamic_label();
    let decline_pop_rcx = ops.new_dynamic_label();
    let decline_pop = ops.new_dynamic_label();
    let decline_pop2 = ops.new_dynamic_label();
    let decline = ops.new_dynamic_label();
    let bit_loop_from1 = ops.new_dynamic_label();
    let atom_opt = crate::codegen::opt::stub_arr_search_atom_opt_enabled();
    let micro_trim = crate::codegen::opt::stub_micro_trim_enabled();

    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => decline
        ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
        ; jne => decline
        ; mov eax, edx
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => decline
        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r11, rax
        ; shl r11, 4
        ; mov r9, [r10 + r11]
        ; test r9, r9
        ; jz => decline
        ; mov r10, [r10 + r11 + 8]
        ; cmp BYTE [rdi + JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET as i32], 0
        ; je => proto_ok
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => proto_ok
    );
    if crate::vm::gc_trace_side_bloom_enabled() && crate::vm::proto_bloom_guard_enabled() {
        dynasm!(ops
            ; mov r11, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
            ; mov edx, eax
            ; shr edx, 10
            ; mov r11, [r11 + rdx * 8]
            ; mov edx, eax
            ; shr edx, 4
            ; bt r11, rdx
            ; jnc => proto_ok
        );
    }
    dynasm!(ops
        ; mov r11, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov r11, [r11 + rax * 8]
        ; test r11, r11
        ; jz => proto_ok
        ; cmp r11, [rdi + JIT_ARR_SUB_PROTO_BITS_OFFSET as i32]
        ; jne => decline
        ; mov edx, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp edx, DWORD [rdi + JIT_ARR_SUB_PROTO_EPOCH_OFFSET as i32]
        ; jne => decline
        ; mov r11d, r11d
        ; mov rdx, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov edx, DWORD [rdx + r11 * 4]
        ; cmp edx, DWORD [rdi + JIT_ARR_SUB_PROTO_VER_OFFSET as i32]
        ; jne => decline
        ; => proto_ok
        ; test r10, r10
        ; jz => not_found
        // Classify needle (`r8`).
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; je => needle_heap
        ; sub eax, TAG_LO as i32
        ; cmp eax, (TAG_HI - TAG_LO) as i32
        ; ja => decline
        ; mov r11, QWORD Value::int(0).bits() as i64
        ; cmp r8, r11
        ; je => decline
        ; mov r11, QWORD Value::UNDEFINED.bits() as i64
        ; cmp r8, r11
        ; je => needle_undef
        // Non-zero Int, Bool, Null, or identity-only Heap object: pure bitwise scan.
        ; => bit_loop_init
        ; xor edx, edx
        ; => bit_loop
        ; cmp [r9 + rdx * 8], r8
        ; je => found
        ; inc rdx
        ; cmp rdx, r10
        ; jb => bit_loop
        ; jmp => not_found
        ; => bit_loop_from1
        ; mov edx, 1
        ; cmp r10, 1
        ; ja => bit_loop
        ; jmp => not_found

        // `undefined`: `includes` also matches holes (`ARR_HOLE_BITS`), `indexOf` skips them.
        ; => needle_undef
        ; test ecx, ecx
        ; jz => bit_loop_init
        ; xor edx, edx
        ; mov r11, QWORD crate::codegen::ARR_HOLE_BITS as i64
        ; => undef_loop
        ; mov rax, [r9 + rdx * 8]
        ; cmp rax, r8
        ; je => found
        ; cmp rax, r11
        ; je => found
        ; inc rdx
        ; cmp rdx, r10
        ; jb => undef_loop
        ; jmp => not_found

        // Heap needle: distinguish non-empty flat String vs identity-only Object/Closure/etc.
        ; => needle_heap
    );
    if atom_opt {
        // Every `TAG_HEAP_HI` value equals itself under both `===` and `SameValueZero`
        // (and `ARR_HOLE_BITS` is not `TAG_HEAP_HI`), so an index-0 pointer match
        // (`r10 >= 1` guaranteed above) finishes without touching mirrors or atoms.
        dynasm!(ops
            ; cmp [r9], r8
            ; je => found_zero
        );
    }
    let id_loop_lbl = if atom_opt && micro_trim {
        bit_loop_from1
    } else {
        bit_loop_init
    };
    dynasm!(ops
        ; mov eax, r8d
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rax * 8]
        ; mov edx, DWORD [r11 + rax * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp edx, crate::heap::FID_MIRROR_STR as i32
        ; je => needle_str
        ; cmp edx, crate::heap::FID_MIRROR_NONE as i32
        ; jne => id_loop_lbl
        ; cmp DWORD [r11 + rax * 8], 0
        ; jne => id_loop_lbl
        ; cmp QWORD [r11 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => id_loop_lbl
        ; jmp => decline

        // Flat non-empty string needle (`eax = nidx`).
        // Fast path 1: if `needle` is an interned atom (`Heap::atoms` bit set),
        // any distinct interned atom in the array is guaranteed `!==` regardless
        // of string length (handles 9..23B inline strings without pinning!).
        ; => needle_str
        ; mov r11, [rdi + JIT_ATOMS_WORDS_OFFSET as i32]
        ; mov rdx, rax
        ; shr rdx, 6
        ; cmp rdx, r11
        ; jae => needle_str_non_atom
    );
    let (atom_found, atom_not_found, atom_decline) = if atom_opt {
        dynasm!(ops
            ; mov r11, [rdi + JIT_ATOMS_RAW_OFFSET as i32]
            ; mov rdx, [r11 + rdx * 8]
            ; bt rdx, rax
            ; jnc => needle_str_non_atom
            ; push rbx
            ; push rsi
            ; mov rbx, [rdi + JIT_ATOMS_WORDS_OFFSET as i32]
            ; mov rsi, r11
            ; xor edx, edx
        );
        (found_pop2, not_found_pop2, decline_pop2)
    } else {
        dynasm!(ops
            ; mov rdx, [rdi + JIT_ATOMS_RAW_OFFSET as i32]
            ; mov r11, rax
            ; shr r11, 6
            ; mov r11, [rdx + r11 * 8]
            ; bt r11, rax
            ; jnc => needle_str_non_atom
            ; push rbx
            ; push rsi
            ; push rbp
            ; mov rbx, [rdi + JIT_ATOMS_WORDS_OFFSET as i32]
            ; mov rsi, rdx
            ; xor edx, edx
        );
        (found_pop, not_found_pop, decline_pop)
    };
    dynasm!(ops
        ; => atom_loop
        ; mov rax, [r9 + rdx * 8]
        ; cmp rax, r8
        ; je => atom_found
        ; mov r11, rax
        ; shr r11, 48
        ; cmp r11d, TAG_HEAP_HI as i32
        ; jne => atom_next
        ; mov eax, eax
        ; mov r11, rax
        ; shr r11, 6
        ; cmp r11, rbx
        ; jae => atom_chk_non_str
        ; mov r11, [rsi + r11 * 8]
        ; bt r11, rax
        ; jc => atom_next
        ; => atom_chk_non_str
        // Non-atom heap element: skip non-strings (objects/closures/classes), decline strings/ropes.
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rax * 8]
        ; mov eax, DWORD [r11 + rax * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp eax, crate::heap::FID_MIRROR_STR as i32
        ; je => atom_decline
        ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
        ; jne => atom_next
        ; mov eax, DWORD [r9 + rdx * 8]
        ; cmp DWORD [r11 + rax * 8], 0
        ; jne => atom_next
        ; cmp QWORD [r11 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; je => atom_decline
        ; => atom_next
        ; inc rdx
        ; cmp rdx, r10
        ; jb => atom_loop
        ; jmp => atom_not_found

        // Fast path 2: non-atom flat ASCII string needle (`eax = nidx`).
        ; => needle_str_non_atom
        ; mov r11, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
        ; mov rdx, [r11 + rax * 8]
        ; test rdx, rdx
        ; jz => decline
        ; cmp rdx, 1
        ; je => decline
        ; push rbx
        ; push rsi
        ; push rbp
    );
    let (str_found, str_not_found, str_decline) = if micro_trim {
        dynasm!(ops
            ; push rcx
            ; mov rbx, rdx
            ; mov rbp, r11
            ; mov rcx, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; mov rsi, [rcx + rax * 8]
            ; xor edx, edx
            ; test rbx, rbx
            ; jns => heap_str_loop
        );
        (found_pop_rcx, not_found_pop_rcx, decline_pop_rcx)
    } else {
        dynasm!(ops
            ; mov rbx, rdx
            ; mov rbp, r11
            ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; mov rsi, [r11 + rax * 8]
            ; xor edx, edx
            ; test rbx, rbx
            ; jns => heap_str_loop
        );
        (found_pop, not_found_pop, decline_pop)
    };
    dynasm!(ops
        // Packed 1..=8-byte ASCII needle (`rbx < 0`, `rsi = len`, `rbp = upvals_mirror`).
        ; => packed_loop
        ; mov rax, [r9 + rdx * 8]
        ; cmp rax, r8
        ; je => str_found
        ; mov r11, rax
        ; shr r11, 48
        ; cmp r11d, TAG_HEAP_HI as i32
        ; jne => packed_next
        ; mov eax, eax
        ; mov r11, [rbp + rax * 8]
        ; cmp r11, rbx
        ; je => packed_chk_len
        ; test r11, r11
        ; js => packed_next
        ; jz => packed_chk_zero
        ; cmp r11, 1
        ; je => str_decline
    );
    if micro_trim {
        dynasm!(ops
            ; cmp [rcx + rax * 8], rsi
            ; jne => packed_next
            ; jmp => str_decline
        );
    } else {
        dynasm!(ops
            ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; cmp [r11 + rax * 8], rsi
            ; jne => packed_next
            ; jmp => str_decline
        );
    }
    dynasm!(ops
        ; => packed_chk_zero
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rax * 8]
        ; cmp DWORD [r11 + rax * 8], 0
        ; jne => packed_next
        ; cmp QWORD [r11 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => packed_next
        ; mov eax, DWORD [r11 + rax * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp eax, crate::heap::FID_MIRROR_STR as i32
        ; je => str_decline
        ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
        ; je => str_decline
        ; jmp => packed_next
        ; => packed_chk_len
        // A closure can have the same packed word as a short string.
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rax * 8]
        ; cmp DWORD [r11 + rax * 8 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_STR as i32
        ; jne => packed_next
    );
    if micro_trim {
        dynasm!(ops
            ; cmp [rcx + rax * 8], rsi
            ; je => str_found
        );
    } else {
        dynasm!(ops
            ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; cmp [r11 + rax * 8], rsi
            ; je => str_found
        );
    }
    dynasm!(ops
        ; => packed_next
        ; inc rdx
        ; cmp rdx, r10
        ; jb => packed_loop
        ; jmp => str_not_found

        // Heap-backed flat ASCII needle (`rbx > 1`, `rsi = len`, `rbp = upvals_mirror`).
        ; => heap_str_loop
        ; mov rax, [r9 + rdx * 8]
        ; cmp rax, r8
        ; je => str_found
        ; mov r11, rax
        ; shr r11, 48
        ; cmp r11d, TAG_HEAP_HI as i32
        ; jne => heap_str_next
        ; mov eax, eax
        ; mov r11, [rbp + rax * 8]
        ; test r11, r11
        ; js => heap_str_chk_packed
        ; jz => heap_str_chk_zero
        ; cmp r11, 1
        ; je => str_decline
    );
    if micro_trim {
        dynasm!(ops
            ; cmp [rcx + rax * 8], rsi
            ; jne => heap_str_next
        );
    } else {
        dynasm!(ops
            ; mov r11, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
            ; cmp [r11 + rax * 8], rsi
            ; jne => heap_str_next
        );
    }
    dynasm!(ops
        // Equal lengths alone do not make a closure's upvalues string bytes.
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rax * 8]
        ; cmp DWORD [r11 + rax * 8 + JIT_HOT_FID_OFF as i32], crate::heap::FID_MIRROR_STR as i32
        ; jne => heap_str_next
        ; mov r11, [rbp + rax * 8]
        // Same byte length `rsi`: compare `[rbx]` vs `[r11]` in 8B + 1B chunks.
        ; push rdx
        ; xor edx, edx
        ; => heap_str_cmp8
        ; lea rax, [rdx + 8]
        ; cmp rax, rsi
        ; ja => heap_str_cmp1
        ; mov rax, [rbx + rdx]
        ; cmp rax, [r11 + rdx]
        ; jne => heap_str_ne
        ; add rdx, 8
        ; jmp => heap_str_cmp8
        ; => heap_str_cmp1
        ; cmp rdx, rsi
        ; jae => heap_str_eq
        ; movzx eax, BYTE [rbx + rdx]
        ; cmp al, BYTE [r11 + rdx]
        ; jne => heap_str_ne
        ; inc rdx
        ; jmp => heap_str_cmp1
        ; => heap_str_eq
        ; pop rdx
        ; jmp => str_found
        ; => heap_str_ne
        ; pop rdx
        ; jmp => heap_str_next
        ; => heap_str_chk_packed
        ; cmp rsi, 8
        ; ja => heap_str_next
        ; jmp => str_decline
        ; => heap_str_chk_zero
        ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        ; lea r11, [r11 + rax * 8]
        ; cmp DWORD [r11 + rax * 8], 0
        ; jne => heap_str_next
        ; cmp QWORD [r11 + rax * 8 + JIT_HOT_VALS_OFF as i32], 0
        ; jne => heap_str_next
        ; mov eax, DWORD [r11 + rax * 8 + JIT_HOT_FID_OFF as i32]
        ; cmp eax, crate::heap::FID_MIRROR_STR as i32
        ; je => str_decline
        ; cmp eax, crate::heap::FID_MIRROR_NONE as i32
        ; je => str_decline
        ; => heap_str_next
        ; inc rdx
        ; cmp rdx, r10
        ; jb => heap_str_loop
        ; jmp => str_not_found

        ; => found_pop_rcx
        ; pop rcx
        ; => found_pop
        ; pop rbp
        ; => found_pop2
        ; pop rsi
        ; pop rbx
        ; => found
        ; test ecx, ecx
        ; jnz => ret_true
        ; mov eax, edx
        ; mov r10, QWORD INT_TAG as i64
        ; or rax, r10
        ; ret
        ; => found_zero
        ; test ecx, ecx
        ; jnz => ret_true
        ; mov rax, QWORD Value::int(0).bits() as i64
        ; ret
        ; => ret_true
        ; mov rax, QWORD Value::TRUE.bits() as i64
        ; ret

        ; => not_found_pop_rcx
        ; pop rcx
        ; => not_found_pop
        ; pop rbp
        ; => not_found_pop2
        ; pop rsi
        ; pop rbx
        ; => not_found
        ; test ecx, ecx
        ; jnz => ret_false
        ; mov rax, QWORD Value::int(-1).bits() as i64
        ; ret
        ; => ret_false
        ; mov rax, QWORD Value::FALSE.bits() as i64
        ; ret

        ; => decline_pop_rcx
        ; pop rcx
        ; => decline_pop
        ; pop rbp
        ; => decline_pop2
        ; pop rsi
        ; pop rbx
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Shared zero-FFI dense `Array.prototype.push(v)` stub (`<stub:arr_push>`).
///
/// Calling convention (preserves all callee-saved regs + `rdi`/`rbx`/`rsi`):
/// - `rdi`: `*mut Vm`
/// - `rdx`: receiver `Value` bits
/// - `r8`:  pushed `Value` bits
/// - Returns `Value::int(new_len).bits()` in `rax`, or `SELF_CALL_DEOPT` on
///   any decline (non-array, unsettled `arr_mirror`, prototype override,
///   `array_proto_has_index`, cross-realm, capacity full / growth needed, or
///   old-to-young nursery write barrier needed).
pub(crate) fn emit_arr_push_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    gen_lane: bool,
) -> dynasmrt::AssemblyOffset {
    use crate::heap::{array_layout, GEN_OLD, GEN_STATE, GEN_VLOG};
    use crate::vm::host_api::{
        JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET, JIT_ARRAY_PROTO_HAS_INDEX_OFFSET,
        JIT_ARRAY_REPROTO_OFFSET, JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET, JIT_ARR_MIRROR_LEN_OFFSET,
        JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_SUB_PROTO_BITS_OFFSET, JIT_ARR_SUB_PROTO_EPOCH_OFFSET,
        JIT_ARR_SUB_PROTO_VER_OFFSET, JIT_CHAIN_EPOCH_OFFSET, JIT_GEN_RAW_OFFSET,
        JIT_OBJS_RAW_OFFSET, JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET,
        JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    let Some(al) = array_layout() else {
        let plain_off = ops.offset();
        dynasm!(ops
            ; => stub
            ; mov rax, QWORD SELF_CALL_DEOPT as i64
            ; ret
        );
        return plain_off;
    };
    let proto_ok = ops.new_dynamic_label();
    let check_subclass = ops.new_dynamic_label();
    let decline = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => decline
        ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
        ; jne => decline
        ; mov eax, edx
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => decline
        // Keep the mirror entry in r11 and the array header in r10 through
        // commit. No calls can move either one during this stub.
        ; mov r11, rax
        ; shl r11, 4
        ; add r11, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r9, [r11]
        ; test r9, r9
        ; jz => decline
        ; mov r10, rax
        ; shl r10, 6
        ; add r10, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov rcx, [r11 + 8]
        ; cmp rcx, [r10 + al.cap_off]
        ; jae => decline
        ; cmp rcx, i32::MAX
        ; jae => decline
        ; cmp BYTE [rdi + JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET as i32], 0
        ; je BYTE => proto_ok
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae BYTE => proto_ok
        ; mov rdx, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov rdx, [rdx + rax * 8]
        ; test rdx, rdx
        ; jnz => check_subclass
        ; => proto_ok
    );
    if gen_lane {
        let wb_ok = ops.new_dynamic_label();
        dynasm!(ops
            // Only GEN_OLD has bit 0 set. Young and dirty holders can skip
            // the value check entirely.
            ; mov rdx, [rdi + JIT_GEN_RAW_OFFSET as i32]
            ; test rdx, rdx
            ; jz BYTE => wb_ok
            ; test BYTE [rdx + rax], GEN_OLD as i8
            ; jz BYTE => wb_ok
            ; mov rax, r8
            ; shr rax, 48
            ; cmp eax, TAG_HEAP_HI as i32
            ; jne BYTE => wb_ok
            ; mov eax, r8d
            ; test BYTE [rdx + rax], (GEN_STATE | GEN_VLOG) as i8
            ; jz => decline
            ; => wb_ok
        );
    } else {
        let wb_ok = ops.new_dynamic_label();
        dynasm!(ops
            // `!gen_lane` means either nursery is off (`gen_raw == 0`: no
            // barrier needed) or the GC oracle (`ZIPP_GCSTATS=1`) is on
            // (`gen_raw != 0`: must decline heap stores to Rust so both the
            // write barrier and the B6 oracle observe the store).
            ; mov rax, r8
            ; shr rax, 48
            ; cmp eax, TAG_HEAP_HI as i32
            ; jne BYTE => wb_ok
            ; cmp QWORD [rdi + JIT_GEN_RAW_OFFSET as i32], 0
            ; jne => decline
            ; => wb_ok
        );
    }
    dynasm!(ops
        ; mov [r9 + rcx * 8], r8
        ; inc rcx
        ; mov [r10 + al.len_off], rcx
        ; mov [r11 + 8], rcx
        ; inc QWORD [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
        ; mov rax, QWORD INT_TAG as i64
        ; or rax, rcx
        ; ret
        // Ordinary dense arrays fall straight through to the barrier.
        // Subclasses must validate both the prototype and its version.
        ; => check_subclass
        ; cmp rdx, [rdi + JIT_ARR_SUB_PROTO_BITS_OFFSET as i32]
        ; jne BYTE => decline
        ; mov ecx, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp ecx, DWORD [rdi + JIT_ARR_SUB_PROTO_EPOCH_OFFSET as i32]
        ; jne BYTE => decline
        ; mov edx, edx
        ; mov rcx, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov ecx, DWORD [rcx + rdx * 4]
        ; cmp ecx, DWORD [rdi + JIT_ARR_SUB_PROTO_VER_OFFSET as i32]
        ; jne BYTE => decline
        ; mov rcx, [r11 + 8]
        ; jmp => proto_ok
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
    // Alternate entry for statically proven plain `NewArrayLit` / `IterToArray`
    // receivers: skips `TAG_HEAP` and `proto_of[idx]`, checking only the hot
    // `array_reproto` latch (stays 0 even when `NodeList extends Array` exists).
    let plain_off = ops.offset();
    dynasm!(ops
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => decline
        ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
        ; jne => decline
        ; cmp BYTE [rdi + JIT_ARRAY_REPROTO_OFFSET as i32], 0
        ; jne => decline
        ; mov eax, edx
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => decline
        ; mov r11, rax
        ; shl r11, 4
        ; add r11, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r9, [r11]
        ; test r9, r9
        ; jz => decline
        ; mov r10, rax
        ; shl r10, 6
        ; add r10, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov rcx, [r11 + 8]
        ; cmp rcx, [r10 + al.cap_off]
        ; jae => decline
        ; cmp rcx, i32::MAX
        ; jae => decline
        ; jmp => proto_ok
    );
    plain_off
}

/// Shared zero-FFI dense `Array.prototype.pop()` stub (`<stub:arr_pop>`).
///
/// Calling convention (preserves all callee-saved regs + `rdi`/`rbx`/`rsi`):
/// - `rdi`: `*mut Vm`
/// - `rdx`: receiver `Value` bits
/// - Returns popped `Value` bits (or `undefined` if empty), or `SELF_CALL_DEOPT`
///   on any decline (non-array, unsettled `arr_mirror`, prototype override,
///   `array_proto_has_index`, cross-realm, or hole at the last slot).
pub(crate) fn emit_arr_pop_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
) {
    use crate::heap::array_layout;
    use crate::vm::host_api::{
        JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET, JIT_ARRAY_PROTO_HAS_INDEX_OFFSET,
        JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET, JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET,
        JIT_ARR_SUB_PROTO_BITS_OFFSET, JIT_ARR_SUB_PROTO_EPOCH_OFFSET,
        JIT_ARR_SUB_PROTO_VER_OFFSET, JIT_CHAIN_EPOCH_OFFSET, JIT_OBJS_RAW_OFFSET,
        JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
        JIT_VERSIONS_RAW_OFFSET,
    };
    let Some(al) = array_layout() else {
        dynasm!(ops
            ; => stub
            ; mov rax, QWORD SELF_CALL_DEOPT as i64
            ; ret
        );
        return;
    };
    let proto_ok = ops.new_dynamic_label();
    let ret_undef = ops.new_dynamic_label();
    let decline = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => decline
        ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
        ; jne => decline
        ; mov eax, edx
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => decline
        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r11, rax
        ; shl r11, 4
        ; mov r9, [r10 + r11]
        ; test r9, r9
        ; jz => decline
        ; cmp BYTE [rdi + JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET as i32], 0
        ; je => proto_ok
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => proto_ok
        ; mov rcx, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov rcx, [rcx + rax * 8]
        ; test rcx, rcx
        ; jz => proto_ok
        ; cmp rcx, [rdi + JIT_ARR_SUB_PROTO_BITS_OFFSET as i32]
        ; jne => decline
        ; mov edx, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp edx, DWORD [rdi + JIT_ARR_SUB_PROTO_EPOCH_OFFSET as i32]
        ; jne => decline
        ; mov ecx, ecx
        ; mov rdx, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov edx, DWORD [rdx + rcx * 4]
        ; cmp edx, DWORD [rdi + JIT_ARR_SUB_PROTO_VER_OFFSET as i32]
        ; jne => decline
        ; => proto_ok
        ; mov rcx, [r10 + r11 + 8]
        ; test rcx, rcx
        ; jz => ret_undef
        ; dec rcx
        ; mov r8, [r9 + rcx * 8]
        ; mov rdx, QWORD crate::codegen::ARR_HOLE_BITS as i64
        ; cmp r8, rdx
        ; je => decline
        ; mov rdx, rax
        ; shl rdx, 6
        ; add rdx, [rdi + JIT_OBJS_RAW_OFFSET as i32]
        ; mov [rdx + al.len_off], rcx
        ; mov [r10 + r11 + 8], rcx
        ; inc QWORD [rdi + JIT_ARRAY_SNAPSHOT_EPOCH_OFFSET as i32]
        ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; inc DWORD [r10 + rax * 4]
        ; mov rax, r8
        ; ret
        ; => ret_undef
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; ret
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Shared zero-FFI dense `Array.prototype.at(index)` stub (`<stub:arr_at>`).
///
/// Calling convention (preserves all callee-saved regs + `rdi`/`rbx`/`rsi`):
/// - `rdi`: `*mut Vm`
/// - `rdx`: receiver `Value` bits
/// - `r8`:  index `Value` bits (Int or `undefined`; other types decline)
/// - Caller MUST have already verified `%Array.prototype%.at` is the boot intrinsic.
/// - Returns element `Value` bits (or `undefined` when out of bounds), or
///   `SELF_CALL_DEOPT` on decline (non-array, unsettled `arr_mirror`,
///   prototype override, `array_proto_has_index`, cross-realm, non-int index,
///   or hole).
pub(crate) fn emit_arr_at_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{
        JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET, JIT_ARRAY_PROTO_HAS_INDEX_OFFSET,
        JIT_ARR_MIRROR_LEN_OFFSET, JIT_ARR_MIRROR_RAW_OFFSET, JIT_ARR_SUB_PROTO_BITS_OFFSET,
        JIT_ARR_SUB_PROTO_EPOCH_OFFSET, JIT_ARR_SUB_PROTO_VER_OFFSET, JIT_CHAIN_EPOCH_OFFSET,
        JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET,
        JIT_VERSIONS_RAW_OFFSET,
    };
    let proto_ok = ops.new_dynamic_label();
    let idx_ready = ops.new_dynamic_label();
    let idx_nonneg = ops.new_dynamic_label();
    let ret_undef = ops.new_dynamic_label();
    let decline = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => decline
        ; cmp BYTE [rdi + JIT_REALM_GLOBALS_NONEMPTY_OFFSET as i32], 0
        ; jne => decline
        ; cmp BYTE [rdi + JIT_ARRAY_PROTO_HAS_INDEX_OFFSET as i32], 0
        ; jne => decline
        ; mov eax, edx
        ; cmp eax, DWORD [rdi + JIT_ARR_MIRROR_LEN_OFFSET as i32]
        ; jae => decline
        ; mov r10, [rdi + JIT_ARR_MIRROR_RAW_OFFSET as i32]
        ; mov r11, rax
        ; shl r11, 4
        ; mov r9, [r10 + r11]
        ; test r9, r9
        ; jz => decline
        ; mov r10, [r10 + r11 + 8]
        ; cmp BYTE [rdi + JIT_ANY_ARRAY_CUSTOM_PROTO_OFFSET as i32], 0
        ; je => proto_ok
        ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
        ; jae => proto_ok
        ; mov rcx, [rdi + JIT_PROTO_RAW_OFFSET as i32]
        ; mov rcx, [rcx + rax * 8]
        ; test rcx, rcx
        ; jz => proto_ok
        ; cmp rcx, [rdi + JIT_ARR_SUB_PROTO_BITS_OFFSET as i32]
        ; jne => decline
        ; mov edx, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; cmp edx, DWORD [rdi + JIT_ARR_SUB_PROTO_EPOCH_OFFSET as i32]
        ; jne => decline
        ; mov ecx, ecx
        ; mov rdx, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov edx, DWORD [rdx + rcx * 4]
        ; cmp edx, DWORD [rdi + JIT_ARR_SUB_PROTO_VER_OFFSET as i32]
        ; jne => decline
        ; => proto_ok
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, INT_TAG_HI as i32
        ; je => idx_ready
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; cmp r8, rax
        ; jne => decline
        ; xor ecx, ecx
        ; jmp => idx_nonneg
        ; => idx_ready
        ; movsxd rcx, r8d
        ; test rcx, rcx
        ; jns => idx_nonneg
        ; add rcx, r10
        ; js => ret_undef
        ; => idx_nonneg
        ; cmp rcx, r10
        ; jae => ret_undef
        ; mov rax, [r9 + rcx * 8]
        ; mov rdx, QWORD crate::codegen::ARR_HOLE_BITS as i64
        ; cmp rax, rdx
        ; je => decline
        ; ret
        ; => ret_undef
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; ret
        ; => decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Shared native-to-native `super(...)` stub (`<stub:super_ctor>`) for derived
/// constructors calling a compiled frame-free base or derived parent constructor
/// without Win64 FFI round-trips (`jit_super_ctor_ic` / `super_ctor_call` /
/// `call_derived_ctor_windowed` / `super_ctor_complete`).
///
/// Calling convention:
/// - `rdi`: `*mut Vm`
/// - `rbx`: caller window base `*mut u64`
/// - `rax`: `ctor` Value bits (`[rbx + 8 * ctor_reg]`)
/// - `rdx`: `*const SuperCtorPlan`
/// - `r8`:  `&caller_window[arg_base]`
/// - `ecx`: `(caller_regs << 16) | (argc & 0xFF)`
///
/// Returns in `rax`:
/// - `SELF_CALL_DEOPT` when nothing observable ran (caller falls back to `jit_super_ctor_ic`)
/// - `CALL_THREW` when an exception was thrown (`vm.pending_throw` is set)
/// - otherwise the completed `this` Value bits (`[rbx]` updated if overridden, `top.super_done = 1`).
fn emit_super_ctor_stub(ops: &mut crate::codegen::X64Asm, stub: dynasmrt::DynamicLabel) {
    use crate::codegen::{
        CROSS_DYN_EPOCH_OK, CROSS_DYN_NO_GLOBALS, CROSS_DYN_OK, CROSS_DYN_REST_ARRAY, CROSS_DYN_ROUTE_SHIFT,
    };
    use crate::vm::host_api::{
        JIT_ACTIVATION_OFFSET, JIT_CALL_DEPTH_OFFSET, JIT_CHAIN_EPOCH_OFFSET,
        JIT_CROSS_TABLE_LEN_OFFSET, JIT_CROSS_TABLE_RAW_OFFSET, JIT_DERIVED_STACK_RAW_OFFSET,
        JIT_EVAL_SCOPE_NONEMPTY_OFFSET, JIT_GC_REQUESTED_OFFSET, JIT_GC_STRESS_OFFSET,
        JIT_GLOBAL_ROUTE_EPOCH_OFFSET, JIT_OBJ_REALM_NONEMPTY_OFFSET,
        JIT_PENDING_CTOR_PROTO_NE_OFFSET, JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_REGS_HW_OFFSET,
        JIT_REGS_LEN_OFFSET, JIT_REGS_PTR_OFFSET, JIT_ROOT_DEPTH_OFFSET, JIT_ROOT_SLOTS_OFFSET,
        JIT_THIS_TDZ_LEN_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    const STUB_FRAME: i32 = 120;
    let act = JIT_ACTIVATION_OFFSET as i32;
    let depth = JIT_CALL_DEPTH_OFFSET as i32;

    let fast_decline = ops.new_dynamic_label();
    let empty_base = ops.new_dynamic_label();
    let decline_pop = ops.new_dynamic_label();
    let route_ok = ops.new_dynamic_label();
    let depth_ok = ops.new_dynamic_label();
    let no_upvals = ops.new_dynamic_label();
    let skip_derived_push = ops.new_dynamic_label();
    let fast_fill = crate::vm::cross3_dyn_fast_fill_enabled();
    let check_ret_undef = ops.new_dynamic_label();
    let slow_ret = ops.new_dynamic_label();
    let slow_bail = ops.new_dynamic_label();
    let bail_call = ops.new_dynamic_label();

    let epoch_ok = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        // 1. Pre-frame guards (pure prefix: any miss returns SELF_CALL_DEOPT with zero mutations).
        ; cmp rax, [rdx]
        ; jne => fast_decline
        ; mov eax, DWORD [rdx + 32]
    );
    if crate::codegen::super_ctor_single_hop_enabled() {
        dynasm!(ops
            ; test eax, eax
            ; jz => epoch_ok
        );
    }
    dynasm!(ops
        ; cmp eax, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
        ; jne => fast_decline
        ; => epoch_ok
        ; mov r10d, DWORD [rdx + 24]
        ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov eax, DWORD [rdx + 28]
    );
    if crate::codegen::super_ctor_single_hop_enabled() {
        dynasm!(ops
            ; mov r10d, DWORD [r11 + r10 * 4]
            ; and r10d, (!crate::heap::VERSION_GUARD) as i32
            ; cmp r10d, eax
            ; jne => fast_decline
        );
    } else {
        dynasm!(ops
            ; cmp DWORD [r11 + r10 * 4], eax
            ; jne => fast_decline
        );
    }
    dynasm!(ops
        ; movzx eax, BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32]
    );
    if crate::codegen::ctor_slow_mask_enabled() {
        dynasm!(ops
            ; and eax, crate::heap::JIT_SLOW_CALL_MASK as i32
        );
    }
    dynasm!(ops
        ; or al, BYTE [rdi + JIT_PENDING_CTOR_PROTO_NE_OFFSET as i32]
        ; jnz => fast_decline
        ; cmp QWORD [rdi + JIT_THIS_TDZ_LEN_OFFSET as i32], 0
        ; jne => fast_decline
        ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
        ; jae => fast_decline
        ; mov rax, [rbx]
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => fast_decline
        ; cmp BYTE [rdx + 48], 2
        ; je => empty_base
        ; mov r9d, DWORD [rdx + 36]
        ; cmp r9d, DWORD [rdi + JIT_CROSS_TABLE_LEN_OFFSET as i32]
        ; jae => fast_decline
        ; mov r11, [rdi + JIT_CROSS_TABLE_RAW_OFFSET as i32]
        ; shl r9, 5
        ; add r11, r9
        ; mov r9d, DWORD [r11 + 12]
        ; test r9d, (CROSS_DYN_OK | CROSS_DYN_REST_ARRAY) as i32
        ; jz => fast_decline
        ; test r9b, CROSS_DYN_NO_GLOBALS as i8
        ; jnz BYTE => route_ok
        ; test r9b, CROSS_DYN_EPOCH_OK as i8
        ; jz => fast_decline
        ; mov eax, r9d
        ; shr eax, CROSS_DYN_ROUTE_SHIFT as i8
        ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], eax
        ; jne => fast_decline
        ; => route_ok
        ; cmp WORD [rdi + act], 0x0101
        ; jne => fast_decline
        ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; cmp eax, crate::vm::native_call_cap() as i32 - 2
        ; jae => fast_decline
        ; mov r10, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
        ; mov r9d, DWORD [r10]
        ; test r9d, r9d
        ; jz => fast_decline
        ; cmp BYTE [rdx + 48], 0
        ; je => depth_ok
        ; cmp r9d, crate::vm::DERIVED_CTOR_STACK_MAX as i32
        ; jae => fast_decline
        ; => depth_ok
        ; dec r9d
        ; shl r9, 6
        ; lea r10, [r10 + r9 + 8]
        ; mov r9d, DWORD [rdi + act + 12]
        ; cmp DWORD [r10 + 48], r9d
        ; jne => fast_decline
        ; cmp QWORD [r10 + 8], rax
        ; jne => fast_decline
        ; cmp BYTE [r10 + 52], 0
        ; jne => fast_decline

        // 2. Allocate stub frame and check contiguous window room (<= regs_hw).
        ; sub rsp, STUB_FRAME
        ; mov [rsp + 72], rdx
        ; mov [rsp + 80], r8
        ; mov [rsp + 96], r10
        ; mov BYTE [rsp + 110], cl
        ; movzx eax, BYTE [rdx + 48]
        ; mov BYTE [rsp + 111], al

        ; mov r9d, ecx
        ; shr r9d, 16
        ; lea rcx, [rbx + r9 * 8]
        ; mov rax, [rdi + JIT_REGS_PTR_OFFSET as i32]
        ; mov r8, [rdi + JIT_REGS_LEN_OFFSET as i32]
        ; lea r9, [rax + r8 * 8]
        ; cmp r9, rcx
        ; jne => decline_pop
        ; movzx eax, WORD [r11 + 24]
        ; mov WORD [rsp + 108], ax
        ; add r8, rax
        ; cmp r8, [rdi + JIT_REGS_HW_OFFSET as i32]
        ; ja => decline_pop

        // 3. Commit window, push caller activation root, install parent activation.
        ; mov [rsp + 64], r9
        ; mov [rdi + JIT_REGS_LEN_OFFSET as i32], r8
        ; mov rax, [rdi + act]
        ; mov [rsp + 40], rax
        // Match the dynamic call stub's 16-byte activation payload on
        // install, save and restore. The low half is the caller's GC root.
        ; movdqu xmm0, [rdi + act + 8]
        ; movdqu [rsp + 48], xmm0
        ; mov ecx, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; movq [rdi + rcx * 8 + JIT_ROOT_SLOTS_OFFSET as i32], xmm0
        ; inc ecx
        ; mov DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32], ecx

        ; mov QWORD [rdi + act], 0x0101
        // The adjacent closure and callee words already match the activation.
        ; movq xmm1, [rdx + 40]
        ; movd eax, xmm1
        ; cmp eax, -1
        ; je BYTE => no_upvals
        ; mov r8, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
        ; movhps xmm1, [r8 + rax * 8]
        ; => no_upvals
        ; movdqu [rdi + act + 8], xmm1

        // 4. For derived parents, push child DerivedCtorState at caller_top + 64.
        ; cmp BYTE [rsp + 111], 0
        ; je => skip_derived_push
        ; mov rax, [r10]
        ; mov [r10 + 64], rax
        ; mov [r10 + 72], rcx
        ; mov rax, [r10 + 16]
        ; mov [r10 + 80], rax
        ; mov rax, [rdx + 8]
        ; mov [r10 + 88], rax
        ; mov rax, [rbx]
        ; mov [r10 + 96], rax
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; mov [r10 + 104], rax
        ; mov eax, DWORD [rdx + 44]
        ; mov DWORD [r10 + 112], eax
        ; mov DWORD [r10 + 116], 0x0000_0100
        ; mov rax, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
        ; inc DWORD [rax]
        ; => skip_derived_push

        // 5. Populate parent window at r9: `this`, unrolled 0..=3 args, undef fill.
        ; mov rax, [rbx]
        ; mov [r9], rax
        ; movzx ecx, BYTE [rsp + 110]
        ; mov r8, [rsp + 80]
    );
    let fill = emit_cross_dyn_args(ops, fast_fill);
    dynasm!(ops
        // 6. Direct native call to parent constructor, then restore caller activation.
        ; inc DWORD [rdi + depth]
        ; mov DWORD [rsp + 104], crate::codegen::NO_BAIL as i32
        ; mov rax, [r11]
        ; mov rcx, r9
        ; lea rdx, [rsp + 104]
        ; mov r8, rdi
        ;; crate::codegen::mark_body(ops)
        ; call rax

        ; mov r11, [rsp + 40]
        ; mov [rdi + act], r11
        ; movdqu xmm0, [rsp + 48]
        ; movdqu [rdi + act + 8], xmm0
        ; dec DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; dec DWORD [rdi + depth]

        ; mov r10d, DWORD [rsp + 104]
        ; cmp r10d, crate::codegen::NO_BAIL as i32
        ; jne => slow_bail

        // 7. Clean native return: close window, pop child derived state, complete caller super().
        ; movzx r11d, WORD [rsp + 108]
        ; sub QWORD [rdi + JIT_REGS_LEN_OFFSET as i32], r11
        ; mov r10, [rsp + 96]
        ; cmp BYTE [rsp + 111], 0
        ; je => check_ret_undef
        ; mov r11, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
        ; dec DWORD [r11]
        ; cmp BYTE [r10 + 116], 0
        ; je => slow_ret
        ; mov r11, QWORD Value::UNDEFINED.bits() as i64
        ; cmp [r10 + 104], r11
        ; jne => slow_ret
        ; => check_ret_undef
        ; mov r11, QWORD Value::UNDEFINED.bits() as i64
        ; cmp rax, r11
        ; jne => slow_ret
        ; mov BYTE [r10 + 52], 1
        ; mov rax, [rbx]
        ; add rsp, STUB_FRAME
        ; ret

        ; => slow_ret
        ; mov rcx, rdi
        ; mov rdx, rbx
        ; mov r8, rax
        ; mov r9, [rsp + 72]
        ; mov rax, QWORD crate::vm::jit_super_ctor_post_ret as *const () as i64
        ; call rax
        ; add rsp, STUB_FRAME
        ; ret

        ; => slow_bail
        ; cmp BYTE [rsp + 111], 0
        ; je => bail_call
        ; mov rax, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
        ; dec DWORD [rax]
        ; => bail_call
        ; mov rcx, rdi
        ; mov rdx, rbx
        ; mov r8, [rsp + 64]
        ; mov r9d, r10d
        ; mov rax, [rsp + 72]
        ; mov [rsp + 32], rax
        ; mov rax, QWORD crate::vm::jit_super_ctor_post_bail as *const () as i64
        ; call rax
        ; add rsp, STUB_FRAME
        ; ret

        ; => empty_base
        ; cmp WORD [rdi + act], 0x0101
        ; jne => fast_decline
        ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
        ; mov r10, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
        ; mov r9d, DWORD [r10]
        ; test r9d, r9d
        ; jz => fast_decline
        ; dec r9d
        ; shl r9, 6
        ; lea r10, [r10 + r9 + 8]
        ; mov r9d, DWORD [rdi + act + 12]
        ; cmp DWORD [r10 + 48], r9d
        ; jne => fast_decline
        ; cmp QWORD [r10 + 8], rax
        ; jne => fast_decline
        ; cmp BYTE [r10 + 52], 0
        ; jne => fast_decline
        ; mov BYTE [r10 + 52], 1
        ; mov rax, [rbx]
        ; ret

        ; => decline_pop
        ; add rsp, STUB_FRAME
        ; => fast_decline
        ; mov rax, QWORD SELF_CALL_DEOPT as i64
        ; ret
    );
    let rest = ops.new_dynamic_label();
    emit_ctor_rest_array(ops, rest, 110, 80, 64, fill.done);
    emit_cross_dyn_fill(ops, fill, fast_fill, Some((rest, false)));
}

/// Shared zero-FFI `new Class(...)` stub (`<stub:new_class>`) for Tier O
/// `Op::NewClass`: probes `Vm::derived_ctor_chain_cache` directly (handling
/// monomorphic AND polymorphic sites such as `new HTMLClasses[tag](doc, tag)`),
/// pops a `ReadyObj` from `vm.heap.ready[slab_class]`, stamps `m.class` +
/// `hot_mirror[idx].fid`, and executes the compiled base or derived constructor
/// natively with zero Win64 FFI round-trip. A plain constructor function's
/// entry (`CTOR_CHAIN_PLAIN`) is served the same way, its instance given the
/// function's `prototype` in place of a class.
///
/// Calling convention:
/// - `rdi`: `*mut Vm` (preserved)
/// - `rbx`: caller's register window base (preserved)
/// - `rax`: callee `Value` bits (`[rbx + 8 * callee]`)
/// - `r8`: `&caller_window[arg_base]`
/// - `ecx`: `(caller_reg_count << 16) | (argc & 0xFF)`
///
/// Returns in `rax`:
/// - `SELF_CALL_DEOPT` when nothing observable ran (caller falls back to `jit_new_ic`)
/// - `CALL_THREW` when an exception was thrown (`vm.pending_throw` is set)
/// - otherwise the constructed instance `Value` bits.
fn emit_new_class_stub(ops: &mut crate::codegen::X64Asm, stub: dynasmrt::DynamicLabel) {
    #[cfg(feature = "safe-sandbox")]
    {
        dynasm!(ops
            ; => stub
            ; mov rax, QWORD SELF_CALL_DEOPT as i64
            ; ret
        );
        return;
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        use crate::codegen::{
            CROSS_DYN_EPOCH_OK, CROSS_DYN_NO_GLOBALS, CROSS_DYN_OK, CROSS_DYN_REST_ARRAY, CROSS_DYN_ROUTE_SHIFT,
        };
        use crate::heap::{ReadyClass, ReadyObj, FID_MIRROR_CLASS};
        use crate::vm::{CTOR_CHAIN_NEW_CLASS_OK, CTOR_CHAIN_PLAIN};
        use crate::vm::host_api::{
            JIT_ACTIVATION_OFFSET, JIT_CALL_DEPTH_OFFSET, JIT_CHAIN_EPOCH_OFFSET,
            JIT_CROSS_TABLE_LEN_OFFSET, JIT_CROSS_TABLE_RAW_OFFSET,
            JIT_DERIVED_CTOR_CHAIN_OFFSET, JIT_DERIVED_STACK_RAW_OFFSET,
            JIT_EVAL_SCOPE_NONEMPTY_OFFSET, JIT_FRAMES_LEN_OFFSET, JIT_GC_REQUESTED_OFFSET,
            JIT_GC_STRESS_OFFSET, JIT_GLOBAL_ROUTE_EPOCH_OFFSET, JIT_HOT_FID_OFF,
            JIT_HOT_MIRROR_RAW_OFFSET, JIT_OBJ_REALM_NONEMPTY_OFFSET,
            JIT_PENDING_CTOR_PROTO_NE_OFFSET, JIT_PROTO_BLOOM_RAW_OFFSET, JIT_PROTO_COUNT_OFFSET,
            JIT_PROTO_LEN_OFFSET, JIT_PROTO_RAW_OFFSET, JIT_READY_ARRAYS_OFFSET, JIT_READY_OFFSET,
            JIT_REALM_GLOBALS_NONEMPTY_OFFSET, JIT_REGS_HW_OFFSET, JIT_REGS_LEN_OFFSET,
            JIT_REGS_PTR_OFFSET, JIT_ROOT_DEPTH_OFFSET, JIT_ROOT_SLOTS_OFFSET,
            JIT_THIS_TDZ_LEN_OFFSET, JIT_UPVALS_MIRROR_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
        };
        const STUB_FRAME: i32 = 136;
        let act = JIT_ACTIVATION_OFFSET as i32;
        let depth = JIT_CALL_DEPTH_OFFSET as i32;
        let rl = crate::heap::ready_layout();

        let fast_decline = ops.new_dynamic_label();
        let empty_base = ops.new_dynamic_label();
        let array_sub = ops.new_dynamic_label();
        let not_plain = ops.new_dynamic_label();
        let plain_stamp = ops.new_dynamic_label();
        let stamped = ops.new_dynamic_label();
        let route_ok = ops.new_dynamic_label();
        let depth_ok = ops.new_dynamic_label();
        let decline_pop = ops.new_dynamic_label();
        let caller_noroot = ops.new_dynamic_label();
        let no_upvals = ops.new_dynamic_label();
        let skip_derived_push = ops.new_dynamic_label();
        let fast_fill = crate::vm::cross3_dyn_fast_fill_enabled();
        let restore_noroot = ops.new_dynamic_label();
        let check_ret_undef = ops.new_dynamic_label();
        let slow_ret = ops.new_dynamic_label();
        let slow_bail = ops.new_dynamic_label();
        let bail_call = ops.new_dynamic_label();

        dynasm!(ops
            ; => stub
            // 1. Pure pre-frame guards (zero mutations before point of commit).
            ; mov r10, rax
            ; shr r10, 48
            ; cmp r10d, TAG_HEAP_HI as i32
            ; jne => fast_decline
            ; mov r9d, eax
            ; mov edx, r9d
            ; imul edx, edx, 0x9E37_79B1u32 as i32
            ; shr edx, 24
            ; shl rdx, 6
            ; lea rdx, [rdi + rdx + JIT_DERIVED_CTOR_CHAIN_OFFSET as i32]
            ; cmp DWORD [rdx], r9d
            ; jne => fast_decline
            ; test BYTE [rdx + 31], CTOR_CHAIN_NEW_CLASS_OK as i8
            ; jz => fast_decline
            ; mov r10d, DWORD [rdx + 8]
            ; cmp r10d, DWORD [rdi + JIT_CHAIN_EPOCH_OFFSET as i32]
            ; jne => fast_decline
            ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov r10d, DWORD [rdx + 4]
            ; cmp DWORD [r11 + r9 * 4], r10d
            ; jne => fast_decline
            ; movzx r10d, BYTE [rdi + crate::vm::host_api::JIT_SLOW_FLAGS_OFFSET as i32]
        );
        if crate::codegen::ctor_slow_mask_enabled() {
            dynasm!(ops
                ; and r10d, crate::heap::JIT_SLOW_CALL_MASK as i32
            );
        }
        dynasm!(ops
            ; or r10b, BYTE [rdi + JIT_PENDING_CTOR_PROTO_NE_OFFSET as i32]
            ; jnz => fast_decline
            ; cmp QWORD [rdi + JIT_THIS_TDZ_LEN_OFFSET as i32], 0
            ; jne => fast_decline
            // Plain ctor-less Array subclass (`kind == 3`, e.g. `new NodeList()`):
            // pop a ReadyArray and stamp its subclass prototype (`entry.target_val`).
            ; cmp BYTE [rdx + 28], 3
            ; je => array_sub
            // Check ready[entry.slab_class] is non-empty (`r10 = &ready[sc]`, `r11 = next`).
            ; movzx r10d, BYTE [rdx + 30]
            ; imul r10, r10, std::mem::size_of::<ReadyClass>() as i32
            ; lea r10, [rdi + r10 + JIT_READY_OFFSET as i32]
            ; mov r11, [r10]
            ; cmp r11, [r10 + 8]
            ; je => fast_decline
            // EmptyBase (`kind == 0`): pop ReadyObj, stamp class + fid, return immediately.
            ; cmp BYTE [rdx + 28], 0
            ; je => empty_base

            // A plain function (`kind == 4`): the instance's [[Prototype]]
            // needs a place in the table.
            ; cmp BYTE [rdx + 28], CTOR_CHAIN_PLAIN as i8
            ; jne BYTE => not_plain
            ; mov r9d, DWORD [r11 + 16]
            ; cmp r9, [rdi + JIT_PROTO_LEN_OFFSET as i32]
            ; jae => fast_decline
            ; => not_plain

            // Non-empty base (`kind == 1`), derived (`kind == 2`) or plain: check stack/cross guards.
            ; cmp DWORD [rdi + depth], crate::vm::native_call_cap() as i32
            ; jae => fast_decline
            ; cmp DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32], crate::vm::native_call_cap() as i32 - 2
            ; jae => fast_decline
            ; cmp QWORD [rdi + JIT_FRAMES_LEN_OFFSET as i32], 0
            ; je => fast_decline
            ; mov r11d, DWORD [rdx + 12]
            ; cmp r11d, DWORD [rdi + JIT_CROSS_TABLE_LEN_OFFSET as i32]
            ; jae => fast_decline
            ; shl r11, 5
            ; add r11, [rdi + JIT_CROSS_TABLE_RAW_OFFSET as i32]
            ; mov r9d, DWORD [r11 + 12]
            ; test r9d, (CROSS_DYN_OK | CROSS_DYN_REST_ARRAY) as i32
            ; jz => fast_decline
            ; test r9b, CROSS_DYN_NO_GLOBALS as i8
            ; jnz BYTE => route_ok
            ; test r9b, CROSS_DYN_EPOCH_OK as i8
            ; jz => fast_decline
            ; shr r9d, CROSS_DYN_ROUTE_SHIFT as i8
            ; cmp DWORD [rdi + JIT_GLOBAL_ROUTE_EPOCH_OFFSET as i32], r9d
            ; jne => fast_decline
            ; => route_ok
            ; cmp BYTE [rdx + 28], 2
            ; jne => depth_ok
            ; mov r9, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
            ; cmp DWORD [r9], crate::vm::DERIVED_CTOR_STACK_MAX as i32
            ; jae => fast_decline
            ; => depth_ok

            // 2. Allocate stub frame and verify contiguous window room BEFORE popping ReadyObj.
            ; sub rsp, STUB_FRAME
            ; mov [rsp + 80], rax
            ; mov [rsp + 120], r8
            ; mov BYTE [rsp + 110], cl
            ; movzx eax, BYTE [rdx + 28]
            ; mov BYTE [rsp + 111], al

            ; mov r9d, ecx
            ; shr r9d, 16
            ; lea rcx, [rbx + r9 * 8]
            ; mov rax, [rdi + JIT_REGS_PTR_OFFSET as i32]
            ; mov r8, [rdi + JIT_REGS_LEN_OFFSET as i32]
            ; lea r9, [rax + r8 * 8]
            ; cmp r9, rcx
            ; jne => decline_pop
            ; movzx eax, WORD [r11 + 24]
            ; mov WORD [rsp + 108], ax
            ; add r8, rax
            ; cmp r8, [rdi + JIT_REGS_HW_OFFSET as i32]
            ; ja => decline_pop

            // 3. Commit window, pop ReadyObj, stamp `m.class` + `hot_mirror[idx].fid`, root `obj`.
            ; mov [rsp + 72], r9
            ; mov [rdi + JIT_REGS_LEN_OFFSET as i32], r8
            ; mov rax, [r10]
            ; lea rcx, [rax + std::mem::size_of::<ReadyObj>() as i32]
            ; mov [r10], rcx
            ; mov r10, [rax]
            ; mov eax, DWORD [rax + 16]
            ; cmp BYTE [rsp + 111], CTOR_CHAIN_PLAIN as i8
            ; je => plain_stamp
            ; mov rcx, [rdx + 48]
            ; mov [r10 + rl.class], rcx
            ; mov ecx, DWORD [rdx]
            ; or ecx, FID_MIRROR_CLASS as i32
            ; mov r8, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; mov r10, rax
            ; shl r10, 4
            ; mov DWORD [r8 + r10 + JIT_HOT_FID_OFF as i32], ecx
            ; => stamped
            ; mov rcx, QWORD Value::heap(0).bits() as i64
            ; or rax, rcx
            ; mov [rsp + 112], rax
            ; mov [r9], rax

            // 4. Save caller activation (pushing root only if frame-free) and install callee's.
            ; mov rax, [rdi + act]
            ; mov [rsp + 48], rax
            ; movdqu xmm0, [rdi + act + 8]
            ; movdqu [rsp + 56], xmm0
            ; cmp ax, 0x0101
            ; jne BYTE => caller_noroot
            ; mov ecx, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
            ; movq [rdi + rcx * 8 + JIT_ROOT_SLOTS_OFFSET as i32], xmm0
            ; inc ecx
            ; mov DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32], ecx
            ; => caller_noroot

            ; mov rax, [rdx + 40]
            ; mov [rsp + 88], rax
            // The adjacent fid and closure fields are the packed bail argument.
            ; mov r8, [rdx + 12]
            ; mov eax, DWORD [rdx + 16]
            ; mov [rsp + 96], r8

            ; mov QWORD [rdi + act], 0x0101
            ; mov r8d, DWORD [rdx + 40]
            ; shl r8, 32
            ; or r8, rax
            // MOVQ also clears the high half for a closure without upvalues.
            ; movq xmm1, r8
            ; cmp eax, -1
            ; je BYTE => no_upvals
            ; mov r8, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
            ; movhps xmm1, [r8 + rax * 8]
            ; => no_upvals
            ; movdqu [rdi + act + 8], xmm1

            // 5. For derived constructors (`kind == 2`), push `DerivedCtorState`.
            ; cmp BYTE [rsp + 111], 2
            ; jne => skip_derived_push
            ; mov r10, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
            ; mov eax, DWORD [r10]
            ; inc DWORD [r10]
            ; shl rax, 6
            ; lea r10, [r10 + rax + 8]
            ; mov [rsp + 128], r10
            ; mov rax, [rdi + JIT_FRAMES_LEN_OFFSET as i32]
            ; mov [r10], rax
            ; mov eax, DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
            ; mov [r10 + 8], rax
            ; mov rax, [rsp + 80]
            ; mov [r10 + 16], rax
            ; mov rax, [rdx + 32]
            ; mov [r10 + 24], rax
            ; mov rax, [rsp + 112]
            ; mov [r10 + 32], rax
            ; mov rax, QWORD Value::UNDEFINED.bits() as i64
            ; mov [r10 + 40], rax
            ; mov eax, DWORD [rdx + 40]
            ; mov DWORD [r10 + 48], eax
            ; mov DWORD [r10 + 52], 0x0000_0100
            ; => skip_derived_push

            // 6. Populate callee args at `[r9 + 8..]` and undef-fill remaining uninit slots.
            ; movzx ecx, BYTE [rsp + 110]
            ; mov r8, [rsp + 120]
        );
        let fill = emit_cross_dyn_args(ops, fast_fill);
        dynasm!(ops
            // 7. Direct native call to constructor, then restore caller activation.
            ; inc DWORD [rdi + depth]
            ; mov DWORD [rsp + 104], crate::codegen::NO_BAIL as i32
            ; mov rax, [r11]
            ; mov rcx, r9
            ; lea rdx, [rsp + 104]
            ; mov r8, rdi
            ;; crate::codegen::mark_body(ops)
            ; call rax

            ; mov r11, [rsp + 48]
            ; mov [rdi + act], r11
            ; movdqu xmm0, [rsp + 56]
            ; movdqu [rdi + act + 8], xmm0
            // The saved caller's frame-free flag is exactly the push predicate.
            ; cmp r11w, 0x0101
            ; jne BYTE => restore_noroot
            ; dec DWORD [rdi + JIT_ROOT_DEPTH_OFFSET as i32]
            ; => restore_noroot
            ; dec DWORD [rdi + depth]

            ; mov r10d, DWORD [rsp + 104]
            ; cmp r10d, crate::codegen::NO_BAIL as i32
            ; jne => slow_bail

            // 8. Clean native return: close window, pop derived state, return `obj`.
            ; movzx r11d, WORD [rsp + 108]
            ; sub QWORD [rdi + JIT_REGS_LEN_OFFSET as i32], r11
            ; cmp BYTE [rsp + 111], 2
            ; jne => check_ret_undef
            ; mov r11, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
            ; dec DWORD [r11]
            ; mov r10, [rsp + 128]
            ; cmp BYTE [r10 + 52], 0
            ; je => slow_ret
            ; mov r11, QWORD Value::UNDEFINED.bits() as i64
            ; cmp [r10 + 40], r11
            ; jne => slow_ret
            ; => check_ret_undef
            ; mov r11, QWORD Value::UNDEFINED.bits() as i64
            ; cmp rax, r11
            ; jne => slow_ret
            ; mov rax, [rsp + 112]
            ; add rsp, STUB_FRAME
            ; ret

            ; => slow_ret
            ; mov rcx, rdi
            ; mov rdx, [rsp + 112]
            ; mov r8, rax
            ; xor r9d, r9d
            ; cmp BYTE [rsp + 111], 2
            ; cmove r9, [rsp + 80]
            ; mov rax, QWORD crate::vm::jit_new_class_post_ret as *const () as i64
            ; call rax
            ; add rsp, STUB_FRAME
            ; ret

            ; => slow_bail
            ; cmp BYTE [rsp + 111], 2
            ; jne => bail_call
            ; mov rax, [rdi + JIT_DERIVED_STACK_RAW_OFFSET as i32]
            ; dec DWORD [rax]
            ; => bail_call
            ; mov rcx, rdi
            ; mov rdx, [rsp + 72]
            ; movzx r8d, BYTE [rsp + 111]
            ; shl r8, 32
            ; or r8, r10
            ; mov r9, [rsp + 88]
            ; mov rax, [rsp + 96]
            ; mov [rsp + 32], rax
            ; mov rax, [rsp + 80]
            ; mov [rsp + 40], rax
            ; mov rax, QWORD crate::vm::jit_new_class_post_bail as *const () as i64
            ; call rax
            ; add rsp, STUB_FRAME
            ; ret

            ; => empty_base
            ; lea rcx, [r11 + std::mem::size_of::<ReadyObj>() as i32]
            ; mov [r10], rcx
            ; mov r10, [r11]
            ; mov eax, DWORD [r11 + 16]
            ; mov r8, [rdx + 48]
            ; mov [r10 + rl.class], r8
            ; or r9d, FID_MIRROR_CLASS as i32
            ; mov r11, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
            ; mov rcx, rax
            ; shl rcx, 4
            ; mov DWORD [r11 + rcx + JIT_HOT_FID_OFF as i32], r9d
            ; mov r10, QWORD Value::heap(0).bits() as i64
            ; or rax, r10
            ; ret

            ; => array_sub
            // Only zero-arg `new SubArray()` uses the ready empty array window.
            ; test cl, cl
            ; jnz => fast_decline
            ; lea r10, [rdi + JIT_READY_ARRAYS_OFFSET as i32]
            ; mov r11, [r10]
            ; cmp r11, [r10 + 8]
            ; je => fast_decline
            ; mov eax, DWORD [r11]
            ; cmp rax, [rdi + JIT_PROTO_LEN_OFFSET as i32]
            ; jae => fast_decline
            ; add r11, BYTE 4
            ; mov [r10], r11
            ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
            ; mov r9, [rdx + 32]
            ; mov [r10 + rax * 8], r9
            ; inc QWORD [rdi + JIT_PROTO_COUNT_OFFSET as i32]
        );
        if crate::vm::gc_trace_side_bloom_enabled() {
            dynasm!(ops
                ; mov r10, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
                ; mov r9d, eax
                ; shr r9d, 10
                ; mov r11, [r10 + r9 * 8]
                ; mov ecx, eax
                ; shr ecx, 4
                ; bts r11, rcx
                ; mov [r10 + r9 * 8], r11
            );
        }
        dynasm!(ops
            ; mov r10, QWORD Value::heap(0).bits() as i64
            ; or rax, r10
            ; ret

            // The instance of a plain function has no class, and the
            // function's `prototype` (`entry.target_val`) for its own: the
            // helper's store logged it for the next collection when it made
            // the entry (`ProtoTable::fresh`).
            ; => plain_stamp
            ; mov r10, [rdi + JIT_PROTO_RAW_OFFSET as i32]
            ; mov rcx, [rdx + 32]
            ; mov [r10 + rax * 8], rcx
            ; inc QWORD [rdi + JIT_PROTO_COUNT_OFFSET as i32]
        );
        if crate::vm::gc_trace_side_bloom_enabled() {
            dynasm!(ops
                ; mov r10, [rdi + JIT_PROTO_BLOOM_RAW_OFFSET as i32]
                ; mov ecx, eax
                ; shr ecx, 10
                ; lea r10, [r10 + rcx * 8]
                ; mov ecx, eax
                ; shr ecx, 4
                ; mov r8, [r10]
                ; bts r8, rcx
                ; mov [r10], r8
            );
        }
        dynasm!(ops
            ; jmp => stamped

            ; => decline_pop
            ; add rsp, STUB_FRAME
            ; => fast_decline
            ; mov rax, QWORD SELF_CALL_DEOPT as i64
            ; ret
        );
        let rest = ops.new_dynamic_label();
        emit_ctor_rest_array(ops, rest, 110, 120, 72, fill.done);
        emit_cross_dyn_fill(ops, fill, fast_fill, Some((rest, false)));
    }
}

/// The element read `emit_ta_cache_get` calls: `ecx` the kind (a numeric
/// `TA_KINDS` index, 0 to 8), `r9` the element base, `rdx` the index, in
/// bounds; the element's Value in `rax`, boxed as `ta_interp_numeric_get_view`
/// boxes it (an integer kind as an Int, a u32 past i32 and the float kinds
/// through `Value::num`'s narrowing, NaN canonical). Clobbers rcx, r10,
/// xmm0, xmm1.
pub(crate) fn emit_ta_read_stub(ops: &mut crate::codegen::X64Asm, stub: dynasmrt::DynamicLabel) {
    let (u8_, i8_, i16_, u16_, i32_, u32_, f32_, f64_) = (
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
    );
    let (int, num, as_dbl, canon) = (
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
        ops.new_dynamic_label(),
    );
    dynasm!(ops
        ; => stub
        ; cmp ecx, 7 ; je => f32_
        ; cmp ecx, 1 ; je => u8_
        ; cmp ecx, 5 ; je => i32_
        ; cmp ecx, 8 ; je => f64_
        ; cmp ecx, 2 ; je => u8_
        ; cmp ecx, 6 ; je => u32_
        ; cmp ecx, 3 ; je => i16_
        ; cmp ecx, 4 ; je => u16_
        ; jmp => i8_
        ; => u8_
        ; movzx eax, BYTE [r9 + rdx]
        ; jmp => int
        ; => i8_
        ; movsx eax, BYTE [r9 + rdx]
        ; jmp => int
        ; => i16_
        ; movsx eax, WORD [r9 + rdx * 2]
        ; jmp => int
        ; => u16_
        ; movzx eax, WORD [r9 + rdx * 2]
        ; jmp => int
        ; => i32_
        ; mov eax, [r9 + rdx * 4]
        ; jmp => int
        ; => u32_
        ; mov eax, [r9 + rdx * 4]
        ; test eax, eax
        ; jns => int
        ; mov eax, eax
        ; cvtsi2sd xmm0, rax                    // exact below 2^32, never integral i32
        ; movq rax, xmm0
        ; ret
        ; => f64_
        ; movsd xmm0, [r9 + rdx * 8]
        ; jmp => num
        ; => f32_
        ; movss xmm0, [r9 + rdx * 4]
        ; cvtss2sd xmm0, xmm0
        ; => num
        // `Value::num`: an exact i32 other than -0 is an Int, NaN canonical.
        // `xmm1` came from `cvtsi2sd` (never NaN), so `ucomisd xmm1, xmm0` sets
        // PF=1 iff `xmm0` is NaN — skip any second `ucomisd xmm0, xmm0`.
        ; cvttsd2si ecx, xmm0
        ; xorps xmm1, xmm1
        ; cvtsi2sd xmm1, ecx
        ; ucomisd xmm1, xmm0
        ; jp => canon
        ; jne => as_dbl
        ; test ecx, ecx
        ; jnz >narrow
        ; movq rax, xmm0
        ; bt rax, 63
        ; jc >ret_rax
        ; narrow:
        ; mov eax, ecx
        ; => int
        ; mov eax, eax
        ; mov r10, QWORD INT_TAG as i64
        ; or rax, r10
        ; ret_rax:
        ; ret
        ; => as_dbl
        ; movq rax, xmm0
        ; ret
        ; => canon
        ; mov rax, QWORD QNAN_BITS as i64
        ; ret
    );
}

/// Shared zero-FFI TypedArray stack-record filler for Tier O `GetIndex*Slow`
/// `ta_fill` cold paths. Probes `Vm::ta_read_cache` for a fixed-length,
/// non-resizable, non-shared view valid for `vm.ab_detach_epoch`; on hit,
/// writes the 40-byte stack `ta_record` at `[r9]` and tail-jumps to
/// `ta_read_lbl` (or returns `undefined` if OOB) without saving XMMs or
/// entering Rust. On miss, leaves `[r9]` untouched and returns `SELF_CALL_DEOPT`.
///
/// Input: `rdi = vm`, `rdx = obj_bits`, `r8 = key_bits`, `r9 = &mut [u64; 5]`.
/// Output: `rax = Value bits` or `SELF_CALL_DEOPT`.
/// Clobbers: `rax, rcx, rdx, r9, r10, r11, xmm0, xmm1` (`r8` untouched).
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
pub(crate) fn emit_ta_fill_cache_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    ta_read_lbl: dynasmrt::DynamicLabel,
) {
    use crate::vm::host_api::{
        JIT_AB_DETACH_EPOCH_OFFSET, JIT_TA_READ_CACHE_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    let ta_data_epoch = &crate::heap::TA_DATA_EPOCH as *const _ as i64;
    let ret_undef = ops.new_dynamic_label();
    let miss = ops.new_dynamic_label();
    dynasm!(ops
        ; => stub
        ; mov rax, rdx
        ; shr rax, 48
        ; cmp eax, TAG_HEAP_HI as i32
        ; jne => miss
        ; mov rax, r8
        ; shr rax, 48
        ; cmp eax, INT_TAG_HI as i32
        ; jne => miss
        ; test r8d, r8d
        ; js => miss
        ; mov r11, [rdi + JIT_TA_READ_CACHE_RAW_OFFSET as i32]
        ; mov eax, edx
        ; shr eax, 7
        ; xor eax, edx
        ; and eax, (crate::vm::TA_READ_CACHE_LEN - 1) as i32
        ; shl rax, 5
        ; add r11, rax
        ; cmp DWORD [r11 + 16], edx
        ; jne => miss
        ; mov eax, DWORD [rdi + JIT_AB_DETACH_EPOCH_OFFSET as i32]
        ; cmp DWORD [r11 + 20], eax
        ; jne => miss
        ; mov [r9], rdx
        ; mov r10, [r11]
        ; mov [r9 + 8], r10
        ; mov rax, [r11 + 8]
        ; mov [r9 + 16], rax
        ; movzx ecx, WORD [r11 + 24]
        ; mov DWORD [r9 + 24], ecx
        ; mov rcx, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
        ; mov edx, edx
        ; mov ecx, DWORD [rcx + rdx * 4]
        ; mov DWORD [r9 + 28], ecx
        ; mov rcx, QWORD ta_data_epoch
        ; mov rcx, [rcx]
        ; mov [r9 + 32], rcx
        ; mov edx, r8d
        ; cmp rdx, rax
        ; jae => ret_undef
        ; movzx ecx, BYTE [r11 + 24]
        ; mov r9, r10
        ; jmp => ta_read_lbl
        ; => ret_undef
        ; mov rax, QWORD Value::UNDEFINED.bits() as i64
        ; ret
        ; => miss
        ; mov rax, QWORD crate::codegen::SELF_CALL_DEOPT as i64
        ; ret
    );
}

/// Tier C's receiver cache: for a VM register whose object a known-shape lane
/// (`PropShapePlan`) found at its planned shape, that shape and the object's
/// vals base, kept in a frame slot, so the next lane access through the
/// register in the same straight run reads or writes the slot's value
/// without the receiver's tag test, mirror loads and shape compare.
///
/// Sound on the shape ways' terms (`emit_ic_probe`): an object keeps its
/// shape and its vals base until something adds, deletes or redefines one of
/// its properties, and only code that can run user code or change a map can
/// do that. Such an op ends what the cache holds: every op forgets every
/// register unless its arm opts in (`rc_pending`), and the arms that opt in
/// change no map — double-only and Int arithmetic that bails rather than
/// coerce, constant loads and moves, and lane accesses, whose other paths
/// (the probe, the helpers, getters and setters) zero every slot the cache
/// holds before they run. A slot of 0 sends the access to the full lane,
/// which fills it again. Jump targets, and the ops a fused emission jumps to
/// (`cache_targeted`), start with nothing cached; the register file stays
/// the only home of every value.
pub(crate) struct RecvCache {
    /// Slot k: the register whose object it holds and the object's shape.
    held: Vec<Option<(u16, u32)>>,
    /// Slot k's last use, for replacing the least recently used.
    used: Vec<u32>,
    clock: u32,
}

impl RecvCache {
    pub(crate) const MAX_SLOTS: usize = 4;

    fn new(slots: usize) -> RecvCache {
        RecvCache {
            held: vec![None; slots],
            used: vec![0; slots],
            clock: 0,
        }
    }

    fn clear(&mut self) {
        self.held.iter_mut().for_each(|h| *h = None);
    }

    fn forget(&mut self, reg: u16) {
        for h in self.held.iter_mut() {
            if h.is_some_and(|(r, _)| r == reg) {
                *h = None;
            }
        }
    }

    fn apply(&mut self, effect: FcEffect) {
        match effect {
            FcEffect::None => {}
            FcEffect::Write(reg) => self.forget(reg),
            FcEffect::Clear => self.clear(),
        }
    }

    /// The slot holding `reg`'s object at `shape`, if one does.
    fn find(&mut self, reg: u16, shape: u32) -> Option<usize> {
        let k = self.held.iter().position(|&h| h == Some((reg, shape)))?;
        self.clock += 1;
        self.used[k] = self.clock;
        Some(k)
    }

    /// The slot `reg`'s object at `shape` goes in: the one holding `reg`,
    /// else an empty one, else the least recently used; none in a body
    /// without the cache.
    fn establish(&mut self, reg: u16, shape: u32) -> Option<usize> {
        let k = match self.held.iter().position(|h| h.is_some_and(|(r, _)| r == reg)) {
            Some(k) => k,
            None => match self.held.iter().position(Option::is_none) {
                Some(k) => k,
                None => (0..self.held.len()).min_by_key(|&k| self.used[k])?,
            },
        };
        self.clock += 1;
        self.used[k] = self.clock;
        self.held[k] = Some((reg, shape));
        Some(k)
    }

    /// The slots holding a register now.
    fn live(&self) -> impl Iterator<Item = usize> + '_ {
        self.held.iter().enumerate().filter(|(_, h)| h.is_some()).map(|(k, _)| k)
    }
}

/// How many receiver-cache slots (`RecvCache`) `proto`'s Tier C body gets:
/// one per register at least two known-shape lane accesses go through, up to
/// `RecvCache::MAX_SLOTS`; none under `ZIPP_NO_RECV_CACHE=1` or a meter.
fn recv_cache_slots(proto: &FuncProto, prop_shape: &PropShapePlan, metered: bool) -> usize {
    if metered || prop_shape.is_empty() || !crate::codegen::recv_cache_enabled() {
        return 0;
    }
    let mut uses: FxHashMap<u16, u32> = FxHashMap::default();
    for &ip in prop_shape.keys() {
        let obj = match proto.code.get(ip) {
            Some(Instr::GetProp { obj, .. } | Instr::SetProp { obj, .. }) => *obj,
            _ => continue,
        };
        *uses.entry(obj).or_insert(0) += 1;
    }
    uses.values().filter(|&&n| n >= 2).count().min(RecvCache::MAX_SLOTS)
}

/// One case of a [`str_case_chains`] run: the literal's bits, the registers
/// its `LoadConst` and `Eq` write, its branch target, and whether the head
/// compares its bits (not for a text an earlier case already has).
struct StrCase {
    bits: u64,
    c: u16,
    t: u16,
    target: u32,
    check: bool,
}

/// A `switch` over string literals (`switch (node.kind) { case "bin": … }`)
/// compiles to a run of `LoadConst c; Eq t, x, c; JumpIfTrue t, T`, one per
/// case, with the same `x`. A literal loads as its one shared string
/// (`Vm::jit_const_str_bits`), so a discriminant holding one of the case
/// literals is equal BITS to it, but `region_poly_eq` sends every `Eq` of two
/// different heap strings to `jit_strict_eq` to compare bytes: the third case
/// cost three helper calls. This maps the head of each run of two or more
/// such cases to `x` and the cases; the head then compares `x`'s bits with
/// each case's first ([`emit_str_case_bits`]). Equal bits are the same
/// string, and an earlier case with different text cannot equal it by
/// content, so the first case whose bits match is the one the run would
/// take; a case repeating an earlier text is never taken by the run, and is
/// not compared. No match falls into the run, unchanged, which still
/// answers a string equal by content only. A run ends where its ops stop
/// matching or at a yield head (which must still exit).
fn str_case_chains(
    proto: &FuncProto,
    const_strs: &FxHashMap<u32, u64>,
    yield_heads: &[u32],
) -> FxHashMap<usize, (u16, Vec<StrCase>)> {
    let code = &proto.code;
    let text = |idx: u32| -> Option<&str> {
        let raw = proto.constants.get(idx as usize)?;
        if !raw.is_heap() || raw.heap_index() & crate::vm::STRING_CONST_BIT == 0 {
            return None;
        }
        let si = (raw.heap_index() & !crate::vm::STRING_CONST_BIT) as usize;
        proto.string_constants.get(si).map(String::as_str)
    };
    let mut out = FxHashMap::default();
    let mut ip = 0;
    while ip + 2 < code.len() {
        let mut x0: Option<u16> = None;
        let mut cases: Vec<StrCase> = Vec::new();
        let mut texts: Vec<&str> = Vec::new();
        let mut j = ip;
        while j + 2 < code.len() {
            let (Instr::LoadConst { dst: c, idx }, Instr::Eq { dst: t, a, b }, Instr::JumpIfTrue { cond, target }) =
                (code[j], code[j + 1], code[j + 2])
            else {
                break;
            };
            let (Some(&bits), Some(s)) = (const_strs.get(&idx), text(idx)) else {
                break;
            };
            if !Value::from_bits(bits).is_heap() {
                break;
            }
            let x = if a == c {
                b
            } else if b == c {
                a
            } else {
                break;
            };
            if x == c || t == x || cond != t || x0.is_some_and(|x0| x0 != x) {
                break;
            }
            if (j..j + 3).any(|k| k > ip && yield_heads.contains(&(k as u32))) {
                break;
            }
            let check = !texts.contains(&s);
            texts.push(s);
            x0 = Some(x);
            cases.push(StrCase { bits, c, t, target, check });
            j += 3;
        }
        match x0 {
            Some(x) if cases.len() >= 2 => {
                out.insert(ip, (x, cases));
                ip = j;
            }
            _ => ip += 1,
        }
    }
    out
}

/// Emit only the final visible write for each distinct register (`case.c`,
/// `case.t`) written across `cases` in execution order, avoiding O(k^2) dead
/// stores on long `switch (node.type)` chains.
fn emit_final_case_writes(
    ops: &mut crate::codegen::X64Asm,
    cases: &[StrCase],
    matched_last: bool,
) {
    let mut writes: Vec<(u16, u64)> = Vec::new();
    let mut set_reg = |r: u16, v: u64| {
        if let Some(slot) = writes.iter_mut().find(|(reg, _)| *reg == r) {
            slot.1 = v;
        } else {
            writes.push((r, v));
        }
    };
    let last = cases.len().saturating_sub(1);
    for (j, case) in cases.iter().enumerate() {
        set_reg(case.c, case.bits);
        set_reg(case.t, BOOL_TAG | u64::from(matched_last && j == last));
    }
    for (reg, val) in writes {
        dynasm!(ops
            ; mov r10, QWORD val as i64
            ; mov [rbx + dreg(reg)], r10
        );
    }
}

/// The head of a [`str_case_chains`] run: checks `x`'s heap tag once, then
/// compares `x`'s 32-bit heap index against each unique case literal.
/// - On match: writes only the final values of registers touched up to that
///   case and jumps to `case.target`.
/// - On non-heap `x` (or an atom `x` when every case literal is an atom): no
///   case can equal `x` by content either, so writes the final no-match
///   register values and jumps straight past the entire `LoadConst; Eq;
///   JumpIfTrue` run (`after_label`).
/// - On non-atom heap `x` (e.g. a dynamically built string): falls through
///   into the original run to compare by content.
fn emit_str_case_bits(
    ops: &mut crate::codegen::X64Asm,
    x: u16,
    cases: &[StrCase],
    labels: &[dynasmrt::DynamicLabel],
    all_atoms: bool,
    after_label: Option<dynasmrt::DynamicLabel>,
) {
    let fall = ops.new_dynamic_label();
    let no_match_done = after_label.map(|_| ops.new_dynamic_label());
    let lands: Vec<_> = cases.iter().map(|_| ops.new_dynamic_label()).collect();
    let non_heap_target = no_match_done.unwrap_or(fall);
    dynasm!(ops
        ; mov rax, [rbx + dreg(x)]
        ; mov r10, rax
        ; shr r10, 32
        ; cmp r10d, 0x7FFD_0000               // Heap Value (top16 = 0x7FFD, bits 32..48 = 0)
        ; jne => non_heap_target
    );
    for (case, &land) in cases.iter().zip(&lands) {
        if case.check {
            dynasm!(ops
                ; cmp eax, (case.bits as u32) as i32
                ; je => land
            );
        }
    }
    if all_atoms {
        if let Some(done) = no_match_done {
            let atoms_words_off = crate::vm::host_api::JIT_ATOMS_WORDS_OFFSET as i32;
            let atoms_raw_off = crate::vm::host_api::JIT_ATOMS_RAW_OFFSET as i32;
            dynasm!(ops
                ; mov edx, eax                     // zero-extended heap idx
                ; mov r8, rdx
                ; shr r8, 6
                ; cmp r8, [rdi + atoms_words_off]
                ; jae => fall
                ; mov r11, [rdi + atoms_raw_off]
                ; mov r8, [r11 + r8 * 8]
                ; bt r8, rdx
                ; jc => done                       // atom != all atom cases => cannot match
            );
        }
    }
    dynasm!(ops ; jmp => fall);
    if let (Some(done), Some(after)) = (no_match_done, after_label) {
        dynasm!(ops ; => done);
        emit_final_case_writes(ops, cases, false);
        dynasm!(ops ; jmp => after);
    }
    for (k, (case, &land)) in cases.iter().zip(&lands).enumerate() {
        if !case.check {
            continue;
        }
        dynasm!(ops ; => land);
        emit_final_case_writes(ops, &cases[..=k], true);
        dynasm!(ops ; jmp => labels[case.target as usize]);
    }
    dynasm!(ops ; => fall);
}

/// One dense plain-integer switch chain (`>= 4` consecutive `LoadInt; Eq;
/// JumpIfTrue` cases over the same scrutinee and temp registers, span <= 255).
pub(crate) struct IntSwitchPlan {
    pub(crate) x: u16,
    pub(crate) c_reg: u16,
    pub(crate) t_reg: u16,
    pub(crate) n_cases: usize,
    pub(crate) min_val: i32,
    pub(crate) last_val: i32,
    pub(crate) targets: Vec<Option<u32>>,
}

/// Scan `proto.code` for dense `LoadInt; Eq; JumpIfTrue` switch chains that
/// can be dispatched in O(1) via an 8-byte-stride jump table.
pub(crate) fn int_case_chains(
    proto: &FuncProto,
    yield_heads: &[u32],
) -> FxHashMap<usize, IntSwitchPlan> {
    let code = &proto.code;
    let n = code.len();
    let mut out = FxHashMap::default();
    if n < 13 {
        return out;
    }
    let mut targeted = vec![false; n];
    for instr in code.iter() {
        if let Some(t) = bytecode_control_target(instr) {
            if (t as usize) < n {
                targeted[t as usize] = true;
            }
        }
    }
    for &yh in yield_heads {
        if (yh as usize) < n {
            targeted[yh as usize] = true;
        }
    }
    let mut ip = 0usize;
    while ip + 12 < n {
        let mut x0: Option<u16> = None;
        let mut c0: Option<u16> = None;
        let mut t0: Option<u16> = None;
        let mut cases: Vec<(i32, u32)> = Vec::new();
        let mut j = ip;
        while j + 2 < n {
            if j > ip && (targeted[j] || targeted[j + 1] || targeted[j + 2]) {
                break;
            }
            if j == ip && (targeted[j + 1] || targeted[j + 2]) {
                break;
            }
            let (
                Instr::LoadInt { dst: c, val },
                Instr::Eq { dst: t, a, b },
                Instr::JumpIfTrue { cond, target },
            ) = (code[j], code[j + 1], code[j + 2])
            else {
                break;
            };
            if cond != t || (target as usize) >= n {
                break;
            }
            let x = if a == c {
                b
            } else if b == c {
                a
            } else {
                break;
            };
            if x == c || x == t || c == t {
                break;
            }
            if x0.is_some_and(|v| v != x)
                || c0.is_some_and(|v| v != c)
                || t0.is_some_and(|v| v != t)
            {
                break;
            }
            x0 = Some(x);
            c0 = Some(c);
            t0 = Some(t);
            cases.push((val, target));
            j += 3;
        }
        if cases.len() >= 4 && j < n {
            let min_val = cases.iter().map(|&(v, _)| v).min().unwrap();
            let max_val = cases.iter().map(|&(v, _)| v).max().unwrap();
            let span_i64 = (max_val as i64) - (min_val as i64);
            if (0..=255).contains(&span_i64) {
                let mut targets = vec![None; (span_i64 as usize) + 1];
                for &(v, tgt) in &cases {
                    let slot = (v as i64 - min_val as i64) as usize;
                    if targets[slot].is_none() {
                        targets[slot] = Some(tgt);
                    }
                }
                let last_val = cases.last().unwrap().0;
                out.insert(
                    ip,
                    IntSwitchPlan {
                        x: x0.unwrap(),
                        c_reg: c0.unwrap(),
                        t_reg: t0.unwrap(),
                        n_cases: cases.len(),
                        min_val,
                        last_val,
                        targets,
                    },
                );
                ip = j;
                continue;
            }
        }
        ip += 1;
    }
    out
}

/// Emit an O(1) indirect jump table head for a dense `LoadInt; Eq; JumpIfTrue`
/// switch chain. Non-Int scrutinees fall through unchanged to the original
/// chain (preserving double `1.0 === 1` and NaN semantics).
pub(crate) fn emit_int_case_jtab(
    ops: &mut crate::codegen::X64Asm,
    plan: &IntSwitchPlan,
    mut resolve_target: impl FnMut(&mut crate::codegen::X64Asm, u32) -> dynasmrt::DynamicLabel,
    after_label: dynasmrt::DynamicLabel,
    pending_jtabs: &mut Vec<(dynasmrt::DynamicLabel, Vec<dynasmrt::DynamicLabel>)>,
) {
    let fall = ops.new_dynamic_label();
    let no_match = ops.new_dynamic_label();
    let jtab = ops.new_dynamic_label();
    let span = (plan.targets.len() - 1) as i32;
    let slot_labels: Vec<dynasmrt::DynamicLabel> = plan
        .targets
        .iter()
        .map(|opt| match opt {
            Some(tgt) => resolve_target(ops, *tgt),
            None => no_match,
        })
        .collect();
    pending_jtabs.push((jtab, slot_labels));
    let last_bits = INT_TAG | (plan.last_val as u32 as u64);
    dynasm!(ops
        ; mov rax, [rbx + dreg(plan.x)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, INT_TAG_HI as i32
        ; jne => fall
        ; mov edx, eax
        ; sub edx, plan.min_val
        ; cmp edx, span
        ; ja => no_match
        ; mov [rbx + dreg(plan.c_reg)], rax
        ; mov r11, QWORD (BOOL_TAG | 1) as i64
        ; mov [rbx + dreg(plan.t_reg)], r11
        ; lea r10, [=> jtab]
        ; lea rax, [r10 + rdx * 8]
        ;; crate::codegen::mark_body(ops)
        ; jmp rax
        ; => no_match
        ; mov r10, QWORD last_bits as i64
        ; mov [rbx + dreg(plan.c_reg)], r10
        ; mov r10, QWORD BOOL_TAG as i64
        ; mov [rbx + dreg(plan.t_reg)], r10
        ; jmp => after_label
        ; => fall
    );
}

/// Emit an O(1) indirect jump table head for a watched constant enum-object
/// switch chain (`UpvalGet`/`LoadGlobal` + `GetProp` + `Eq` + `JumpIfTrue`,
/// such as `htmlparser2` `Tokenizer.parse` and `parse5` `_callState`).
/// Guards exact object identity and `Heap::versions[enum_obj_idx] == baked_ver`;
/// any guard miss or non-Int scrutinee falls through unchanged to the original
/// chain.
pub(crate) fn emit_enum_case_jtab(
    ops: &mut crate::codegen::X64Asm,
    plan: &crate::codegen::EnumSwitchPlan,
    proto_upvals: usize,
    proto_upvals_vals: bool,
    mut resolve_target: impl FnMut(&mut crate::codegen::X64Asm, u32) -> dynasmrt::DynamicLabel,
    after_label: dynasmrt::DynamicLabel,
    pending_jtabs: &mut Vec<(dynasmrt::DynamicLabel, Vec<dynasmrt::DynamicLabel>)>,
) {
    let fall = ops.new_dynamic_label();
    let no_match = ops.new_dynamic_label();
    let jtab = ops.new_dynamic_label();
    let span = (plan.targets.len() - 1) as i32;
    let slot_labels: Vec<dynasmrt::DynamicLabel> = plan
        .targets
        .iter()
        .map(|opt| match opt {
            Some(tgt) => resolve_target(ops, *tgt),
            None => no_match,
        })
        .collect();
    pending_jtabs.push((jtab, slot_labels));
    let obj_bits = Value::heap(plan.enum_obj_idx).bits();
    let last_bits = INT_TAG | (plan.last_val as u32 as u64);
    if let Some(up_idx) = plan.upval_idx {
        let act_off = crate::vm::host_api::JIT_ACT_UPVALS_OFFSET as i32;
        dynasm!(ops
            ; mov rax, [rdi + act_off]
            ; test rax, rax
            ; jz => fall
        );
        if proto_upvals_vals {
            super::emit_misc::emit_load_upval_val(ops, 0, up_idx, 0);
        } else {
            let mirror_off = crate::vm::host_api::JIT_CELL_MIRROR_RAW_OFFSET as i32;
            super::emit_misc::emit_load_upval_cell(ops, 0, proto_upvals, up_idx, 1);
            dynasm!(ops
                ; mov r11, [rdi + mirror_off]
                ; mov rax, [r11 + rcx * 8]
            );
        }
    } else {
        dynasm!(ops
            ; mov rax, [r12 + (plan.global_idx as i32) * 8]
        );
    }
    dynasm!(ops
        ; mov r10, QWORD obj_bits as i64
        ; cmp rax, r10
        ; jne => fall
        ; mov r11, [rdi + crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32]
        ; cmp DWORD [r11 + (plan.enum_obj_idx as i32) * 4], plan.enum_obj_ver as i32
        ; jne => fall
        ; mov rax, [rbx + dreg(plan.x)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, INT_TAG_HI as i32
        ; jne => fall
        ; mov edx, eax
        ; sub edx, plan.min_val
        ; cmp edx, span
        ; ja => no_match
    );
    if let Some(u_reg) = plan.u_reg {
        dynasm!(ops
            ; mov r11, QWORD obj_bits as i64
            ; mov [rbx + dreg(u_reg)], r11
        );
    }
    dynasm!(ops
        ; mov [rbx + dreg(plan.c_reg)], rax
        ; mov r11, QWORD (BOOL_TAG | 1) as i64
        ; mov [rbx + dreg(plan.t_reg)], r11
        ; lea r10, [=> jtab]
        ; lea rax, [r10 + rdx * 8]
        ;; crate::codegen::mark_body(ops)
        ; jmp rax
        ; => no_match
    );
    if let Some(u_reg) = plan.u_reg {
        dynasm!(ops
            ; mov r10, QWORD obj_bits as i64
            ; mov [rbx + dreg(u_reg)], r10
        );
    }
    dynasm!(ops
        ; mov r10, QWORD last_bits as i64
        ; mov [rbx + dreg(plan.c_reg)], r10
        ; mov r10, QWORD BOOL_TAG as i64
        ; mov [rbx + dreg(plan.t_reg)], r10
        ; jmp => after_label
        ; => fall
    );
}

/// What an op does to the registers `FloatCache` holds.
#[derive(Clone, Copy)]
pub(crate) enum FcEffect {
    /// Writes no register.
    None,
    /// Writes only this register.
    Write(u16),
    /// May write others (calls, multi-result ops, windows): forget everything.
    Clear,
}

/// `FcEffect` of one op. Only ops known to write their `dst` alone (or
/// nothing) are listed; everything else clears the cache.
fn fc_effect(instr: &Instr) -> FcEffect {
    match *instr {
        Instr::Add { dst, .. }
        | Instr::Sub { dst, .. }
        | Instr::Mul { dst, .. }
        | Instr::Div { dst, .. }
        | Instr::Mod { dst, .. }
        | Instr::AddInt { dst, .. }
        | Instr::Neg { dst, .. }
        | Instr::Not { dst, .. }
        | Instr::Lt { dst, .. }
        | Instr::Le { dst, .. }
        | Instr::Gt { dst, .. }
        | Instr::Ge { dst, .. }
        | Instr::Eq { dst, .. }
        | Instr::Ne { dst, .. }
        | Instr::LoadInt { dst, .. }
        | Instr::LoadConst { dst, .. }
        | Instr::Move { dst, .. }
        | Instr::GetProp { dst, .. }
        | Instr::GetIndex { dst, .. }
        | Instr::LoadGlobal { dst, .. }
        | Instr::MathOp { dst, .. }
        | Instr::TypeOf { dst, .. }
        | Instr::TypeOfIs { dst, .. }
        | Instr::TypeOfSame { dst, .. } => FcEffect::Write(dst),
        Instr::SetProp { .. }
        | Instr::SetIndex { .. }
        | Instr::StoreGlobal { .. }
        | Instr::StoreGlobalStrict { .. }
        | Instr::Jump { .. }
        | Instr::JumpIfFalse { .. }
        | Instr::JumpIfTrue { .. }
        | Instr::JumpIfNotLt { .. }
        | Instr::JumpIfNotLe { .. } => FcEffect::None,
        _ => FcEffect::Clear,
    }
}

/// The arithmetic ops Tier C may compile as one double operation once
/// feedback says so (`float_op_plan`): every `Add`, `Sub`,
/// `Mul` and `Div` but a truncation-only one (its Int path wraps), in a body
/// that is not metered, not Python, and whose registers nothing but its own
/// ops can write (no direct eval, `with`, eval scope or mapped `arguments`).
/// None under `ZIPP_NO_FLOAT_CACHE=1`.
pub(crate) fn float_op_candidates(proto: &FuncProto, trunc_arith: &[bool], metered: bool) -> Vec<bool> {
    let code = &proto.code;
    let mut out = vec![false; code.len()];
    if metered
        || !crate::codegen::float_cache_enabled()
        || proto.arguments_reg.is_some()
        || !proto.eval_sites.is_empty()
        || has_py_ops(code)
        || code.iter().any(|i| {
            matches!(
                i,
                Instr::DirectEval { .. }
                    | Instr::EvalScopeHas { .. }
                    | Instr::EvalScopeSet { .. }
                    | Instr::WithHas { .. }
                    | Instr::WithGet { .. }
                    | Instr::WithSet { .. }
            )
        })
    {
        return out;
    }
    for (ip, instr) in code.iter().enumerate() {
        out[ip] = !trunc_arith.get(ip).copied().unwrap_or(true)
            && matches!(
                instr,
                Instr::Add { .. } | Instr::Sub { .. } | Instr::Mul { .. } | Instr::Div { .. }
            );
    }
    out
}

/// The candidates (`float_op_candidates`) Tier C compiles as one double
/// operation: an `Add`, `Sub` or `Mul` whose compiled generic form has
/// computed on a double (`ArithFb`), and every `Div` (whose only path is the
/// double one anyway) once the body has one of the others; not one whose
/// double-only form met a non-number in an earlier compile
/// (`Jit::note_float_bail`). Such an op takes Int operands as their doubles,
/// so two Ints give a double where the generic op's Int path gave an Int:
/// the same number.
pub(crate) fn float_op_plan(code: &[Instr], cands: &[bool], arith_fb: Option<&[u8]>) -> Vec<bool> {
    let mut out = vec![false; code.len()];
    let Some(fb) = arith_fb.filter(|fb| fb.len() == code.len()) else {
        return out;
    };
    let double = crate::codegen::ARITH_FB_DOUBLE;
    let other = crate::codegen::ARITH_FB_OTHER;
    let mut marked = false;
    for (ip, instr) in code.iter().enumerate() {
        if !cands.get(ip).copied().unwrap_or(false) || fb[ip] & other != 0 {
            continue;
        }
        let float = !matches!(instr, Instr::Div { .. }) && fb[ip] & double != 0;
        marked |= float;
        out[ip] = float || matches!(instr, Instr::Div { .. });
    }
    if !marked {
        out.fill(false);
    }
    out
}

/// The xmm register holding `reg`'s numeric value for a double-only op: its
/// `FloatCache` register, else `scratch` (0 or 1) loaded as a number (an Int
/// as its double; anything else jumps to `bail`), copied into a cache slot
/// when the body has one to give (not `keep`, an operand the op still reads).
fn float_operand(
    ops: &mut crate::codegen::X64Asm,
    fc: &mut FloatCache,
    reg: u16,
    scratch: u8,
    keep: Option<u8>,
    bail: dynasmrt::DynamicLabel,
) -> u8 {
    if let Some(x) = fc.find(reg) {
        return x;
    }
    load_num_xmm(ops, reg, scratch, bail);
    match fc.claim(reg, keep) {
        Some(x) => {
            dynasm!(ops ; movapd Rx(x), Rx(scratch));
            x
        }
        None => scratch,
    }
}

/// `regs[dst] = regs[a] <op> regs[b]` as one double operation (see
/// `float_op_plan`), its operands from `FloatCache` where it holds them
/// (`float_operand`); the result stored as a double, as the generic op's
/// double path stores it, and cached. An operand that is not a number bails
/// at `ip` after `jit_float_bail` has marked the op and evicted the body, so
/// the next compile makes it generic.
#[allow(clippy::too_many_arguments)]
fn emit_float_binop(
    ops: &mut crate::codegen::X64Asm,
    fc: &mut FloatCache,
    func_id: u32,
    ip: usize,
    epilogue: dynasmrt::DynamicLabel,
    dst: u16,
    a: u16,
    b: u16,
    op: DOp,
) {
    let bail = ops.new_dynamic_label();
    let done = ops.new_dynamic_label();
    let xa = float_operand(ops, fc, a, 0, None, bail);
    let xb = float_operand(ops, fc, b, 1, Some(xa), bail);
    if xa != 0 {
        dynasm!(ops ; movapd xmm0, Rx(xa));
    }
    match op {
        DOp::Add => dynasm!(ops ; addsd xmm0, Rx(xb)),
        DOp::Sub => dynasm!(ops ; subsd xmm0, Rx(xb)),
        DOp::Mul => dynasm!(ops ; mulsd xmm0, Rx(xb)),
        DOp::Div => dynasm!(ops ; divsd xmm0, Rx(xb)),
    }
    store_xmm(ops, dst);
    if let Some(xd) = fc.claim(dst, None) {
        dynasm!(ops ; movapd Rx(xd), xmm0);
    }
    dynasm!(ops
        ; jmp => done
        ; => bail
        ; mov rcx, rdi
        ; mov edx, func_id as i32
        ; mov r8d, ip as i32
        ; mov rax, QWORD crate::vm::jit_float_bail as *const () as i64
        ; call rax
        ; mov DWORD [rsi], ip as i32
        ; jmp => epilogue
        ; => done
    );
}

/// `regs[dst] = Math.sqrt(regs[arg])` in a body with double-only ops, after
/// the caller's identity guard: the argument as `float_operand` gives it
/// (anything but a number bails), the root stored as a double, as `sqrtsd`
/// gives it, and cached. The generic arm's `emit_box_num` would make an
/// integral root an Int: the same number.
fn emit_float_unary_sqrt(
    ops: &mut crate::codegen::X64Asm,
    fc: &mut FloatCache,
    dst: u16,
    arg: u16,
    bail: dynasmrt::DynamicLabel,
) {
    let xa = float_operand(ops, fc, arg, 0, None, bail);
    dynasm!(ops ; sqrtsd xmm0, Rx(xa));
    store_xmm(ops, dst);
    if let Some(xd) = fc.claim(dst, None) {
        dynasm!(ops ; movapd Rx(xd), xmm0);
    }
}

/// The known-shape lane of a `GetProp` (`PropShapePlan`): a receiver whose
/// live shape mirror is `shape` has the key as own data in `slot`, read from
/// the live vals mirror, and the op is done (`done`). It is one way of the
/// shape-way probe (`emit_ic_probe`) with its pattern known when compiling,
/// on the same soundness: a mirror refreshed after the map's last
/// version-bumping mutation, one key sequence and its attributes per shape.
/// Anything else falls through with the receiver's bits in rax, as the
/// probe after it expects.
///
/// With the receiver cache (`RecvCache`): a hit keeps the vals base in the
/// frame slot at `est`, and a miss zeroes every slot in `zero` (`est`'s
/// among them) before the probe and helpers, which may run user code.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_prop_shape_get(
    ops: &mut crate::codegen::X64Asm,
    obj: u16,
    dst: u16,
    shape: u32,
    slot: u32,
    done: dynasmrt::DynamicLabel,
    est: Option<i32>,
    zero: &[i32],
) {
    let miss = ops.new_dynamic_label();
    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
    let hot_vals = crate::vm::host_api::JIT_HOT_VALS_OFF as i32;
    dynasm!(ops
        ; mov rax, [rbx + dreg(obj)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, 0x7FFD                    // a heap value
        ; jne => miss
        ; mov ecx, eax
        ; mov r9, [rdi + hot_off]
        ; lea r9, [r9 + rcx*8]
        ; cmp DWORD [r9 + rcx*8], shape as i32 // live mirror shape (idx*16)
        ; jne => miss
        ; mov r9, [r9 + rcx*8 + hot_vals]      // live vals base
    );
    if let Some(off) = est {
        dynasm!(ops ; mov [rsp + off], r9);
    }
    dynasm!(ops
        ; mov r10, [r9 + (slot as i32) * 8]
        ; mov [rbx + dreg(dst)], r10
        ; jmp => done
        ; => miss
    );
    emit_recv_cache_zero(ops, zero);
}

/// The known-shape lane of a `SetProp` (`PropShapePlan`, a slot a write
/// proved writable at `shape`): the store, then the nursery barrier for a
/// heap value as the shape-way store does it (`emit_heap_store_barrier`).
/// Anything else falls through with the receiver's bits in rax. `est` and
/// `zero` as `emit_prop_shape_get`'s.
#[allow(clippy::too_many_arguments)]
fn emit_prop_shape_set(
    ops: &mut crate::codegen::X64Asm,
    obj: u16,
    val: u16,
    shape: u32,
    slot: u32,
    gen_lane: bool,
    done: dynasmrt::DynamicLabel,
    est: Option<i32>,
    zero: &[i32],
) {
    let miss = ops.new_dynamic_label();
    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
    let hot_vals = crate::vm::host_api::JIT_HOT_VALS_OFF as i32;
    dynasm!(ops
        ; mov rax, [rbx + dreg(obj)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, 0x7FFD
        ; jne => miss
        ; mov ecx, eax
        ; mov r9, [rdi + hot_off]
        ; lea r9, [r9 + rcx*8]
        ; cmp DWORD [r9 + rcx*8], shape as i32
        ; jne => miss
        ; mov r9, [r9 + rcx*8 + hot_vals]
    );
    if let Some(off) = est {
        dynasm!(ops ; mov [rsp + off], r9);
    }
    dynasm!(ops
        ; mov r10, [rbx + dreg(val)]
        ; mov [r9 + (slot as i32) * 8], r10   // COMMIT
        ; shr r10, 48
        ; cmp r10d, 0x7FFD                    // a primitive needs no barrier
        ; jne => done
        ; mov edx, eax                        // holder heap idx
        ; mov r8, [rbx + dreg(val)]
    );
    super::emit_heap_store_barrier(ops, gen_lane, done);
    dynasm!(ops ; => miss);
    emit_recv_cache_zero(ops, zero);
}

/// Tier C's class-method lane of a `GetProp` (`ClassReadPlan`): a receiver
/// whose mirror has the lane's shape and names its class
/// (`FID_MIRROR_CLASS`), with the class at the version and
/// `class_proto_epoch` the read resolved under, reads the method the
/// interpreter's cache found, and the op is done (`done`). The guards are
/// the interpreter's `ClassMethod` hit's (`ic_get_prop` way 0) and the
/// class-read memo's (`jit_class_read_hit`), whose method value they keep
/// alive as the class's chain does: a changed member bumps the version or
/// the epoch. Anything else falls through with the receiver's bits in rax.
pub(crate) fn emit_class_read_get(
    ops: &mut crate::codegen::X64Asm,
    obj: u16,
    dst: u16,
    lane: &crate::codegen::ClassReadLane,
    done: dynasmrt::DynamicLabel,
) {
    let miss = ops.new_dynamic_label();
    emit_class_read_guard(ops, obj, lane, miss);
    dynasm!(ops
        ; mov r10, QWORD lane.value as i64
        ; mov [rbx + dreg(dst)], r10
        ; jmp => done
        ; => miss
    );
}

/// The guards of the class-method lane (`emit_class_read_get`) for the
/// receiver in `obj`: anything but a receiver of the lane's shape and class,
/// with the class at the lane's version and epoch, jumps to `miss` with the
/// receiver's bits in rax. Clobbers rcx, r10 and r11.
pub(crate) fn emit_class_read_guard(
    ops: &mut crate::codegen::X64Asm,
    obj: u16,
    lane: &crate::codegen::ClassReadLane,
    miss: dynasmrt::DynamicLabel,
) {
    dynasm!(ops ; mov rax, [rbx + dreg(obj)]);
    emit_class_guard(ops, 0, lane.recv_shape, lane.class, lane.ver, Some(lane.epoch), miss);
}

/// Shared class-method proof for windowed and register-resident receivers.
/// Only a clean parentless class can omit the global epoch. Its version
/// covers all member mutations (`Vm::note_class_member_change`).
/// HotMirror starts with adjacent shape and fid words (layout checked in
/// host_api), so one x86-64 comparison proves both the absence of an own
/// shadow and the receiver's class. On success [r11 + rcx*8] still names
/// the mirror for a following slot load. Only rcx, r10 and r11 are scratch.
pub(crate) fn emit_class_guard(
    ops: &mut crate::codegen::X64Asm,
    ro: u8,
    shape: u32,
    class: u32,
    ver: u32,
    epoch: Option<u32>,
    miss: dynasmrt::DynamicLabel,
) {
    debug_assert!(!matches!(ro, 1 | 10 | 11));
    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
    let versions_raw = crate::vm::host_api::JIT_VERSIONS_RAW_OFFSET as i32;
    let epoch_off = crate::vm::host_api::JIT_CLASS_PROTO_EPOCH_OFFSET as i32;
    let packed = u64::from(shape) | (u64::from(crate::heap::class_mirror_fid(class)) << 32);
    let Ok(class_off) = i32::try_from(u64::from(class) * 4) else {
        dynasm!(ops ; jmp => miss);
        return;
    };
    dynasm!(ops
        ; mov r10, Rq(ro)
        ; shr r10, 48
        ; cmp r10d, TAG_HEAP_HI as i32
        ; jne => miss
        ; mov ecx, Rd(ro)
        ; mov r11, [rdi + hot_off]
        ; lea r11, [r11 + rcx*8]
        ; mov r10, QWORD packed as i64
        ; cmp [r11 + rcx*8], r10
        ; jne => miss
        ; mov r10, [rdi + versions_raw]
        ; cmp DWORD [r10 + class_off], ver as i32
        ; jne => miss
    );
    if let Some(epoch) = epoch {
        dynasm!(ops
            ; cmp DWORD [rdi + epoch_off], epoch as i32
            ; jne => miss
        );
    }
}

/// Inline stamped prototype-method read guard for ES5 `Foo.prototype.m()`
/// calls: proves a plain shaped receiver matches one of `lane.recv_shapes`
/// (so has no own shadowing property), carries `FID_MIRROR_NONE`, has
/// `proto_of[idx] == lane.first_bits`, `heap.chain_epoch == lane.chain_epoch`,
/// and loads the LIVE method Value directly from `lane.holder_slot_addr` into
/// `rax` (valid for both shaped and dictionary-mode prototype holders while
/// `chain_epoch` stands still). On any mismatch, jumps to `miss`. Clobbers
/// rax, rcx, rdx, r8, r9, r10, r11.
pub(crate) fn emit_proto_read_guard(
    ops: &mut crate::codegen::X64Asm,
    obj: u16,
    lane: &crate::codegen::ProtoReadLane,
    miss: dynasmrt::DynamicLabel,
) {
    let hot_off = crate::vm::host_api::JIT_HOT_MIRROR_RAW_OFFSET as i32;
    let fid_off = crate::vm::host_api::JIT_HOT_FID_OFF as i32;
    let chain_epoch_off = crate::vm::host_api::JIT_CHAIN_EPOCH_OFFSET as i32;
    let proto_raw = crate::vm::host_api::JIT_PROTO_RAW_OFFSET as i32;
    let proto_len = crate::vm::host_api::JIT_PROTO_LEN_OFFSET as i32;
    let n_shapes = (lane.n_shapes as usize).clamp(1, 8);
    let n_first = (lane.n_first as usize).clamp(1, 8);
    dynasm!(ops
        ; mov rax, [rbx + dreg(obj)]
        ; mov r10, rax
        ; shr r10, 48
        ; cmp r10d, 0x7FFD                    // a heap value
        ; jne => miss
        ; mov ecx, eax                        // heap idx (zero-extended)
        ; mov r11, [rdi + hot_off]
        ; lea r9, [r11 + rcx*8]
    );
    if n_shapes == 1 {
        dynasm!(ops
            ; cmp DWORD [r9 + rcx*8], lane.recv_shapes[0] as i32
            ; jne => miss
        );
    } else {
        let shape_ok = ops.new_dynamic_label();
        dynasm!(ops ; mov edx, DWORD [r9 + rcx*8]);
        for &sh in &lane.recv_shapes[..n_shapes] {
            dynasm!(ops
                ; cmp edx, sh as i32
                ; je => shape_ok
            );
        }
        dynasm!(ops
            ; jmp => miss
            ; => shape_ok
        );
    }
    dynasm!(ops
        ; cmp DWORD [r9 + rcx*8 + fid_off], crate::heap::FID_MIRROR_NONE as i32
        ; jne => miss
        ; cmp DWORD [rdi + chain_epoch_off], lane.chain_epoch as i32
        ; jne => miss
        ; cmp rcx, [rdi + proto_len]
        ; jae => miss
        ; mov r8, [rdi + proto_raw]
        ; mov r8, [r8 + rcx*8]                // proto_of[idx]
    );
    if n_first == 1 {
        dynasm!(ops
            ; mov r10, QWORD lane.first_bits[0] as i64
            ; cmp r8, r10
            ; jne => miss
        );
    } else {
        let first_ok = ops.new_dynamic_label();
        for &fb in &lane.first_bits[..n_first] {
            dynasm!(ops
                ; mov r10, QWORD fb as i64
                ; cmp r8, r10
                ; je => first_ok
            );
        }
        dynasm!(ops
            ; jmp => miss
            ; => first_ok
        );
    }
    dynasm!(ops
        ; mov r8, QWORD lane.holder_slot_addr as i64
        ; mov rax, [r8]
    );
}

/// Go on at the ip in eax, which a `JumpFinally`'s or an `EndFinally`'s
/// routing returned: the label of whichever of `landings` it is (every
/// `break`/`continue` target and `finally` entry of the body), else the
/// interpreter, at that ip (the routing is done; it must not run again).
fn emit_ip_dispatch(
    ops: &mut crate::codegen::X64Asm,
    labels: &[dynasmrt::DynamicLabel],
    landings: &[u32],
    epilogue: dynasmrt::DynamicLabel,
) {
    for &l in landings {
        dynasm!(ops
            ; cmp eax, l as i32
            ; je => labels[l as usize]
        );
    }
    dynasm!(ops
        ; mov DWORD [rsi], eax
        ; jmp => epilogue
    );
}

/// Zero the receiver-cache slots at `offs` (`RecvCache`): on a lane's miss
/// path, before code that may run user code or change a map.
fn emit_recv_cache_zero(ops: &mut crate::codegen::X64Asm, offs: &[i32]) {
    for &off in offs {
        dynasm!(ops ; mov QWORD [rsp + off], 0);
    }
}

/// A known-shape `GetProp` through the receiver cache (`RecvCache`): the
/// value at `slot` of the vals base in the frame slot at `off`, and the op is
/// done; a zeroed slot falls through to the full lane.
fn emit_recv_cached_get(
    ops: &mut crate::codegen::X64Asm,
    off: i32,
    dst: u16,
    slot: u32,
    done: dynasmrt::DynamicLabel,
) {
    let full = ops.new_dynamic_label();
    dynasm!(ops
        ; mov r9, [rsp + off]
        ; test r9, r9
        ; jz => full
        ; mov r10, [r9 + (slot as i32) * 8]
        ; mov [rbx + dreg(dst)], r10
        ; jmp => done
        ; => full
    );
}

/// A known-shape `SetProp` through the receiver cache (`RecvCache`), the
/// store and barrier as `emit_prop_shape_set`'s; a zeroed slot falls through
/// to the full lane.
fn emit_recv_cached_set(
    ops: &mut crate::codegen::X64Asm,
    off: i32,
    obj: u16,
    val: u16,
    slot: u32,
    gen_lane: bool,
    done: dynasmrt::DynamicLabel,
) {
    let full = ops.new_dynamic_label();
    dynasm!(ops
        ; mov r9, [rsp + off]
        ; test r9, r9
        ; jz => full
        ; mov r10, [rbx + dreg(val)]
        ; mov [r9 + (slot as i32) * 8], r10   // COMMIT
        ; shr r10, 48
        ; cmp r10d, 0x7FFD                    // a primitive needs no barrier
        ; jne => done
        ; mov edx, [rbx + dreg(obj)]          // holder heap idx (low 32)
        ; mov r8, [rbx + dreg(val)]
    );
    super::emit_heap_store_barrier(ops, gen_lane, done);
    dynasm!(ops ; => full);
}

env_off_switch! {
    /// Read the string mirrors even for permanently pinned ASCII characters.
    fn coll_ascii_key_enabled() = "ZIPP_NO_COLL_ASCII_KEY"
}

/// Shared zero-FFI 2-way memo probe stub for proved `Map.get`/`Map.has`/`Set.has`
/// lookups (`<stub:coll_lookup>`).
///
/// Calling convention (matches `emit_coll_lookup_proved`'s call site):
/// - `rdi`: `*mut Vm` (preserved)
/// - `rdx`: `recv_bits` (proven `Map` for op 0/1 or `Set` for op 2; preserved on miss)
/// - `r8`:  `key_bits` (preserved on miss)
/// - `r9d`: `op` (`0` = Map.get, `1` = Map.has, `2` = Set.has; preserved on miss)
/// - Returns `rax = Value` bits on hit, or tail-jumps to `jit_coll_lookup_direct`
///   with Win64 `(rcx=rdi, rdx, r8, r9d)` intact on miss.
fn emit_coll_lookup_stub(
    ops: &mut crate::codegen::X64Asm,
    stub: dynasmrt::DynamicLabel,
    coll_lookup_direct: usize,
) {
    use crate::vm::host_api::{
        JIT_COLL_LOOKUP_MEMO_RAW_OFFSET, JIT_HOT_FID_OFF, JIT_HOT_MIRROR_LEN_OFFSET,
        JIT_HOT_MIRROR_RAW_OFFSET, JIT_HOT_VALS_OFF, JIT_THIS_MIRROR_RAW_OFFSET,
        JIT_UPVALS_MIRROR_RAW_OFFSET, JIT_VERSIONS_RAW_OFFSET,
    };
    let slow = ops.new_dynamic_label();
    let long_str_memo = crate::vm::coll_memo_str_long_enabled();
    let trim = crate::codegen::opt::stub_micro_trim_enabled();
    dynasm!(ops
        ; => stub
        ; cmp edx, 0x4000_0000
        ; jae => slow
    );
    if trim {
        // Compute the receiver half independently of the key mirror loads.
        // r9 packs (coll_op, coll_ver), little-endian. Its bottom two bits
        // still carry the original op on every miss, including key declines.
        dynasm!(ops
            ; mov eax, edx
            ; lea r9d, [r9 + rax * 4]
            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov r10d, DWORD [r10 + rax * 4]
            ; imul eax, r9d, 0x9E37_79B1u32 as i32
            ; shl r10, 32
            ; or r9, r10
        );
    }
    dynasm!(ops
        ; mov rcx, r8
        ; shr rcx, 48
        ; cmp ecx, TAG_HEAP_HI as i32
        ; jne > not_heap
        ; mov ecx, r8d
    );
    if coll_ascii_key_enabled() {
        // Slots below INTERN_EMPTY permanently hold their own ASCII byte.
        // Form exactly the packed key and length that the three mirrors
        // would supply. Keep r8 intact for a miss, including NUL.
        dynasm!(ops
            ; cmp ecx, crate::heap::INTERN_EMPTY as i32
            ; jae BYTE > ordinary_key
            ; mov r11d, ecx
            ; bts r11, 63
            ; mov ecx, 1
            ; jmp > have_key
            ; ordinary_key:
        );
    }
    dynasm!(ops
        ; cmp ecx, DWORD [rdi + JIT_HOT_MIRROR_LEN_OFFSET as i32]
        ; jae => slow
        ; mov r10, [rdi + JIT_HOT_MIRROR_RAW_OFFSET as i32]
        // The doubled index is independent of the 16-byte mirror base load.
        ; lea r11, [rcx + rcx]
        ; cmp DWORD [BYTE r10 + r11 * 8 + JIT_HOT_FID_OFF as i8], crate::heap::FID_MIRROR_STR as i32
        ; jne > try_obj_key
        ; mov r10, [rdi + JIT_UPVALS_MIRROR_RAW_OFFSET as i32]
        ; mov r11, [r10 + rcx * 8]
        ; test r11, r11
        ; jns > try_long_str
        ; mov r10, [rdi + JIT_THIS_MIRROR_RAW_OFFSET as i32]
        ; mov rcx, [r10 + rcx * 8]
        ; jmp > have_key
        ; try_long_str:
    );
    if long_str_memo {
        // Frozen `>8B` / non-ASCII flat `HeapObj::Str`: `key_a = key_bits`
        // (bit 63 = 0), `key_b = version | (1 << 32)` (disjoint from packed
        // ASCII `key_a` bit 63 = 1 and `Object`/`Int` `key_b = 0`, Step 39C).
        dynasm!(ops
            ; mov r10, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov ecx, DWORD [r10 + rcx * 4]
            ; bts rcx, 32
            ; mov r11, r8
            ; jmp > have_key
        );
    } else {
        dynasm!(ops ; jmp => slow);
    }
    dynasm!(ops
        ; not_heap:
        ; cmp ecx, INT_TAG_HI as i32
        ; jne => slow
        ; jmp BYTE > raw_key
        ; try_obj_key:
        ; cmp QWORD [BYTE r10 + r11 * 8 + JIT_HOT_VALS_OFF as i8], 0
        ; je => slow
        ; raw_key:
        ; mov r11, r8
        ; xor ecx, ecx
        ; have_key:
    );
    if trim {
        dynasm!(ops
            ; mov r10, r11
            ; shr r10, 32
            ; xor r10d, r11d
            ; imul r10d, r10d, 0xC2B2_AE35u32 as i32
            ; xor eax, r10d
            ; shr eax, 21
            ; shl eax, 6
            ; mov r10, [rdi + JIT_COLL_LOOKUP_MEMO_RAW_OFFSET as i32]
            ; test r10, r10
            ; jz BYTE => slow
            ; add r10, rax
            ; cmp QWORD [r10], r9
            ; jne BYTE > try_way1
            ; cmp QWORD [r10 + 8], r11
            ; jne BYTE > try_way1
            ; cmp QWORD [r10 + 16], rcx
            ; jne BYTE > try_way1
            ; way_hit:
            ; mov rax, [r10 + 24]
            ; ret
            ; try_way1:
            ; add r10, BYTE 32
            ; cmp QWORD [r10], r9
            ; jne BYTE => slow
            ; cmp QWORD [r10 + 8], r11
            ; jne BYTE => slow
            ; cmp QWORD [r10 + 16], rcx
            ; je BYTE < way_hit
            ; => slow
            ; and r9d, BYTE 3
            ; mov rcx, rdi
            ; mov rax, QWORD coll_lookup_direct as i64
            ; jmp rax
        );
    } else {
        dynasm!(ops
            ; mov eax, edx
            ; shl eax, 2
            ; or eax, r9d
            ; imul eax, eax, 0x9E37_79B1u32 as i32
            ; mov r10, r11
            ; shr r10, 32
            ; xor r10d, r11d
            ; imul r10d, r10d, 0xC2B2_AE35u32 as i32
            ; xor eax, r10d
            ; shr eax, 21
            ; shl rax, 6
            ; mov r10, [rdi + JIT_COLL_LOOKUP_MEMO_RAW_OFFSET as i32]
            ; test r10, r10
            ; jz => slow
            ; add r10, rax
            ; mov eax, edx
            ; shl eax, 2
            ; or eax, r9d
            ; cmp DWORD [r10], eax
            ; jne > try_way1
            ; cmp QWORD [r10 + 8], r11
            ; jne > try_way1
            ; cmp QWORD [r10 + 16], rcx
            ; je > way_hit
            ; try_way1:
            ; add r10, 32
            ; cmp DWORD [r10], eax
            ; jne => slow
            ; cmp QWORD [r10 + 8], r11
            ; jne => slow
            ; cmp QWORD [r10 + 16], rcx
            ; jne => slow
            ; way_hit:
            ; mov ecx, edx
            ; mov r11, [rdi + JIT_VERSIONS_RAW_OFFSET as i32]
            ; mov eax, DWORD [r11 + rcx * 4]
            ; cmp DWORD [r10 + 4], eax
            ; jne => slow
            ; mov rax, [r10 + 24]
            ; ret
            ; => slow
            ; mov rcx, rdi
            ; mov rax, QWORD coll_lookup_direct as i64
            ; jmp rax
        );
    }
}

/// Whether `ZIPP_PERF_MAP=ops` (Linux) or `ZIPP_PROF_PC_CODE` (the sampler's
/// code dump) asks for per-op offsets (`write_op_offsets`).
pub(crate) fn perf_map_ops() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        (cfg!(target_os = "linux") && crate::env_var_os("ZIPP_PERF_MAP").is_some_and(|v| v == "ops"))
            || crate::env_var_os("ZIPP_PROF_PC_CODE").is_some()
    })
}

/// Append `func_id body_start ip offset op` lines for one Tier C body to
/// `/tmp/zipp-ops-<pid>.txt`, or to `ops.txt` in `ZIPP_PROF_PC_CODE`'s
/// directory.
pub(crate) fn write_op_offsets(func_id: u32, start: u64, code: &[Instr], offsets: &[(usize, usize)]) {
    use std::io::Write;
    if let Some(mut f) = op_offsets_file() {
        for &(ip, off) in offsets {
            let op = format!("{:?}", code[ip]);
            let name = op.split([' ', '{', '(']).next().unwrap_or("");
            let _ = writeln!(f, "{func_id} {start:x} {ip} {off:x} {name}");
        }
    }
}

/// As `write_op_offsets`, a Tier O body's ops, already named. They are not
/// bytecodes: the `ip` column holds their order.
pub(crate) fn write_op_names(func_id: u32, start: u64, ops: &[(usize, String)]) {
    use std::io::Write;
    if let Some(mut f) = op_offsets_file() {
        for (k, (off, name)) in ops.iter().enumerate() {
            let _ = writeln!(f, "{func_id} {start:x} {k} {off:x} {name}");
        }
    }
}

fn op_offsets_file() -> Option<std::io::BufWriter<std::fs::File>> {
    let path = match crate::env_var_os("ZIPP_PROF_PC_CODE") {
        Some(dir) => std::path::PathBuf::from(dir).join("ops.txt"),
        None => std::path::PathBuf::from(format!("/tmp/zipp-ops-{}.txt", std::process::id())),
    };
    std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(std::io::BufWriter::new)
}
