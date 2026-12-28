//! Tier O SSA optimizations: natural-loop LICM and dominance-based GVN.
//!
//! Runs between `build::build` and `alloc::allocate` on the SSA `Func`:
//! 1. **Natural-loop LICM**: hoists loop-invariant pure ops and pure deopting
//!    guards/loads (`LoadGlobal`, `GuardConstObj`, `GuardClass`, `GuardFid`,
//!    `ShapeVals`, `LoadSlot`, `ClassConst`, `MathGuard`, `TaggedToF64`,
//!    `TaggedToI32`, `F64ToI32`) from always-executed loop blocks into the loop
//!    preheader (splitting a preheader when needed). Hoisted guards deopt at
//!    the loop header's entry `FrameState` (with header phis substituted by
//!    their preheader inputs, preserving `why` for deopt feedback) so even
//!    0-iteration loops preserve exact JS semantics.
//! 2. **Dominator-tree GVN**: eliminates redundant pure conversions, atomicity
//!    checks, guards, shape checks, global loads, and slot loads across
//!    dominated blocks whenever no intervening CFG path invalidates them.

use rustc_hash::{FxHashMap, FxHashSet};

use super::build::{Block, CallLane, Cmp, FrameState, Func, Inst, Op, PropSlow, RegExpExecMode, Rep, Term, B, V};
#[cfg(not(feature = "safe-sandbox"))]
use super::build::{VirtMake, VirtObj};
use crate::value::Value;

/// Run trivial-phi elimination, short-circuit threading, dominance-based GVN
/// (including dominated `GetPropShape`/`SetPropShape` lowering), natural-loop
/// LICM, and pure DCE in place on `f`.
pub(crate) fn optimize(f: &mut Func, generic: Option<&FxHashSet<u32>>) {
    if f.blocks.is_empty() || f.insts.len() < 2 {
        return;
    }
    simplify_phis(f);
    let merged = merge_single_pred_jumps(f);
    let threaded = thread_short_circuit(f);
    // Propagating branch-known booleans into dominated uses and FrameStates
    // frees inlined-predicate return phis (e.g. `isParent(node)`,
    // `isElement(node)`) so a second `thread_short_circuit` can thread their
    // false arms directly out of the merge block before `fold_implied_branches`.
    // Gate on inlined bodies or first-pass CFG simplification so large non-inlined
    // functions do not pay redundant compile-time passes.
    if f.inlined != 0 || merged || threaded {
        fold_branch_bool_uses(f);
        dce_pure(f);
        merge_single_pred_jumps(f);
        thread_short_circuit(f);
    }
    simplify_phis(f);
    if dispatch_field_reuse_enabled() {
        guard_dispatch_reads(f, generic);
    }
    let lowered = dom_gvn(f, false);
    if lowered {
        dom_gvn(f, false);
    }
    if fold_implied_branches(f) {
        simplify_phis(f);
    }
    try_shape_cse(f);
    let empty_virts = EntryVirts::default();
    licm(f, &empty_virts, generic);
    hoist_d3_targets(f);
    hoist_strict_eq_identity(f);
    if let Some(entry_virts) = scalarize_local_closures_and_cells(f) {
        licm(f, &entry_virts, generic);
        for blk in &mut f.blocks {
            blk.entry_state = None;
        }
        simplify_phis(f);
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        local_array_lists(f, generic);
        // Once an object is not made, what was in it may not be either.
        let passes = (0..4).take_while(|_| scalarize_local_objects(f)).count();
        if passes != 0 {
            // A loop that makes nothing may let its guards out.
            licm(f, &empty_virts, generic);
        }
    }
    if super::opt_array_length_reuse_enabled() {
        guard_repeated_length_reads(f, generic);
    }
    // A class test proves its receiver's shape only on the success edge.
    // Introduce dependent HotVals after LICM so it cannot lift the raw
    // pointer above that branch.
    dom_gvn(f, true);
    simplify_phis(f);
    if implied_struct_branch_enabled() && fold_implied_branches(f) {
        simplify_phis(f);
    }
    fold_branch_bool_uses(f);
    simplify_phis(f);
    specialize_singleton_array_phi(f);
    fuse_get_index_f64(f);
    if super::opt_local_closure_sroa_enabled() {
        fuse_get_index_i32(f);
    }
    if super::opt_narrow_i32_phis_enabled() {
        narrow_f64_i32_phis(f);
        narrow_tagged_i32_loop_phis(f);
    }
    if super::opt_ushr_i32_enabled() {
        simplify_ushr_and_i32_bits(f);
    }
    if super::opt_counted_add_wrap_enabled() {
        relax_counted_add_wrap(f);
    }
    dce_pure(f);
    hoist_commit_tail_guards(f);
    if super::opt_branch_fuse_const_enabled() {
        merge_empty_jump_trampolines_and_sink_consts(f);
    }
    if super::opt_const_key_no_ta_enabled() && f.ta_records > 0 {
        compact_const_key_ta_records(f);
    }
    if early_dispatch_load_enabled() {
        schedule_dispatch_loads(f);
    }
    if f.inlined != 0 && inline_predicate_shape_enabled() {
        share_predicate_shape(f);
    }
}

env_off_switch! {
    fn inline_predicate_shape_enabled() = "ZIPP_NO_OPT_INLINE_PREDICATE_SHAPE"
}

/// For an inlined `x.kind === literal` followed by a guarded read of x,
/// probe the shape once. A miss must still execute the predicate's own
/// slow path: objects of another shape can legitimately test false.
/// Run last so the checked load stays ahead of every other use of vals.
fn share_predicate_shape(f: &mut Func) {
    for bi in 0..f.blocks.len() {
        let block = &f.blocks[bi];
        let Term::Branch { cond, t, f: miss } = block.term else { continue };
        let &[.., read, atom, cmp] = block.insts.as_slice() else { continue };
        if t == miss || t as usize <= bi || cond != cmp
            || !matches!(f.insts[cmp as usize].op, Op::StrictEqAtom { eq: true, a, atom_ok, .. }
                if a == read && atom_ok == atom)
            || !matches!(f.insts[atom as usize].op, Op::IsAtomOrPrim(a) if a == read)
        {
            continue;
        }
        let Op::GetPropShape { obj, shape, slot, slow: slow @ PropSlow::InlineMega { .. } } =
            f.insts[read as usize].op else { continue };
        let next = &f.blocks[t as usize];
        let &[vals, load, ..] = next.insts.as_slice() else { continue };
        let Some(fs) = f.insts[vals as usize].fs else { continue };
        let Op::LoadSlot { vals: base, slot: field } = f.insts[load as usize].op else { continue };
        if next.preds.as_slice() != [bi as B] || base != vals || f.insts[load as usize].fs.is_some()
            || shape == crate::shape::DICT || shape == crate::shape::EMPTY
            || !matches!(f.insts[vals as usize].op, Op::ShapeVals { obj: o, shape: s }
                if o == obj && s == shape)
        {
            continue;
        }

        // On a hit the only intervening operations are a plain slot read
        // and a strict string comparison. On a miss vals stays null, even
        // if a getter changed x. Resume at the second read in that case.
        let pos = block.insts.len() - 3;
        f.blocks[t as usize].insts.remove(0);
        f.blocks[bi].insts.insert(pos, vals);
        f.insts[vals as usize] = Inst {
            op: Op::TryShapeVals { obj, shape },
            rep: Rep::Raw,
            fs: None,
            block: bi as B,
        };
        f.insts[read as usize].op = Op::LoadSlotOrSlow { vals, obj, slot, slow };
        f.insts[load as usize].op = Op::LoadSlotOrSlow { vals, obj, slot: field, slow: PropSlow::Deopt };
        f.insts[load as usize].fs = Some(fs);
    }
}

env_off_switch! {
    fn dispatch_join_load_enabled() = "ZIPP_NO_OPT_DISPATCH_JOIN_LOAD"
}

env_off_switch! {
    fn dispatch_vals_enabled() = "ZIPP_NO_OPT_DISPATCH_VALS"
}

/// Find the checked base common to both arms of a small dispatch diamond.
/// Follow only forward edges. Every path must preserve the backing storage
/// and the value in the slot, including paths which take an uncommon arm.
fn dispatch_base(f: &Func, block: usize, end: usize, vals: V, budget: &mut usize) -> Option<usize> {
    *budget = budget.checked_sub(1)?;
    let b = &f.blocks[block];
    for &v in b.insts[..end].iter().rev() {
        if v == vals {
            return Some(block);
        }
        if !matches!(f.insts[v as usize].op,
            Op::Phi(_) | Op::LoadSlot { .. } | Op::GuardConstObj { .. }
            | Op::InBitmaskI(..) | Op::StrictEqBits(..) | Op::InRangeI(..))
        {
            return None;
        }
    }
    if b.entry_state.is_some() || b.preds.is_empty() {
        return None;
    }
    let mut found = None;
    for &pred in &b.preds {
        let p = pred as usize;
        if p >= block {
            return None;
        }
        found = Some(dispatch_base(f, p, f.blocks[p].insts.len(), vals, budget)?);
    }
    found
}

/// Overlap a dependent object read with the comparisons that select an
/// argument. Start the nullable shape probe too when the path up to the
/// branch cannot run user code. The truthiness test and all slot accesses
/// through the nested receiver stay at their original program points.
pub(crate) fn schedule_join_loads(f: &mut Func) {
    if !early_dispatch_load_enabled() || !dispatch_join_load_enabled() {
        return;
    }
    for bi in 0..f.blocks.len() {
        let b = &f.blocks[bi];
        let Some(&test) = b.insts.last() else { continue };
        let Op::TruthyShape { obj, shape } = f.insts[test as usize].op else { continue };
        let read = &f.insts[obj as usize];
        let Op::LoadSlot { vals, .. } = read.op else { continue };
        if b.preds.len() != 2 || read.fs.is_some() || read.block as usize != bi
            || !matches!(f.insts[vals as usize].op, Op::HotVals(_))
        {
            continue;
        }
        let Some(pos) = b.insts.iter().position(|&v| v == obj) else { continue };
        let Some(src) = dispatch_base(f, bi, pos, vals, &mut 16) else { continue };
        if src == bi {
            continue;
        }
        let Some(at) = f.blocks[src].insts.iter().position(|&v| v == vals) else { continue };
        f.blocks[bi].insts.remove(pos);
        f.insts[obj as usize].block = src as B;
        f.blocks[src].insts.insert(at + 1, obj);

        // dispatch_base checked all paths up to the original read. Check
        // the remainder separately. Inlined StringFromChar either produces
        // a pinned ASCII string or exits. Its non-inlined form can call out.
        let b = &f.blocks[bi];
        let Term::Branch { cond, t, f: miss } = b.term else { continue };
        if !dispatch_vals_enabled() || cond != test || t == miss || t as usize <= bi
            || shape == crate::shape::EMPTY || shape == crate::shape::DICT
            || !b.insts[pos..b.insts.len() - 1].iter().all(|&v| matches!(
                f.insts[v as usize].op, Op::GuardConstObj { .. } | Op::GuardFid { .. }
                | Op::LoadGlobal(_) | Op::RouteGuard | Op::StringFromChar { inlined: true, .. }
            ))
        {
            continue;
        }
        let hit = &f.blocks[t as usize];
        let Some(&ptr) = hit.insts.first() else { continue };
        if hit.preds.as_slice() != [bi as B] || hit.entry_state.is_some()
            || f.insts[ptr as usize].fs.is_some()
            || !matches!(f.insts[ptr as usize].op, Op::HotVals(o) if o == obj)
        {
            continue;
        }
        // An early miss leaves a null pointer. Keep the original call
        // edge even when the receiver is truthy but has another layout.
        f.blocks[t as usize].insts.remove(0);
        f.insts[ptr as usize].block = src as B;
        f.insts[ptr as usize].op = Op::TryShapeVals { obj, shape };
        f.blocks[src].insts.insert(at + 2, ptr);
        f.insts[test as usize].op = Op::TruthyVals { obj, vals: ptr };
    }
}

env_off_switch! {
    fn early_dispatch_load_enabled() = "ZIPP_NO_OPT_EARLY_DISPATCH_LOAD"
}

/// Start the dependent field read while independent method and argument
/// checks are still in flight. Only ordinary slots on an already proven
/// layout qualify. The crossed operations either succeed without calling
/// out or bail with their original frame state. Do not move the shape
/// test itself, or speculate a read through a nullable TryShapeVals.
fn schedule_dispatch_loads(f: &mut Func) {
    for b in &mut f.blocks {
        let [.., load, test] = *b.insts.as_slice() else { continue };
        if !matches!(f.insts[test as usize].op, Op::TruthyShape { obj, .. } if obj == load) {
            continue;
        }
        let read = &f.insts[load as usize];
        let Op::LoadSlot { vals, .. } = read.op else { continue };
        if read.fs.is_some() || !matches!(f.insts[vals as usize].op, Op::HotVals(_) | Op::ShapeVals { .. }) {
            continue;
        }
        let end = b.insts.len() - 2;
        let mut start = end;
        while start > 0 && matches!(f.insts[b.insts[start - 1] as usize].op,
            Op::GuardFid { .. } | Op::GuardConstObj { .. } | Op::LoadGlobal(_) | Op::RouteGuard
            | Op::StringFromChar { inlined: true, .. })
        {
            start -= 1;
        }
        if start < end {
            b.insts[start..=end].rotate_right(1);
        }
    }
}

/// Step 51B:
/// 1. Rewrite `F64ToI32(UshrF(a, b))` -> `Op::Bit(BitwiseOp::Ushr, a, b)` (exact
///    since `UshrF` yields `[0, 2^32 - 1]`, eliminating the u32->f64->i32 round-trip).
/// 2. Relax `wrap: false -> true` on `AddI`/`SubI`/`AddIK` whose only readers are
///    `ToInt32`-truncating ops (`Bit`, `BitNotI`, `UshrI`, `UshrF`, `ImulI`, or
///    already-wrapping `AddI`/`SubI`/`AddIK`) and that appear in no `FrameState`,
///    `Phi`, or block terminator (exact since `|a +/- b| <= 2^32 < 2^53`).
/// 3. Fold identity `Rep::I32` bitwise ops (`x | 0`, `x ^ 0`, `x & -1`,
///    `x << 0`, `x >> 0`, `x >>> 0`, and commutative left-identities for `|`, `^`, `&`).
fn simplify_ushr_and_i32_bits(f: &mut Func) {
    use crate::bytecode::BitwiseOp;
    let nv = f.insts.len();
    if nv == 0 {
        return;
    }
    // Phase 1: `F64ToI32(UshrF(a, b))` -> `Bit(Ushr, a, b)` (non-deopting).
    for v in 0..nv {
        if let Op::F64ToI32(u) = f.insts[v].op {
            if let Op::UshrF(a, b) = f.insts[u as usize].op {
                f.insts[v].op = Op::Bit(BitwiseOp::Ushr, a, b);
                f.insts[v].rep = Rep::I32;
                f.insts[v].fs = None;
            }
        }
    }
    // Phase 2: fixed-point `wrap: false -> true` relaxation for `AddI`/`SubI`/`AddIK`.
    let mut non_trunc_use = vec![false; nv];
    let mut in_fs_or_ctrl = vec![false; nv];
    for blk in &f.blocks {
        for &v in &blk.insts {
            let inst = &f.insts[v as usize];
            if let Op::Phi(ins) = &inst.op {
                for &u in ins {
                    in_fs_or_ctrl[u as usize] = true;
                }
            }
            if let Some(s) = inst.fs {
                for &(_, u) in &f.states[s as usize].regs {
                    in_fs_or_ctrl[u as usize] = true;
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => in_fs_or_ctrl[cond as usize] = true,
            Term::Switch { val, .. } => in_fs_or_ctrl[val as usize] = true,
            Term::Return(u) => in_fs_or_ctrl[u as usize] = true,
            Term::Jump(_) | Term::Exit => {}
        }
    }
    let mut relaxed = true;
    while relaxed {
        relaxed = false;
        non_trunc_use.copy_from_slice(&in_fs_or_ctrl);
        let mut has_any_use = vec![false; nv];
        for blk in &f.blocks {
            for &v in &blk.insts {
                let op = &f.insts[v as usize].op;
                let trunc_reader = matches!(
                    op,
                    Op::Bit(..)
                        | Op::BitNotI(_)
                        | Op::UshrI(..)
                        | Op::UshrF(..)
                        | Op::ImulI(..)
                        | Op::AddI(_, _, true)
                        | Op::SubI(_, _, true)
                        | Op::AddIK(_, _, true)
                );
                op.for_each_operand(|u| {
                    has_any_use[u as usize] = true;
                    if !trunc_reader {
                        non_trunc_use[u as usize] = true;
                    }
                });
            }
        }
        for blk in &f.blocks {
            for &v in &blk.insts {
                let vi = v as usize;
                if non_trunc_use[vi] || !has_any_use[vi] {
                    continue;
                }
                let changed = match &mut f.insts[vi].op {
                    Op::AddI(_, _, wrap) | Op::SubI(_, _, wrap) | Op::AddIK(_, _, wrap)
                        if !*wrap =>
                    {
                        *wrap = true;
                        true
                    }
                    _ => false,
                };
                if changed {
                    f.insts[vi].fs = None;
                    relaxed = true;
                }
            }
        }
    }
    // Phase 3: identity bitwise folds (`x | 0`, `x ^ 0`, `x & -1`, `x << 0`, `x >> 0`, `x >>> 0`).
    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut any_subst = false;
    let const_i32 = |f: &Func, v: V| -> Option<i32> {
        match f.insts[v as usize].op {
            Op::ConstI32(k) => Some(k),
            _ => None,
        }
    };
    let resolve_v = |subst: &[V], mut v: V| -> V {
        while subst[v as usize] != v {
            v = subst[v as usize];
        }
        v
    };
    for blk in &f.blocks {
        for &v in &blk.insts {
            if let Op::Bit(op, a, b) = f.insts[v as usize].op {
                let ra = resolve_v(&subst, a);
                let rb = resolve_v(&subst, b);
                let ca = const_i32(f, ra);
                let cb = const_i32(f, rb);
                let repl = match op {
                    BitwiseOp::Or | BitwiseOp::Xor => {
                        if cb == Some(0) && f.insts[ra as usize].rep == Rep::I32 {
                            Some(ra)
                        } else if ca == Some(0) && f.insts[rb as usize].rep == Rep::I32 {
                            Some(rb)
                        } else {
                            None
                        }
                    }
                    BitwiseOp::And => {
                        if cb == Some(-1) && f.insts[ra as usize].rep == Rep::I32 {
                            Some(ra)
                        } else if ca == Some(-1) && f.insts[rb as usize].rep == Rep::I32 {
                            Some(rb)
                        } else {
                            None
                        }
                    }
                    BitwiseOp::Shl | BitwiseOp::Shr | BitwiseOp::Ushr => {
                        if cb.is_some_and(|k| (k & 31) == 0)
                            && f.insts[ra as usize].rep == Rep::I32
                        {
                            Some(ra)
                        } else {
                            None
                        }
                    }
                };
                if let Some(r) = repl {
                    subst[v as usize] = r;
                    any_subst = true;
                }
            }
        }
    }
    if any_subst {
        for i in 0..nv {
            let r = resolve_v(&subst, i as V);
            subst[i] = r;
        }
        for inst in &mut f.insts {
            inst.op.map_operands(|u| subst[u as usize]);
            if let Op::Phi(ins) = &mut inst.op {
                for u in ins {
                    *u = subst[*u as usize];
                }
            }
        }
        for st in &mut f.states {
            for (_, u) in &mut st.regs {
                *u = subst[*u as usize];
            }
        }
        for blk in &mut f.blocks {
            match &mut blk.term {
                Term::Branch { cond, .. } => *cond = subst[*cond as usize],
                Term::Switch { val, .. } => *val = subst[*val as usize],
                Term::Return(u) => *u = subst[*u as usize],
                Term::Jump(_) | Term::Exit => {}
            }
        }
    }
}

/// Prove overflow-freedom for `Op::AddIK(v, +1 / -1, false)` in counted loops
/// (Step 53E): when a dominating single-predecessor branch edge proves
/// `CmpI(Lt, a, b)` (so `a < b <= i32::MAX`, hence `a + 1` cannot overflow
/// `i32`, and `b > a >= i32::MIN`, hence `b - 1` cannot underflow `i32`) or
/// symmetrically `CmpI(Gt, a, b)` (and their negations on the false edge),
/// set `wrap = true` and drop `fs = None` on the dominated `AddIK`.
fn relax_counted_add_wrap(f: &mut Func) {
    let nb = f.blocks.len();
    if nb == 0 {
        return;
    }
    let idom = compute_idom(f);
    let mut children = vec![Vec::new(); nb];
    for b in 1..nb {
        let d = idom[b];
        if d < nb {
            children[d].push(b);
        }
    }
    // Single-predecessor branch facts: block `succ` enters ONLY when
    // `(v, step)` cannot overflow (`step` is `+1` or `-1`).
    let mut edge_facts: Vec<([(V, i32); 2], u8)> = vec![([(0, 0); 2], 0); nb];
    let mut any_facts = false;
    for b in 0..nb {
        let Term::Branch { cond, t, f: fb } = f.blocks[b].term else {
            continue;
        };
        let Op::CmpI(cmp, a, rhs) = f.insts[cond as usize].op else {
            continue;
        };
        if f.insts[a as usize].rep != Rep::I32 || f.insts[rhs as usize].rep != Rep::I32 {
            continue;
        }
        let ti = t as usize;
        let fi = fb as usize;
        let t_only = f.blocks[ti].preds.len() == 1 && f.blocks[ti].preds[0] as usize == b;
        let f_only = f.blocks[fi].preds.len() == 1 && f.blocks[fi].preds[0] as usize == b;
        match cmp {
            Cmp::Lt => {
                if t_only {
                    edge_facts[ti] = ([(a, 1), (rhs, -1)], 2);
                    any_facts = true;
                }
            }
            Cmp::Gt => {
                if t_only {
                    edge_facts[ti] = ([(a, -1), (rhs, 1)], 2);
                    any_facts = true;
                }
            }
            Cmp::Ge => {
                if f_only {
                    edge_facts[fi] = ([(a, 1), (rhs, -1)], 2);
                    any_facts = true;
                }
            }
            Cmp::Le => {
                if f_only {
                    edge_facts[fi] = ([(a, -1), (rhs, 1)], 2);
                    any_facts = true;
                }
            }
            _ => {}
        }
    }
    if !any_facts {
        return;
    }
    let mut active: Vec<(V, i32)> = Vec::new();
    let mut stack: Vec<(usize, bool)> = vec![(0, false)];
    while let Some((b, leaving)) = stack.pop() {
        if leaving {
            let n = edge_facts[b].1 as usize;
            active.truncate(active.len() - n);
            continue;
        }
        let (facts, n) = edge_facts[b];
        if n > 0 {
            active.extend_from_slice(&facts[..n as usize]);
            stack.push((b, true));
        }
        if !active.is_empty() {
            for &v in &f.blocks[b].insts {
                let vi = v as usize;
                if let Op::AddIK(a, k, ref mut wrap) = f.insts[vi].op {
                    if !*wrap && (k == 1 || k == -1) && active.contains(&(a, k)) {
                        *wrap = true;
                        f.insts[vi].fs = None;
                    }
                }
            }
        }
        for &c in children[b].iter().rev() {
            stack.push((c, false));
        }
    }
}

/// Clear dead `ta` stack-record slots on constant-key shaped `GetIndex` /
/// `SetIndex` ops (where `emit` bypasses the integer/TypedArray lane completely)
/// and densely remap the remaining live `ta` indices so prologues drop unused
/// 32-byte `TA_RECORD` stack space and entry zero-stores.
fn compact_const_key_ta_records(f: &mut Func) {
    let mut to_clear: Vec<V> = Vec::new();
    for blk in &f.blocks {
        for &v in &blk.insts {
            let inst = &f.insts[v as usize];
            let clear = match &inst.op {
                Op::GetIndex {
                    key,
                    ta: Some(_),
                    keyed: Some(kg),
                    ..
                } if inst.rep == Rep::Tagged => {
                    !kg.ways.is_empty()
                        && f.insts[*key as usize].rep == Rep::Tagged
                        && matches!(f.insts[*key as usize].op, Op::ConstTagged(bits) if bits == kg.key_bits)
                }
                Op::SetIndex {
                    key,
                    ta: Some(_),
                    keyed: Some(kg),
                    ..
                } => {
                    !kg.ways.is_empty()
                        && f.insts[*key as usize].rep == Rep::Tagged
                        && matches!(f.insts[*key as usize].op, Op::ConstTagged(bits) if bits == kg.key_bits)
                }
                _ => false,
            };
            if clear {
                to_clear.push(v);
            }
        }
    }
    for v in to_clear {
        match &mut f.insts[v as usize].op {
            Op::GetIndex { ta, .. } | Op::SetIndex { ta, .. } => *ta = None,
            _ => {}
        }
    }
    let mut remap = vec![u8::MAX; usize::from(f.ta_records)];
    let mut const_slots: FxHashMap<u64, u8> = FxHashMap::default();
    let mut next: u8 = 0;
    // Also detect old TA slots that only ever reference a single SSA `obj` value
    // so duplicate slots for the same `obj` (e.g. after local helper inlining)
    // collapse into one stack record.
    let mut slot_obj: Vec<Option<Option<V>>> = vec![None; usize::from(f.ta_records)];
    for blk in &f.blocks {
        for &v in &blk.insts {
            if let Op::GetIndex { obj, ta: Some(k), .. } | Op::SetIndex { obj, ta: Some(k), .. } =
                f.insts[v as usize].op
            {
                let idx = usize::from(k);
                if idx < slot_obj.len() {
                    match slot_obj[idx] {
                        None => slot_obj[idx] = Some(Some(obj)),
                        Some(Some(prev)) if prev == obj => {}
                        _ => slot_obj[idx] = Some(None),
                    }
                }
            }
        }
    }
    let mut single_obj_slots: FxHashMap<V, u8> = FxHashMap::default();
    for blk in &f.blocks {
        for &v in &blk.insts {
            let (obj, old_k) = match f.insts[v as usize].op {
                Op::GetIndex { obj, ta: Some(k), .. } | Op::SetIndex { obj, ta: Some(k), .. } => {
                    (obj, k)
                }
                _ => continue,
            };
            let idx = usize::from(old_k);
            if idx >= remap.len() {
                continue;
            }
            let new_k = if let Op::ConstTagged(bits) = f.insts[obj as usize].op {
                *const_slots.entry(bits).or_insert_with(|| {
                    let s = next;
                    next += 1;
                    s
                })
            } else if slot_obj[idx] == Some(Some(obj)) {
                *single_obj_slots.entry(obj).or_insert_with(|| {
                    let s = next;
                    next += 1;
                    s
                })
            } else {
                if remap[idx] == u8::MAX {
                    remap[idx] = next;
                    next += 1;
                }
                remap[idx]
            };
            match &mut f.insts[v as usize].op {
                Op::GetIndex { ta: Some(k), .. } | Op::SetIndex { ta: Some(k), .. } => *k = new_k,
                _ => {}
            }
        }
    }
    f.ta_records = next;
}

#[inline]
fn invert_int_cmp(c: Cmp) -> Cmp {
    match c {
        Cmp::Lt => Cmp::Ge,
        Cmp::Le => Cmp::Gt,
        Cmp::Gt => Cmp::Le,
        Cmp::Ge => Cmp::Lt,
        Cmp::Eq => Cmp::Ne,
        Cmp::Ne => Cmp::Eq,
    }
}

/// Evaluate a constant SSA value through an optional unary boolean op (`None`,
/// `NotB`, `TaggedTruthy`, `I32Truthy`, `F64Truthy`) when statically decidable.
fn eval_const_cond(f: &Func, v: V, unary: Option<&Op>) -> Option<bool> {
    let inst = &f.insts[v as usize];
    match unary {
        None => match inst.op {
            Op::ConstBool(b) => Some(b),
            _ => None,
        },
        Some(Op::NotB(_)) => match inst.op {
            Op::ConstBool(b) => Some(!b),
            _ => None,
        },
        Some(Op::I32Truthy(_)) => match inst.op {
            Op::ConstI32(n) => Some(n != 0),
            _ => None,
        },
        Some(Op::F64Truthy(_)) => match inst.op {
            Op::ConstF64(x) => Some(x != 0.0 && !x.is_nan()),
            _ => None,
        },
        Some(Op::TaggedTruthy(_)) => match inst.op {
            Op::ConstTagged(bits) => {
                if bits == Value::TRUE.bits() {
                    Some(true)
                } else if bits == Value::FALSE.bits()
                    || bits == Value::NULL.bits()
                    || bits == Value::UNDEFINED.bits()
                {
                    Some(false)
                } else {
                    let val = Value::from_bits(bits);
                    if val.is_int() {
                        Some(val.as_int() != 0)
                    } else if val.is_double() {
                        let x = val.as_f64();
                        Some(x != 0.0 && !x.is_nan())
                    } else {
                        None
                    }
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// Merge `b --Jump--> s` whenever `s` has `b` as its sole predecessor, no
/// `Phi`s, and no OSR `entry_state`. Inlined multi-block callees (`inline_cfg`)
/// end their return block with `Jump(cont_id)` before the caller's branch;
/// merging `cb_ret -> cont_id` exposes the return `Phi` + `Term::Branch` in one
/// block so `thread_short_circuit` can thread short-circuit false arms straight
/// to the branch target.
fn merge_single_pred_jumps(f: &mut Func) -> bool {
    let mut merged_any = false;
    loop {
        let mut progress = false;
        let nb = f.blocks.len();
        for b in 0..nb {
            let Term::Jump(s) = f.blocks[b].term else {
                continue;
            };
            let si = s as usize;
            if si == b
                || si == 0
                || f.blocks[si].preds.as_slice() != [b as B]
                || f.blocks[b].preds.contains(&s)
            {
                continue;
            }
            if f.blocks[si].entry_state.is_some() {
                continue;
            }
            if f.blocks[si]
                .insts
                .first()
                .is_some_and(|&v| matches!(f.insts[v as usize].op, Op::Phi(_)))
            {
                continue;
            }
            let moved = std::mem::take(&mut f.blocks[si].insts);
            for &v in &moved {
                f.insts[v as usize].block = b as B;
            }
            f.blocks[b].insts.extend(moved);
            let new_term = std::mem::replace(&mut f.blocks[si].term, Term::Exit);
            f.blocks[si].preds.clear();
            for succ in new_term.succs() {
                for p in &mut f.blocks[succ as usize].preds {
                    if *p == s {
                        *p = b as B;
                    }
                }
            }
            f.blocks[b].term = new_term;
            progress = true;
            merged_any = true;
        }
        if !progress {
            break;
        }
    }
    if merged_any {
        rebuild_rpo(f);
    }
    merged_any
}

/// Propagate branch-known boolean/boxed-boolean constants into merge phis,
/// thread short-circuit `&&`/`||` merge blocks directly to their known targets,
/// fold constant branches, and invert `NotB` over integer/equality compares.
fn thread_short_circuit(f: &mut Func) -> bool {
    let mut c_bool: [Option<V>; 2] = [None, None];
    let mut c_tag: [Option<V>; 2] = [None, None];
    for (vi, inst) in f.insts.iter().enumerate() {
        match inst.op {
            Op::ConstBool(false) => c_bool[0] = Some(vi as V),
            Op::ConstBool(true) => c_bool[1] = Some(vi as V),
            Op::ConstTagged(b) if b == Value::FALSE.bits() => c_tag[0] = Some(vi as V),
            Op::ConstTagged(b) if b == Value::TRUE.bits() => c_tag[1] = Some(vi as V),
            _ => {}
        }
    }
    let get_const_bool = |f: &mut Func, cache: &mut [Option<V>; 2], val: bool| -> V {
        let idx = usize::from(val);
        if let Some(v) = cache[idx] {
            return v;
        }
        let v = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ConstBool(val),
            rep: Rep::Bool,
            fs: None,
            block: 0,
        });
        cache[idx] = Some(v);
        v
    };
    let get_const_tag = |f: &mut Func, cache: &mut [Option<V>; 2], val: bool| -> V {
        let idx = usize::from(val);
        if let Some(v) = cache[idx] {
            return v;
        }
        let bits = if val { Value::TRUE.bits() } else { Value::FALSE.bits() };
        let v = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ConstTagged(bits),
            rep: Rep::Tagged,
            fs: None,
            block: 0,
        });
        cache[idx] = Some(v);
        v
    };

    // Step 1: On every `Term::Branch { cond, t, f: fb }` with `t != fb`, replace
    // `cond` (and `Box(cond)` / `NotB` inner) in target merge phis with the
    // edge-known boolean constant.
    let nb = f.blocks.len();
    for b in 0..nb {
        let Term::Branch { cond, t, f: fb } = f.blocks[b].term else {
            continue;
        };
        if t == fb {
            continue;
        }
        // `(ssa_val, is_tagged, val_on_true_edge)`
        let mut known: [(V, bool, bool); 4] = [(0, false, false); 4];
        let mut nknown = 0usize;
        if f.insts[cond as usize].rep == Rep::Bool {
            known[nknown] = (cond, false, true);
            nknown += 1;
        }
        let not_inner = match f.insts[cond as usize].op {
            Op::NotB(inner) if f.insts[inner as usize].rep == Rep::Bool => {
                known[nknown] = (inner, false, false);
                nknown += 1;
                Some(inner)
            }
            _ => None,
        };
        for &iv in &f.blocks[b].insts {
            if let Op::Box(inner) = f.insts[iv as usize].op {
                if inner == cond && nknown < 4 {
                    known[nknown] = (iv, true, true);
                    nknown += 1;
                } else if not_inner == Some(inner) && nknown < 4 {
                    known[nknown] = (iv, true, false);
                    nknown += 1;
                }
            }
        }
        for (tgt, edge_is_true) in [(t as usize, true), (fb as usize, false)] {
            let mut pidx_opt = None;
            let mut pcount = 0usize;
            for (k, &p) in f.blocks[tgt].preds.iter().enumerate() {
                if p as usize == b {
                    pidx_opt = Some(k);
                    pcount += 1;
                }
            }
            if pcount != 1 {
                continue;
            }
            let pidx = pidx_opt.expect("pcount == 1");
            let phis: Vec<V> = f.blocks[tgt]
                .insts
                .iter()
                .copied()
                .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                .collect();
            for phi in phis {
                let raw_in = match &f.insts[phi as usize].op {
                    Op::Phi(ins) => ins[pidx],
                    _ => continue,
                };
                let phi_rep = f.insts[phi as usize].rep;
                for &(kv, is_tag, val_on_true) in &known[..nknown] {
                    if raw_in == kv {
                        let edge_val = if edge_is_true { val_on_true } else { !val_on_true };
                        if !is_tag && phi_rep == Rep::Bool {
                            let cv = get_const_bool(f, &mut c_bool, edge_val);
                            if let Op::Phi(ins) = &mut f.insts[phi as usize].op {
                                ins[pidx] = cv;
                            }
                        } else if is_tag && phi_rep == Rep::Tagged {
                            let cv = get_const_tag(f, &mut c_tag, edge_val);
                            if let Op::Phi(ins) = &mut f.insts[phi as usize].op {
                                ins[pidx] = cv;
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    // Step 2: Thread short-circuit merge blocks (`Phi* [UnaryBool(phi)] Branch`)
    // whenever an incoming predecessor delivers a statically decidable constant.
    let mut any_cfg_changed = false;
    for _round in 0..4 {
        let nb = f.blocks.len();
        let nv = f.insts.len();
        // Track all uses of every SSA value outside direct successor-phi forwarding.
        let mut state_or_entry_used = vec![false; nv];
        for st in &f.states {
            st.for_each_val(|u| {
                state_or_entry_used[u as usize] = true;
            });
        }
        for blk in &f.blocks {
            if let Some((_, regs)) = &blk.entry_state {
                for &(_, u) in regs {
                    state_or_entry_used[u as usize] = true;
                }
            }
        }
        let mut round_changed = false;
        for m in 1..nb {
            if f.blocks[m].preds.len() < 2 {
                continue;
            }
            let Term::Branch { cond, t: mt, f: mf } = f.blocks[m].term else {
                continue;
            };
            if mt == mf || mt as usize == m || mf as usize == m {
                continue;
            }
            let mut n_phis = 0usize;
            while n_phis < f.blocks[m].insts.len()
                && matches!(f.insts[f.blocks[m].insts[n_phis] as usize].op, Op::Phi(_))
            {
                n_phis += 1;
            }
            if n_phis == 0 {
                continue;
            }
            let tail_len = f.blocks[m].insts.len() - n_phis;
            let (branch_phi, unary_v): (V, Option<V>) = if tail_len == 0 {
                if !f.blocks[m].insts[..n_phis].contains(&cond) {
                    continue;
                }
                (cond, None)
            } else if tail_len == 1 {
                let u = f.blocks[m].insts[n_phis];
                if u != cond || f.insts[u as usize].fs.is_some() {
                    continue;
                }
                let src_phi = match f.insts[u as usize].op {
                    Op::TaggedTruthy(p)
                    | Op::I32Truthy(p)
                    | Op::F64Truthy(p)
                    | Op::NotB(p) => p,
                    _ => continue,
                };
                if !f.blocks[m].insts[..n_phis].contains(&src_phi) {
                    continue;
                }
                (src_phi, Some(u))
            } else {
                continue;
            };

            // Verify no phi of `m` (nor `unary_v`) escapes outside `m` except
            // into `mt`/`mf`'s phis at `m`'s predecessor slot.
            let m_defs = &f.blocks[m].insts;
            let mut escapes = false;
            for &dv in m_defs {
                if state_or_entry_used[dv as usize] {
                    escapes = true;
                    break;
                }
            }
            if escapes {
                continue;
            }
            let mt_midx = {
                let mut idx = None;
                let mut cnt = 0usize;
                for (k, &q) in f.blocks[mt as usize].preds.iter().enumerate() {
                    if q as usize == m {
                        idx = Some(k);
                        cnt += 1;
                    }
                }
                if cnt == 1 { idx } else { None }
            };
            let mf_midx = {
                let mut idx = None;
                let mut cnt = 0usize;
                for (k, &q) in f.blocks[mf as usize].preds.iter().enumerate() {
                    if q as usize == m {
                        idx = Some(k);
                        cnt += 1;
                    }
                }
                if cnt == 1 { idx } else { None }
            };
            'chk: for (bi, blk) in f.blocks.iter().enumerate() {
                if bi == m {
                    continue;
                }
                for &iv in &blk.insts {
                    if let Op::Phi(ref ins) = f.insts[iv as usize].op {
                        for (k, &u) in ins.iter().enumerate() {
                            if m_defs.contains(&u) {
                                // Only phis of `m` (never `unary_v`) may feed `mt`/`mf` at `m`'s slot.
                                let ok_slot = unary_v != Some(u)
                                    && ((bi == mt as usize && mt_midx == Some(k))
                                        || (bi == mf as usize && mf_midx == Some(k)));
                                if !ok_slot {
                                    escapes = true;
                                    break 'chk;
                                }
                            }
                        }
                    } else {
                        f.insts[iv as usize].op.for_each_operand(|u| {
                            if m_defs.contains(&u) {
                                escapes = true;
                            }
                        });
                        if escapes {
                            break 'chk;
                        }
                    }
                }
                match blk.term {
                    Term::Branch { cond: c, .. } if m_defs.contains(&c) => {
                        escapes = true;
                        break 'chk;
                    }
                    Term::Switch { val: sv, .. } if m_defs.contains(&sv) => {
                        escapes = true;
                        break 'chk;
                    }
                    Term::Return(rv) if m_defs.contains(&rv) => {
                        escapes = true;
                        break 'chk;
                    }
                    _ => {}
                }
            }
            if escapes {
                continue;
            }

            let unary_op = unary_v.map(|u| f.insts[u as usize].op.clone());
            let mut pidx = f.blocks[m].preds.len();
            while pidx > 0 {
                pidx -= 1;
                let p = f.blocks[m].preds[pidx] as usize;
                if p == m
                    || f.blocks[m]
                        .preds
                        .iter()
                        .filter(|&&q| q as usize == p)
                        .count()
                        != 1
                {
                    continue;
                }
                let can_redirect = match f.blocks[p].term {
                    Term::Jump(j) => j as usize == m,
                    Term::Branch { t: pt, f: pf, .. } => {
                        pt != pf && ((pt as usize == m) ^ (pf as usize == m))
                    }
                    _ => false,
                };
                if !can_redirect {
                    continue;
                }
                let raw_in = match &f.insts[branch_phi as usize].op {
                    Op::Phi(ins) => ins[pidx],
                    _ => continue,
                };
                let Some(is_true) = eval_const_cond(f, raw_in, unary_op.as_ref()) else {
                    continue;
                };
                let (target, midx_opt) = if is_true {
                    (mt as usize, mt_midx)
                } else {
                    (mf as usize, mf_midx)
                };
                let Some(midx) = midx_opt else {
                    continue;
                };
                if f.blocks[target].preds.contains(&(p as B)) {
                    continue;
                }
                // Redirect `p -> m` to `p -> target`.
                redirect_term(&mut f.blocks[p].term, m as B, target as B);
                f.blocks[target].preds.push(p as B);
                let t_phis: Vec<V> = f.blocks[target]
                    .insts
                    .iter()
                    .copied()
                    .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                    .collect();
                let m_phis_snapshot: Vec<V> = f.blocks[m].insts[..n_phis].to_vec();
                for tphi in t_phis {
                    let from_m = match &f.insts[tphi as usize].op {
                        Op::Phi(ins) => ins[midx],
                        _ => continue,
                    };
                    let forwarded = if m_phis_snapshot.contains(&from_m) {
                        match &f.insts[from_m as usize].op {
                            Op::Phi(mins) => mins[pidx],
                            _ => from_m,
                        }
                    } else {
                        from_m
                    };
                    if let Op::Phi(ins) = &mut f.insts[tphi as usize].op {
                        ins.push(forwarded);
                    }
                }
                f.blocks[m].preds.remove(pidx);
                for &mphi in &m_phis_snapshot {
                    if let Op::Phi(ins) = &mut f.insts[mphi as usize].op {
                        ins.remove(pidx);
                    }
                }
                round_changed = true;
                any_cfg_changed = true;
                if f.blocks[m].preds.is_empty() {
                    break;
                }
            }
        }
        if !round_changed {
            break;
        }
    }

    // Step 3: Fold `NotB` over pure invertible compares (`CmpI`, `CmpB`,
    // `StrictEqBits`, `StrictEqAtom`, `NotB`) and fold constant `Term::Branch`.
    let nv = f.insts.len();
    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut dead = vec![false; nv];
    let mut any_subst = false;
    for b in 0..f.blocks.len() {
        for k in 0..f.blocks[b].insts.len() {
            let v = f.blocks[b].insts[k];
            if let Op::NotB(raw_inner) = f.insts[v as usize].op {
                let inner = resolve(&subst, raw_inner);
                match f.insts[inner as usize].op {
                    Op::ConstBool(c) => {
                        let cv = get_const_bool(f, &mut c_bool, !c);
                        if subst.len() <= cv as usize {
                            let old_len = subst.len();
                            subst.resize(cv as usize + 1, 0);
                            for k in old_len..subst.len() {
                                subst[k] = k as V;
                            }
                            dead.resize(subst.len(), false);
                        }
                        subst[v as usize] = cv;
                        dead[v as usize] = true;
                        any_subst = true;
                    }
                    Op::NotB(x) => {
                        subst[v as usize] = resolve(&subst, x);
                        dead[v as usize] = true;
                        any_subst = true;
                    }
                    Op::CmpI(c, x, y) => {
                        f.insts[v as usize].op = Op::CmpI(invert_int_cmp(c), x, y);
                    }
                    Op::CmpB(eq, x, y) => {
                        f.insts[v as usize].op = Op::CmpB(!eq, x, y);
                    }
                    Op::StrictEqBits(eq, a, bits) => {
                        f.insts[v as usize].op = Op::StrictEqBits(!eq, a, bits);
                    }
                    Op::StrictEqAtom {
                        eq,
                        a,
                        atom_bits,
                        atom_ok,
                    } => {
                        f.insts[v as usize].op = Op::StrictEqAtom {
                            eq: !eq,
                            a,
                            atom_bits,
                            atom_ok,
                        };
                    }
                    _ => {}
                }
            }
        }
    }
    if any_subst {
        for blk in &mut f.blocks {
            blk.insts.retain(|&v| !dead[v as usize]);
            match &mut blk.term {
                Term::Branch { cond, .. } => *cond = resolve(&subst, *cond),
                Term::Switch { val, .. } => *val = resolve(&subst, *val),
                Term::Return(v) => *v = resolve(&subst, *v),
                Term::Jump(_) | Term::Exit => {}
            }
            if let Some((_, regs)) = &mut blk.entry_state {
                for (_, u) in regs.iter_mut() {
                    *u = resolve(&subst, *u);
                }
            }
        }
        for (vi, inst) in f.insts.iter_mut().enumerate() {
            if !dead[vi] {
                inst.op.map_operands(|u| resolve(&subst, u));
            }
        }
        for st in &mut f.states {
            st.for_each_val_mut(|u| {
                *u = resolve(&subst, *u);
            });
        }
    }

    for b in 0..f.blocks.len() {
        while let Term::Branch { cond, t, f: fb } = f.blocks[b].term {
            let Op::NotB(inner) = f.insts[cond as usize].op else {
                break;
            };
            f.blocks[b].term = Term::Branch {
                cond: inner,
                t: fb,
                f: t,
            };
        }
        if let Term::Branch { cond, t, f: fb } = f.blocks[b].term {
            if let Op::ConstBool(c) = f.insts[cond as usize].op {
                let (taken, untaken) = if c { (t, fb) } else { (fb, t) };
                if taken != untaken {
                    if let Some(pidx) = f.blocks[untaken as usize]
                        .preds
                        .iter()
                        .position(|&p| p as usize == b)
                    {
                        f.blocks[untaken as usize].preds.remove(pidx);
                        let phis: Vec<V> = f.blocks[untaken as usize]
                            .insts
                            .iter()
                            .copied()
                            .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                            .collect();
                        for phi in phis {
                            if let Op::Phi(ins) = &mut f.insts[phi as usize].op {
                                ins.remove(pidx);
                            }
                        }
                    }
                }
                f.blocks[b].term = Term::Jump(taken);
                any_cfg_changed = true;
            }
        }
    }

    if any_cfg_changed {
        rebuild_rpo(f);
    }
    any_cfg_changed || any_subst
}

env_off_switch! {
    /// `ZIPP_NO_OPT_IMPLIED_BRANCH=1`: Tier O tests a value's truthiness
    /// every time it is asked, and keeps a branch a dominating branch has
    /// already decided (`fold_implied_branches`).
    fn implied_branch_fold_enabled() = "ZIPP_NO_OPT_IMPLIED_BRANCH"
}

env_off_switch! {
    /// `ZIPP_NO_OPT_IMPLIED_STRUCT_BRANCH=1`: restrict `fold_implied_branches`
    /// to identical SSA condition IDs only (disables structural equivalence,
    /// mutual exclusion, empty-diamond collapse, and the post-`dom_gvn` pass).
    fn implied_struct_branch_enabled() = "ZIPP_NO_OPT_IMPLIED_STRUCT_BRANCH"
}

#[inline]
fn unwrap_not_b(f: &Func, mut v: V, mut flip: bool) -> (V, bool) {
    let mut steps = 0u8;
    while steps < 8 {
        if let Op::NotB(inner) = f.insts[v as usize].op {
            v = inner;
            flip = !flip;
            steps += 1;
        } else {
            break;
        }
    }
    (v, flip)
}

#[inline]
fn bits_strictly_disjoint(b1: u64, b2: u64) -> bool {
    if b1 == b2 {
        return false;
    }
    let v1 = Value::from_bits(b1);
    let v2 = Value::from_bits(b2);
    let p1 = v1.is_null() || v1.is_undefined() || v1.is_bool();
    let p2 = v2.is_null() || v2.is_undefined() || v2.is_bool();
    if p1 && p2 {
        return true;
    }
    if (p1 && v2.is_number()) || (p2 && v1.is_number()) {
        return true;
    }
    if v1.is_int() && v2.is_int() {
        return v1.as_int() != v2.as_int();
    }
    false
}

/// If knowing `known_cond == known_val` statically determines `query_cond`,
/// returns `Some(query_val)`. Covers pure immutable JS predicates without
/// sharing boolean SSA defs across blocks (preserving single-use branch fusion).
fn branch_fact_implies(f: &Func, known_cond: V, known_val: bool, query_cond: V) -> Option<bool> {
    if known_cond == query_cond {
        return Some(known_val);
    }
    let (k, kval) = unwrap_not_b(f, known_cond, known_val);
    let (q, qflip) = unwrap_not_b(f, query_cond, false);
    if k == q {
        return Some(kval ^ qflip);
    }
    let res = match (&f.insts[k as usize].op, &f.insts[q as usize].op) {
        (
            Op::StrictEqAtom {
                eq: e1,
                a: a1,
                atom_bits: b1,
                ..
            },
            Op::StrictEqAtom {
                eq: e2,
                a: a2,
                atom_bits: b2,
                ..
            },
        ) if a1 == a2 => {
            let eq_b1 = if *e1 { kval } else { !kval };
            if b1 == b2 {
                Some(if *e2 { eq_b1 } else { !eq_b1 })
            } else if eq_b1 {
                Some(!*e2)
            } else {
                None
            }
        }
        (Op::StrictEqBits(e1, a1, b1), Op::StrictEqBits(e2, a2, b2)) if a1 == a2 => {
            let eq_b1 = if *e1 { kval } else { !kval };
            if b1 == b2 {
                Some(if *e2 { eq_b1 } else { !eq_b1 })
            } else if eq_b1 && bits_strictly_disjoint(*b1, *b2) {
                Some(!*e2)
            } else {
                None
            }
        }
        (Op::StrictEqAtom { eq: e1, a: a1, .. }, Op::StrictEqBits(e2, a2, b2)) if a1 == a2 => {
            let is_str = if *e1 { kval } else { !kval };
            if is_str && !Value::from_bits(*b2).is_heap() {
                Some(!*e2)
            } else {
                None
            }
        }
        (Op::StrictEqBits(e1, a1, b1), Op::StrictEqAtom { eq: e2, a: a2, .. }) if a1 == a2 => {
            let eq_b1 = if *e1 { kval } else { !kval };
            if eq_b1 && !Value::from_bits(*b1).is_heap() {
                Some(!*e2)
            } else {
                None
            }
        }
        (Op::IsNullish { is_ne: n1, a: a1, .. }, Op::IsNullish { is_ne: n2, a: a2, .. })
            if a1 == a2 =>
        {
            Some(if n1 == n2 { kval } else { !kval })
        }
        (Op::IsNullish { is_ne: n1, a: a1, .. }, Op::StrictEqBits(e2, a2, b2)) if a1 == a2 => {
            let is_nullish = if *n1 { !kval } else { kval };
            let v2 = Value::from_bits(*b2);
            if !is_nullish && (v2.is_null() || v2.is_undefined()) {
                Some(!*e2)
            } else {
                None
            }
        }
        (Op::StrictEqBits(e1, a1, b1), Op::IsNullish { is_ne: n2, a: a2, .. }) if a1 == a2 => {
            let eq_b1 = if *e1 { kval } else { !kval };
            let v1 = Value::from_bits(*b1);
            if eq_b1 && (v1.is_null() || v1.is_undefined()) {
                Some(!*n2)
            } else {
                None
            }
        }
        (Op::StrictEqH(e1, x1, y1), Op::StrictEqH(e2, x2, y2))
            if (x1 == x2 && y1 == y2) || (x1 == y2 && y1 == x2) =>
        {
            Some(if e1 == e2 { kval } else { !kval })
        }
        (
            Op::StrictEqId {
                eq: e1,
                a: x1,
                b: y1,
                ..
            },
            Op::StrictEqId {
                eq: e2,
                a: x2,
                b: y2,
                ..
            },
        ) if (x1 == x2 && y1 == y2) || (x1 == y2 && y1 == x2) => {
            Some(if e1 == e2 { kval } else { !kval })
        }
        (
            Op::TypeOfIs {
                a: a1,
                code: c1,
                neg: n1,
            },
            Op::TypeOfIs {
                a: a2,
                code: c2,
                neg: n2,
            },
        ) if a1 == a2 => {
            let is_c1 = if *n1 { !kval } else { kval };
            if c1 == c2 {
                Some(if *n2 { !is_c1 } else { is_c1 })
            } else if is_c1 {
                Some(*n2)
            } else {
                None
            }
        }
        (Op::CmpI(c1, x1, y1), Op::CmpI(c2, x2, y2)) if x1 == x2 && y1 == y2 => {
            if c1 == c2 {
                Some(kval)
            } else if *c1 == invert_int_cmp(*c2) {
                Some(!kval)
            } else {
                None
            }
        }
        _ => None,
    };
    res.map(|r| r ^ qflip)
}

/// Remove predecessor `pred` (and its matching phi input slot) from `target`.
fn remove_pred_and_phi_slot(f: &mut Func, target: B, pred: B) {
    if let Some(pidx) = f.blocks[target as usize]
        .preds
        .iter()
        .position(|&q| q == pred)
    {
        f.blocks[target as usize].preds.remove(pidx);
        let phis: Vec<V> = f.blocks[target as usize]
            .insts
            .iter()
            .copied()
            .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
            .collect();
        for phi in phis {
            if let Op::Phi(ins) = &mut f.insts[phi as usize].op {
                ins.remove(pidx);
            }
        }
    }
}

/// Collapse `branch cond ? t : f` where both arms reach the same target block
/// (directly or through a single-pred empty `jump` block created by branch
/// folding) with identical incoming `Phi` operands on both edges.
fn collapse_trivial_branch_diamonds(f: &mut Func) -> bool {
    let mut collapsed = false;
    let resolve_edge = |f: &Func, arm: B, from: B| -> (B, B, bool) {
        let ab = &f.blocks[arm as usize];
        if arm != from
            && ab.insts.is_empty()
            && ab.entry_state.is_none()
            && ab.preds.len() == 1
            && ab.preds[0] == from
        {
            if let Term::Jump(tgt) = ab.term {
                if tgt != arm && tgt != from {
                    return (tgt, arm, true);
                }
            }
        }
        (arm, from, false)
    };
    loop {
        let mut progress = false;
        let nb = f.blocks.len();
        for b in 0..nb {
            let Term::Branch { t, f: fb, .. } = f.blocks[b].term else {
                continue;
            };
            let bb = b as B;
            if t == fb {
                // Degenerate identical-arm branch: keep one edge.
                let mut dup_idx = None;
                let mut seen = false;
                for (i, &p) in f.blocks[t as usize].preds.iter().enumerate() {
                    if p == bb {
                        if seen {
                            dup_idx = Some(i);
                            break;
                        }
                        seen = true;
                    }
                }
                if let Some(rm) = dup_idx {
                    let keep = f.blocks[t as usize]
                        .preds
                        .iter()
                        .position(|&p| p == bb)
                        .expect("seen");
                    let phis_match = f.blocks[t as usize]
                        .insts
                        .iter()
                        .copied()
                        .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                        .all(|phi| match &f.insts[phi as usize].op {
                            Op::Phi(ins) => ins[keep] == ins[rm],
                            _ => true,
                        });
                    if phis_match {
                        f.blocks[t as usize].preds.remove(rm);
                        let phis: Vec<V> = f.blocks[t as usize]
                            .insts
                            .iter()
                            .copied()
                            .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                            .collect();
                        for phi in phis {
                            if let Op::Phi(ins) = &mut f.insts[phi as usize].op {
                                ins.remove(rm);
                            }
                        }
                        f.blocks[b].term = Term::Jump(t);
                        progress = true;
                        collapsed = true;
                    }
                }
                continue;
            }
            let (tt, t_pred, t_via_empty) = resolve_edge(f, t, bb);
            let (ft, f_pred, f_via_empty) = resolve_edge(f, fb, bb);
            if tt != ft || (!t_via_empty && !f_via_empty) || t_pred == f_pred {
                continue;
            }
            let preds = &f.blocks[tt as usize].preds;
            let (Some(ti), Some(fi)) = (
                preds.iter().position(|&p| p == t_pred),
                preds.iter().position(|&p| p == f_pred),
            ) else {
                continue;
            };
            let phis_match = f.blocks[tt as usize]
                .insts
                .iter()
                .copied()
                .take_while(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                .all(|phi| match &f.insts[phi as usize].op {
                    Op::Phi(ins) => ins[ti] == ins[fi],
                    _ => true,
                });
            if !phis_match {
                continue;
            }
            // Drop one of the two edges (preferring to remove an empty trampoline
            // and keep direct edge `bb -> tt` when one exists).
            if t_via_empty && !f_via_empty {
                remove_pred_and_phi_slot(f, tt, t_pred);
                f.blocks[t_pred as usize].preds.clear();
                f.blocks[t_pred as usize].term = Term::Exit;
                f.blocks[b].term = Term::Jump(tt);
            } else if f_via_empty && !t_via_empty {
                remove_pred_and_phi_slot(f, tt, f_pred);
                f.blocks[f_pred as usize].preds.clear();
                f.blocks[f_pred as usize].term = Term::Exit;
                f.blocks[b].term = Term::Jump(tt);
            } else {
                // Both arms go through empty single-pred jumps: drop `f_pred` and
                // rewrite `t_pred`'s slot in `tt.preds` to `bb`.
                remove_pred_and_phi_slot(f, tt, f_pred);
                if let Some(slot) = f.blocks[tt as usize]
                    .preds
                    .iter_mut()
                    .find(|p| **p == t_pred)
                {
                    *slot = bb;
                }
                f.blocks[t_pred as usize].preds.clear();
                f.blocks[t_pred as usize].term = Term::Exit;
                f.blocks[f_pred as usize].preds.clear();
                f.blocks[f_pred as usize].term = Term::Exit;
                f.blocks[b].term = Term::Jump(tt);
            }
            progress = true;
            collapsed = true;
        }
        if !progress {
            break;
        }
    }
    collapsed
}

/// Fold a branch on a condition that a dominating branch decided.
///
/// `if (this.decodeEntities) { ... }` inlined under the caller's own test
/// of the same property, or an inlined `a && b` after `a` was tested, is
/// two branches on one value once GVN has given the two tests one value
/// (`GvnEnv::truthy`). A block whose only predecessor ends in a branch on
/// `c` is reached by one edge of it, so `c` is known in the block and in
/// every block it dominates; a branch on `c` there goes one way.
///
/// The edge not taken loses its predecessor (and that slot of its phis);
/// `rebuild_rpo` drops what is no longer reached. Returns whether a branch
/// was folded.
fn fold_implied_branches(f: &mut Func) -> bool {
    if !implied_branch_fold_enabled() {
        return false;
    }
    let nb = f.blocks.len();
    if nb < 3 {
        return false;
    }
    let idom = compute_idom(f);
    let mut children = vec![Vec::new(); nb];
    for b in 1..nb {
        let d = idom[b];
        if d < nb {
            children[d].push(b);
        }
    }
    let mut changed = false;
    // Dominator-tree walk, each block with the conditions known on entry.
    let mut stack: Vec<(usize, Vec<(V, bool)>)> = vec![(0, Vec::new())];
    while let Some((b, mut known)) = stack.pop() {
        if let [p] = f.blocks[b].preds[..] {
            if let Term::Branch { cond, t, f: fb } = f.blocks[p as usize].term {
                if t != fb && (t as usize == b || fb as usize == b) {
                    known.push((cond, t as usize == b));
                }
            }
        }
        if let Term::Branch { cond, t, f: fb } = f.blocks[b].term {
            if t != fb {
                let use_struct = implied_struct_branch_enabled();
                let decided = if let Op::ConstBool(value) = f.insts[cond as usize].op {
                    Some(value)
                } else if use_struct {
                    known
                        .iter()
                        .find_map(|&(c, kv)| branch_fact_implies(f, c, kv, cond))
                } else {
                    known.iter().find(|&&(c, _)| c == cond).map(|&(_, v)| v)
                };
                if let Some(val) = decided {
                    let (taken, untaken) = if val { (t, fb) } else { (fb, t) };
                    remove_pred_and_phi_slot(f, untaken, b as B);
                    f.blocks[b].term = Term::Jump(taken);
                    changed = true;
                }
            }
        }
        for &c in &children[b] {
            stack.push((c, known.clone()));
        }
    }
    if changed {
        rebuild_rpo(f);
        if implied_struct_branch_enabled() {
            dce_pure(f);
            if collapse_trivial_branch_diamonds(f) {
                rebuild_rpo(f);
                dce_pure(f);
            }
        }
    }
    changed
}

/// Remove side-effect-free, non-deopting instructions whose SSA results have
/// zero uses (such as `Op::Box` or `Op::CmpI` orphaned by short-circuit jump
/// threading or `NotB` compare inversion).
fn dce_pure(f: &mut Func) {
    loop {
        let nv = f.insts.len();
        let mut used = vec![false; nv];
        for blk in &f.blocks {
            for &v in &blk.insts {
                let op = &f.insts[v as usize].op;
                op.for_each_operand(|u| {
                    used[u as usize] = true;
                });
                if let Op::Phi(ins) = op {
                    for &u in ins {
                        used[u as usize] = true;
                    }
                }
            }
            match blk.term {
                Term::Branch { cond, .. } => used[cond as usize] = true,
                Term::Switch { val, .. } => used[val as usize] = true,
                Term::Return(v) => used[v as usize] = true,
                Term::Jump(_) | Term::Exit => {}
            }
            if let Some((_, regs)) = &blk.entry_state {
                for &(_, u) in regs {
                    used[u as usize] = true;
                }
            }
        }
        for st in &f.states {
            st.for_each_val(|u| {
                used[u as usize] = true;
            });
        }
        let mut removed = false;
        for blk in &mut f.blocks {
            let before = blk.insts.len();
            blk.insts.retain(|&v| {
                if used[v as usize] {
                    return true;
                }
                let inst = &f.insts[v as usize];
                if inst.fs.is_some() {
                    // Boxing fails for no program to see.
                    return !matches!(inst.op, Op::BigFromRaw { .. });
                }
                !matches!(
                    inst.op,
                    Op::Phi(_)
                        | Op::Box(_)
                        | Op::NotB(_)
                        | Op::BitNotI(_)
                        | Op::NegF(_)
                        | Op::I32ToF64(_)
                        | Op::F64ToI32(_)
                        | Op::AddF(..)
                        | Op::SubF(..)
                        | Op::MulF(..)
                        | Op::DivF(..)
                        | Op::Bit(..)
                        | Op::UshrI(..)
                        | Op::UshrF(..)
                        | Op::ImulI(..)
                        | Op::CmpF(..)
                        | Op::CmpI(..)
                        | Op::InRangeI(..)
                        | Op::InBitmaskI(..)
                        | Op::CmpB(..)
                        | Op::StrictEqBits(..)
                        | Op::StrictEqAtom { .. }
                        | Op::IsIdentityVal(_)
                        | Op::StrictEqId { .. }
                        | Op::F64Truthy(_)
                        | Op::I32Truthy(_)
                        | Op::TaggedTruthy(_)
                        | Op::IsAtomOrPrim(_)
                        | Op::IsFid { .. }
                        | Op::IsClassPoly { .. }
                        | Op::IsProtoPoly { .. }
                        | Op::LoadProtoSlot { .. }
                        | Op::StrictEqH(..)
                        | Op::IsNullish { .. }
                        | Op::TypeOfIs { .. }
                        | Op::MathF1(..)
                        | Op::Clz32(_)
                        | Op::NumIs(..)
                        | Op::MinMaxF(..)
                        | Op::MinMaxI(..)
                        | Op::LoadSlot { .. }
                        | Op::HotVals(_)
                        | Op::TryShapeVals { .. }
                        | Op::ReadD3EvictGen
                        | Op::TryD3Target(_)
                        | Op::CharCodeStr(_)
                )
            });
            if blk.insts.len() < before {
                removed = true;
            }
        }
        if !removed {
            break;
        }
    }
}

/// Eliminate trivial phis (`Phi(x, x, ...)` and self-looping invariant phis
/// `Phi(x, phi)` created by `build.rs` for unmodified live registers at merge
/// blocks and loop headers).
///
/// Running this before `licm` exposes true loop-invariant operands (`Param`,
/// preheader defs) so `Op::Length`, `Op::CharCodeStr`, `ShapeVals`, `LoadSlot`,
/// `GuardClass`, etc. actually hoist; running it again after `dom_gvn` cleans
/// up any phis whose inputs became identical after GVN.
fn simplify_phis(f: &mut Func) {
    let nv = f.insts.len();
    if nv == 0 {
        return;
    }
    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut dead = vec![false; nv];
    let mut any_changed = false;
    loop {
        let mut progress = false;
        for b in 0..f.blocks.len() {
            for &v in &f.blocks[b].insts {
                let vi = v as usize;
                if dead[vi] {
                    continue;
                }
                let Op::Phi(ref ins) = f.insts[vi].op else {
                    break;
                };
                let mut unique: Option<V> = None;
                let mut trivial = true;
                for &raw in ins {
                    let u = resolve(&subst, raw);
                    if u == v {
                        continue;
                    }
                    match unique {
                        None => unique = Some(u),
                        Some(prev) if prev == u => {}
                        Some(_) => {
                            trivial = false;
                            break;
                        }
                    }
                }
                if trivial {
                    if let Some(u) = unique {
                        if f.insts[u as usize].rep == f.insts[vi].rep {
                            subst[vi] = u;
                            dead[vi] = true;
                            progress = true;
                            any_changed = true;
                        }
                    }
                }
            }
        }
        if !progress {
            break;
        }
    }
    if !any_changed {
        return;
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|&v| !dead[v as usize]);
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = resolve(&subst, *cond),
            Term::Switch { val, .. } => *val = resolve(&subst, *val),
            Term::Return(v) => *v = resolve(&subst, *v),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = resolve(&subst, *u);
            }
        }
    }
    for (vi, inst) in f.insts.iter_mut().enumerate() {
        if !dead[vi] {
            inst.op.map_operands(|u| resolve(&subst, u));
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| {
            *u = resolve(&subst, *u);
        });
    }
}

// ── Dominators & RPO ────────────────────────────────────────────────────────

fn compute_idom(f: &Func) -> Vec<usize> {
    let nb = f.blocks.len();
    let mut idom = vec![usize::MAX; nb];
    idom[0] = 0;

    fn intersect(mut b1: usize, mut b2: usize, idom: &[usize]) -> usize {
        while b1 != b2 {
            while b1 > b2 {
                b1 = idom[b1];
            }
            while b2 > b1 {
                b2 = idom[b2];
            }
        }
        b1
    }

    let mut changed = true;
    while changed {
        changed = false;
        for b in 1..nb {
            let mut new_idom = usize::MAX;
            for &p in &f.blocks[b].preds {
                let pi = p as usize;
                if idom[pi] != usize::MAX {
                    new_idom = if new_idom == usize::MAX {
                        pi
                    } else {
                        intersect(pi, new_idom, &idom)
                    };
                }
            }
            if new_idom != usize::MAX && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

#[inline]
fn dominates(a: usize, mut b: usize, idom: &[usize]) -> bool {
    while b > a {
        let d = idom[b];
        if d == b || d == usize::MAX {
            return false;
        }
        b = d;
    }
    b == a
}

/// Reorder `f.blocks` into clean reverse postorder from block 0, remapping all
/// block indices in terminators, predecessor lists, and `Inst::block`.
fn rebuild_rpo(f: &mut Func) {
    let nb = f.blocks.len();
    let mut order = Vec::with_capacity(nb);
    let mut seen = vec![false; nb];
    let mut stack = vec![(0usize, f.blocks[0].term.succs())];
    seen[0] = true;
    while let Some((b, succs)) = stack.last_mut() {
        if let Some(s) = succs.next() {
            let s = s as usize;
            if !seen[s] {
                seen[s] = true;
                stack.push((s, f.blocks[s].term.succs()));
            }
        } else {
            order.push(*b);
            stack.pop();
        }
    }
    order.reverse();
    let mut old_to_new = vec![B::MAX; nb];
    for (new_id, &old_id) in order.iter().enumerate() {
        old_to_new[old_id] = new_id as B;
    }
    let mut old_blocks: Vec<Option<Block>> = f.blocks.drain(..).map(Some).collect();
    let mut new_blocks = Vec::with_capacity(order.len());
    for &old_id in &order {
        let mut blk = old_blocks[old_id].take().expect("unique in RPO");
        let mut new_preds = Vec::with_capacity(blk.preds.len());
        let mut keep_idx: Option<Vec<usize>> = None;
        for (k, &p) in blk.preds.iter().enumerate() {
            let mapped = old_to_new[p as usize];
            if mapped != B::MAX {
                new_preds.push(mapped);
            } else if keep_idx.is_none() {
                keep_idx = Some((0..k).collect());
            }
            if mapped != B::MAX {
                if let Some(ref mut ki) = keep_idx {
                    ki.push(k);
                }
            }
        }
        if let Some(ref ki) = keep_idx {
            for &iv in &blk.insts {
                let Op::Phi(ref mut ins) = f.insts[iv as usize].op else {
                    break;
                };
                *ins = ki.iter().map(|&k| ins[k]).collect();
            }
        }
        blk.preds = new_preds;
        match &mut blk.term {
            Term::Jump(t) => *t = old_to_new[*t as usize],
            Term::Branch { t, f: fb, .. } => {
                *t = old_to_new[*t as usize];
                *fb = old_to_new[*fb as usize];
            }
            Term::Switch { targets, default, .. } => {
                for opt in targets.iter_mut() {
                    if let Some(tb) = opt {
                        *tb = old_to_new[*tb as usize];
                    }
                }
                *default = old_to_new[*default as usize];
            }
            Term::Return(_) | Term::Exit => {}
        }
        new_blocks.push(blk);
    }
    f.blocks = new_blocks;
    for inst in &mut f.insts {
        if let Some(&m) = old_to_new.get(inst.block as usize) {
            if m != B::MAX {
                inst.block = m;
            }
        }
    }
}

fn redirect_term(term: &mut Term, old: B, new: B) {
    match term {
        Term::Jump(t) => {
            if *t == old {
                *t = new;
            }
        }
        Term::Branch { t, f, .. } => {
            if *t == old {
                *t = new;
            }
            if *f == old {
                *f = new;
            }
        }
        Term::Switch { targets, default, .. } => {
            for opt in targets.iter_mut() {
                if *opt == Some(old) {
                    *opt = Some(new);
                }
            }
            if *default == old {
                *default = new;
            }
        }
        Term::Return(_) | Term::Exit => {}
    }
}

// ── Natural-Loop LICM ───────────────────────────────────────────────────────

struct NatLoop {
    header: usize,
    body: Vec<bool>,
    body_count: usize,
    dom_all_latches: Vec<bool>,
}

fn is_pure_licm_op(op: &Op, loop_stores_slot: bool) -> bool {
    match op {
        Op::IsAtomOrPrim(_)
        | Op::IsIdentityVal(_)
        | Op::IsFid { .. }
        | Op::I32ToF64(_)
        | Op::F64ToI32(_)
        | Op::Box(_)
        | Op::NotB(_)
        | Op::BitNotI(_)
        | Op::NegF(_)
        | Op::AddF(..)
        | Op::SubF(..)
        | Op::MulF(..)
        | Op::DivF(..)
        | Op::Bit(..)
        | Op::UshrI(..)
        | Op::UshrF(..)
        | Op::ImulI(..)
        | Op::CmpF(..)
        | Op::CmpI(..)
        | Op::InRangeI(..)
        | Op::InBitmaskI(..)
        | Op::CmpB(..)
        | Op::StrictEqBits(..)
        | Op::StrictEqAtom { .. }
        | Op::F64Truthy(_)
        | Op::I32Truthy(_)
        | Op::TypeOfIs { .. }
        | Op::Clz32(_)
        | Op::NumIs(..)
        | Op::MinMaxF(..)
        | Op::MinMaxI(..)
        | Op::MathF1(..) => true,
        Op::LoadSlot { .. } | Op::CharCodeStr(_) => !loop_stores_slot,
        _ => false,
    }
}

/// The element stores of a loop or function that move nothing, and the
/// pushes to Arrays and pops (`Op::ArrPush`, `Op::ArrPop`, `Op::ArrPut`).
#[derive(Clone, Copy, Default)]
struct ElemStores {
    /// To plain Arrays.
    arrays: bool,
    /// To buffers, through typed arrays and DataViews.
    buffers: bool,
    /// At the ends of Arrays, whose lengths change, and whose elements may
    /// move.
    appends: bool,
}

impl ElemStores {
    fn note(&mut self, op: &Op) {
        self.arrays |= matches!(op, Op::ArrSet { .. } | Op::ArrPut { .. });
        self.appends |= matches!(op, Op::ArrPush { .. } | Op::ArrPop(_) | Op::ArrPut { .. });
        self.buffers |= matches!(op, Op::TaSet { .. } | Op::DvSet { .. });
    }
}

/// Whether `v` is a read of the one shape its site has met that a call answers
/// for any other: `guard_loop_reads` may guard it instead.
fn guardable_read(f: &Func, v: V, generic: Option<&FxHashSet<u32>>) -> bool {
    let inst = &f.insts[v as usize];
    let Some((_, shape, _, ip)) = one_shape_read(f, v) else {
        return false;
    };
    let known = |s: u32| generic.is_some_and(|g| g.contains(&s));
    shape != crate::shape::DICT
        && shape != crate::shape::EMPTY
        && inst.fs.is_some_and(|fs| f.states[fs as usize].ip == ip)
        && !known(ip)
        && !known(ip | super::build::SPEC_ANY_BIT)
        && !known(super::build::ALL_SITES)
}

/// The object, shape, slot and position of a read whose slow path is a call,
/// by itself or behind a test of the shape it shares (`try_shape_cse`).
fn one_shape_read(f: &Func, v: V) -> Option<(V, u32, u32, u32)> {
    match f.insts[v as usize].op {
        Op::GetPropShape { obj, shape, slot, slow: PropSlow::Top { ip, .. } } => Some((obj, shape, slot, ip)),
        Op::LoadSlotOrSlow { vals, obj, slot, slow: PropSlow::Top { ip, .. } } => match f.insts[vals as usize].op {
            Op::TryShapeVals { obj: o, shape } if o == obj => Some((obj, shape, slot, ip)),
            _ => None,
        },
        _ => None,
    }
}

env_off_switch! {
    fn guard_loop_reads_enabled() = "ZIPP_NO_OPT_GUARD_LOOP_READS"
}

/// `reads` (`guardable_read`) as guards at their own bytecode, which deopt for
/// another shape: nothing else in their loop can run user code, so that what
/// the loop goes by (its arrays' addresses, its globals) holds throughout.
fn guard_loop_reads(f: &mut Func, reads: &[(usize, V)]) {
    for &(b, v) in reads {
        let (Some((obj, shape, slot, ip)), Some(fs)) = (one_shape_read(f, v), f.insts[v as usize].fs) else {
            continue;
        };
        let why = ip | super::build::SPEC_ANY_BIT;
        let mut state = f.states[fs as usize].clone();
        state.why = why;
        f.states.push(state);
        let vals = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ShapeVals { obj, shape },
            rep: Rep::Raw,
            fs: Some(f.states.len() as u32 - 1),
            block: b as B,
        });
        let pos = f.blocks[b].insts.iter().position(|&u| u == v).expect("the read is in its block");
        f.blocks[b].insts.insert(pos, vals);
        f.insts[v as usize].op = Op::LoadSlot { vals, slot };
        f.insts[v as usize].fs = None;
    }
}

fn is_guard_licm_op(
    op: &Op,
    loop_reshapes: bool,
    loop_stores_global: bool,
    loop_stores_slot: bool,
    loop_stores_elem: ElemStores,
) -> bool {
    match op {
        Op::ArrGet { .. } => !loop_reshapes && !loop_stores_elem.arrays && !loop_stores_elem.appends,
        Op::TaGet { .. } => !loop_reshapes && !loop_stores_elem.buffers,
        Op::LoadGlobal(_) | Op::LoadGlobalOrUndef(_) | Op::RouteGuard => !loop_stores_global,
        Op::GuardConstObj { .. }
        | Op::StaticVals { .. }
        | Op::GuardClass { .. }
        | Op::ShapeVals { .. }
        | Op::ShapeValsAny { .. }
        | Op::ClassConst { .. }
        | Op::PrivOnce { .. } => !loop_reshapes,
        Op::GuardCharCodeStr(_)
        | Op::GuardStrFn(..)
        | Op::GuardSuper { .. }
        | Op::GuardNew { .. }
        | Op::GuardArrIter
        | Op::GuardArrayFn(_)
        | Op::DvIntrinsic { .. } => {
            !loop_reshapes && !loop_stores_slot
        }
        Op::DvBase(_) | Op::DvLen { .. } | Op::TaBase { .. } | Op::TaLen { .. } | Op::GuardArrProto(_)
        | Op::GuardArr(_) => !loop_reshapes,
        Op::ArrBase(_) | Op::ArrLen { .. } | Op::Length { pure_deopt: true, .. } => {
            !loop_reshapes && !loop_stores_elem.appends
        }
        Op::GuardNotSame(..) => true,
        Op::MathGuard { .. } => !loop_reshapes && !loop_stores_global,
        Op::GuardFid { .. }
        | Op::TaggedToF64(_)
        | Op::TaggedToI32(_)
        | Op::TaggedToI32Exact(_) => true,
        _ => false,
    }
}

/// The value whose length or elements `op` answers by.
fn sized_by(op: &Op) -> Option<V> {
    match *op {
        Op::ArrBase(o) | Op::ArrLen { obj: o, .. } | Op::ArrGet { obj: o, .. } | Op::Length { obj: o, .. } => Some(o),
        _ => None,
    }
}

/// Whether `a` and `b` are never one Array: one of them is made in this body,
/// after the other was known.
fn never_one_array(f: &Func, idom: &[usize], a: V, b: V) -> bool {
    let made = |v: V| matches!(f.insts[v as usize].op, Op::NewArrayLit { .. } | Op::IterToArray { .. });
    let before = |x: V, y: V| {
        let (bx, by) = (f.insts[x as usize].block as usize, f.insts[y as usize].block as usize);
        if bx != by {
            // (Not of a preheader made since `idom` was.)
            return bx.max(by) < idom.len() && dominates(bx, by, idom);
        }
        f.blocks[bx].insts.iter().find(|&&v| v == x || v == y) == Some(&x)
    };
    a != b && ((made(a) && made(b)) || (made(a) && before(b, a)) || (made(b) && before(a, b)))
}

/// `obj.push(...)` and `obj.pop()` at the `array_fn_sites` as `Op::ArrPush`
/// and `Op::ArrPop`, so that nothing
/// known of objects, globals and other Arrays is forgotten at it. `early`:
/// leave the stacks of literals, which `scalarize_stack_lits` looks for later,
/// as they are.
pub(crate) fn lower_array_fns(f: &mut Func, early: bool) {
    use super::build::{ArrayFn, MethodIntr};
    if f.array_fn_sites.is_empty() {
        return;
    }
    let popped: FxHashSet<V> = f
        .insts
        .iter()
        .filter_map(|i| match i.op {
            Op::CallOut { lane: CallLane::Method { obj_v, intr: Some(MethodIntr::Pop), .. }, .. } if early => Some(obj_v),
            _ => None,
        })
        .collect();
    let bits = f.heap.map_or(0, |h| h.push_intrinsic_bits);
    for b in 0..f.blocks.len() {
        let mut idx = 0;
        while idx < f.blocks[b].insts.len() {
            let v = f.blocks[b].insts[idx];
            idx += 1;
            let Op::CallOut { ip, argc, ref lane, .. } = f.insts[v as usize].op else { continue };
            let (obj, args, read) = match *lane {
                CallLane::Method { obj_v, args_v, .. } => (obj_v, args_v, None),
                CallLane::Plain { callee_v, this_v: Some(this), args_v, .. } => match f.insts[callee_v as usize].op {
                    Op::CallOut { ip: at, lane: CallLane::Prop { obj_v, .. }, .. }
                        if obj_v == this && f.array_fn_sites.contains(&at) =>
                    {
                        (this, [args_v[0], args_v[1], args_v[2], None], Some(callee_v))
                    }
                    Op::ConstTagged(c) if c == bits => (this, [args_v[0], args_v[1], args_v[2], None], None),
                    _ => continue,
                },
                _ => continue,
            };
            let vals: Vec<V> = args[..args.len().min(argc as usize)].iter().copied().flatten().collect();
            let (Some(fs), true) = (f.insts[v as usize].fs, f.array_fn_sites.contains(&ip)) else { continue };
            if vals.len() != argc as usize
                || f.insts[obj as usize].rep != Rep::Tagged
                || (popped.contains(&obj) && matches!(f.insts[obj as usize].op, Op::NewArrayLit { .. }))
            {
                continue;
            }
            // (Neither is taken with any other number of arguments.)
            let kind = if argc == 0 { ArrayFn::Pop } else { ArrayFn::Push };
            let guard = |f: &mut Func, op: Op, rep: Rep, fs: u32, block: B| {
                f.insts.push(Inst { op, rep, fs: Some(fs), block });
                f.insts.len() as V - 1
            };
            if let Some(read) = read {
                // The split form: `push` is read, the arguments are worked
                // out, and what was read is called.
                let (Some(rs), rb) = (f.insts[read as usize].fs, f.insts[read as usize].block) else { continue };
                let guards = [
                    guard(f, Op::GuardArr(obj), Rep::Void, rs, rb),
                    guard(f, Op::GuardArrProto(obj), Rep::Void, rs, rb),
                    guard(f, Op::GuardArrayFn(kind), Rep::Void, rs, rb),
                ];
                let at = f.blocks[rb as usize].insts.iter().position(|&u| u == read).expect("the read is in its block");
                f.blocks[rb as usize].insts.splice(at..at, guards);
                f.insts[read as usize].op = Op::ConstTagged(bits);
                f.insts[read as usize].fs = None;
                if rb as usize == b {
                    idx += guards.len();
                }
            } else if matches!(f.insts[v as usize].op, Op::CallOut { lane: CallLane::Method { .. }, .. }) {
                let g = guard(f, Op::GuardArrayFn(kind), Rep::Void, fs, b as B);
                f.blocks[b].insts.insert(idx - 1, g);
                idx += 1;
            }
            f.insts[v as usize].op = match kind {
                ArrayFn::Push => Op::ArrPush { obj, vals },
                ArrayFn::Pop => Op::ArrPop(obj),
            };
        }
    }
    if early {
        return;
    }
    // Few programs read the length it answers.
    let mut read = vec![false; f.insts.len()];
    for blk in &f.blocks {
        for &v in &blk.insts {
            match &f.insts[v as usize].op {
                Op::Phi(ins) => ins.iter().for_each(|&u| read[u as usize] = true),
                op => op.for_each_operand(|u| read[u as usize] = true),
            }
        }
        match blk.term {
            Term::Branch { cond: u, .. } | Term::Switch { val: u, .. } | Term::Return(u) => read[u as usize] = true,
            Term::Jump(_) | Term::Exit => {}
        }
        for &(_, u) in blk.entry_state.iter().flat_map(|(_, regs)| regs) {
            read[u as usize] = true;
        }
    }
    for state in &f.states {
        state.for_each_val(|u| read[u as usize] = true);
    }
    for (i, _) in f.insts.iter_mut().zip(read).filter(|(i, read)| !read && matches!(i.op, Op::ArrPush { .. })) {
        i.rep = Rep::Void;
    }
}

type EntryVirts = FxHashMap<usize, (Vec<(u16, V)>, Vec<(u16, u32, Vec<(u16, V)>)>)>;

fn licm(f: &mut Func, entry_virts: &EntryVirts, generic: Option<&FxHashSet<u32>>) {
    let nb = f.blocks.len();
    if nb <= 1 {
        return;
    }
    let idom = compute_idom(f);
    // Group all back-edges by header.
    let mut latches_by_header: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for bi in 0..nb {
        for s in f.blocks[bi].term.succs() {
            let h = s as usize;
            if h != 0 && dominates(h, bi, &idom) {
                latches_by_header.entry(h).or_default().push(bi);
            }
        }
    }
    if latches_by_header.is_empty() {
        return;
    }
    let mut loops: Vec<NatLoop> = Vec::with_capacity(latches_by_header.len());
    let mut work = Vec::new();
    for (header, latches) in latches_by_header {
        let mut body = vec![false; nb];
        body[header] = true;
        let mut body_count = 1usize;
        for &l in &latches {
            if !body[l] {
                body[l] = true;
                body_count += 1;
                work.push(l);
            }
        }
        while let Some(u) = work.pop() {
            for &p in &f.blocks[u].preds {
                let pi = p as usize;
                if !body[pi] {
                    body[pi] = true;
                    body_count += 1;
                    work.push(pi);
                }
            }
        }
        let mut dom_all_latches = vec![false; nb];
        for b in 0..nb {
            if body[b] && latches.iter().all(|&l| dominates(b, l, &idom)) {
                dom_all_latches[b] = true;
            }
        }
        loops.push(NatLoop {
            header,
            body,
            body_count,
            dom_all_latches,
        });
    }
    // Innermost loops first so hoisted invariants cascade out of outer loops.
    loops.sort_unstable_by_key(|l| (l.body_count, l.header));

    let mut any_preheader_created = false;
    let mut li = 0;
    while li < loops.len() {
        let h = loops[li].header;
        let outside_preds: Vec<B> = f.blocks[h]
            .preds
            .iter()
            .copied()
            .filter(|&p| !loops[li].body[p as usize])
            .collect();
        if outside_preds.is_empty() {
            li += 1;
            continue;
        }
        // Loop-wide side-effect summary.
        let mut loop_reshapes = false;
        let mut loop_stores_global = false;
        let mut loop_stores_slot = false;
        let mut loop_stores_elem = ElemStores::default();
        let mut reads: Vec<(usize, V)> = Vec::new();
        // The Arrays appended to, each with a state of its append.
        let mut appended: Vec<(V, u32)> = Vec::new();
        for b in 0..f.blocks.len() {
            if !loops[li].body[b] {
                continue;
            }
            for &v in &f.blocks[b].insts {
                let op = &f.insts[v as usize].op;
                loop_stores_elem.note(op);
                if let (&(Op::ArrPush { obj, .. } | Op::ArrPop(obj) | Op::ArrPut { obj, .. }), Some(s)) =
                    (op, f.insts[v as usize].fs)
                {
                    if appended.iter().all(|a| a.0 != obj) {
                        appended.push((obj, s));
                    }
                }
                if op.may_reshape() {
                    if guard_loop_reads_enabled() && guardable_read(f, v, generic) {
                        reads.push((b, v));
                        continue;
                    }
                    loop_reshapes = true;
                    loop_stores_global = true;
                    loop_stores_slot = true;
                    break;
                }
                match op {
                    Op::StoreGlobal(..) => loop_stores_global = true,
                    Op::StoreSlot { .. } => loop_stores_slot = true,
                    _ => {}
                }
            }
            if loop_reshapes {
                break;
            }
        }
        // Check whether header `h` has a valid entry state whose values all
        // resolve cleanly at the preheader (defined outside `body` or phis of `h`).
        let val_ok_at_pre = |u: V| {
            let ub = f.insts[u as usize].block as usize;
            !loops[li].body[ub] || (ub == h && matches!(f.insts[u as usize].op, Op::Phi(_)))
        };
        let entry_ok = f.blocks[h].entry_state.as_ref().is_some_and(|(_, regs)| {
            regs.iter().all(|&(_, u)| val_ok_at_pre(u))
        }) && entry_virts.get(&h).is_none_or(|(vc, vcl)| {
            vc.iter().all(|&(_, u)| val_ok_at_pre(u))
                && vcl
                    .iter()
                    .all(|(_, _, caps)| caps.iter().all(|&(_, u)| val_ok_at_pre(u)))
        });

        if !loop_reshapes && !reads.is_empty() {
            // Worth it when something in the loop may then leave it.
            let outside = |u: V| !loops[li].body[f.insts[u as usize].block as usize];
            let leaves = |b: usize| {
                f.blocks[b].insts.iter().any(|&v| {
                    let inst = &f.insts[v as usize];
                    let mut fixed = matches!(inst.op, Op::GetPropShape { .. })
                        || (inst.fs.is_some()
                            && !is_guard_licm_op(
                                &inst.op,
                                true,
                                true,
                                true,
                                ElemStores { arrays: true, buffers: true, appends: true },
                            )
                            && is_guard_licm_op(
                                &inst.op,
                                false,
                                loop_stores_global,
                                loop_stores_slot,
                                loop_stores_elem,
                            ));
                    inst.op.for_each_operand(|u| fixed &= outside(u));
                    fixed
                })
            };
            if entry_ok && (0..f.blocks.len()).any(|b| loops[li].dom_all_latches[b] && leaves(b)) {
                guard_loop_reads(f, &reads);
            } else {
                loop_reshapes = true;
                loop_stores_global = true;
                loop_stores_slot = true;
            }
        }

        let body_ops = || {
            let in_loop = |&(b, _): &(usize, &Block)| loops[li].body[b];
            f.blocks.iter().enumerate().filter(in_loop).flat_map(|(_, blk)| &blk.insts).map(|&v| &f.insts[v as usize].op)
        };
        let captures_fixed = entry_ok
            && !loop_reshapes
            && hoist_captures_enabled()
            && body_ops().any(reads_capture)
            && body_ops().all(loop_keeps_captures);

        // Fixpoint selection of invariant instructions from always-executed blocks.
        let mut hoisted: Vec<(usize, V)> = Vec::new();
        let mut hoisted_set: FxHashSet<V> = FxHashSet::default();
        // What must not be one of the Arrays appended to for that.
        let mut apart: Vec<(V, V, u32)> = Vec::new();
        let mut changed = true;
        while changed {
            changed = false;
            for b in 0..f.blocks.len() {
                if !loops[li].dom_all_latches[b] {
                    continue;
                }
                for &v in &f.blocks[b].insts {
                    if hoisted_set.contains(&v) {
                        continue;
                    }
                    let inst = &f.insts[v as usize];
                    let eligible = if let Op::HotVals(obj) = inst.op {
                        // Never hoist `HotVals(obj)` ahead of an unhoisted
                        // `GuardClass`/`ShapeVals` in the loop body that proves
                        // `obj` is a heap object of the expected shape.
                        !loop_reshapes
                            && !(0..f.blocks.len()).any(|lb| {
                                loops[li].body[lb]
                                    && f.blocks[lb].insts.iter().any(|&iv| {
                                        !hoisted_set.contains(&iv)
                                            && matches!(
                                                f.insts[iv as usize].op,
                                                Op::GuardClass { obj: o, .. }
                                                    | Op::ShapeVals { obj: o, .. }
                                                    | Op::ShapeValsAny { obj: o, .. }
                                                    if o == obj
                                            )
                                    })
                            })
                    } else if matches!(inst.op, Op::TryShapeVals { .. }) {
                        !loop_reshapes
                    } else if reads_capture(&inst.op) {
                        captures_fixed
                    } else if inst.fs.is_none() {
                        is_pure_licm_op(&inst.op, loop_stores_slot)
                    } else {
                        // An append to one Array leaves the others as they are.
                        let others = sized_by(&inst.op).filter(|&o| {
                            entry_ok
                                && !appended.is_empty()
                                && !loop_reshapes
                                && appended.iter().all(|&(a, _)| {
                                    let fixed = |u: V| {
                                        !loops[li].body[f.insts[u as usize].block as usize] || hoisted_set.contains(&u)
                                    };
                                    a != o && (never_one_array(f, &idom, a, o) || (fixed(a) && fixed(o)))
                                })
                        });
                        let mut stores = loop_stores_elem;
                        stores.appends &= others.is_none();
                        let ok = entry_ok
                            && is_guard_licm_op(
                                &inst.op,
                                loop_reshapes,
                                loop_stores_global,
                                loop_stores_slot,
                                stores,
                            );
                        if let (Some(o), true) = (others, ok) {
                            for &(a, s) in &appended {
                                if !never_one_array(f, &idom, a, o) && apart.iter().all(|p| (p.0, p.1) != (o, a)) {
                                    apart.push((o, a, s));
                                }
                            }
                        }
                        ok
                    };
                    if !eligible {
                        continue;
                    }
                    let mut inv = true;
                    inst.op.for_each_operand(|u| {
                        let ub = f.insts[u as usize].block as usize;
                        if loops[li].body[ub] && !hoisted_set.contains(&u) {
                            inv = false;
                        }
                    });
                    if inv {
                        hoisted_set.insert(v);
                        hoisted.push((b, v));
                        changed = true;
                    }
                }
            }
        }
        // All-paths `LoadGlobal(g)` hoisting: when `!loop_stores_global && entry_ok`,
        // if a global `g` is loaded on every path from some always-executed loop
        // block (`dom_all_latches`) to the loop latches (e.g. across an if/else chain
        // like UTF-8 encoding branches in `crcUpdate`), hoist one `LoadGlobal(g)`
        // to the preheader so `dom_gvn` eliminates every in-loop reload.
        let mut hoist_all_paths_lg: Vec<(u32, u32)> = Vec::new();
        if !loop_stores_global && entry_ok && super::opt_local_closure_sroa_enabled() {
            let mut already_lg: FxHashSet<u32> = FxHashSet::default();
            for &(_, v) in &hoisted {
                if let Op::LoadGlobal(g) = f.insts[v as usize].op {
                    already_lg.insert(g);
                }
            }
            let mut cand_lgs: Vec<(u32, u32)> = Vec::new();
            let mut seen_cand: FxHashSet<u32> = FxHashSet::default();
            for b in 0..f.blocks.len() {
                if !loops[li].body[b] {
                    continue;
                }
                for &v in &f.blocks[b].insts {
                    if let Op::LoadGlobal(g) = f.insts[v as usize].op {
                        if !already_lg.contains(&g) && seen_cand.insert(g) {
                            if let Some(s) = f.insts[v as usize].fs {
                                cand_lgs.push((g, f.states[s as usize].why));
                            }
                        }
                    }
                }
            }
            for (g, why) in cand_lgs {
                let nb_now = f.blocks.len();
                let mut must_lg = vec![false; nb_now];
                for b in 0..nb_now {
                    if loops[li].body[b]
                        && f.blocks[b]
                            .insts
                            .iter()
                            .any(|&v| matches!(f.insts[v as usize].op, Op::LoadGlobal(gg) if gg == g))
                    {
                        must_lg[b] = true;
                    }
                }
                let mut prog = true;
                while prog {
                    prog = false;
                    for b in 0..nb_now {
                        if !loops[li].body[b] || must_lg[b] {
                            continue;
                        }
                        let mut any_succ = false;
                        let mut all_ok = true;
                        for s in f.blocks[b].term.succs() {
                            any_succ = true;
                            let si = s as usize;
                            if !loops[li].body[si] || si == h || !must_lg[si] {
                                all_ok = false;
                                break;
                            }
                        }
                        if any_succ && all_ok {
                            must_lg[b] = true;
                            prog = true;
                        }
                    }
                }
                if (0..nb_now).any(|b| loops[li].dom_all_latches[b] && must_lg[b]) {
                    hoist_all_paths_lg.push((g, why));
                }
            }
        }
        if hoisted.is_empty() && hoist_all_paths_lg.is_empty() {
            li += 1;
            continue;
        }

        // Reuse dedicated preheader or split a new one on all outside edges into `h`.
        let mut h_phi_to_pre: FxHashMap<V, V> = FxHashMap::default();
        let pre: usize = if outside_preds.len() == 1
            && matches!(f.blocks[outside_preds[0] as usize].term, Term::Jump(t) if t == h as B)
        {
            let p = outside_preds[0] as usize;
            let pidx = f.blocks[h]
                .preds
                .iter()
                .position(|&q| q as usize == p)
                .expect("outside pred in h.preds");
            for &phi in &f.blocks[h].insts {
                if let Op::Phi(ins) = &f.insts[phi as usize].op {
                    h_phi_to_pre.insert(phi, ins[pidx]);
                }
            }
            p
        } else {
            let pre_id = f.blocks.len();
            for &op in &outside_preds {
                redirect_term(&mut f.blocks[op as usize].term, h as B, pre_id as B);
            }
            let mut out_indices = Vec::new();
            let mut in_indices = Vec::new();
            let mut inside_preds = Vec::new();
            for (idx, &p) in f.blocks[h].preds.iter().enumerate() {
                if loops[li].body[p as usize] {
                    in_indices.push(idx);
                    inside_preds.push(p);
                } else {
                    out_indices.push(idx);
                }
            }
            let mut pre_insts: Vec<V> = Vec::new();
            let h_insts_snapshot = f.blocks[h].insts.clone();
            for phi in h_insts_snapshot {
                let Op::Phi(ins) = f.insts[phi as usize].op.clone() else {
                    break;
                };
                let out_ins: Vec<V> = out_indices.iter().map(|&idx| ins[idx]).collect();
                let in_ins: Vec<V> = in_indices.iter().map(|&idx| ins[idx]).collect();
                let pre_val = if out_ins.len() == 1 || out_ins.iter().all(|&x| x == out_ins[0]) {
                    out_ins[0]
                } else {
                    let pv = f.insts.len() as V;
                    let rep = f.insts[phi as usize].rep;
                    f.insts.push(Inst {
                        op: Op::Phi(out_ins),
                        rep,
                        fs: None,
                        block: pre_id as B,
                    });
                    pre_insts.push(pv);
                    pv
                };
                h_phi_to_pre.insert(phi, pre_val);
                let mut new_ins = Vec::with_capacity(1 + in_ins.len());
                new_ins.push(pre_val);
                new_ins.extend(in_ins);
                f.insts[phi as usize].op = Op::Phi(new_ins);
            }
            let mut new_h_preds = Vec::with_capacity(1 + inside_preds.len());
            new_h_preds.push(pre_id as B);
            new_h_preds.extend(inside_preds);
            f.blocks[h].preds = new_h_preds;
            f.blocks.push(Block {
                insts: pre_insts,
                term: Term::Jump(h as B),
                preds: outside_preds,
                entry_state: None,
            });
            any_preheader_created = true;
            // Extend membership bitvectors for all outer loops.
            for outer in &mut loops[li + 1..] {
                let inside = outer.body[h];
                outer.body.push(inside);
                outer.dom_all_latches.push(inside && outer.dom_all_latches[h]);
            }
            pre_id
        };

        // Precompute `pre`-substituted `FrameState` entries lazily per `why`.
        let pre_entry = f.blocks[h].entry_state.as_ref().map(|(ip, regs)| {
            let map_v = |u: V| h_phi_to_pre.get(&u).copied().unwrap_or(u);
            let mapped: Vec<(u16, V)> = regs.iter().map(|&(r, u)| (r, map_v(u))).collect();
            let (vcells, vclos) = match entry_virts.get(&h) {
                Some((vc, vcl)) => (
                    vc.iter().map(|&(r, u)| (r, map_v(u))).collect(),
                    vcl.iter()
                        .map(|(r, mc_ip, caps)| {
                            (
                                *r,
                                *mc_ip,
                                caps.iter().map(|&(cr, u)| (cr, map_v(u))).collect(),
                            )
                        })
                        .collect(),
                ),
                None => (Vec::new(), Vec::new()),
            };
            (*ip, mapped, vcells, vclos)
        });
        let mut fs_by_why: FxHashMap<u32, u32> = FxHashMap::default();

        // Remove hoisted instructions from their original blocks and append to `pre`.
        let mut by_block: FxHashMap<usize, FxHashSet<V>> = FxHashMap::default();
        for &(b, v) in &hoisted {
            by_block.entry(b).or_default().insert(v);
        }
        for (b, set) in by_block {
            f.blocks[b].insts.retain(|v| !set.contains(v));
        }
        for (_, v) in hoisted {
            if let Some(orig_s) = f.insts[v as usize].fs {
                let why = f.states[orig_s as usize].why;
                let new_s = *fs_by_why.entry(why).or_insert_with(|| {
                    let (ip, ref regs, ref vcells, ref vclos) =
                        pre_entry.as_ref().expect("guard hoist requires entry_state");
                    let id = f.states.len() as u32;
                    f.states.push(FrameState {
                        ip: *ip,
                        why,
                        regs: regs.clone(),
                        virt_cells: vcells.clone(),
                        virt_closures: vclos.clone(),
                        virt_objs: Vec::new(),
                    });
                    id
                });
                f.insts[v as usize].fs = Some(new_s);
            }
            f.insts[v as usize].block = pre as B;
            f.blocks[pre].insts.push(v);
        }
        for (o, a, s) in apart {
            // (Some may be of what was not hoisted after all.)
            let outside = |u: V| f.insts[u as usize].block as usize == pre || !loops[li].body[f.insts[u as usize].block as usize];
            if !outside(o) || !outside(a) {
                continue;
            }
            let why = f.states[s as usize].why;
            let new_s = *fs_by_why.entry(why).or_insert_with(|| {
                let (ip, ref regs, ref vcells, ref vclos) = pre_entry.as_ref().expect("guard hoist requires entry_state");
                f.states.push(FrameState {
                    ip: *ip,
                    why,
                    regs: regs.clone(),
                    virt_cells: vcells.clone(),
                    virt_closures: vclos.clone(),
                    virt_objs: Vec::new(),
                });
                f.states.len() as u32 - 1
            });
            let g = f.insts.len() as V;
            f.insts.push(Inst { op: Op::GuardNotSame(o, a), rep: Rep::Void, fs: Some(new_s), block: pre as B });
            f.blocks[pre].insts.push(g);
        }
        for (g, why) in hoist_all_paths_lg {
            let new_s = *fs_by_why.entry(why).or_insert_with(|| {
                let (ip, ref regs, ref vcells, ref vclos) =
                    pre_entry.as_ref().expect("guard hoist requires entry_state");
                let id = f.states.len() as u32;
                f.states.push(FrameState {
                    ip: *ip,
                    why,
                    regs: regs.clone(),
                    virt_cells: vcells.clone(),
                    virt_closures: vclos.clone(),
                    virt_objs: Vec::new(),
                });
                id
            });
            let lg_v = f.insts.len() as V;
            f.insts.push(Inst {
                op: Op::LoadGlobal(g),
                rep: Rep::Tagged,
                fs: Some(new_s),
                block: pre as B,
            });
            f.blocks[pre].insts.push(lg_v);
        }
        li += 1;
    }

    if any_preheader_created {
        rebuild_rpo(f);
    }
}

// ── Dominance-Based GVN ─────────────────────────────────────────────────────

env_off_switch! {
    /// Keep separate reads of the same binding even on a pure path.
    fn capture_read_reuse_enabled() = "ZIPP_NO_OPT_CAPTURE_READ_REUSE"
}

#[derive(Clone, Copy, PartialEq)]
enum Capture {
    Upval(u16),
    Cell(V),
}

#[derive(Default, Clone)]
struct GvnEnv {
    // Two recent reads cover an alternating subject and cursor without
    // allocating another map for every node in the dominator tree.
    captures: [Option<(Capture, V)>; 2],
    // Pure immutable expressions (survive all side effects).
    atoms: FxHashMap<V, V>,
    i2f: FxHashMap<V, V>,
    t2f: FxHashMap<V, V>,
    t2i: FxHashMap<V, V>,
    t2i_exact: FxHashMap<V, V>,
    f2i: FxHashMap<V, V>,
    boxed: FxHashMap<V, V>,
    /// `TaggedTruthy(x)` by `x`: `ToBoolean` runs no user code and reads
    /// nothing that changes (a string that grows in place is a new value).
    truthy: FxHashMap<V, V>,
    fids: FxHashSet<(V, u32)>,
    /// Constructors proved to be this value.
    new_callees: FxHashSet<(V, u64)>,
    // Reshape-sensitive expressions.
    shapes: FxHashMap<(V, u32), V>,
    try_shapes: FxHashMap<(V, u32), V>,
    shape_sets: Vec<(V, V)>,
    /// Shapes proven by a dominating `ShapeVals` (`Some(vals_v)`) or class guard
    /// (`None` until lazily materialized as `Op::HotVals(obj)`).
    proven_shapes: FxHashMap<(V, u32), Option<V>>,
    const_objs: FxHashSet<(V, u32, u32)>,
    statics: FxHashMap<(V, u32, u32), V>,
    classes: FxHashSet<(V, u32, u32, u32, u32)>,
    proto_polys: FxHashSet<(V, u16)>,
    class_consts: FxHashMap<(u64, super::super::ClassStamp), V>,
    priv_once: FxHashSet<usize>,
    math_guards: FxHashSet<(Option<V>, u32, u8)>,
    /// `GuardSuper` lanes passed since the last store of a slot or reshape.
    supers: Vec<u16>,
    /// The constructions proved still to be what they were, since then.
    news: Vec<&'static super::super::NewLanePlan>,
    /// `GuardArrIter` holds, and the Arrays `GuardArrProto` was asked of.
    arr_iter: bool,
    arr_protos: Vec<V>,
    /// As much of `GuardArr`.
    arrs: Vec<V>,
    /// What `GuardArrayFn` holds for.
    array_fns: Vec<super::build::ArrayFn>,
    lengths: FxHashMap<V, V>,
    // Global-sensitive expressions.
    globals: FxHashMap<u32, V>,
    globals_undef: FxHashMap<u32, V>,
    // Slot-sensitive expressions.
    slots: FxHashMap<(V, u32), V>,
    char_code_strs: FxHashMap<V, V>,
    guard_char_code_strs: FxHashMap<V, V>,
    guard_str_fns: FxHashMap<(V, super::build::StrFn), V>,
    /// `DvIntrinsic` accessors proved, `DvBase` and `DvLen` by their view.
    dv_slots: Vec<u8>,
    dv_bases: FxHashMap<V, V>,
    dv_lens: FxHashMap<V, V>,
    /// `TaBase` and `TaLen` by their array and kind.
    ta_bases: FxHashMap<(V, u8), V>,
    ta_lens: FxHashMap<(V, u8), V>,
    /// `ArrBase` and `ArrLen` by their array.
    arr_bases: FxHashMap<V, V>,
    arr_lens: FxHashMap<V, V>,
    /// `ArrGet` and `TaGet` by their address (one array's, of one kind), key
    /// and representation.
    elems: FxHashMap<(V, V, Rep), V>,
    // `priv_lanes`-proved private data fields: `(obj, brand, id) -> value`.
    priv_fields: FxHashMap<(V, u64, u32), V>,
}

/// Whether captured variables hold what they did after `op`: it is a pure
/// computation, a guard that leaves the compiled code, or a store of an
/// element.
fn keeps_captures(op: &Op) -> bool {
    op.is_imm()
        || is_pure_licm_op(op, false)
        || is_guard_licm_op(op, false, false, false, ElemStores::default())
        || matches!(
            op,
            Op::CharCodeAt { .. }
                | Op::StrHas { .. }
                | Op::AddIK(..)
                | Op::AddI(..)
                | Op::SubI(..)
                | Op::ModI(..)
                | Op::DvGet { .. }
                | Op::DvSet { .. }
                | Op::TaGet { .. }
                | Op::TaSet { .. }
                | Op::ArrGet { .. }
                | Op::ArrSet { .. }
                | Op::ArrPush { .. }
                | Op::ArrPop(_)
                | Op::ArrPut { .. }
        )
}

/// A read of a captured variable, or of a closure's `this`.
fn reads_capture(op: &Op) -> bool {
    matches!(op, Op::UpvalGet(_) | Op::CellGet { .. } | Op::CalleeUpvalGet { .. } | Op::CalleeThis { .. })
}

/// `keeps_captures` of an op that a loop with one in it may have besides.
fn loop_keeps_captures(op: &Op) -> bool {
    keeps_captures(op)
        || reads_capture(op)
        || matches!(
            op,
            Op::Phi(_)
                | Op::StoreGlobal(..)
                | Op::StoreSlot { .. }
                | Op::CbPut { .. }
                | Op::TaggedTruthy(_)
                | Op::StrictEqT(..)
                | Op::GetIndex { inlined: true, .. }
                | Op::GetPropShape { slow: PropSlow::Deopt, .. }
                | Op::GetPropPoly { slow: PropSlow::Deopt, .. }
                | Op::Literal { inlined: true, .. }
                | Op::NewArrayLit { inlined: true, .. }
                | Op::NewObject { inlined: true, .. }
        )
}

env_off_switch! {
    /// Read a captured variable in every round of a loop, as before.
    fn hoist_captures_enabled() = "ZIPP_NO_OPT_HOIST_CAPTURES"
}

impl GvnEnv {
    fn capture_read(&mut self, op: &Op, v: V) -> Option<V> {
        let key = match *op {
            Op::UpvalGet(idx) => Capture::Upval(idx),
            Op::CellGet { cell, .. } => Capture::Cell(cell),
            // Only preserve reads through pure computations and guards
            // that leave optimized code on failure. In particular, a call
            // or any write (even to a different capture) may alias a cell.
            _ => {
                if self.captures[0].is_some() && !keeps_captures(op) {
                    self.captures = [None; 2];
                }
                return None;
            }
        };
        for &(seen, prev) in self.captures.iter().flatten() {
            if seen == key {
                return Some(prev);
            }
        }
        self.captures = [Some((key, v)), self.captures[0]];
        None
    }

    /// Forgets what an append to one of `grown` changes.
    fn clear_grown(&mut self, f: &Func, idom: &[usize], grown: &[V]) {
        self.elems.clear();
        let same = |o: V| grown.iter().any(|&a| !never_one_array(f, idom, a, o));
        self.lengths.retain(|&o, _| !same(o));
        self.arr_bases.retain(|&o, _| !same(o));
        self.arr_lens.retain(|&o, _| !same(o));
    }

    fn clear_reshape(&mut self) {
        self.shapes.clear();
        self.try_shapes.clear();
        self.shape_sets.clear();
        self.proven_shapes.clear();
        self.const_objs.clear();
        self.statics.clear();
        self.classes.clear();
        self.proto_polys.clear();
        self.class_consts.clear();
        self.priv_once.clear();
        self.math_guards.clear();
        self.supers.clear();
        self.news.clear();
        self.arr_iter = false;
        self.arr_protos.clear();
        self.arrs.clear();
        self.array_fns.clear();
        self.lengths.clear();
        self.globals.clear();
        self.globals_undef.clear();
        self.slots.clear();
        self.char_code_strs.clear();
        self.guard_char_code_strs.clear();
        self.guard_str_fns.clear();
        self.dv_slots.clear();
        self.dv_bases.clear();
        self.dv_lens.clear();
        self.ta_bases.clear();
        self.ta_lens.clear();
        self.arr_bases.clear();
        self.arr_lens.clear();
        self.elems.clear();
        self.priv_fields.clear();
    }

    fn clear_globals(&mut self) {
        self.globals.clear();
        self.globals_undef.clear();
    }

    fn clear_slots(&mut self) {
        self.slots.clear();
        self.proto_polys.clear();
        self.supers.clear();
        self.news.clear();
        self.arr_iter = false;
        self.array_fns.clear();
        self.char_code_strs.clear();
        self.guard_char_code_strs.clear();
        self.guard_str_fns.clear();
        self.dv_slots.clear();
    }

    fn clear_priv(&mut self) {
        self.priv_fields.clear();
    }
}

fn resolve(subst: &[V], mut v: V) -> V {
    while subst[v as usize] != v {
        v = subst[v as usize];
    }
    v
}

/// Side effects on any CFG path strictly between dominator `d`'s exit and `c`'s
/// entry (including `c` itself if `c` is re-entered via a back-edge).
fn between_effects(
    d: usize,
    c: usize,
    f: &Func,
    blk_reshapes: &[bool],
    blk_stores_global: &[bool],
    blk_stores_slot: &[bool],
    blk_stores_priv: &[bool],
) -> (bool, bool, bool, bool) {
    let preds = &f.blocks[c].preds;
    if preds.len() == 1 && preds[0] as usize == d {
        return (false, false, false, false);
    }
    let nb = f.blocks.len();
    let mut seen = vec![false; nb];
    seen[d] = true;
    let mut work = Vec::new();
    for &p in preds {
        let pi = p as usize;
        if !seen[pi] {
            seen[pi] = true;
            work.push(pi);
        }
    }
    let mut any_reshape = false;
    let mut any_global = false;
    let mut any_slot = false;
    let mut any_priv = false;
    while let Some(u) = work.pop() {
        any_reshape |= blk_reshapes[u];
        any_global |= blk_stores_global[u];
        any_slot |= blk_stores_slot[u];
        any_priv |= blk_stores_priv[u];
        if any_reshape && any_global && any_slot && any_priv {
            break;
        }
        for &p in &f.blocks[u].preds {
            let pi = p as usize;
            if !seen[pi] {
                seen[pi] = true;
                work.push(pi);
            }
        }
    }
    (any_reshape, any_global, any_slot, any_priv)
}

/// A truthy shape guard or single-way class test proves a receiver shape.
struct EdgeShape {
    obj: V,
    shape: u32,
    class: Option<(u32, u32, u32)>,
}

/// Require the test to end the predecessor, with no intervening operation
/// that could change the receiver, and no other way to enter the true arm.
fn shape_on_true_edge(f: &Func, from: B, to: B) -> Option<EdgeShape> {
    let pred = &f.blocks[from as usize];
    let Term::Branch { cond, t, f: miss } = pred.term else {
        return None;
    };
    if t != to
        || t == miss
        || pred.insts.last() != Some(&cond)
        || f.blocks[to as usize].preds.as_slice() != [from]
    {
        return None;
    }
    match f.insts[cond as usize].op {
        Op::TruthyShape { obj, shape } => Some(EdgeShape { obj, shape, class: None }),
        Op::IsClassPoly { obj, ref ways, epoch } => {
            let &[(shape, class, ver)] = ways.as_slice() else { return None };
            Some(EdgeShape { obj, shape, class: Some((class, ver, epoch)) })
        }
        Op::IsProtoPoly { obj, plan } => {
            let p = &f.proto_poly_plans[plan as usize];
            if p.key_id != 0 {
                return None;
            }
            let &[shape] = p.recv_shapes.as_slice() else { return None };
            Some(EdgeShape { obj, shape, class: None })
        }
        _ => None,
    }
}

env_off_switch! {
    fn dispatch_field_reuse_enabled() = "ZIPP_NO_OPT_DISPATCH_FIELD_REUSE"
}

env_off_switch! {
    fn inline_literal_reuse_enabled() = "ZIPP_NO_OPT_INLINE_LITERAL_REUSE"
}

env_off_switch! {
    fn store_slot_forward_enabled() = "ZIPP_NO_OPT_STORE_SLOT_FORWARD"
}

/// Turn a monomorphic top-level read into a guard at the very same bytecode.
/// A getter or a different shape must resume *before* this access. Only the
/// success path can supply a stable value to GVN.
fn guard_slot_read(f: &mut Func, bi: usize, pos: usize, generic: Option<&FxHashSet<u32>>) {
    let read = f.blocks[bi].insts[pos];
    let first = &f.insts[read as usize];
    let Op::GetPropShape { obj, shape, slot, slow: PropSlow::Top { ip, .. } } = first.op else {
        return;
    };
    let Some(fs) = first.fs else { return };
    if shape == crate::shape::DICT || shape == crate::shape::EMPTY
        || f.states[fs as usize].ip != ip
        || generic.is_some_and(|g| g.contains(&ip) || g.contains(&super::build::ALL_SITES))
    {
        return;
    }
    let vals = f.insts.len() as V;
    f.insts.push(Inst {
        op: Op::ShapeVals { obj, shape },
        rep: Rep::Raw,
        fs: Some(fs),
        block: bi as B,
    });
    f.blocks[bi].insts.insert(pos, vals);
    f.insts[read as usize].op = Op::LoadSlot { vals, slot };
    f.insts[read as usize].fs = None;
}

/// Two common dispatch idioms read the same field again on the taken edge:
/// `if (p.item) p.item.kind` and `if (p.item.kind === k) cb(p.item)`.
/// In the latter case the kind read can itself be a getter. Guard it at
/// its own resume point too. GVN independently checks dominance, aliasing
/// and intervening effects before eliminating any actual read.
fn guard_dispatch_reads(f: &mut Func, generic: Option<&FxHashSet<u32>>) {
    for bi in 0..f.blocks.len() {
        let block = &f.blocks[bi];
        let Term::Branch { cond, t, f: other } = block.term else { continue };
        if t == other || t as usize <= bi || block.insts.last() != Some(&cond) {
            continue;
        }
        let next = &f.blocks[t as usize];
        if next.preds.as_slice() != [bi as B] {
            continue;
        }
        let ids = &block.insts;
        let (pos, nested) = match f.insts[cond as usize].op {
            Op::TaggedTruthy(a) if ids.len() >= 2 && ids[ids.len() - 2] == a => (ids.len() - 2, false),
            Op::StrictEqBits(true, kind, _) | Op::StrictEqH(true, kind, _) => {
                let Some(i) = ids[..ids.len() - 1].iter().rposition(|&v| v == kind) else { continue };
                if i == 0 || !ids[i + 1..ids.len() - 1].iter().all(|&v| {
                    matches!(f.insts[v as usize].op, Op::GuardConstObj { .. })
                }) {
                    continue;
                }
                let Op::GetPropShape { obj, slow: PropSlow::Top { .. }, .. } = f.insts[kind as usize].op else {
                    continue;
                };
                if obj != ids[i - 1] {
                    continue;
                }
                (i - 1, true)
            }
            _ => continue,
        };
        let Op::GetPropShape { obj, shape, slot, slow: PropSlow::Top { .. } } =
            f.insts[ids[pos] as usize].op else { continue };
        let Some((&first, rest)) = next.insts.split_first() else { continue };
        let repeated = match f.insts[first as usize].op {
            Op::GetPropShape { obj: o, shape: sh, slot: s, .. } => o == obj && sh == shape && s == slot,
            Op::ShapeVals { obj: o, shape: sh } if o == obj && sh == shape => rest.iter()
                .take_while(|&&v| matches!(f.insts[v as usize].op, Op::LoadSlot { .. } | Op::GuardClass { .. }))
                .any(|&v| matches!(f.insts[v as usize].op, Op::LoadSlot { vals, slot: s } if vals == first && s == slot)),
            _ => false,
        };
        if repeated {
            if nested {
                guard_slot_read(f, bi, pos + 1, generic);
            }
            guard_slot_read(f, bi, pos, generic);
        }
    }
}

/// For `if (p.items.length > 0) ... p.items[p.items.length - 1]`, the
/// isolated first read normally has a slow path that can call a getter.
/// Guard that read at its own bytecode position instead. On a miss the
/// interpreter performs both reads, even if the first getter changes p's
/// shape. On success ordinary GVN can reuse the slot and its pure length.
fn guard_repeated_length_reads(f: &mut Func, generic: Option<&FxHashSet<u32>>) {
    for bi in 0..f.blocks.len() {
        let block = &f.blocks[bi];
        let Term::Branch { cond, t, f: miss } = block.term else { continue };
        let &[.., read, len, cmp] = block.insts.as_slice() else { continue };
        if cmp != cond || t == miss
            || !matches!(f.insts[cmp as usize].op, Op::CmpI(_, a, b) if a == len || b == len)
            || !matches!(f.insts[len as usize].op, Op::Length { obj, pure_deopt: true, .. } if obj == read)
        {
            continue;
        }
        let Op::GetPropShape { obj, shape, slot, .. } = f.insts[read as usize].op else {
            continue;
        };
        let repeated = [t, miss].into_iter().any(|to| {
            let next = &f.blocks[to as usize];
            let &[vals, load, length, ..] = next.insts.as_slice() else { return false };
            to as usize > bi && next.preds.as_slice() == [bi as B]
                && matches!(f.insts[vals as usize].op, Op::ShapeVals { obj: o, shape: sh }
                    if o == obj && sh == shape)
                && matches!(f.insts[load as usize].op, Op::LoadSlot { vals: v, slot: s }
                    if v == vals && s == slot)
                && matches!(f.insts[length as usize].op, Op::Length { obj: o, pure_deopt: true, .. }
                    if o == load)
        });
        if repeated {
            let pos = block.insts.len() - 3;
            guard_slot_read(f, bi, pos, generic);
        }
    }
}

env_off_switch! {
    fn proven_poly_slot_enabled() = "ZIPP_NO_OPT_PROVEN_POLY_SLOT"
}

fn dom_gvn(f: &mut Func, use_class_edges: bool) -> bool {
    let nb = f.blocks.len();
    let idom = compute_idom(f);
    let mut children = vec![Vec::new(); nb];
    for b in 1..nb {
        let d = idom[b];
        if d < nb {
            children[d].push(b);
        }
    }
    let forward_slots = use_class_edges && store_slot_forward_enabled();
    let reuse_captures = use_class_edges && capture_read_reuse_enabled();
    let proven_poly = use_class_edges && proven_poly_slot_enabled();
    let priv_gvn = super::opt_priv_gvn_enabled();
    // (Not those of fields the receivers' own maps hold: other operations
    // reach the same slots.)
    let priv_lane_at = |f: &Func, ip: u32| -> Option<crate::codegen::PrivLane> {
        if !priv_gvn {
            return None;
        }
        f.heap
            .and_then(|h| h.priv_lanes)
            .and_then(|p| p.lanes.get(&(ip as usize)).copied())
            .filter(|l| l.ways == 0)
    };
    let mut blk_reshapes = vec![false; nb];
    let mut blk_stores_global = vec![false; nb];
    let mut blk_stores_slot = vec![false; nb];
    let mut blk_stores_priv = vec![false; nb];
    let elem_stores = {
        let mut s = ElemStores::default();
        for &v in f.blocks.iter().flat_map(|b| &b.insts) {
            s.note(&f.insts[v as usize].op);
        }
        s.arrays || s.buffers
    };
    let grown: Vec<V> = f
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter_map(|&v| match f.insts[v as usize].op {
            Op::ArrPush { obj, .. } | Op::ArrPop(obj) | Op::ArrPut { obj, .. } => Some(obj),
            _ => None,
        })
        .collect();
    for b in 0..nb {
        for &v in &f.blocks[b].insts {
            let op = &f.insts[v as usize].op;
            match *op {
                Op::GetPriv { ip, .. } if priv_lane_at(f, ip).is_some() => continue,
                Op::SetPriv {
                    ip,
                    is_init: false,
                    ..
                } if priv_lane_at(f, ip).is_some() => {
                    blk_stores_priv[b] = true;
                    continue;
                }
                _ => {}
            }
            if op.may_reshape() {
                blk_reshapes[b] = true;
                blk_stores_global[b] = true;
                blk_stores_slot[b] = true;
                blk_stores_priv[b] = true;
                break;
            }
            match op {
                Op::StoreGlobal(..) => blk_stores_global[b] = true,
                Op::StoreSlot { .. } => blk_stores_slot[b] = true,
                _ => {}
            }
        }
    }

    let nv = f.insts.len();
    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut dead = vec![false; nv];
    let mut any_changed = false;
    let mut any_lowered_shape = false;
    let mut inserts_before: Vec<(usize, V, V)> = Vec::new();
    let mut rewrites: Vec<(V, Op)> = Vec::new();
    let mut proven_class_calls: Vec<V> = Vec::new();

    // Iterative DFS over the dominator tree.
    let mut stack: Vec<(usize, GvnEnv)> = vec![(0, GvnEnv::default())];
    while let Some((b, mut env)) = stack.pop() {
        let blen = f.blocks[b].insts.len();
        for idx in 0..blen {
            let v = f.blocks[b].insts[idx];
            let op = &f.insts[v as usize].op;
            if reuse_captures {
                if let Some(prev) = env.capture_read(op, v) {
                    // The first read already checked initialization. Use
                    // the usual GVN substitution for deopt states as well.
                    dead[v as usize] = true;
                    subst[v as usize] = prev;
                    any_changed = true;
                    continue;
                }
            }
            let hit: Option<Option<V>> = match *op {
                Op::IsAtomOrPrim(a) => {
                    let a = resolve(&subst, a);
                    if let Some(&prev) = env.atoms.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.atoms.insert(a, v);
                        None
                    }
                }
                Op::I32ToF64(a) => {
                    let a = resolve(&subst, a);
                    if let Some(&prev) = env.i2f.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.i2f.insert(a, v);
                        None
                    }
                }
                Op::TaggedToF64(a) => {
                    let a = resolve(&subst, a);
                    if let Some(&prev) = env.t2f.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.t2f.insert(a, v);
                        None
                    }
                }
                Op::TaggedToI32(a) => {
                    let a = resolve(&subst, a);
                    if let Op::Box(inner) = f.insts[a as usize].op {
                        let inner = resolve(&subst, inner);
                        if f.insts[inner as usize].rep == Rep::I32 {
                            Some(Some(inner))
                        } else if let Some(&prev) = env.t2i.get(&a) {
                            Some(Some(prev))
                        } else {
                            env.t2i.insert(a, v);
                            None
                        }
                    } else if let Some(&prev) = env.t2i.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.t2i.insert(a, v);
                        None
                    }
                }
                Op::TaggedToI32Exact(a) => {
                    let a = resolve(&subst, a);
                    if let Op::Box(inner) = f.insts[a as usize].op {
                        let inner = resolve(&subst, inner);
                        if f.insts[inner as usize].rep == Rep::I32 {
                            Some(Some(inner))
                        } else if let Some(&prev) = env.t2i_exact.get(&a) {
                            Some(Some(prev))
                        } else {
                            env.t2i_exact.insert(a, v);
                            env.t2i.entry(a).or_insert(v);
                            None
                        }
                    } else if let Some(&prev) = env.t2i_exact.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.t2i_exact.insert(a, v);
                        env.t2i.entry(a).or_insert(v);
                        None
                    }
                }
                Op::F64ToI32(a) => {
                    let a = resolve(&subst, a);
                    if let Some(&prev) = env.f2i.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.f2i.insert(a, v);
                        None
                    }
                }
                Op::Box(a) => {
                    let a = resolve(&subst, a);
                    if let Some(&prev) = env.boxed.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.boxed.insert(a, v);
                        None
                    }
                }
                Op::TaggedTruthy(a) if implied_branch_fold_enabled() => {
                    let a = resolve(&subst, a);
                    if let Some(&prev) = env.truthy.get(&a) {
                        Some(Some(prev))
                    } else {
                        env.truthy.insert(a, v);
                        None
                    }
                }
                Op::GuardFid { v: x, fid } => {
                    let x = resolve(&subst, x);
                    if env.fids.contains(&(x, fid)) {
                        Some(None)
                    } else {
                        env.fids.insert((x, fid));
                        None
                    }
                }
                Op::ShapeVals { obj, shape } => {
                    let obj = resolve(&subst, obj);
                    if let Some(&prev) = env.shapes.get(&(obj, shape)) {
                        Some(Some(prev))
                    } else {
                        env.shapes.insert((obj, shape), v);
                        let proof = env.proven_shapes.insert((obj, shape), Some(v));
                        // Only a class guard leaves a proof without a values
                        // pointer. It already checked the heap tag and the
                        // exact shape alongside the class. Wait until after
                        // LICM so the load stays below the guard.
                        if use_class_edges && proof == Some(None) {
                            rewrites.push((v, Op::HotVals(obj)));
                            any_changed = true;
                        }
                        None
                    }
                }
                Op::ShapeValsAny { obj, ref set } => {
                    let obj = resolve(&subst, obj);
                    let says = |&&(o, p): &&(V, V)| {
                        o == obj
                            && matches!(f.insts[p as usize].op,
                                Op::ShapeValsAny { set: ref known, .. } if known.iter().all(|sh| set.contains(sh)))
                    };
                    let one = set.iter().find_map(|&sh| env.shapes.get(&(obj, sh)).copied());
                    if let Some(prev) = one.or_else(|| env.shape_sets.iter().find(says).map(|s| s.1)) {
                        Some(Some(prev))
                    } else {
                        env.shape_sets.push((obj, v));
                        None
                    }
                }
                Op::TryShapeVals { obj, shape } => {
                    let obj = resolve(&subst, obj);
                    if let Some(&Some(vals_v)) = env.proven_shapes.get(&(obj, shape)) {
                        Some(Some(vals_v))
                    } else if let Some(&prev) = env.try_shapes.get(&(obj, shape)) {
                        Some(Some(prev))
                    } else {
                        env.try_shapes.insert((obj, shape), v);
                        None
                    }
                }
                Op::HotVals(obj) => {
                    let obj = resolve(&subst, obj);
                    if let Some((_, &prev)) = env.shapes.iter().find(|&(&(o, _), _)| o == obj) {
                        Some(Some(prev))
                    } else {
                        for (&(o, _), slot) in &mut env.proven_shapes {
                            if o == obj && slot.is_none() {
                                *slot = Some(v);
                            }
                        }
                        None
                    }
                }
                Op::GuardSuper { lane } => {
                    let (lanes, seen) = (&f.super_lanes, &mut env.supers);
                    if seen.iter().any(|&l| lanes[l as usize] == lanes[lane as usize]) {
                        Some(None)
                    } else {
                        seen.push(lane);
                        None
                    }
                }
                Op::GuardArrIter => std::mem::replace(&mut env.arr_iter, true).then_some(None),
                Op::GuardArrayFn(k) => {
                    let seen = env.array_fns.contains(&k);
                    if !seen {
                        env.array_fns.push(k);
                    }
                    seen.then_some(None)
                }
                Op::ArrPush { obj, .. } | Op::ArrPop(obj) | Op::ArrPut { obj, .. } => {
                    let obj = resolve(&subst, obj);
                    env.clear_grown(f, &idom, &[obj]);
                    None
                }
                Op::GuardArrProto(obj) | Op::GuardArr(obj) => {
                    let obj = resolve(&subst, obj);
                    let seen = if matches!(op, Op::GuardArr(_)) { &mut env.arrs } else { &mut env.arr_protos };
                    if seen.contains(&obj) {
                        Some(None)
                    } else {
                        seen.push(obj);
                        None
                    }
                }
                Op::GuardNew { callee, plan } => {
                    let known = env.news.iter().any(|p| {
                        p.callee_bits == plan.callee_bits
                            && p.callee_ver == plan.callee_ver
                            && p.epoch == plan.epoch
                            && plan.hops.iter().all(|h| p.hops.contains(h))
                    });
                    let callee = callee.map(|c| resolve(&subst, c));
                    let same = callee.is_none_or(|c| env.new_callees.contains(&(c, plan.callee_bits)));
                    if known && same {
                        Some(None)
                    } else {
                        env.news.push(plan);
                        env.new_callees.extend(callee.map(|c| (c, plan.callee_bits)));
                        None
                    }
                }
                Op::StaticVals { obj, class, ver, .. } => {
                    let at = (resolve(&subst, obj), class, ver);
                    if let Some(&prev) = env.statics.get(&at) {
                        Some(Some(prev))
                    } else {
                        env.const_objs.insert(at);
                        env.statics.insert(at, v);
                        None
                    }
                }
                Op::GuardConstObj { obj, oidx, ver } => {
                    let obj = resolve(&subst, obj);
                    if env.const_objs.contains(&(obj, oidx, ver)) {
                        Some(None)
                    } else {
                        env.const_objs.insert((obj, oidx, ver));
                        None
                    }
                }
                Op::IsClassPoly { obj, ref ways, epoch } => {
                    // A dominating class guard can prove the branch into an
                    // inlined method too. Keep the body's own cold exits.
                    let obj = resolve(&subst, obj);
                    if ways.iter().any(|&(shape, class, ver)| {
                        env.classes.contains(&(obj, shape, class, ver, epoch))
                    }) {
                        rewrites.push((v, Op::ConstBool(true)));
                        any_changed = true;
                    }
                    None
                }
                Op::IsProtoPoly { obj, plan } => {
                    let obj = resolve(&subst, obj);
                    let p = &f.proto_poly_plans[plan as usize];
                    if env
                        .proto_polys
                        .iter()
                        .any(|&(po, pp)| po == obj && f.proto_poly_plans[pp as usize] == *p)
                    {
                        rewrites.push((v, Op::ConstBool(true)));
                        any_changed = true;
                    }
                    None
                }
                Op::GuardClass {
                    obj,
                    recv_shape,
                    class,
                    ver,
                    epoch,
                } => {
                    let obj = resolve(&subst, obj);
                    if recv_shape != crate::shape::DICT && recv_shape != crate::shape::EMPTY {
                        env.proven_shapes.entry((obj, recv_shape)).or_insert(None);
                    }
                    let key = (obj, recv_shape, class, ver, epoch);
                    if env.classes.contains(&key) {
                        Some(None)
                    } else {
                        env.classes.insert(key);
                        None
                    }
                }
                Op::GetPropShape { obj, .. } | Op::GetPropPoly { obj, .. } => {
                    let obj = resolve(&subst, obj);
                    // A callee's IC may cover several receiver layouts even
                    // when this inlined call has already checked one. Only
                    // reuse a concrete own slot. Absence needs prototype checks.
                    let proven = match *op {
                        Op::GetPropShape { shape, slot, .. } => env.proven_shapes
                            .get(&(obj, shape)).map(|&vals| (shape, slot, vals)),
                        Op::GetPropPoly { ref ways, slow: PropSlow::InlineMega { .. }, .. }
                            if proven_poly => ways.iter().find_map(|&(shape, slot)| {
                                if slot == crate::codegen::SHAPE_PAIR_ABSENT_SLOT
                                    || shape == crate::shape::EMPTY || shape == crate::shape::DICT
                                {
                                    return None;
                                }
                                env.proven_shapes.get(&(obj, shape)).map(|&vals| (shape, slot, vals))
                            }),
                        _ => None,
                    };
                    if let Some((shape, slot, opt_vals)) = proven {
                        let vals_v = if let Some(vv) = opt_vals {
                            vv
                        } else {
                            let hv = f.insts.len() as V;
                            f.insts.push(Inst {
                                op: Op::HotVals(obj),
                                rep: Rep::Raw,
                                fs: None,
                                block: b as B,
                            });
                            subst.push(hv);
                            dead.push(false);
                            inserts_before.push((b, v, hv));
                            env.shapes.insert((obj, shape), hv);
                            env.proven_shapes.insert((obj, shape), Some(hv));
                            hv
                        };
                        rewrites.push((v, Op::LoadSlot { vals: vals_v, slot }));
                        any_changed = true;
                        any_lowered_shape = true;
                        if let Some(&prev) = env.slots.get(&(vals_v, slot)) {
                            Some(Some(prev))
                        } else {
                            env.slots.insert((vals_v, slot), v);
                            None
                        }
                    } else {
                        if op.may_reshape() {
                            env.clear_reshape();
                        }
                        None
                    }
                }
                Op::SetPropShape {
                    obj,
                    val,
                    shape,
                    slot,
                    ..
                } => {
                    let obj = resolve(&subst, obj);
                    let val = resolve(&subst, val);
                    if let Some(&opt_vals) = env.proven_shapes.get(&(obj, shape)) {
                        let vals_v = if let Some(vv) = opt_vals {
                            vv
                        } else {
                            let hv = f.insts.len() as V;
                            f.insts.push(Inst {
                                op: Op::HotVals(obj),
                                rep: Rep::Raw,
                                fs: None,
                                block: b as B,
                            });
                            subst.push(hv);
                            dead.push(false);
                            inserts_before.push((b, v, hv));
                            env.shapes.insert((obj, shape), hv);
                            env.proven_shapes.insert((obj, shape), Some(hv));
                            hv
                        };
                        rewrites.push((
                            v,
                            Op::StoreSlot {
                                vals: vals_v,
                                obj,
                                val,
                                slot,
                            },
                        ));
                        any_changed = true;
                        any_lowered_shape = true;
                        env.clear_slots();
                        None
                    } else {
                        env.clear_reshape();
                        None
                    }
                }
                Op::PrivOnce { flag } => (!env.priv_once.insert(flag)).then_some(None),
                Op::ClassConst { bits, epoch } => {
                    if let Some(&prev) = env.class_consts.get(&(bits, epoch)) {
                        Some(Some(prev))
                    } else {
                        env.class_consts.insert((bits, epoch), v);
                        None
                    }
                }
                Op::MathGuard { recv, gidx, op: mop } => {
                    let key = (recv.map(|r| resolve(&subst, r)), gidx, mop);
                    if env.math_guards.contains(&key) {
                        Some(None)
                    } else {
                        env.math_guards.insert(key);
                        None
                    }
                }
                Op::Length {
                    obj,
                    pure_deopt: true,
                    ..
                } => {
                    let obj = resolve(&subst, obj);
                    if let Some(&prev) = env.lengths.get(&obj) {
                        Some(Some(prev))
                    } else {
                        env.lengths.insert(obj, v);
                        None
                    }
                }
                // Kept with the slots, under a number that is none's.
                Op::RouteGuard => {
                    if env.globals.contains_key(&u32::MAX) {
                        Some(None)
                    } else {
                        env.globals.insert(u32::MAX, v);
                        None
                    }
                }
                Op::LoadGlobal(idx) => {
                    if let Some(&prev) = env.globals.get(&idx) {
                        Some(Some(prev))
                    } else {
                        env.globals.insert(idx, v);
                        None
                    }
                }
                Op::LoadGlobalOrUndef(idx) => {
                    if let Some(&prev) = env.globals_undef.get(&idx) {
                        Some(Some(prev))
                    } else {
                        env.globals_undef.insert(idx, v);
                        None
                    }
                }
                Op::LoadSlot { vals, slot } => {
                    let vals = resolve(&subst, vals);
                    // A direct store writes the tagged bits unchanged. A class
                    // guard can exit before the reload but cannot change them.
                    // Look only in this block, stopping at every other op.
                    let stored = if forward_slots && f.insts[v as usize].fs.is_none() {
                        let prior = f.blocks[b].insts[..idx].iter().rev().find(|&&u| {
                            !matches!(f.insts[u as usize].op, Op::GuardClass { .. })
                        });
                        prior.and_then(|&u| match f.insts[u as usize].op {
                            Op::StoreSlot { vals: base, slot: s, val, .. }
                                if s == slot && resolve(&subst, base) == vals
                                    && f.insts[val as usize].rep == Rep::Tagged =>
                            {
                                Some(resolve(&subst, val))
                            }
                            _ => None,
                        })
                    } else {
                        None
                    };
                    if let Some(prev) = stored.or_else(|| env.slots.get(&(vals, slot)).copied()) {
                        Some(Some(prev))
                    } else {
                        env.slots.insert((vals, slot), v);
                        None
                    }
                }
                Op::CharCodeStr(obj) => {
                    let obj = resolve(&subst, obj);
                    if let Some(&prev) = env.char_code_strs.get(&obj) {
                        Some(Some(prev))
                    } else {
                        env.char_code_strs.insert(obj, v);
                        None
                    }
                }
                Op::DvIntrinsic { slot } => {
                    if env.dv_slots.contains(&slot) {
                        Some(None)
                    } else {
                        env.dv_slots.push(slot);
                        None
                    }
                }
                Op::DvBase(obj) => {
                    let obj = resolve(&subst, obj);
                    if let Some(&prev) = env.dv_bases.get(&obj) {
                        Some(Some(prev))
                    } else {
                        env.dv_bases.insert(obj, v);
                        None
                    }
                }
                Op::DvLen { obj, .. } => {
                    let obj = resolve(&subst, obj);
                    if let Some(&prev) = env.dv_lens.get(&obj) {
                        Some(Some(prev))
                    } else {
                        env.dv_lens.insert(obj, v);
                        None
                    }
                }
                Op::ArrGet { base, key, .. } | Op::TaGet { base, key, .. } => {
                    let key = (resolve(&subst, base), resolve(&subst, key), f.insts[v as usize].rep);
                    // One that fails for no element answers for one that does
                    // not, but not the other way.
                    let full = |v: V| matches!(f.insts[v as usize].op, Op::ArrGet { full: true, .. });
                    if let Some(&prev) = env.elems.get(&key).filter(|&&prev| full(prev) || !full(v)) {
                        Some(Some(prev))
                    } else {
                        env.elems.insert(key, v);
                        None
                    }
                }
                Op::ArrSet { .. } | Op::TaSet { .. } | Op::DvSet { .. } => {
                    env.elems.clear();
                    None
                }
                Op::ArrBase(obj) | Op::ArrLen { obj, .. } => {
                    let obj = resolve(&subst, obj);
                    let seen = if matches!(op, Op::ArrBase(_)) { &mut env.arr_bases } else { &mut env.arr_lens };
                    if let Some(&prev) = seen.get(&obj) {
                        Some(Some(prev))
                    } else {
                        seen.insert(obj, v);
                        None
                    }
                }
                Op::TaBase { obj, kind } | Op::TaLen { obj, kind, .. } => {
                    let key = (resolve(&subst, obj), kind);
                    let seen = if matches!(op, Op::TaBase { .. }) { &mut env.ta_bases } else { &mut env.ta_lens };
                    if let Some(&prev) = seen.get(&key) {
                        Some(Some(prev))
                    } else {
                        seen.insert(key, v);
                        None
                    }
                }
                Op::GuardStrFn(obj, which) => {
                    let key = (resolve(&subst, obj), which);
                    if let Some(&prev) = env.guard_str_fns.get(&key) {
                        Some(Some(prev))
                    } else {
                        env.guard_str_fns.insert(key, v);
                        None
                    }
                }
                Op::GuardCharCodeStr(obj) => {
                    let obj = resolve(&subst, obj);
                    if let Some(&prev) = env.guard_char_code_strs.get(&obj) {
                        Some(Some(prev))
                    } else {
                        env.guard_char_code_strs.insert(obj, v);
                        env.char_code_strs.insert(obj, v);
                        None
                    }
                }
                Op::CallOut {
                    ip,
                    lane:
                        CallLane::Method {
                            obj_v,
                            class_proven: false,
                            ..
                        }
                        | CallLane::Prop {
                            obj_v,
                            class_proven: false,
                            ..
                        },
                    ..
                } => {
                    let obj_v = resolve(&subst, obj_v);
                    if let Some(cl) = f.class_read.get(&ip) {
                        if env
                            .classes
                            .contains(&(obj_v, cl.recv_shape, cl.class, cl.ver, cl.epoch))
                        {
                            proven_class_calls.push(v);
                        }
                    }
                    if op.may_reshape() {
                        env.clear_reshape();
                    }
                    None
                }
                Op::GetPriv { obj, ip, .. } => {
                    if let Some(lane) = priv_lane_at(f, ip) {
                        let obj = resolve(&subst, obj);
                        if let Some(&prev) = env.priv_fields.get(&(obj, lane.brand, lane.id)) {
                            Some(Some(prev))
                        } else {
                            env.priv_fields.insert((obj, lane.brand, lane.id), v);
                            None
                        }
                    } else {
                        env.clear_reshape();
                        None
                    }
                }
                Op::SetPriv {
                    obj,
                    val,
                    ip,
                    is_init: false,
                    ..
                } => {
                    if let Some(lane) = priv_lane_at(f, ip) {
                        let obj = resolve(&subst, obj);
                        let val = resolve(&subst, val);
                        // Aliasing safety: another SSA receiver may alias `obj`, so
                        // invalidate every cached read of `(brand, id)` before
                        // recording the new value for `obj`.
                        env.priv_fields
                            .retain(|&(_, br, id), _| br != lane.brand || id != lane.id);
                        env.priv_fields.insert((obj, lane.brand, lane.id), val);
                    } else {
                        env.clear_reshape();
                    }
                    None
                }
                Op::AddStrPure(..) | Op::Literal { inlined: true, .. }
                    if use_class_edges
                        && (matches!(op, Op::AddStrPure(..)) || inline_literal_reuse_enabled()) =>
                {
                    // Inline literals take a fresh ready object or bail before
                    // any refill. Like successful string addition, they cannot
                    // run JS, collect, or resize an existing holder's slots.
                    // Keep just the next access's values pointer. A top-level
                    // literal can resume after a helper and must clear it.
                    let proof = f.blocks[b].insts.get(idx + 1).and_then(|&next| {
                        let Op::ShapeVals { obj, shape } = f.insts[next as usize].op else {
                            return None;
                        };
                        let key = (resolve(&subst, obj), shape);
                        env.shapes.get(&key).copied().map(|vals| (key, vals))
                    });
                    env.clear_reshape();
                    if let Some((key, vals)) = proof {
                        env.shapes.insert(key, vals);
                        env.proven_shapes.insert(key, Some(vals));
                    }
                    None
                }
                _ => {
                    if op.may_reshape() {
                        env.clear_reshape();
                    } else if matches!(op, Op::StoreGlobal(..)) {
                        env.clear_globals();
                    } else if matches!(op, Op::StoreSlot { .. }) {
                        env.clear_slots();
                    }
                    None
                }
            };
            if let Some(replacement) = hit {
                dead[v as usize] = true;
                if let Some(prev) = replacement {
                    subst[v as usize] = prev;
                }
                any_changed = true;
            }
        }
        // Push children in reverse so lower RPO indices visit first.
        let ch = &children[b];
        for &c in ch.iter().rev() {
            let mut child_env = env.clone();
            // A join or loop header may have an intervening assignment.
            // The shape and slot checks below do not track binding writes.
            if f.blocks[c].preds.as_slice() != [b as B] {
                child_env.captures = [None; 2];
            }
            let (r, g, s, p) = between_effects(
                b,
                c,
                f,
                &blk_reshapes,
                &blk_stores_global,
                &blk_stores_slot,
                &blk_stores_priv,
            );
            if elem_stores {
                child_env.elems.clear();
            }
            if !grown.is_empty() && f.blocks[c].preds.as_slice() != [b as B] {
                child_env.clear_grown(f, &idom, &grown);
            }
            if r {
                child_env.clear_reshape();
            } else {
                if g {
                    child_env.clear_globals();
                }
                if s {
                    child_env.clear_slots();
                }
                if p {
                    child_env.clear_priv();
                }
            }
            if use_class_edges {
                if let Some(EdgeShape { obj, shape, class }) = shape_on_true_edge(f, b as B, c as B) {
                    let obj = resolve(&subst, obj);
                    if shape != crate::shape::DICT && shape != crate::shape::EMPTY {
                        child_env.proven_shapes.entry((obj, shape)).or_insert(None);
                    }
                    if let Some((class, ver, epoch)) = class {
                        child_env.classes.insert((obj, shape, class, ver, epoch));
                    }
                }
                if let Term::Branch { cond, t, f: miss } = f.blocks[b].term {
                    if t == c as B
                        && t != miss
                        && f.blocks[b].insts.last() == Some(&cond)
                        && f.blocks[c].preds.as_slice() == [b as B]
                    {
                        if let Op::IsProtoPoly { obj, plan } = f.insts[cond as usize].op {
                            let obj = resolve(&subst, obj);
                            child_env.proto_polys.insert((obj, plan));
                        }
                    }
                }
            }
            stack.push((c, child_env));
        }
    }

    for v in proven_class_calls {
        if let Op::CallOut {
            lane:
                CallLane::Method { class_proven, .. } | CallLane::Prop { class_proven, .. },
            ..
        } = &mut f.insts[v as usize].op
        {
            *class_proven = true;
        }
    }
    if !any_changed {
        return false;
    }
    for (v, new_op) in rewrites {
        f.insts[v as usize].op = new_op;
        f.insts[v as usize].fs = None;
    }
    if !inserts_before.is_empty() {
        let mut by_blk: FxHashMap<usize, Vec<(V, V)>> = FxHashMap::default();
        for (bi, before_v, hv) in inserts_before {
            by_blk.entry(bi).or_default().push((before_v, hv));
        }
        for (bi, items) in by_blk {
            let old = std::mem::take(&mut f.blocks[bi].insts);
            let mut out = Vec::with_capacity(old.len() + items.len());
            for iv in old {
                for &(before_v, hv) in &items {
                    if before_v == iv {
                        out.push(hv);
                    }
                }
                out.push(iv);
            }
            f.blocks[bi].insts = out;
        }
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|&v| !dead[v as usize]);
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = resolve(&subst, *cond),
            Term::Switch { val, .. } => *val = resolve(&subst, *val),
            Term::Return(v) => *v = resolve(&subst, *v),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = resolve(&subst, *u);
            }
        }
    }
    for (vi, inst) in f.insts.iter_mut().enumerate() {
        if !dead[vi] {
            inst.op.map_operands(|u| resolve(&subst, u));
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| {
            *u = resolve(&subst, *u);
        });
    }
    any_lowered_shape
}

/// Share a single non-deopting `Op::TryShapeVals { obj, shape }` across `>= 2`
/// dominated `GetPropShape` / `SetPropShape` accesses on the same `(obj, shape)`
/// with no intervening unrelated reshape. Preserves exact non-deopting slow-path
/// semantics (including poly harvesting): when `TryShapeVals` hits (`vals != 0`),
/// no slow path runs for any member in the group; when it misses (`vals == 0`),
/// every member safely routes to its own slow path (`<stub:mega_prop>` /
/// `jit_set_prop_slow`).
fn try_shape_cse(f: &mut Func) {
    let nb = f.blocks.len();
    let idom = compute_idom(f);
    let mut children = vec![Vec::new(); nb];
    for b in 1..nb {
        let d = idom[b];
        if d < nb {
            children[d].push(b);
        }
    }
    let mut blk_reshapes = vec![false; nb];
    for b in 0..nb {
        for &v in &f.blocks[b].insts {
            if f.insts[v as usize].op.may_reshape() {
                blk_reshapes[b] = true;
                break;
            }
        }
    }
    let mut groups: FxHashMap<V, Vec<V>> = FxHashMap::default();
    let mut stack: Vec<(usize, FxHashMap<(V, u32), V>)> = vec![(0, FxHashMap::default())];
    while let Some((b, mut active)) = stack.pop() {
        for &v in &f.blocks[b].insts {
            let op = &f.insts[v as usize].op;
            match *op {
                Op::GetPropShape { obj, shape, .. } | Op::SetPropShape { obj, shape, .. }
                    if shape != crate::shape::DICT && shape != crate::shape::EMPTY =>
                {
                    let key = (obj, shape);
                    if let Some(&v0) = active.get(&key) {
                        groups.entry(v0).or_insert_with(|| vec![v0]).push(v);
                        if op.may_reshape() {
                            active.retain(|&k, _| k == key);
                        }
                    } else {
                        if op.may_reshape() {
                            active.clear();
                        }
                        active.insert(key, v);
                    }
                }
                _ if op.may_reshape() => {
                    active.clear();
                }
                _ => {}
            }
        }
        for &c in children[b].iter().rev() {
            let (any_r, _, _, _) = between_effects(
                b,
                c,
                f,
                &blk_reshapes,
                &blk_reshapes,
                &blk_reshapes,
                &blk_reshapes,
            );
            if any_r {
                stack.push((c, FxHashMap::default()));
            } else {
                stack.push((c, active.clone()));
            }
        }
    }
    if groups.is_empty() {
        return;
    }
    let mut by_blk: FxHashMap<usize, Vec<(V, V)>> = FxHashMap::default();
    // Deterministic insertion order by root instruction id.
    let mut roots: Vec<V> = groups.keys().copied().collect();
    roots.sort_unstable();
    for v0 in roots {
        let group = &groups[&v0];
        let (obj, shape) = match f.insts[v0 as usize].op {
            Op::GetPropShape { obj, shape, .. } | Op::SetPropShape { obj, shape, .. } => (obj, shape),
            _ => continue,
        };
        let blk = f.insts[v0 as usize].block;
        // Leave matching loads for the post-LICM edge proof. Introducing
        // a nullable pointer here would force every use to check it again.
        if let &[pred] = f.blocks[blk as usize].preds.as_slice() {
            if shape_on_true_edge(f, pred, blk).is_some_and(|edge| {
                edge.obj == obj && edge.shape == shape && edge.class.is_none()
            }) {
                continue;
            }
        }
        let tsv = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::TryShapeVals { obj, shape },
            rep: Rep::Raw,
            fs: None,
            block: blk,
        });
        by_blk.entry(blk as usize).or_default().push((v0, tsv));
        for &u in group {
            let new_op = match f.insts[u as usize].op {
                Op::GetPropShape { obj, slot, slow, .. } => Op::LoadSlotOrSlow {
                    vals: tsv,
                    obj,
                    slot,
                    slow,
                },
                Op::SetPropShape {
                    obj,
                    val,
                    slot,
                    ip,
                    packed,
                    ..
                } => Op::StoreSlotOrSlow {
                    vals: tsv,
                    obj,
                    val,
                    slot,
                    ip,
                    packed,
                },
                _ => continue,
            };
            f.insts[u as usize].op = new_op;
        }
    }
    for (bi, items) in by_blk {
        let old = std::mem::take(&mut f.blocks[bi].insts);
        let mut out = Vec::with_capacity(old.len() + items.len());
        for iv in old {
            for &(before_v, tsv) in &items {
                if before_v == iv {
                    out.push(tsv);
                }
            }
            out.push(iv);
        }
        f.blocks[bi].insts = out;
    }
}

/// Hoist loop-invariant `CallLane::Plain` D3 target lookups (`hot_mirror[callee].fid`
/// -> `d3_table[fid]`) to natural-loop preheaders as `(Op::TryD3Target(callee),
/// Op::ReadD3EvictGen)`, validated per call against `JitHotTables::d3_evict_gen`.
/// Runs outermost-first so nested loops share one preheader lookup.
fn hoist_d3_targets(f: &mut Func) {
    if !super::opt_d3_enabled() {
        return;
    }
    let nb = f.blocks.len();
    if nb <= 1 {
        return;
    }
    let idom = compute_idom(f);
    let mut latches_by_header: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for bi in 0..nb {
        for s in f.blocks[bi].term.succs() {
            let h = s as usize;
            if h != 0 && dominates(h, bi, &idom) {
                latches_by_header.entry(h).or_default().push(bi);
            }
        }
    }
    if latches_by_header.is_empty() {
        return;
    }
    struct SimpleLoop {
        header: usize,
        body: Vec<bool>,
        body_count: usize,
    }
    let mut loops: Vec<SimpleLoop> = Vec::with_capacity(latches_by_header.len());
    let mut work = Vec::new();
    for (header, latches) in latches_by_header {
        let mut body = vec![false; nb];
        body[header] = true;
        let mut body_count = 1usize;
        for &l in &latches {
            if !body[l] {
                body[l] = true;
                body_count += 1;
                work.push(l);
            }
        }
        while let Some(u) = work.pop() {
            for &p in &f.blocks[u].preds {
                let pi = p as usize;
                if !body[pi] {
                    body[pi] = true;
                    body_count += 1;
                    work.push(pi);
                }
            }
        }
        loops.push(SimpleLoop {
            header,
            body,
            body_count,
        });
    }
    // Outermost loops first so a callee invariant across nested loops hoists once.
    loops.sort_unstable_by_key(|l| (std::cmp::Reverse(l.body_count), l.header));

    const MAX_HOISTED_PER_LOOP: usize = 4;
    let mut any_preheader_created = false;
    let mut li = 0;
    while li < loops.len() {
        let h = loops[li].header;
        let outside_preds: Vec<B> = f.blocks[h]
            .preds
            .iter()
            .copied()
            .filter(|&p| !loops[li].body[p as usize])
            .collect();
        if outside_preds.is_empty() {
            li += 1;
            continue;
        }
        let mut sites: Vec<(V, V)> = Vec::new();
        let mut uniq_callees: Vec<V> = Vec::new();
        for b in 0..f.blocks.len() {
            if !loops[li].body[b] {
                continue;
            }
            for &v in &f.blocks[b].insts {
                if let Op::CallOut {
                    ip,
                    argc,
                    lane:
                        CallLane::Plain {
                            callee_v,
                            d3_probe: true,
                            d3_cached: None,
                            ..
                        },
                    ..
                } = f.insts[v as usize].op
                {
                    if argc > 3 || f.captured.contains_key(&ip) {
                        continue;
                    }
                    let cinst = &f.insts[callee_v as usize];
                    if cinst.rep != Rep::Tagged
                        || matches!(cinst.op, Op::ConstTagged(_))
                        || loops[li].body[cinst.block as usize]
                    {
                        continue;
                    }
                    if !uniq_callees.contains(&callee_v) {
                        if uniq_callees.len() >= MAX_HOISTED_PER_LOOP {
                            continue;
                        }
                        uniq_callees.push(callee_v);
                    }
                    sites.push((v, callee_v));
                }
            }
        }
        if sites.is_empty() {
            li += 1;
            continue;
        }
        // Reuse dedicated preheader or split a new one on all outside edges into `h`.
        let pre: usize = if outside_preds.len() == 1
            && matches!(f.blocks[outside_preds[0] as usize].term, Term::Jump(t) if t == h as B)
        {
            outside_preds[0] as usize
        } else {
            let pre_id = f.blocks.len();
            for &op in &outside_preds {
                redirect_term(&mut f.blocks[op as usize].term, h as B, pre_id as B);
            }
            let mut out_indices = Vec::new();
            let mut in_indices = Vec::new();
            let mut inside_preds = Vec::new();
            for (idx, &p) in f.blocks[h].preds.iter().enumerate() {
                if loops[li].body[p as usize] {
                    in_indices.push(idx);
                    inside_preds.push(p);
                } else {
                    out_indices.push(idx);
                }
            }
            let mut pre_insts: Vec<V> = Vec::new();
            let h_insts_snapshot = f.blocks[h].insts.clone();
            for phi in h_insts_snapshot {
                let Op::Phi(ins) = f.insts[phi as usize].op.clone() else {
                    break;
                };
                let out_ins: Vec<V> = out_indices.iter().map(|&idx| ins[idx]).collect();
                let in_ins: Vec<V> = in_indices.iter().map(|&idx| ins[idx]).collect();
                let pre_val = if out_ins.len() == 1 || out_ins.iter().all(|&x| x == out_ins[0]) {
                    out_ins[0]
                } else {
                    let pv = f.insts.len() as V;
                    let rep = f.insts[phi as usize].rep;
                    f.insts.push(Inst {
                        op: Op::Phi(out_ins),
                        rep,
                        fs: None,
                        block: pre_id as B,
                    });
                    pre_insts.push(pv);
                    pv
                };
                let mut new_ins = Vec::with_capacity(1 + in_ins.len());
                new_ins.push(pre_val);
                new_ins.extend(in_ins);
                f.insts[phi as usize].op = Op::Phi(new_ins);
            }
            let mut new_h_preds = Vec::with_capacity(1 + inside_preds.len());
            new_h_preds.push(pre_id as B);
            new_h_preds.extend(inside_preds);
            f.blocks[h].preds = new_h_preds;
            f.blocks.push(Block {
                insts: pre_insts,
                term: Term::Jump(h as B),
                preds: outside_preds,
                entry_state: None,
            });
            any_preheader_created = true;
            for other in &mut loops[li + 1..] {
                let inside = other.body[h];
                other.body.push(inside);
            }
            pre_id
        };

        let gen_v = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ReadD3EvictGen,
            rep: Rep::I32,
            fs: None,
            block: pre as B,
        });
        f.blocks[pre].insts.push(gen_v);

        let mut tgt_by_callee: FxHashMap<V, V> = FxHashMap::default();
        for callee_v in uniq_callees {
            let tgt_v = f.insts.len() as V;
            f.insts.push(Inst {
                op: Op::TryD3Target(callee_v),
                rep: Rep::Raw,
                fs: None,
                block: pre as B,
            });
            f.blocks[pre].insts.push(tgt_v);
            tgt_by_callee.insert(callee_v, tgt_v);
        }
        for (site_v, callee_v) in sites {
            let tgt_v = tgt_by_callee[&callee_v];
            if let Op::CallOut {
                lane: CallLane::Plain { d3_cached, .. },
                ..
            } = &mut f.insts[site_v as usize].op
            {
                *d3_cached = Some((tgt_v, gen_v));
            }
        }
        li += 1;
    }

    if any_preheader_created {
        rebuild_rpo(f);
    }
}

/// Hoist loop-invariant `Op::IsIdentityVal(inv)` checks into natural-loop
/// preheaders and rewrite `Op::StrictEqH(eq, a, inv)` (or `StrictEqH(eq, inv, a)`)
/// into `Op::StrictEqId { eq, a, b: inv, b_id }` so loops like
/// `while (node !== end)` skip per-iteration `hot_mirror[node]` loads.
fn hoist_strict_eq_identity(f: &mut Func) {
    if !super::opt_strict_eq_nonstr_enabled() {
        return;
    }
    let nb = f.blocks.len();
    if nb <= 1 {
        return;
    }
    let has_strict_eq = f
        .insts
        .iter()
        .any(|inst| matches!(inst.op, Op::StrictEqH(..)));
    if !has_strict_eq {
        return;
    }
    let idom = compute_idom(f);
    let mut latches_by_header: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for bi in 0..nb {
        for s in f.blocks[bi].term.succs() {
            let h = s as usize;
            if h != 0 && dominates(h, bi, &idom) {
                latches_by_header.entry(h).or_default().push(bi);
            }
        }
    }
    if latches_by_header.is_empty() {
        return;
    }
    struct EqLoop {
        header: usize,
        body: Vec<bool>,
        body_count: usize,
    }
    let mut loops: Vec<EqLoop> = Vec::with_capacity(latches_by_header.len());
    let mut work = Vec::new();
    for (header, latches) in latches_by_header {
        let mut body = vec![false; nb];
        body[header] = true;
        let mut body_count = 1usize;
        for &l in &latches {
            if !body[l] {
                body[l] = true;
                body_count += 1;
                work.push(l);
            }
        }
        while let Some(u) = work.pop() {
            for &p in &f.blocks[u].preds {
                let pi = p as usize;
                if !body[pi] {
                    body[pi] = true;
                    body_count += 1;
                    work.push(pi);
                }
            }
        }
        loops.push(EqLoop {
            header,
            body,
            body_count,
        });
    }
    loops.sort_unstable_by_key(|l| (std::cmp::Reverse(l.body_count), l.header));

    const MAX_HOISTED_ID_PER_LOOP: usize = 3;
    let mut any_preheader_created = false;
    let mut li = 0;
    while li < loops.len() {
        let h = loops[li].header;
        let outside_preds: Vec<B> = f.blocks[h]
            .preds
            .iter()
            .copied()
            .filter(|&p| !loops[li].body[p as usize])
            .collect();
        if outside_preds.is_empty() {
            li += 1;
            continue;
        }
        let is_inv = |f: &Func, body: &[bool], u: V| -> bool {
            let inst = &f.insts[u as usize];
            inst.rep == Rep::Tagged
                && !matches!(inst.op, Op::ConstTagged(_))
                && !body[inst.block as usize]
        };
        let mut sites: Vec<(V, bool, V, V)> = Vec::new();
        let mut uniq_invs: Vec<V> = Vec::new();
        for b in 0..f.blocks.len() {
            if !loops[li].body[b] {
                continue;
            }
            for &v in &f.blocks[b].insts {
                let Op::StrictEqH(eq, x, y) = f.insts[v as usize].op else {
                    continue;
                };
                let picked = if is_inv(f, &loops[li].body, y) {
                    Some((x, y))
                } else if is_inv(f, &loops[li].body, x) {
                    Some((y, x))
                } else {
                    None
                };
                let Some((var_v, inv_v)) = picked else {
                    continue;
                };
                if !uniq_invs.contains(&inv_v) {
                    if uniq_invs.len() >= MAX_HOISTED_ID_PER_LOOP {
                        continue;
                    }
                    uniq_invs.push(inv_v);
                }
                sites.push((v, eq, var_v, inv_v));
            }
        }
        if sites.is_empty() {
            li += 1;
            continue;
        }
        let pre: usize = if outside_preds.len() == 1
            && matches!(f.blocks[outside_preds[0] as usize].term, Term::Jump(t) if t == h as B)
        {
            outside_preds[0] as usize
        } else {
            let pre_id = f.blocks.len();
            for &op in &outside_preds {
                redirect_term(&mut f.blocks[op as usize].term, h as B, pre_id as B);
            }
            let mut out_indices = Vec::new();
            let mut in_indices = Vec::new();
            let mut inside_preds = Vec::new();
            for (idx, &p) in f.blocks[h].preds.iter().enumerate() {
                if loops[li].body[p as usize] {
                    in_indices.push(idx);
                    inside_preds.push(p);
                } else {
                    out_indices.push(idx);
                }
            }
            let mut pre_insts: Vec<V> = Vec::new();
            let h_insts_snapshot = f.blocks[h].insts.clone();
            for phi in h_insts_snapshot {
                let Op::Phi(ins) = f.insts[phi as usize].op.clone() else {
                    break;
                };
                let out_ins: Vec<V> = out_indices.iter().map(|&idx| ins[idx]).collect();
                let in_ins: Vec<V> = in_indices.iter().map(|&idx| ins[idx]).collect();
                let pre_val = if out_ins.len() == 1 || out_ins.iter().all(|&x| x == out_ins[0]) {
                    out_ins[0]
                } else {
                    let pv = f.insts.len() as V;
                    let rep = f.insts[phi as usize].rep;
                    f.insts.push(Inst {
                        op: Op::Phi(out_ins),
                        rep,
                        fs: None,
                        block: pre_id as B,
                    });
                    pre_insts.push(pv);
                    pv
                };
                let mut new_ins = Vec::with_capacity(1 + in_ins.len());
                new_ins.push(pre_val);
                new_ins.extend(in_ins);
                f.insts[phi as usize].op = Op::Phi(new_ins);
            }
            let mut new_h_preds = Vec::with_capacity(1 + inside_preds.len());
            new_h_preds.push(pre_id as B);
            new_h_preds.extend(inside_preds);
            f.blocks[h].preds = new_h_preds;
            f.blocks.push(Block {
                insts: pre_insts,
                term: Term::Jump(h as B),
                preds: outside_preds,
                entry_state: None,
            });
            any_preheader_created = true;
            for other in &mut loops[li + 1..] {
                let inside = other.body[h];
                other.body.push(inside);
            }
            pre_id
        };

        let mut id_by_inv: FxHashMap<V, V> = FxHashMap::default();
        for inv_v in uniq_invs {
            let id_v = f.insts.len() as V;
            f.insts.push(Inst {
                op: Op::IsIdentityVal(inv_v),
                rep: Rep::Bool,
                fs: None,
                block: pre as B,
            });
            f.blocks[pre].insts.push(id_v);
            id_by_inv.insert(inv_v, id_v);
        }
        for (site_v, eq, var_v, inv_v) in sites {
            let b_id = id_by_inv[&inv_v];
            f.insts[site_v as usize].op = Op::StrictEqId {
                eq,
                a: var_v,
                b: inv_v,
                b_id,
            };
        }
        li += 1;
    }

    if any_preheader_created {
        rebuild_rpo(f);
    }
}

#[inline]
fn is_pure_const_op(op: &Op) -> bool {
    matches!(
        op,
        Op::ConstI32(_) | Op::ConstF64(_) | Op::ConstBool(_) | Op::ConstTagged(_)
    )
}

#[inline]
fn is_fusible_branch_op(op: &Op, has_prop_fuse: bool) -> bool {
    matches!(
        op,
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
            | Op::StrHas { .. }
            | Op::IsFid { .. }
            | Op::IsClassPoly { .. }
            | Op::IsProtoPoly { .. }
            | Op::AddRun { .. }
    ) || (has_prop_fuse && matches!(op, Op::HasProp { .. }))
}

/// 1. Collapse empty single-predecessor `jump succ` trampoline blocks so a
///    trailing compare/predicate in the predecessor lands directly before
///    `succ`'s `Term::Branch` (restoring `TypeOfIs`/`HasProp`/`StrictEqBits`
///    branch fusion across inlined `&&`/`||` chains).
/// 2. Sink a fusible `Term::Branch` condition (or D3-eligible tail `CallOut`)
///    past trailing pure `Op::Const*` instructions appended by earlier passes
///    (e.g. `fold_branch_bool_uses` appending constants to `b0`), before
///    `alloc::allocate` computes live ranges.
fn merge_empty_jump_trampolines_and_sink_consts(f: &mut Func) {
    let mut merged = false;
    loop {
        let mut progress = false;
        let nb = f.blocks.len();
        for bi in 0..nb {
            let Term::Jump(succ) = f.blocks[bi].term else {
                continue;
            };
            let si = succ as usize;
            if si == 0 || si == bi {
                continue;
            }
            if !f.blocks[si].insts.is_empty()
                || f.blocks[si].entry_state.is_some()
                || f.blocks[si].preds.len() != 1
                || f.blocks[si].preds[0] != bi as B
            {
                continue;
            }
            let succs = f.blocks[si].term.succs();
            if succs.contains(&succ) {
                continue;
            }
            let new_term = std::mem::replace(&mut f.blocks[si].term, Term::Exit);
            f.blocks[si].preds.clear();
            f.blocks[bi].term = new_term;
            for tgt in succs {
                for p in &mut f.blocks[tgt as usize].preds {
                    if *p == succ {
                        *p = bi as B;
                    }
                }
            }
            progress = true;
            merged = true;
        }
        if !progress {
            break;
        }
    }
    if merged {
        rebuild_rpo(f);
    }

    let has_prop_fuse = super::opt_has_prop_inline_enabled();
    for bi in 0..f.blocks.len() {
        let len = f.blocks[bi].insts.len();
        if len < 2 {
            continue;
        }
        let mut k = len;
        while k > 0 && is_pure_const_op(&f.insts[f.blocks[bi].insts[k - 1] as usize].op) {
            k -= 1;
        }
        if k == 0 || k == len {
            continue;
        }
        let prev = f.blocks[bi].insts[k - 1];
        let should_sink = match f.blocks[bi].term {
            Term::Branch { cond, .. } => {
                cond == prev && is_fusible_branch_op(&f.insts[prev as usize].op, has_prop_fuse)
            }
            Term::Return(rv) => {
                rv == prev
                    && f.insts[prev as usize].rep == Rep::Tagged
                    && matches!(
                        f.insts[prev as usize].op,
                        Op::CallOut {
                            argc,
                            lane: CallLane::Plain { .. } | CallLane::Method { intr: None, .. },
                            ..
                        } if argc <= 3
                    )
            }
            Term::Jump(tgt) => {
                let is_call = f.insts[prev as usize].rep == Rep::Tagged
                    && matches!(
                        f.insts[prev as usize].op,
                        Op::CallOut {
                            argc,
                            lane: CallLane::Plain { .. } | CallLane::Method { intr: None, .. },
                            ..
                        } if argc <= 3
                    );
                if !is_call {
                    false
                } else {
                    let tb = &f.blocks[tgt as usize];
                    tb.insts
                        .iter()
                        .all(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
                        && match tb.term {
                            Term::Return(rv) if rv == prev => true,
                            Term::Return(rv) => match f.insts[rv as usize].op {
                                Op::Phi(ref ins) => tb
                                    .preds
                                    .iter()
                                    .position(|&p| p as usize == bi)
                                    .is_some_and(|idx| ins.get(idx) == Some(&prev)),
                                _ => false,
                            },
                            _ => false,
                        }
                }
            }
            _ => false,
        };
        if should_sink {
            f.blocks[bi].insts[k - 1..].rotate_left(1);
        }
    }
}

/// Propagate known boolean outcomes along `Term::Branch { cond: c, t, f }` edges
/// (`c == true` on `t`, `c == false` on `f`) into successor `Phi` inputs and
/// blocks strictly dominated by single-predecessor targets (including `Op::Box(c)`
/// -> `ConstTagged(TRUE/FALSE)`). Eliminates redundant materialization/boxing on
/// `&&` / `||` short-circuit paths and drops `uses[c]` to 1 so compares like
/// `StrictEqH`, `StrictEqAtom`, `CmpI`, and `TypeOfIs` fuse into `Term::Branch`.
fn fold_branch_bool_uses(f: &mut Func) {
    let nb = f.blocks.len();
    if nb <= 1 {
        return;
    }
    let nv = f.insts.len();
    // Single O(nv) pass: record `Op::Box(c)`, `Op::NotB(c)`, `Op::Box(NotB(c))`
    // defs and total uses of each SSA value.
    let mut uses = vec![0u32; nv];
    let mut box_of: FxHashMap<V, Vec<V>> = FxHashMap::default();
    let mut not_of: FxHashMap<V, Vec<V>> = FxHashMap::default();
    let mut not_box_of: FxHashMap<V, Vec<V>> = FxHashMap::default();
    for (vi, inst) in f.insts.iter().enumerate() {
        match inst.op {
            Op::Box(u) if f.insts[u as usize].rep == Rep::Bool => {
                box_of.entry(u).or_default().push(vi as V);
                if let Op::NotB(inner) = f.insts[u as usize].op {
                    if f.insts[inner as usize].rep == Rep::Bool {
                        not_box_of.entry(inner).or_default().push(vi as V);
                    }
                }
            }
            Op::NotB(u) if f.insts[u as usize].rep == Rep::Bool => {
                not_of.entry(u).or_default().push(vi as V);
            }
            _ => {}
        }
    }
    for blk in &f.blocks {
        for &v in &blk.insts {
            let op = &f.insts[v as usize].op;
            op.for_each_operand(|u| uses[u as usize] += 1);
            if let Op::Phi(ins) = op {
                for &u in ins {
                    uses[u as usize] += 1;
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => uses[cond as usize] += 1,
            Term::Switch { val, .. } => uses[val as usize] += 1,
            Term::Return(v) => uses[v as usize] += 1,
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &blk.entry_state {
            for &(_, u) in regs {
                uses[u as usize] += 1;
            }
        }
    }
    for st in &f.states {
        st.for_each_val(|u| {
            uses[u as usize] += 1;
        });
    }

    // Collect only Branch blocks whose `Rep::Bool` condition has a second use
    // (direct or via `Op::Box(c)`). Skips 95%+ of blocks (and `compute_idom`)
    // in O(nb) time when nothing is foldable.
    let mut candidates: Vec<(usize, V, usize, usize)> = Vec::new();
    for bi in 0..nb {
        let Term::Branch { cond: c, t, f: fb } = f.blocks[bi].term else {
            continue;
        };
        if t == fb || f.insts[c as usize].rep != Rep::Bool {
            continue;
        }
        if matches!(f.insts[c as usize].op, Op::ConstBool(_)) {
            continue;
        }
        if uses[c as usize] <= 1
            && !box_of.contains_key(&c)
            && !not_of.contains_key(&c)
            && !not_box_of.contains_key(&c)
        {
            continue;
        }
        candidates.push((bi, c, t as usize, fb as usize));
    }
    if candidates.is_empty() {
        return;
    }

    let idom = compute_idom(f);
    // Build dominator-tree children adjacency list once so collecting blocks
    // dominated by `target_b` is O(|subtree|) instead of O(nb).
    let mut dom_children: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for b in 1..nb {
        let p = idom[b];
        if p != usize::MAX && p != b {
            dom_children[p].push(b);
        }
    }
    let mut fs_blocks: Vec<Vec<usize>> = vec![Vec::new(); f.states.len()];
    for (bi, blk) in f.blocks.iter().enumerate() {
        for &v in &blk.insts {
            if let Some(sid) = f.insts[v as usize].fs {
                let list = &mut fs_blocks[sid as usize];
                if list.last() != Some(&bi) {
                    list.push(bi);
                }
            }
        }
    }

    let mut c_true_b: Option<V> = None;
    let mut c_false_b: Option<V> = None;
    let mut c_true_t: Option<V> = None;
    let mut c_false_t: Option<V> = None;
    let true_bits = crate::value::Value::TRUE.bits();
    let false_bits = crate::value::Value::FALSE.bits();
    for &v in &f.blocks[0].insts {
        match f.insts[v as usize].op {
            Op::ConstBool(true) if c_true_b.is_none() => c_true_b = Some(v),
            Op::ConstBool(false) if c_false_b.is_none() => c_false_b = Some(v),
            Op::ConstTagged(bits) if bits == true_bits && c_true_t.is_none() => c_true_t = Some(v),
            Op::ConstTagged(bits) if bits == false_bits && c_false_t.is_none() => c_false_t = Some(v),
            _ => {}
        }
    }
    let get_const_bool = |f: &mut Func, slot: &mut Option<V>, val: bool| -> V {
        if let Some(v) = *slot {
            return v;
        }
        let v = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ConstBool(val),
            rep: Rep::Bool,
            fs: None,
            block: 0,
        });
        f.blocks[0].insts.push(v);
        *slot = Some(v);
        v
    };
    let get_const_tagged = |f: &mut Func, slot: &mut Option<V>, bits: u64| -> V {
        if let Some(v) = *slot {
            return v;
        }
        let v = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ConstTagged(bits),
            rep: Rep::Tagged,
            fs: None,
            block: 0,
        });
        f.blocks[0].insts.push(v);
        *slot = Some(v);
        v
    };

    let mut dom_blocks: Vec<usize> = Vec::new();
    let mut dom_mark: Vec<u32> = vec![0; nb];
    let mut mark_gen: u32 = 0;

    for (bi, c, t_blk, fb_blk) in candidates {
        let box_slice: &[V] = box_of.get(&c).map(Vec::as_slice).unwrap_or(&[]);
        let not_slice: &[V] = not_of.get(&c).map(Vec::as_slice).unwrap_or(&[]);
        let not_box_slice: &[V] = not_box_of.get(&c).map(Vec::as_slice).unwrap_or(&[]);
        let is_box_c = |u: V| -> bool { box_slice.contains(&u) };
        let is_not_c = |u: V| -> bool { not_slice.contains(&u) };
        let is_not_box_c = |u: V| -> bool { not_box_slice.contains(&u) };

        for (target_b, val_bool) in [(t_blk, true), (fb_blk, false)] {
            if target_b == 0 {
                continue;
            }
            let bits = if val_bool { true_bits } else { false_bits };
            let neg_bits = if val_bool { false_bits } else { true_bits };
            // 1. Rewrite incoming edge `bi -> target_b` in `target_b`'s phis.
            let mut pred_indices: Vec<usize> = Vec::new();
            for (k, &p) in f.blocks[target_b].preds.iter().enumerate() {
                if p as usize == bi {
                    pred_indices.push(k);
                }
            }
            if !pred_indices.is_empty() {
                let phi_vs: Vec<V> = f.blocks[target_b]
                    .insts
                    .iter()
                    .copied()
                    .take_while(|&v| matches!(f.insts[v as usize].op, Op::Phi(_)))
                    .collect();
                for pv in phi_vs {
                    let mut need_b = false;
                    let mut need_t = false;
                    let mut need_nb = false;
                    let mut need_nt = false;
                    if let Op::Phi(ins) = &f.insts[pv as usize].op {
                        for &k in &pred_indices {
                            if let Some(&u) = ins.get(k) {
                                if u == c {
                                    need_b = true;
                                } else if is_box_c(u) {
                                    need_t = true;
                                } else if is_not_c(u) {
                                    need_nb = true;
                                } else if is_not_box_c(u) {
                                    need_nt = true;
                                }
                            }
                        }
                    }
                    if !need_b && !need_t && !need_nb && !need_nt {
                        continue;
                    }
                    let kb = need_b.then(|| {
                        let slot = if val_bool { &mut c_true_b } else { &mut c_false_b };
                        get_const_bool(f, slot, val_bool)
                    });
                    let kt = need_t.then(|| {
                        let slot = if val_bool { &mut c_true_t } else { &mut c_false_t };
                        get_const_tagged(f, slot, bits)
                    });
                    let knb = need_nb.then(|| {
                        let slot = if !val_bool { &mut c_true_b } else { &mut c_false_b };
                        get_const_bool(f, slot, !val_bool)
                    });
                    let knt = need_nt.then(|| {
                        let slot = if !val_bool { &mut c_true_t } else { &mut c_false_t };
                        get_const_tagged(f, slot, neg_bits)
                    });
                    if let Op::Phi(ins) = &mut f.insts[pv as usize].op {
                        for &k in &pred_indices {
                            if let Some(u) = ins.get_mut(k) {
                                if *u == c {
                                    *u = kb.expect("allocated");
                                } else if is_box_c(*u) {
                                    *u = kt.expect("allocated");
                                } else if is_not_c(*u) {
                                    *u = knb.expect("allocated");
                                } else if is_not_box_c(*u) {
                                    *u = knt.expect("allocated");
                                }
                            }
                        }
                    }
                }
            }

            // 2. When `bi` is the sole predecessor of `target_b`, traverse only
            // `target_b`'s dominator subtree in O(|subtree|).
            if f.blocks[target_b].preds.len() != 1 {
                continue;
            }
            mark_gen = mark_gen.wrapping_add(1);
            if mark_gen == 0 {
                dom_mark.fill(0);
                mark_gen = 1;
            }
            dom_blocks.clear();
            dom_blocks.push(target_b);
            dom_mark[target_b] = mark_gen;
            let mut di = 0;
            while di < dom_blocks.len() {
                let u = dom_blocks[di];
                di += 1;
                for &ch in &dom_children[u] {
                    if dom_mark[ch] != mark_gen {
                        dom_mark[ch] = mark_gen;
                        dom_blocks.push(ch);
                    }
                }
            }
            let mut need_b = false;
            let mut need_t = false;
            let mut need_nb = false;
            let mut need_nt = false;
            let mut rewrite_sids: Vec<usize> = Vec::new();
            let mut note_u = |u: V| -> bool {
                if u == c {
                    need_b = true;
                    true
                } else if is_box_c(u) {
                    need_t = true;
                    true
                } else if is_not_c(u) {
                    need_nb = true;
                    true
                } else if is_not_box_c(u) {
                    need_nt = true;
                    true
                } else {
                    false
                }
            };
            for &blk in &dom_blocks {
                for &v in &f.blocks[blk].insts {
                    let inst = &f.insts[v as usize];
                    match &inst.op {
                        Op::Phi(ins) => {
                            for (k, &u) in ins.iter().enumerate() {
                                if f.blocks[blk]
                                    .preds
                                    .get(k)
                                    .is_some_and(|&p| dom_mark[p as usize] == mark_gen)
                                {
                                    note_u(u);
                                }
                            }
                        }
                        op => {
                            op.for_each_operand(|u| {
                                note_u(u);
                            });
                        }
                    }
                    if let Some(sid) = inst.fs {
                        let sidx = sid as usize;
                        if !fs_blocks[sidx].is_empty()
                            && fs_blocks[sidx].iter().all(|&b0| dom_mark[b0] == mark_gen)
                            && !rewrite_sids.contains(&sidx)
                        {
                            let mut hits = false;
                            f.states[sidx].for_each_val(|u| {
                                if note_u(u) {
                                    hits = true;
                                }
                            });
                            if hits {
                                rewrite_sids.push(sidx);
                            }
                        }
                    }
                }
                match f.blocks[blk].term {
                    Term::Branch { cond: u, .. } | Term::Switch { val: u, .. } | Term::Return(u) => {
                        note_u(u);
                    }
                    Term::Jump(_) | Term::Exit => {}
                }
                if let Some((_, regs)) = &f.blocks[blk].entry_state {
                    for &(_, u) in regs {
                        note_u(u);
                    }
                }
            }
            if !need_b && !need_t && !need_nb && !need_nt {
                continue;
            }
            let kb = need_b.then(|| {
                let slot = if val_bool { &mut c_true_b } else { &mut c_false_b };
                get_const_bool(f, slot, val_bool)
            });
            let kt = need_t.then(|| {
                let slot = if val_bool { &mut c_true_t } else { &mut c_false_t };
                get_const_tagged(f, slot, bits)
            });
            let knb = need_nb.then(|| {
                let slot = if !val_bool { &mut c_true_b } else { &mut c_false_b };
                get_const_bool(f, slot, !val_bool)
            });
            let knt = need_nt.then(|| {
                let slot = if !val_bool { &mut c_true_t } else { &mut c_false_t };
                get_const_tagged(f, slot, neg_bits)
            });
            let map_val = |u: V| -> V {
                if u == c {
                    kb.expect("allocated")
                } else if is_box_c(u) {
                    kt.expect("allocated")
                } else if is_not_c(u) {
                    knb.expect("allocated")
                } else if is_not_box_c(u) {
                    knt.expect("allocated")
                } else {
                    u
                }
            };
            for &blk in &dom_blocks {
                let insts_copy = f.blocks[blk].insts.clone();
                let preds_copy = f.blocks[blk].preds.clone();
                for v in insts_copy {
                    match &mut f.insts[v as usize].op {
                        Op::Phi(ins) => {
                            for (k, u) in ins.iter_mut().enumerate() {
                                if preds_copy
                                    .get(k)
                                    .is_some_and(|&p| dom_mark[p as usize] == mark_gen)
                                {
                                    *u = map_val(*u);
                                }
                            }
                        }
                        op => op.map_operands(map_val),
                    }
                }
                match &mut f.blocks[blk].term {
                    Term::Branch { cond: u, .. }
                    | Term::Switch { val: u, .. }
                    | Term::Return(u) => *u = map_val(*u),
                    Term::Jump(_) | Term::Exit => {}
                }
                if let Some((_, regs)) = &mut f.blocks[blk].entry_state {
                    for (_, u) in regs.iter_mut() {
                        *u = map_val(*u);
                    }
                }
            }
            for sidx in rewrite_sids {
                f.states[sidx].for_each_val_mut(|u| {
                    *u = map_val(*u);
                });
            }
        }
    }
}

/// Fuse `[...str.matchAll(re)].length` (compiled as consecutive `RegExpMethod(MatchAll)`
/// -> `NewArrayLit([])` -> `ArrayAppend(spread=true)` -> `Length`) into a single
/// `RegExpMethod { op: MatchAll, exec_mode: CountOnly }` returning the raw match
/// count directly (`Rep::I32` or `Rep::Tagged`). On any guard failure, the helper
/// returns `SELF_CALL_DEOPT` with zero observable effects and resumes at `MatchAll`.
#[cfg(not(feature = "safe-sandbox"))]
fn fuse_matchall_count(f: &mut Func, is_generic: &impl Fn(u32) -> bool) {
    use crate::bytecode::RegExpMethod as R;
    let mut rewrites: Vec<(usize, V, V, V, V)> = Vec::new();
    for (bi, blk) in f.blocks.iter().enumerate() {
        let insts = &blk.insts;
        if insts.len() < 4 {
            continue;
        }
        let mut pos = 0;
        while pos + 3 < insts.len() {
            let v_ma = insts[pos];
            let v_arr = insts[pos + 1];
            let v_sp = insts[pos + 2];
            let v_len = insts[pos + 3];
            let ma_ok = match f.insts[v_ma as usize].op {
                Op::RegExpMethod {
                    op: R::MatchAll,
                    exec_mode: RegExpExecMode::Normal,
                    argc: 1,
                    arg0_v: Some(a0),
                    callee_v,
                    this_ssa,
                    ip,
                    ..
                } => {
                    !is_generic(ip)
                        && f.insts[v_ma as usize].fs.is_some()
                        && f.insts[a0 as usize].rep == Rep::Tagged
                        && f.insts[callee_v as usize].rep == Rep::Tagged
                        && f.insts[this_ssa as usize].rep == Rep::Tagged
                }
                _ => false,
            };
            if !ma_ok {
                pos += 1;
                continue;
            }
            let arr_ok = matches!(
                &f.insts[v_arr as usize].op,
                Op::NewArrayLit { vals, .. } if vals.is_empty()
            );
            if !arr_ok {
                pos += 1;
                continue;
            }
            let sp_ok = match f.insts[v_sp as usize].op {
                Op::ArrayAppend {
                    arr,
                    val,
                    spread: true,
                    packed,
                    ..
                } => {
                    let arr_reg = (packed & 0xFFFF) as u16;
                    let val_reg = ((packed >> 16) & 0xFFFF) as u16;
                    arr_reg != val_reg && arr == v_arr && val == v_ma
                }
                _ => false,
            };
            if !sp_ok {
                pos += 1;
                continue;
            }
            let len_ok = matches!(
                f.insts[v_len as usize].op,
                Op::Length { obj, .. } if obj == v_sp
            ) && matches!(f.insts[v_len as usize].rep, Rep::I32 | Rep::Tagged);
            if !len_ok {
                pos += 1;
                continue;
            }
            // Verify none of `v_ma`, `v_arr`, `v_sp` escapes into any instruction,
            // terminator, entry_state, or FrameState outside `{v_arr, v_sp, v_len}`.
            let is_dead_tmp = |u: V| u == v_ma || u == v_arr || u == v_sp;
            let mut escapes = false;
            'check: for b in &f.blocks {
                for &iv in &b.insts {
                    if iv == v_arr || iv == v_sp || iv == v_len {
                        continue;
                    }
                    let inst = &f.insts[iv as usize];
                    match &inst.op {
                        Op::Phi(ins) => {
                            if ins.iter().any(|&u| is_dead_tmp(u)) {
                                escapes = true;
                                break 'check;
                            }
                        }
                        op => {
                            op.for_each_operand(|u| {
                                if is_dead_tmp(u) {
                                    escapes = true;
                                }
                            });
                            if escapes {
                                break 'check;
                            }
                        }
                    }
                    if let Some(sid) = inst.fs {
                        f.states[sid as usize].for_each_val(|u| {
                            if is_dead_tmp(u) {
                                escapes = true;
                            }
                        });
                        if escapes {
                            break 'check;
                        }
                    }
                }
                match b.term {
                    Term::Branch { cond: u, .. }
                    | Term::Switch { val: u, .. }
                    | Term::Return(u)
                        if is_dead_tmp(u) =>
                    {
                        escapes = true;
                        break 'check;
                    }
                    _ => {}
                }
                if let Some((_, ref regs)) = b.entry_state {
                    if regs.iter().any(|&(_, u)| is_dead_tmp(u)) {
                        escapes = true;
                        break 'check;
                    }
                }
            }
            if !escapes {
                rewrites.push((bi, v_ma, v_arr, v_sp, v_len));
                pos += 4;
            } else {
                pos += 1;
            }
        }
    }
    if rewrites.is_empty() {
        return;
    }
    let mut repl: FxHashMap<V, V> = FxHashMap::default();
    for &(bi, v_ma, v_arr, v_sp, v_len) in &rewrites {
        let len_rep = f.insts[v_len as usize].rep;
        if let Op::RegExpMethod { exec_mode, .. } = &mut f.insts[v_ma as usize].op {
            *exec_mode = RegExpExecMode::CountOnly;
        }
        f.insts[v_ma as usize].rep = len_rep;
        f.blocks[bi]
            .insts
            .retain(|&iv| iv != v_arr && iv != v_sp && iv != v_len);
        repl.insert(v_len, v_ma);
    }
    let map_v = |u: V| repl.get(&u).copied().unwrap_or(u);
    for b in &mut f.blocks {
        for &iv in &b.insts {
            match &mut f.insts[iv as usize].op {
                Op::Phi(ins) => {
                    for u in ins.iter_mut() {
                        *u = map_v(*u);
                    }
                }
                op => op.map_operands(map_v),
            }
        }
        match &mut b.term {
            Term::Branch { cond: u, .. }
            | Term::Switch { val: u, .. }
            | Term::Return(u) => *u = map_v(*u),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, ref mut regs)) = b.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = map_v(*u);
            }
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| *u = map_v(*u));
    }
}

/// 26D: Fuse `(str.match(re) ?? []).length` and `(str.match(re) || []).length`
/// when `str.match(re)`, the fallback `[]`, and the merged `Phi` never escape
/// past `.length`, into `RegExpMethod { op: Match, exec_mode: CountOnly }`
/// (`jit_str_match_count_reg`). Non-global, sticky, non-ASCII, or non-pristine
/// calls return `SELF_CALL_DEOPT` before mutating `re.lastIndex` and deopt to
/// the original `match` bytecode IP.
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) fn fuse_match_count(f: &mut Func, generic: Option<&FxHashSet<u32>>) {
    use crate::bytecode::RegExpMethod as R;
    const UNDEF_BITS: u64 = crate::value::Value::UNDEFINED.bits();
    const NULL_BITS: u64 = crate::value::Value::NULL.bits();
    if f.blocks.is_empty()
        || f.insts.len() < 4
        || generic.is_some_and(|g| g.contains(&super::build::ALL_SITES))
    {
        return;
    }
    let is_generic = |ip: u32| generic.is_some_and(|g| g.contains(&ip));

    struct MatchCountSite {
        b_match: usize,
        b_mid: Option<usize>,
        b_empty: usize,
        b_join: usize,
        v_m: V,
        v_c1: V,
        v_c2: Option<V>,
        v_empty: V,
        v_phi: V,
        v_len: V,
    }

    let mut sites: Vec<MatchCountSite> = Vec::new();
    let mut touched_blocks: FxHashSet<usize> = FxHashSet::default();
    let nb = f.blocks.len();

    for bi in 0..nb {
        if touched_blocks.contains(&bi) {
            continue;
        }
        let b = &f.blocks[bi];
        if b.insts.len() < 2 {
            continue;
        }
        let v_m = b.insts[b.insts.len() - 2];
        let v_c1 = b.insts[b.insts.len() - 1];
        let Op::RegExpMethod {
            op: R::Match,
            exec_mode: RegExpExecMode::Normal,
            argc: 1,
            arg0_v: Some(_),
            arg1_v: None,
            ip,
            ..
        } = f.insts[v_m as usize].op
        else {
            continue;
        };
        if is_generic(ip) || f.insts[v_m as usize].fs.is_none() {
            continue;
        }
        let Term::Branch { cond, t, f: fb } = b.term else {
            continue;
        };
        if cond != v_c1 {
            continue;
        }
        let (t, fb) = (t as usize, fb as usize);

        // Identify either:
        // (a) 2-block StrictEqBits null/undefined check (`??`), or
        // (b) 1-block IsNullish (`??`) or TaggedTruthy (`||`).
        let (b_mid, v_c2, b_empty, b_join, non_null_pred) = match f.insts[v_c1 as usize].op {
            Op::StrictEqBits(eq1, a1, bits1)
                if a1 == v_m && (bits1 == UNDEF_BITS || bits1 == NULL_BITS) =>
            {
                let (e_blk, m_blk) = if eq1 { (t, fb) } else { (fb, t) };
                if m_blk == bi || e_blk == bi || m_blk == e_blk || touched_blocks.contains(&m_blk) {
                    continue;
                }
                let mb = &f.blocks[m_blk];
                if mb.preds.as_slice() != [bi as u32] || mb.insts.len() != 1 {
                    continue;
                }
                let vc2 = mb.insts[0];
                let want_bits2 = if bits1 == UNDEF_BITS {
                    NULL_BITS
                } else {
                    UNDEF_BITS
                };
                let Op::StrictEqBits(eq2, a2, bits2) = f.insts[vc2 as usize].op else {
                    continue;
                };
                if a2 != v_m || bits2 != want_bits2 {
                    continue;
                }
                let Term::Branch {
                    cond: c2,
                    t: t2,
                    f: f2,
                } = mb.term
                else {
                    continue;
                };
                if c2 != vc2 {
                    continue;
                }
                let (e2, j_blk) = if eq2 {
                    (t2 as usize, f2 as usize)
                } else {
                    (f2 as usize, t2 as usize)
                };
                if e2 != e_blk {
                    continue;
                }
                let eb = &f.blocks[e_blk];
                if eb.preds.len() != 2
                    || !eb.preds.contains(&(bi as u32))
                    || !eb.preds.contains(&(m_blk as u32))
                {
                    continue;
                }
                (Some(m_blk), Some(vc2), e_blk, j_blk, m_blk as u32)
            }
            Op::IsNullish { is_ne, a, .. } if a == v_m => {
                let (j_blk, e_blk) = if is_ne { (t, fb) } else { (fb, t) };
                if e_blk == bi || f.blocks[e_blk].preds.as_slice() != [bi as u32] {
                    continue;
                }
                (None, None, e_blk, j_blk, bi as u32)
            }
            Op::TaggedTruthy(a) if a == v_m => {
                let (j_blk, e_blk) = (t, fb);
                if e_blk == bi || f.blocks[e_blk].preds.as_slice() != [bi as u32] {
                    continue;
                }
                (None, None, e_blk, j_blk, bi as u32)
            }
            _ => continue,
        };

        if b_join == bi
            || b_join == b_empty
            || b_mid == Some(b_join)
            || touched_blocks.contains(&b_empty)
            || touched_blocks.contains(&b_join)
        {
            continue;
        }
        let eb = &f.blocks[b_empty];
        if eb.insts.len() != 1 || !matches!(eb.term, Term::Jump(j) if j == b_join as u32) {
            continue;
        }
        let v_empty = eb.insts[0];
        let empty_arr_ok = matches!(
            &f.insts[v_empty as usize].op,
            Op::NewArrayLit { vals, .. } if vals.is_empty()
        );
        if !empty_arr_ok {
            continue;
        }
        let jb = &f.blocks[b_join];
        if jb.preds.len() != 2 || jb.insts.len() < 2 {
            continue;
        }
        let Some(m_pos) = jb.preds.iter().position(|&p| p == non_null_pred) else {
            continue;
        };
        let Some(e_pos) = jb.preds.iter().position(|&p| p == b_empty as u32) else {
            continue;
        };
        if m_pos == e_pos {
            continue;
        }
        let v_phi = jb.insts[0];
        let Op::Phi(ref ins) = f.insts[v_phi as usize].op else {
            continue;
        };
        if ins.len() != 2 || ins[m_pos] != v_m || ins[e_pos] != v_empty {
            continue;
        }
        if jb.insts[1..]
            .iter()
            .any(|&iv| matches!(f.insts[iv as usize].op, Op::Phi(_)))
        {
            continue;
        }
        let v_len = jb.insts[1];
        let len_ok = matches!(
            f.insts[v_len as usize].op,
            Op::Length { obj, .. } if obj == v_phi
        ) && matches!(f.insts[v_len as usize].rep, Rep::I32 | Rep::Tagged);
        if !len_ok {
            continue;
        }

        let is_dead = |u: V| {
            u == v_m || u == v_c1 || v_c2 == Some(u) || u == v_empty || u == v_phi
        };
        let is_dead_inst = |iv: V| {
            iv == v_c1 || v_c2 == Some(iv) || iv == v_empty || iv == v_phi || iv == v_len
        };
        let mut escapes = false;
        'check: for (obi, ob) in f.blocks.iter().enumerate() {
            for &iv in &ob.insts {
                if is_dead_inst(iv) {
                    continue;
                }
                let inst = &f.insts[iv as usize];
                match &inst.op {
                    Op::Phi(pins) => {
                        if pins.iter().any(|&u| is_dead(u)) {
                            escapes = true;
                            break 'check;
                        }
                    }
                    op => {
                        op.for_each_operand(|u| {
                            if is_dead(u) {
                                escapes = true;
                            }
                        });
                        if escapes {
                            break 'check;
                        }
                    }
                }
                if let Some(sid) = inst.fs {
                    f.states[sid as usize].for_each_val(|u| {
                        if is_dead(u) {
                            escapes = true;
                        }
                    });
                    if escapes {
                        break 'check;
                    }
                }
            }
            if obi != bi && Some(obi) != b_mid {
                match ob.term {
                    Term::Branch { cond: u, .. }
                    | Term::Switch { val: u, .. }
                    | Term::Return(u)
                        if is_dead(u) =>
                    {
                        escapes = true;
                        break 'check;
                    }
                    _ => {}
                }
            }
            if Some(obi) != b_mid && obi != b_empty {
                if let Some((_, ref regs)) = ob.entry_state {
                    if regs.iter().any(|&(_, u)| is_dead(u)) {
                        escapes = true;
                        break 'check;
                    }
                }
            }
        }
        if !escapes {
            touched_blocks.insert(bi);
            if let Some(m) = b_mid {
                touched_blocks.insert(m);
            }
            touched_blocks.insert(b_empty);
            touched_blocks.insert(b_join);
            sites.push(MatchCountSite {
                b_match: bi,
                b_mid,
                b_empty,
                b_join,
                v_m,
                v_c1,
                v_c2,
                v_empty,
                v_phi,
                v_len,
            });
        }
    }

    if sites.is_empty() {
        return;
    }
    let mut repl: FxHashMap<V, V> = FxHashMap::default();
    for s in &sites {
        let len_rep = f.insts[s.v_len as usize].rep;
        if let Op::RegExpMethod { exec_mode, .. } = &mut f.insts[s.v_m as usize].op {
            *exec_mode = RegExpExecMode::CountOnly;
        }
        f.insts[s.v_m as usize].rep = len_rep;
        f.blocks[s.b_match].insts.retain(|&iv| iv != s.v_c1);
        f.blocks[s.b_match].term = Term::Jump(s.b_join as u32);
        if let Some(m) = s.b_mid {
            f.blocks[m].insts.clear();
            f.blocks[m].preds.clear();
            f.blocks[m].entry_state = None;
            f.blocks[m].term = Term::Exit;
        }
        f.blocks[s.b_empty].insts.clear();
        f.blocks[s.b_empty].preds.clear();
        f.blocks[s.b_empty].entry_state = None;
        f.blocks[s.b_empty].term = Term::Exit;
        f.blocks[s.b_join]
            .insts
            .retain(|&iv| iv != s.v_phi && iv != s.v_len);
        f.blocks[s.b_join].preds = vec![s.b_match as u32];
        let _ = (s.v_c2, s.v_empty);
        repl.insert(s.v_len, s.v_m);
    }
    let map_v = |u: V| repl.get(&u).copied().unwrap_or(u);
    for b in &mut f.blocks {
        for &iv in &b.insts {
            match &mut f.insts[iv as usize].op {
                Op::Phi(ins) => {
                    for u in ins.iter_mut() {
                        *u = map_v(*u);
                    }
                }
                op => op.map_operands(map_v),
            }
        }
        match &mut b.term {
            Term::Branch { cond: u, .. }
            | Term::Switch { val: u, .. }
            | Term::Return(u) => *u = map_v(*u),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, ref mut regs)) = b.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = map_v(*u);
            }
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| *u = map_v(*u));
    }
}

/// Escape-free `RegExp.prototype.exec` & `String.prototype.match` specialization:
/// - **Level 1 (`BoolOnly`)**: when an `exec`/`match` result is only tested for nullness/truthiness
///   and never appears in a `FrameState` or `Phi`, route through the zero-alloc, zero-`write_state`
///   boolean helper (`jit_regexp_exec_bool_reg` / `jit_str_match_bool_reg`).
/// - **Level 2 (`Spans`)**: when an `exec`/`match` result does not escape and all non-nullness uses
///   are `m.index`, `m.length`, `m[k]` (`0 <= k <= 8`), `m[k].length`, `+m[k]`, or
///   `m.groups.<prop>.length` / `+m.groups.<prop>` with no interfering ops along any CFG path
///   between the match and any live observation point (use or `FrameState`), route through
///   `jit_regexp_exec_spans` / `jit_str_match_spans` and rewrite consumers to `Op::RegExpSpan*`
///   ops (avoiding match Array, `RegexpResultProps` / `SlotTable`, unused captures, and window spills).
/// - **`for (m of s.matchAll(re))`**: the value a step of that iterator writes is a match result
///   too. When the body's uses of it meet Level 2's conditions, and nothing observes it once
///   the iterator is done (the step leaves the register as it was), the step becomes
///   `jit_matchall_step_spans` (`Func::iter_spans`) and its value the virtual result
///   (`Func::span_vals`), read by the same `Op::RegExpSpan*` ops.
pub(crate) fn optimize_regexp_exec(
    f: &mut Func,
    proto: &crate::bytecode::FuncProto,
    generic: Option<&FxHashSet<u32>>,
) {
    use crate::bytecode::RegExpMethod as R;
    if f.blocks.is_empty() || f.insts.len() < 2 {
        return;
    }
    let has_exec = f.blocks.iter().any(|b| {
        b.insts.iter().any(|&v| {
            matches!(
                f.insts[v as usize].op,
                Op::RegExpMethod {
                    op: R::Exec | R::Match | R::MatchAll,
                    exec_mode: RegExpExecMode::Normal,
                    ..
                }
            )
        })
    });
    if !has_exec {
        return;
    }
    simplify_phis(f);
    let is_generic = |ip: u32| generic.is_some_and(|g| g.contains(&ip));
    let all_generic = is_generic(super::build::ALL_SITES);
    #[cfg(not(feature = "safe-sandbox"))]
    if !all_generic && super::opt_matchall_count_fuse_enabled() {
        fuse_matchall_count(f, &is_generic);
    }

    let candidates: Vec<V> = f
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter().copied())
        .filter(|&v| {
            matches!(
                f.insts[v as usize].op,
                Op::RegExpMethod {
                    op: R::Exec | R::Match,
                    exec_mode: RegExpExecMode::Normal,
                    ..
                }
            )
        })
        .collect();

    // The steps of an iterator this body took from a `matchAll` call: the
    // value register's load, with the step and the done register's load.
    let mut steps: FxHashMap<V, (V, V)> = FxHashMap::default();
    let mut candidates = candidates;
    if !all_generic {
        let get_iter = crate::vm::jit_get_iterator as *const () as usize as u64;
        for blk in &f.blocks {
            for (pos, &sv) in blk.insts.iter().enumerate() {
                let Op::IterStep {
                    ip,
                    value_dst,
                    done_dst,
                    iter,
                    ..
                } = f.insts[sv as usize].op
                else {
                    continue;
                };
                let Some(sid) = f.insts[sv as usize].fs else {
                    continue;
                };
                let it_v = f.states[sid as usize].regs.iter().find(|&&(r, _)| r == iter).map(|&(_, v)| v);
                let from_match_all = it_v.is_some_and(|it_v| match f.insts[it_v as usize].op {
                    Op::IterPure { helper, src } if helper == get_iter => {
                        matches!(f.insts[src as usize].op, Op::RegExpMethod { op: R::MatchAll, .. })
                    }
                    _ => false,
                });
                if is_generic(ip) || !from_match_all {
                    continue;
                }
                let (mut val, mut done) = (None, None);
                for &lv in &blk.insts[pos + 1..] {
                    match f.insts[lv as usize].op {
                        Op::WindowLoad(r) if r == value_dst && val.is_none() => val = Some(lv),
                        Op::WindowLoad(r) if r == done_dst && done.is_none() => done = Some(lv),
                        Op::WindowLoad(_) => {}
                        _ => break,
                    }
                }
                if let (Some(val), Some(done)) = (val, done) {
                    steps.insert(val, (sv, done));
                    candidates.push(val);
                }
            }
        }
    }

    #[inline]
    fn is_nullish_use(op: &Op, target: V) -> bool {
        match op {
            Op::StrictEqBits(_, u, bits) => {
                *u == target && (*bits == Value::NULL.bits() || *bits == Value::UNDEFINED.bits())
            }
            Op::IsNullish { a, .. } => *a == target,
            Op::TaggedTruthy(u) => *u == target,
            _ => false,
        }
    }

    #[inline]
    fn is_mutating_between(op: &Op) -> bool {
        op.may_reshape()
            || matches!(
                op,
                Op::StoreGlobal(..)
                    | Op::UpvalSet(..)
                    | Op::CellSet { .. }
                    | Op::StoreSlot { .. }
                    | Op::CalleeUpvalSet { .. }
                    | Op::Handler { .. }
                    | Op::EndFinally { .. }
                    | Op::IterCloseFin { .. }
                    | Op::JumpFinally { .. }
                    | Op::Throw { .. }
                    | Op::ReturnFinally { .. }
                    | Op::RegExpMethod { .. }
                    | Op::RegExpLitTest { .. }
                    | Op::RegExpLitProbe { .. }
            )
    }

    #[inline]
    fn is_interfering(op: &Op, exec_this: V) -> bool {
        // Reading `.lastIndex` on the exact RegExp receiver of `exec` is a
        // non-configurable own data slot (never runs user JS, never allocates,
        // never mutates `vm.exec_spans`).
        if matches!(
            op,
            Op::CallOut {
                lane: CallLane::Prop {
                    obj_v,
                    is_last_index: true,
                    ..
                },
                ..
            } if *obj_v == exec_this
        ) {
            return false;
        }
        op.may_reshape()
            || matches!(
                op,
                Op::CallOut { .. }
                    | Op::RegExpMethod { .. }
                    | Op::RegExpLitTest { .. }
                    | Op::RegExpLitProbe { .. }
                    | Op::CellSet { checked: true, .. }
                    | Op::UpvalSet(..)
                    | Op::AllocOut { .. }
                    | Op::NewArrayLit { .. }
                    | Op::NewEmptyColl { .. }
                    | Op::NewObject { .. }
                    | Op::NewInst { .. }
                    | Op::NewPlannedObject { .. }
                    | Op::NewLane { .. }
                    | Op::NewClass { .. }
                    | Op::Literal { .. }
                    | Op::MakeCell { .. }
                    | Op::MakeClosure { .. }
                    | Op::MakeFunc { .. }
                    | Op::ConcatChain { .. }
                    | Op::AddT(..)
                    | Op::StrAppend(..)
                    | Op::TypeOf(..)
                    | Op::ForInKeys { .. }
                    | Op::ForInLive { .. }
                    | Op::IterStep { .. }
                    | Op::IterToArray { .. }
                    | Op::ArrayAppend { .. }
                    | Op::ObjectKeys { .. }
            )
    }

    enum SpanRewrite {
        CapLen { dst: V, src_v: V, k: u8, new_fs: u32 },
        CapNum { dst: V, src_v: V, k: u8, new_fs: u32 },
        CapStr { dst: V, src_v: V, k: u8 },
        GroupLen { dst: V, groups_v: V, packed: u64, by_shape: bool, new_fs: u32 },
        GroupNum { dst: V, groups_v: V, packed: u64, by_shape: bool, new_fs: u32 },
    }

    let mut any_spans = false;

    for ev in candidates {
        let step = steps.get(&ev).copied();
        let (ev_op, argc, arg0_v, callee_v, this_ssa, ev_ip) = match f.insts[ev as usize].op {
            Op::RegExpMethod {
                op: ev_op @ (R::Exec | R::Match),
                exec_mode: RegExpExecMode::Normal,
                argc,
                arg0_v,
                callee_v,
                this_ssa,
                ip,
                ..
            } => (ev_op, argc, arg0_v, callee_v, this_ssa, ip),
            Op::WindowLoad(_) if step.is_some() => (R::Exec, 1, None, ev, ev, 0),
            _ => continue,
        };

        let nv = f.insts.len();
        let mut def_loc: Vec<Option<(usize, usize)>> = vec![None; nv];
        let mut inst_uses: Vec<Vec<V>> = vec![Vec::new(); nv];
        let mut in_phi = vec![false; nv];
        let mut in_bad_term = vec![false; nv];
        let mut in_branch_term = vec![false; nv];
        let mut in_entry_state = vec![false; nv];
        let mut fs_users: Vec<Vec<V>> = vec![Vec::new(); nv];

        for (bi, blk) in f.blocks.iter().enumerate() {
            for (pos, &v) in blk.insts.iter().enumerate() {
                def_loc[v as usize] = Some((bi, pos));
                let inst = &f.insts[v as usize];
                match &inst.op {
                    Op::Phi(ins) => {
                        for &u in ins {
                            in_phi[u as usize] = true;
                        }
                    }
                    op => {
                        op.for_each_operand(|u| {
                            let list = &mut inst_uses[u as usize];
                            if list.last() != Some(&v) {
                                list.push(v);
                            }
                        });
                    }
                }
                if let Some(sid) = inst.fs {
                    f.states[sid as usize].for_each_val(|u| {
                        let list = &mut fs_users[u as usize];
                        if list.last() != Some(&v) {
                            list.push(v);
                        }
                    });
                }
            }
            match blk.term {
                Term::Branch { cond, .. } => {
                    in_branch_term[cond as usize] = true;
                }
                Term::Switch { val, .. } | Term::Return(val) => {
                    in_bad_term[val as usize] = true;
                }
                Term::Jump(_) | Term::Exit => {}
            }
            if let Some((_, regs)) = &blk.entry_state {
                for &(_, u) in regs {
                    in_entry_state[u as usize] = true;
                }
            }
        }

        if def_loc[ev as usize].is_none()
            || in_phi[ev as usize]
            || in_bad_term[ev as usize]
            || in_entry_state[ev as usize]
        {
            continue;
        }

        let match_re_kind = if ev_op == R::Match {
            let flags_idx = match arg0_v.map(|v| &f.insts[v as usize].op) {
                Some(Op::RegExpLitProbe { flags, .. }) => Some(*flags as usize),
                Some(Op::CallOut { helper, packed, .. })
                    if *helper == crate::vm::jit_new_regexp_ic as *const () as u64 =>
                {
                    Some(((*packed >> 16) & 0xFFFF) as usize)
                }
                _ => None,
            };
            match flags_idx.and_then(|fi| proto.string_constants.get(fi)) {
                Some(fs) if fs.contains('g') => 2u8, // known global: never BoolOnly/Spans
                Some(_) => 0u8,                      // known non-global
                None => 1u8,                         // unknown flags (may be /g)
            }
        } else {
            0u8
        };
        // Keep the original call's frame state at the adjacent length
        // instruction. No other instruction, branch or deopt may observe
        // the array, and a miss has to replay both operations.
        #[cfg(not(feature = "safe-sandbox"))]
        if ev_op == R::Match && !all_generic && !is_generic(ev_ip) && argc == 1
            && super::opt_match_count_fuse_enabled()
            && f.insts[this_ssa as usize].rep == Rep::Tagged
            && f.insts[callee_v as usize].rep == Rep::Tagged
            && arg0_v.is_some_and(|arg| f.insts[arg as usize].rep == Rep::Tagged)
            && inst_uses[ev as usize].len() == 1
            && !in_branch_term[ev as usize] && f.insts[ev as usize].fs.is_some()
        {
            let len = &inst_uses[ev as usize][0];
            let (bi, pos) = def_loc[ev as usize].unwrap();
            let output = &f.insts[*len as usize];
            if matches!(output.op, Op::Length { obj, ip, .. } if obj == ev && !is_generic(ip))
                && matches!(output.rep, Rep::I32 | Rep::Tagged)
                && f.blocks[bi].insts.get(pos + 1) == Some(len)
                && fs_users[ev as usize].iter().all(|u| u == len)
            {
                let call = &mut f.insts[ev as usize];
                if let Op::RegExpMethod { exec_mode, .. } = &mut call.op {
                    *exec_mode = RegExpExecMode::CountNonEmpty;
                }
                let state = call.fs.take();
                let op = std::mem::replace(&mut call.op, Op::ConstTagged(Value::UNDEFINED.bits()));
                let output = &mut f.insts[*len as usize];
                output.op = op;
                output.fs = state;
                f.blocks[bi].insts.remove(pos);
                continue;
            }
        }
        if match_re_kind == 2 {
            continue;
        }

        let bool_only_ok = fs_users[ev as usize].is_empty()
            && inst_uses[ev as usize]
                .iter()
                .all(|&u| is_nullish_use(&f.insts[u as usize].op, ev));

        // Level 1 (`BoolOnly`): when only nullness/truthiness is observed and no
        // FrameState keeps `ev` live, use the zero-alloc, zero-`write_state` bool
        // helper (works for ASCII + non-ASCII, >8 captures, and even across interfering ops).
        // Skip for `String.prototype.match` with unknown flags since matching `/g` deopts.
        if bool_only_ok && step.is_none() {
            if match_re_kind == 0 {
                if let Op::RegExpMethod { exec_mode, .. } = &mut f.insts[ev as usize].op {
                    *exec_mode = RegExpExecMode::BoolOnly;
                }
            }
            continue;
        }

        // The receiver whose `lastIndex` read does not interfere: a step's
        // matcher is the iterator's own, which the body cannot name.
        let re_ssa = if step.is_some() {
            V::MAX
        } else {
            if all_generic || is_generic(ev_ip) || argc != 1 {
                continue;
            }
            let Some(a0) = arg0_v else {
                continue;
            };
            if f.insts[this_ssa as usize].rep != Rep::Tagged
                || f.insts[callee_v as usize].rep != Rep::Tagged
                || f.insts[a0 as usize].rep != Rep::Tagged
            {
                continue;
            }
            if ev_op == R::Match {
                a0
            } else {
                this_ssa
            }
        };
        let mut index_uses: Vec<(V, V)> = Vec::new();
        let mut arr_len_uses: Vec<(V, V)> = Vec::new();
        let mut groups_uses: Vec<(V, V)> = Vec::new();
        let mut iter_uses: Vec<V> = Vec::new();
        let mut cap_uses: Vec<(V, V, u8)> = Vec::new();
        // The checks that `const [a, b] = m` may read the elements where they
        // are (`Builder::built_in_array`): a match result passes both. The one
        // of how an Array iterates stays.
        let mut arr_checks: Vec<V> = Vec::new();
        let mut ok = true;

        let mut scan_uses = |src_v: V, iters: Option<&mut Vec<V>>| -> bool {
            let mut iters = iters;
            for &u in &inst_uses[src_v as usize] {
                let op = &f.insts[u as usize].op;
                if is_nullish_use(op, src_v) {
                    continue;
                }
                match *op {
                    Op::ArrBase(arr) if arr == src_v && inst_uses[u as usize].is_empty() && !in_phi[u as usize] => {
                        arr_checks.push(u);
                    }
                    Op::GuardArrProto(arr) if arr == src_v => arr_checks.push(u),
                    Op::IterToArray { src, ip: it_ip, .. }
                        if iters.is_some() && src == src_v && !is_generic(it_ip) =>
                    {
                        if !in_phi[u as usize]
                            && !in_bad_term[u as usize]
                            && !in_entry_state[u as usize]
                            && f.insts[u as usize].fs.is_some()
                        {
                            if let Some(ref mut v) = iters {
                                v.push(u);
                            }
                        } else {
                            return false;
                        }
                    }
                    Op::Length { obj, ip: len_ip, .. } if obj == src_v && !is_generic(len_ip) => {
                        if f.insts[u as usize].fs.is_some() {
                            arr_len_uses.push((u, src_v));
                        } else {
                            return false;
                        }
                    }
                    Op::CallOut {
                        ip: prop_ip,
                        lane:
                            CallLane::Prop {
                                obj_v,
                                name,
                                is_groups,
                                ..
                            },
                        ..
                    } if obj_v == src_v && !is_generic(prop_ip) => {
                        if is_groups {
                            groups_uses.push((u, src_v));
                        } else if proto
                            .string_constants
                            .get(name as usize)
                            .map(String::as_str)
                            == Some("index")
                        {
                            index_uses.push((u, src_v));
                        } else {
                            return false;
                        }
                    }
                    Op::GetIndex {
                        obj,
                        key,
                        ip: gi_ip,
                        inlined: false,
                        ..
                    } if obj == src_v && !is_generic(gi_ip) => {
                        let k = match f.insts[key as usize].op {
                            Op::ConstI32(n) if (0..=8).contains(&n) => Some(n as u8),
                            Op::ConstTagged(bits) if Value::from_bits(bits).is_int() => {
                                let n = Value::from_bits(bits).as_int();
                                (0..=8).contains(&n).then_some(n as u8)
                            }
                            _ => None,
                        };
                        if let Some(k) = k {
                            cap_uses.push((u, src_v, k));
                        } else {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
            true
        };
        if !scan_uses(ev, Some(&mut iter_uses)) {
            ok = false;
        } else {
            for &it in &iter_uses {
                if !scan_uses(it, None) {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        // For `str.match(re)` with unknown flags, a `.length`-only consumer is
        // the standard global match-count idiom (`str.match(/.../g).length`);
        // leave it on `RegExpExecMode::Normal` so it never deopts Tier O.
        if match_re_kind != 0
            && index_uses.is_empty()
            && groups_uses.is_empty()
            && cap_uses.is_empty()
            && iter_uses.is_empty()
        {
            continue;
        }

        let mut rewrites: Vec<SpanRewrite> = Vec::new();
        let mut deleted: FxHashSet<V> = FxHashSet::default();
        let mut replaced_consumers: FxHashSet<V> = FxHashSet::default();
        let mut str_caps: Vec<V> = Vec::new();
        let mut req_len_mask: u16 = 0;
        let mut req_num_mask: u16 = 0;
        let mut req_str_mask: u16 = 0;
        let mut allow_named = false;
        let require_arr_iter = !iter_uses.is_empty();

        // Validate intermediate value `mid_v` (`m[k]` or `g.prop`) whose consumers must all
        // be `Op::Length` or `Op::ToNum` in the same block with no mutating ops in between
        // and no external FrameState uses.
        let check_mid = |mid_v: V| -> Option<(u32, Vec<(V, bool)>, Vec<V>)> {
            let mid_fs = f.insts[mid_v as usize].fs?;
            let (mblk, mpos) = def_loc[mid_v as usize]?;
            if in_phi[mid_v as usize]
                || in_bad_term[mid_v as usize]
                || in_branch_term[mid_v as usize]
                || in_entry_state[mid_v as usize]
            {
                return None;
            }
            let uses = &inst_uses[mid_v as usize];
            if uses.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(uses.len());
            for &cu in uses {
                let (cblk, cpos) = def_loc[cu as usize]?;
                if cblk != mblk || cpos <= mpos {
                    return None;
                }
                for &between in &f.blocks[mblk].insts[mpos + 1..cpos] {
                    if is_mutating_between(&f.insts[between as usize].op) {
                        return None;
                    }
                }
                match f.insts[cu as usize].op {
                    Op::Length { obj, .. } if obj == mid_v => out.push((cu, true)),
                    Op::ToNum { src, .. } if src == mid_v => out.push((cu, false)),
                    _ => return None,
                }
            }
            // Ensure `mid_v` only appears in FrameStates of its own `Length`/`ToNum` consumers
            // (and never in any other live instruction's FrameState). An identity guard
            // between the read and its consumer (`Number(m[k])` checks the callee after
            // the argument is read) is the exception: it leaves the body before the read
            // instead, which nothing between the two can tell from leaving after it.
            let last = out.iter().filter_map(|&(cu, _)| def_loc[cu as usize]).map(|(_, p)| p).max()?;
            let mut guards = Vec::new();
            for &fsu in &fs_users[mid_v as usize] {
                if out.iter().any(|&(cu, _)| cu == fsu) {
                    continue;
                }
                match def_loc[fsu as usize] {
                    Some((gblk, gpos))
                        if gblk == mblk
                            && gpos > mpos
                            && gpos < last
                            && matches!(f.insts[fsu as usize].op, Op::GuardBits { .. }) =>
                    {
                        guards.push(fsu)
                    }
                    _ => return None,
                }
            }
            Some((mid_fs, out, guards))
        };

        let mut moved_guards: Vec<(V, u32)> = Vec::new();
        for &(cap_v, src_v, k) in &cap_uses {
            if let Some((cap_fs, consumers, guards)) = check_mid(cap_v) {
                moved_guards.extend(guards.into_iter().map(|g| (g, cap_fs)));
                deleted.insert(cap_v);
                for (cu, is_len) in consumers {
                    replaced_consumers.insert(cu);
                    if is_len {
                        req_len_mask |= 1u16 << k;
                        rewrites.push(SpanRewrite::CapLen {
                            dst: cu,
                            src_v,
                            k,
                            new_fs: cap_fs,
                        });
                    } else {
                        req_num_mask |= 1u16 << k;
                        rewrites.push(SpanRewrite::CapNum {
                            dst: cu,
                            src_v,
                            k,
                            new_fs: cap_fs,
                        });
                    }
                }
            } else if f.insts[cap_v as usize].rep == Rep::Tagged
                && f.insts[cap_v as usize].fs.is_some()
            {
                req_str_mask |= 1u16 << k;
                str_caps.push(cap_v);
                rewrites.push(SpanRewrite::CapStr { dst: cap_v, src_v, k });
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }

        for &(g_v, _) in &groups_uses {
            if f.insts[g_v as usize].fs.is_none()
                || in_phi[g_v as usize]
                || in_bad_term[g_v as usize]
                || in_entry_state[g_v as usize]
            {
                ok = false;
                break;
            }
            allow_named = true;
            for &gu in &inst_uses[g_v as usize] {
                let op = &f.insts[gu as usize].op;
                if is_nullish_use(op, g_v) {
                    continue;
                }
                let prop_info = match *op {
                    Op::GetPropShape {
                        obj,
                        shape,
                        slot,
                        slow: PropSlow::Top { ip: gp_ip, .. },
                    } if obj == g_v && !is_generic(gp_ip) => {
                        Some((((shape as u64) << 32) | (slot as u64), true))
                    }
                    Op::CallOut {
                        ip: gp_ip,
                        lane: CallLane::Prop { obj_v, name, .. },
                        ..
                    } if obj_v == g_v && !is_generic(gp_ip) => {
                        Some((((f.func_id as u64) << 32) | (name as u64), false))
                    }
                    _ => None,
                };
                let Some((packed, by_shape)) = prop_info else {
                    ok = false;
                    break;
                };
                let Some((p_fs, consumers, guards)) = check_mid(gu) else {
                    ok = false;
                    break;
                };
                moved_guards.extend(guards.into_iter().map(|g| (g, p_fs)));
                deleted.insert(gu);
                for (pu, is_len) in consumers {
                    replaced_consumers.insert(pu);
                    if is_len {
                        rewrites.push(SpanRewrite::GroupLen {
                            dst: pu,
                            groups_v: g_v,
                            packed,
                            by_shape,
                            new_fs: p_fs,
                        });
                    } else {
                        rewrites.push(SpanRewrite::GroupNum {
                            dst: pu,
                            groups_v: g_v,
                            packed,
                            by_shape,
                            new_fs: p_fs,
                        });
                    }
                }
            }
            if !ok {
                break;
            }
        }
        if !ok {
            continue;
        }

        deleted.extend(arr_checks);

        // Non-interference check via backward CFG walk from every observation point of
        // `ev`, any `it`, and any `g_v` back to `ev`'s definition.
        let mut own_ops: FxHashSet<V> = FxHashSet::default();
        own_ops.insert(ev);
        own_ops.extend(index_uses.iter().map(|&(u, _)| u));
        own_ops.extend(arr_len_uses.iter().map(|&(u, _)| u));
        own_ops.extend(groups_uses.iter().map(|&(u, _)| u));
        own_ops.extend(iter_uses.iter().copied());
        own_ops.extend(str_caps.iter().copied());
        own_ops.extend(deleted.iter().copied());
        own_ops.extend(replaced_consumers.iter().copied());

        let mut watch_vals: Vec<V> =
            Vec::with_capacity(1 + iter_uses.len() + groups_uses.len());
        watch_vals.push(ev);
        watch_vals.extend(iter_uses.iter().copied());
        watch_vals.extend(groups_uses.iter().map(|&(u, _)| u));

        let mut obs: Vec<(usize, usize)> = Vec::new();
        for &w in &watch_vals {
            for &u in &inst_uses[w as usize] {
                if let Some(loc) = def_loc[u as usize] {
                    obs.push(loc);
                }
            }
            for &u in &fs_users[w as usize] {
                if !deleted.contains(&u) {
                    if let Some(loc) = def_loc[u as usize] {
                        obs.push(loc);
                    }
                }
            }
        }
        for &cu in &replaced_consumers {
            if let Some(loc) = def_loc[cu as usize] {
                obs.push(loc);
            }
        }
        for (bi, blk) in f.blocks.iter().enumerate() {
            if let Term::Branch { cond, .. } = blk.term {
                if watch_vals.contains(&cond) {
                    obs.push((bi, blk.insts.len()));
                }
            }
        }

        // A step that finds the iterator done leaves the value register as
        // it was: nothing may observe the load on a path from the done
        // branch (`t` of the branch on the done load's truthiness) before
        // the step runs again.
        if let Some((_, done_v)) = step {
            if allow_named {
                continue;
            }
            let truthy = match inst_uses[done_v as usize][..] {
                [c] if matches!(f.insts[c as usize].op, Op::TaggedTruthy(d) if d == done_v) => c,
                _ => continue,
            };
            if in_phi[truthy as usize] || !inst_uses[truthy as usize].is_empty() {
                continue;
            }
            let mut exits = f.blocks.iter().filter_map(|blk| match blk.term {
                Term::Branch { cond, t, .. } if cond == truthy => Some(t as usize),
                _ => None,
            });
            let (Some(exit), None) = (exits.next(), exits.next()) else {
                continue;
            };
            let (step_blk, step_pos) = def_loc[ev as usize].expect("checked above");
            let mut seen = vec![false; f.blocks.len()];
            let mut todo = vec![exit];
            seen[exit] = true;
            let mut stale = false;
            while let Some(bi) = todo.pop() {
                if bi == step_blk {
                    stale |= obs.iter().any(|&(ob, op)| ob == bi && op < step_pos);
                    continue;
                }
                stale |= obs.iter().any(|&(ob, _)| ob == bi);
                for s in f.blocks[bi].term.succs() {
                    if !seen[s as usize] {
                        seen[s as usize] = true;
                        todo.push(s as usize);
                    }
                }
            }
            if stale {
                continue;
            }
        }

        let mut visited_full = vec![false; f.blocks.len()];
        let mut work: Vec<usize> = Vec::new();
        'interf: for (bi, pos) in obs {
            let mut hit_ev = false;
            for &iv in f.blocks[bi].insts[..pos].iter().rev() {
                if iv == ev {
                    hit_ev = true;
                    break;
                }
                if !own_ops.contains(&iv) && is_interfering(&f.insts[iv as usize].op, re_ssa) {
                    ok = false;
                    break 'interf;
                }
            }
            if hit_ev {
                continue;
            }
            if f.blocks[bi].preds.is_empty() {
                ok = false;
                break 'interf;
            }
            for &p in &f.blocks[bi].preds {
                let pi = p as usize;
                if !visited_full[pi] {
                    visited_full[pi] = true;
                    work.push(pi);
                }
            }
            while let Some(pi) = work.pop() {
                let mut hit_in_p = false;
                for &iv in f.blocks[pi].insts.iter().rev() {
                    if iv == ev {
                        hit_in_p = true;
                        break;
                    }
                    if !own_ops.contains(&iv) && is_interfering(&f.insts[iv as usize].op, re_ssa)
                    {
                        ok = false;
                        break 'interf;
                    }
                }
                if hit_in_p {
                    continue;
                }
                if f.blocks[pi].preds.is_empty() {
                    ok = false;
                    break 'interf;
                }
                for &pp in &f.blocks[pi].preds {
                    let ppi = pp as usize;
                    if !visited_full[ppi] {
                        visited_full[ppi] = true;
                        work.push(ppi);
                    }
                }
            }
        }
        if !ok {
            continue;
        }

        // Commit rewrite.
        if let Some((step_v, _)) = step {
            // Is this loop the iterator's only holder? Then the step that
            // finishes it may hand the iterator back for the next call
            // (`Vm::matchall_spare_put`). The `matchAll` call sits in the
            // block of the `GetIterator` that is its one reader, so each
            // loop entry has an iterator of its own; no frame state past
            // that reader names the call's result, so no register outside
            // the loop's hidden one holds it; and the hidden register's
            // value goes nowhere but to the read of `next`. (The steps and
            // the closes take it from the frame: the primed `next` is the
            // native one or the step declines, and a close is not a finish.)
            // The header of an enclosing loop merges the hidden register
            // with the next entry's, and frame states name the merge (a
            // register some handler reads counts as live everywhere): no
            // instruction may read one. What a frame state hands the
            // interpreter is a register the bytecode writes before it
            // reads, the statement's close handler being armed only
            // between a step that found a value and the next step.
            let prime = crate::vm::jit_iter_prime as *const () as usize as u64;
            let sole_holder = (|| {
                let Op::IterStep { iter, .. } = f.insts[step_v as usize].op else {
                    return false;
                };
                let sid = f.insts[step_v as usize].fs.expect("a step has a frame state");
                let Some(it_v) = f.states[sid as usize].regs.iter().find(|&&(r, _)| r == iter).map(|&(_, v)| v)
                else {
                    return false;
                };
                let Op::IterPure { src: mv, .. } = f.insts[it_v as usize].op else {
                    return false;
                };
                let same_block = matches!(
                    (def_loc[mv as usize], def_loc[it_v as usize]),
                    (Some((a, _)), Some((b, _))) if a == b
                );
                let mut merged: Vec<V> = vec![it_v];
                let mut k = 0;
                while in_phi[it_v as usize] && k < merged.len() {
                    let x = merged[k];
                    k += 1;
                    for blk in &f.blocks {
                        for &pv in &blk.insts {
                            let Op::Phi(ins) = &f.insts[pv as usize].op else {
                                continue;
                            };
                            if !ins.contains(&x) || merged.contains(&pv) {
                                continue;
                            }
                            if !inst_uses[pv as usize].is_empty()
                                || in_bad_term[pv as usize]
                                || in_branch_term[pv as usize]
                            {
                                return false;
                            }
                            merged.push(pv);
                        }
                    }
                }
                same_block
                    && inst_uses[mv as usize][..] == [it_v]
                    && fs_users[mv as usize].iter().all(|&u| u == it_v)
                    && !in_phi[mv as usize]
                    && !in_entry_state[mv as usize]
                    && !in_bad_term[mv as usize]
                    && !in_bad_term[it_v as usize]
                    && inst_uses[it_v as usize].iter().all(|&u| {
                        matches!(f.insts[u as usize].op, Op::IterPure { helper, src } if helper == prime && src == it_v)
                    })
            })();
            f.iter_spans.insert(
                step_v,
                (req_len_mask as u64)
                    | ((req_num_mask as u64) << 16)
                    | ((req_str_mask as u64) << 32)
                    | (u64::from(require_arr_iter) << 49)
                    | (u64::from(sole_holder) << 50),
            );
            f.span_vals.insert(ev);
        } else if let Op::RegExpMethod { exec_mode, .. } = &mut f.insts[ev as usize].op {
            *exec_mode = RegExpExecMode::Spans {
                req_len_mask,
                req_num_mask,
                req_str_mask,
                allow_named,
                require_arr_iter,
            };
        }
        for (g, fs) in moved_guards {
            f.insts[g as usize].fs = Some(fs);
        }
        for it in iter_uses {
            f.insts[it as usize].op = Op::RegExpSpanIter { exec_v: ev };
        }
        for (u, src_v) in index_uses {
            f.insts[u as usize].op = Op::RegExpSpanIndex { exec_v: src_v };
        }
        for (u, src_v) in arr_len_uses {
            f.insts[u as usize].op = Op::RegExpSpanArrLen { exec_v: src_v };
        }
        for (g_v, src_v) in groups_uses {
            f.insts[g_v as usize].op = Op::RegExpSpanGroups { exec_v: src_v };
        }
        for rw in rewrites {
            match rw {
                SpanRewrite::CapLen {
                    dst,
                    src_v,
                    k,
                    new_fs,
                } => {
                    f.insts[dst as usize].op = Op::RegExpSpanLen { exec_v: src_v, k };
                    f.insts[dst as usize].fs = Some(new_fs);
                }
                SpanRewrite::CapNum {
                    dst,
                    src_v,
                    k,
                    new_fs,
                } => {
                    f.insts[dst as usize].op = Op::RegExpSpanNum { exec_v: src_v, k };
                    f.insts[dst as usize].fs = Some(new_fs);
                }
                SpanRewrite::CapStr { dst, src_v, k } => {
                    f.insts[dst as usize].op = Op::RegExpSpanStr { exec_v: src_v, k };
                }
                SpanRewrite::GroupLen {
                    dst,
                    groups_v,
                    packed,
                    by_shape,
                    new_fs,
                } => {
                    f.insts[dst as usize].op = Op::RegExpSpanGroupLen {
                        groups_v,
                        packed,
                        by_shape,
                    };
                    f.insts[dst as usize].fs = Some(new_fs);
                }
                SpanRewrite::GroupNum {
                    dst,
                    groups_v,
                    packed,
                    by_shape,
                    new_fs,
                } => {
                    f.insts[dst as usize].op = Op::RegExpSpanGroupNum {
                        groups_v,
                        packed,
                        by_shape,
                    };
                    f.insts[dst as usize].fs = Some(new_fs);
                }
            }
        }
        if !deleted.is_empty() {
            for blk in &mut f.blocks {
                blk.insts.retain(|v| !deleted.contains(v));
            }
        }
        any_spans = true;
    }

    #[cfg(not(feature = "safe-sandbox"))]
    if crate::vm::str_slice_match_fuse_enabled() && fuse_str_slice_match(f, proto) {
        any_spans = true;
    }

    if any_spans {
        let mut fs_live = vec![false; f.states.len()];
        for blk in &f.blocks {
            for &v in &blk.insts {
                if let Some(sid) = f.insts[v as usize].fs {
                    fs_live[sid as usize] = true;
                }
            }
        }
        for (sid, st) in f.states.iter_mut().enumerate() {
            if !fs_live[sid] {
                st.regs.clear();
                st.virt_cells.clear();
                st.virt_closures.clear();
                st.virt_objs.clear();
            }
        }
    }
}

/// Fuse single-use `str.slice(start).match(re)` (when `.match(re)` is already
/// `RegExpExecMode::Spans` or `BoolOnly`) directly into `Op::RegExpMethod` with
/// `this_ssa = str`, `callee_v = slice_callee`, `arg1_v = Some(start)`, and
/// `ip`/`fs` moved back to the `slice` call so any guard decline replays
/// `str.slice(start)` with zero observable effects.
#[cfg(not(feature = "safe-sandbox"))]
fn fuse_str_slice_match(f: &mut Func, proto: &crate::bytecode::FuncProto) -> bool {
    use crate::bytecode::RegExpMethod as R;
    let has_cand = f.blocks.iter().any(|blk| {
        blk.insts.iter().any(|&v| {
            matches!(
                f.insts[v as usize].op,
                Op::RegExpMethod {
                    op: R::Match,
                    exec_mode: RegExpExecMode::Spans { .. } | RegExpExecMode::BoolOnly,
                    arg0_v: Some(_),
                    arg1_v: None,
                    argc: 1,
                    ..
                }
            )
        })
    });
    if !has_cand {
        return false;
    }
    let nv = f.insts.len();
    let mut use_cnt = vec![0u32; nv];
    let mut in_term_or_phi = vec![false; nv];
    let mut in_entry = vec![false; nv];
    let mut fs_users: Vec<Vec<(usize, usize)>> = vec![Vec::new(); nv];

    for (bi, blk) in f.blocks.iter().enumerate() {
        for (pos, &v) in blk.insts.iter().enumerate() {
            let inst = &f.insts[v as usize];
            inst.op.for_each_operand(|u| use_cnt[u as usize] += 1);
            if let Op::Phi(ins) = &inst.op {
                for &u in ins {
                    use_cnt[u as usize] += 1;
                    in_term_or_phi[u as usize] = true;
                }
            }
            if let Some(sid) = inst.fs {
                let st = &f.states[sid as usize];
                for &(_, u) in &st.regs {
                    fs_users[u as usize].push((bi, pos));
                }
                if st.has_virtuals() {
                    // Conservative: skip if scalarized cells/closures appear in a FrameState.
                    for &(_, u) in &st.regs {
                        fs_users[u as usize].push((usize::MAX, usize::MAX));
                    }
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => in_term_or_phi[cond as usize] = true,
            Term::Switch { val, .. } | Term::Return(val) => in_term_or_phi[val as usize] = true,
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &blk.entry_state {
            for &(_, u) in regs {
                in_entry[u as usize] = true;
            }
        }
    }

    let mut changed = false;
    let mut deleted: FxHashSet<V> = FxHashSet::default();
    for bi in 0..f.blocks.len() {
        let len = f.blocks[bi].insts.len();
        for ev_pos in 0..len {
            let ev = f.blocks[bi].insts[ev_pos];
            let Op::RegExpMethod {
                op: R::Match,
                exec_mode: RegExpExecMode::Spans { .. } | RegExpExecMode::BoolOnly,
                callee_v: match_prop_v,
                this_ssa: slice_v,
                arg0_v: Some(re_v),
                arg1_v: None,
                argc: 1,
                ..
            } = f.insts[ev as usize].op
            else {
                continue;
            };
            if deleted.contains(&slice_v) || deleted.contains(&match_prop_v) {
                continue;
            }
            if use_cnt[slice_v as usize] != 2
                || use_cnt[match_prop_v as usize] != 1
                || in_term_or_phi[slice_v as usize]
                || in_term_or_phi[match_prop_v as usize]
                || in_entry[slice_v as usize]
                || in_entry[match_prop_v as usize]
            {
                continue;
            }
            let Op::CallOut {
                lane: CallLane::Prop { obj_v: mp_obj, name: mp_name, .. },
                ..
            } = f.insts[match_prop_v as usize].op
            else {
                continue;
            };
            if mp_obj != slice_v
                || proto
                    .string_constants
                    .get(mp_name as usize)
                    .map(String::as_str)
                    != Some("match")
            {
                continue;
            }
            let Op::CallOut {
                ip: slice_ip,
                argc: 1,
                lane:
                    CallLane::Plain {
                        callee_v: slice_callee_v,
                        this_v: Some(orig_s_v),
                        args_v: [Some(start_v), None, None],
                        ..
                    },
                ..
            } = f.insts[slice_v as usize].op
            else {
                continue;
            };
            let Some(slice_fs) = f.insts[slice_v as usize].fs else {
                continue;
            };
            let Op::CallOut {
                lane: CallLane::Prop { obj_v: sc_obj, name: sc_name, .. },
                ..
            } = f.insts[slice_callee_v as usize].op
            else {
                continue;
            };
            if sc_obj != orig_s_v
                || proto
                    .string_constants
                    .get(sc_name as usize)
                    .map(String::as_str)
                    != Some("slice")
            {
                continue;
            }
            if f.insts[orig_s_v as usize].rep != Rep::Tagged
                || f.insts[re_v as usize].rep != Rep::Tagged
                || f.insts[slice_callee_v as usize].rep != Rep::Tagged
                || !matches!(
                    f.insts[start_v as usize].rep,
                    Rep::Tagged | Rep::I32 | Rep::F64
                )
            {
                continue;
            }
            let Some(slice_pos) = f.blocks[bi].insts[..ev_pos]
                .iter()
                .position(|&x| x == slice_v)
            else {
                continue;
            };
            let Some(mp_pos) = f.blocks[bi].insts[slice_pos + 1..ev_pos]
                .iter()
                .position(|&x| x == match_prop_v)
                .map(|o| slice_pos + 1 + o)
            else {
                continue;
            };
            // Ensure neither `slice_v` nor `match_prop_v` is observed by any
            // FrameState outside the fused `(slice_pos..=ev_pos)` window.
            let slice_fs_ok = fs_users[slice_v as usize]
                .iter()
                .all(|&(b, p)| b == bi && p > slice_pos && p <= ev_pos);
            let mp_fs_ok = fs_users[match_prop_v as usize]
                .iter()
                .all(|&(b, p)| b == bi && p > mp_pos && p <= ev_pos);
            if !slice_fs_ok || !mp_fs_ok {
                continue;
            }
            // Ensure every instruction between `slice_v` and `ev` (besides
            // `match_prop_v`) is pure, non-throwing, and independent of them.
            let mid_ok = f.blocks[bi].insts[slice_pos + 1..ev_pos]
                .iter()
                .all(|&mv| {
                    mv == match_prop_v
                        || matches!(
                            f.insts[mv as usize].op,
                            Op::ConstI32(_)
                                | Op::ConstF64(_)
                                | Op::ConstBool(_)
                                | Op::ConstTagged(_)
                                | Op::Param(_)
                                | Op::UpvalGet(_)
                                | Op::RegExpLitProbe { .. }
                        )
                });
            if !mid_ok {
                continue;
            }
            if let Op::RegExpMethod {
                callee_v,
                this_ssa,
                arg1_v,
                ip,
                ..
            } = &mut f.insts[ev as usize].op
            {
                *this_ssa = orig_s_v;
                *callee_v = slice_callee_v;
                *arg1_v = Some(start_v);
                *ip = slice_ip;
            }
            f.insts[ev as usize].fs = Some(slice_fs);
            deleted.insert(slice_v);
            deleted.insert(match_prop_v);
            changed = true;
        }
    }
    if changed {
        for blk in &mut f.blocks {
            blk.insts.retain(|v| !deleted.contains(v));
        }
    }
    changed
}

/// Fuse single-use `Op::TaggedToF64(Op::GetIndex { ta: Some(_), keyed: None,
/// inlined: false, f64_ok: true })` into an unboxed `Rep::F64` `Op::GetIndex`
/// so `Float32Array` / `Float64Array` / `Int32Array` / numeric dense-Array
/// loops read straight into `xmm` without `<stub:ta_read>`, NaN-boxing, or
/// re-unboxing.
fn fuse_get_index_f64(f: &mut Func) {
    let nv = f.insts.len();
    let allow_fs_uses = super::opt_f64_fs_fuse_enabled();
    let mut real_uses = vec![0u32; nv];
    let mut t2f_uses = vec![0u32; nv];
    let mut has_same_blk_t2f = vec![false; nv];
    let mut fs_uses = vec![0u32; nv];
    for (bi, blk) in f.blocks.iter().enumerate() {
        for &v in &blk.insts {
            let op = &f.insts[v as usize].op;
            if let Op::TaggedToF64(gi) = *op {
                t2f_uses[gi as usize] = t2f_uses[gi as usize].saturating_add(1);
                if f.insts[gi as usize].block == bi as B {
                    has_same_blk_t2f[gi as usize] = true;
                }
            }
            op.for_each_operand(|u| real_uses[u as usize] = real_uses[u as usize].saturating_add(1));
            if let Op::Phi(ins) = op {
                for &u in ins {
                    real_uses[u as usize] = real_uses[u as usize].saturating_add(1);
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => real_uses[cond as usize] = real_uses[cond as usize].saturating_add(1),
            Term::Switch { val, .. } => real_uses[val as usize] = real_uses[val as usize].saturating_add(1),
            Term::Return(v) => real_uses[v as usize] = real_uses[v as usize].saturating_add(1),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &blk.entry_state {
            for &(_, u) in regs {
                fs_uses[u as usize] = fs_uses[u as usize].saturating_add(1);
            }
        }
    }
    for st in &f.states {
        st.for_each_val(|u| {
            fs_uses[u as usize] = fs_uses[u as usize].saturating_add(1);
        });
    }

    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut deleted: Vec<bool> = vec![false; nv];
    let mut promoted: Vec<bool> = vec![false; nv];
    let mut any = false;
    for blk in &f.blocks {
        for &u in &blk.insts {
            let Op::TaggedToF64(gi) = f.insts[u as usize].op else {
                continue;
            };
            let gi_idx = gi as usize;
            let ok_uses = if allow_fs_uses {
                real_uses[gi_idx] == t2f_uses[gi_idx]
                    && t2f_uses[gi_idx] >= 1
                    && has_same_blk_t2f[gi_idx]
            } else {
                real_uses[gi_idx] == 1 && fs_uses[gi_idx] == 0 && has_same_blk_t2f[gi_idx]
            };
            if !ok_uses {
                continue;
            }
            if promoted[gi_idx] {
                subst[u as usize] = gi;
                deleted[u as usize] = true;
                any = true;
                continue;
            }
            if f.insts[gi_idx].rep != Rep::Tagged {
                continue;
            }
            if matches!(
                f.insts[gi_idx].op,
                Op::GetIndex {
                    ta: Some(_),
                    inlined: false,
                    f64_ok: true,
                    keyed: None,
                    ..
                }
            ) {
                f.insts[gi_idx].rep = Rep::F64;
                promoted[gi_idx] = true;
                subst[u as usize] = gi;
                deleted[u as usize] = true;
                any = true;
            }
        }
    }
    if !any {
        return;
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|&v| !deleted[v as usize]);
        for &v in &blk.insts {
            let op = &mut f.insts[v as usize].op;
            match op {
                Op::Phi(ins) => {
                    for u in ins.iter_mut() {
                        *u = subst[*u as usize];
                    }
                }
                _ => op.map_operands(|u| subst[u as usize]),
            }
        }
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = subst[*cond as usize],
            Term::Switch { val, .. } => *val = subst[*val as usize],
            Term::Return(v) => *v = subst[*v as usize],
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = subst[*u as usize];
            }
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| {
            *u = subst[*u as usize];
        });
    }
}

/// Whether each value converted by a `TaggedToI32` or `F64ToI32` must stay
/// whole in the frame states: the int32 goes to an operation that means ToInt32
/// only while its guards hold (an element store to another kind of array, a
/// `Math.imul` that was replaced), and a state other than that operation's own
/// holds the value, from which the interpreter would carry on and hand it over.
fn whole_in_states(f: &Func) -> Vec<bool> {
    let nv = f.insts.len();
    let mut whole = vec![false; nv];
    // The conversion's operand, and the state of the operation it goes to.
    let mut args: Vec<(V, Option<u32>)> = Vec::new();
    for &v in f.blocks.iter().flat_map(|blk| &blk.insts) {
        let inst = &f.insts[v as usize];
        let (vals, fs) = match inst.op {
            Op::TaSet { val, .. } | Op::DvSet { val, .. } => ([val, val], inst.fs),
            Op::ImulI(a, b) => ([a, b], None),
            Op::Clz32(a) => ([a, a], None),
            _ => continue,
        };
        for val in vals {
            if let Op::TaggedToI32(x) | Op::F64ToI32(x) = f.insts[val as usize].op {
                args.push((x, fs));
            }
        }
    }
    if args.is_empty() {
        return whole;
    }
    for &v in f.blocks.iter().flat_map(|blk| &blk.insts) {
        let inst = &f.insts[v as usize];
        let Some(sid) = inst.fs else { continue };
        let own = matches!(inst.op, Op::TaSet { .. } | Op::DvSet { .. });
        f.states[sid as usize].for_each_val(|u| {
            whole[u as usize] |= args.iter().any(|&(x, fs)| x == u && !(own && fs == Some(sid)));
        });
    }
    whole
}

/// Fuse single-use `Op::TaggedToI32(Op::GetIndex { ta: Some(_), keyed: None })`
/// into an unboxed `Rep::I32` `Op::GetIndex` so integer TypedArray lookups
/// (especially `Uint32Array` CRC tables where half the entries exceed `i32::MAX`)
/// read straight into a 32-bit GPR (`mov dst, DWORD [base + idx*4]`) without
/// `<stub:ta_read>`, NaN-boxing, `f64` conversion, or 50/50 branch mispredictions.
fn fuse_get_index_i32(f: &mut Func) {
    let nv = f.insts.len();
    let allow_fs = super::opt_ta_i32_fs_fuse_enabled();
    let mut uses = vec![0u32; nv];
    let mut unmodeled_fs = vec![false; nv];
    for blk in &f.blocks {
        for &v in &blk.insts {
            let inst = &f.insts[v as usize];
            let op = &inst.op;
            op.for_each_operand(|u| uses[u as usize] = uses[u as usize].saturating_add(1));
            if let Op::Phi(ins) = op {
                for &u in ins {
                    uses[u as usize] = uses[u as usize].saturating_add(1);
                }
            }
            if allow_fs {
                // Reject only if an unmodeled cold exit (`BailOnly` / `Throw` /
                // `JumpFinally`) captures `gi` in its `FrameState` — those can
                // resume into bytecode outside the SSA graph where `gi` might be
                // observed without `ToInt32`/`ToUint32`. Otherwise, since
                // `uses[gi] == 1` with sole consumer `TaggedToI32(gi)` (only
                // emitted for `ToInt32`/`ToUint32`, `whole_in_states` telling
                // where that may turn out otherwise), every reachable
                // deopt either never reads `gi` again (post-`u`) or consumes it
                // via `ToInt32`/`ToUint32` (for which `i32` bit-cast of `u32`
                // produces the identical JS value).
                if matches!(
                    op,
                    Op::BailOnly { .. } | Op::Throw { .. } | Op::JumpFinally { .. }
                ) {
                    if let Some(sid) = inst.fs {
                        f.states[sid as usize].for_each_val(|u| {
                            unmodeled_fs[u as usize] = true;
                        });
                    }
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => {
                uses[cond as usize] = uses[cond as usize].saturating_add(1);
            }
            Term::Switch { val, .. } => {
                uses[val as usize] = uses[val as usize].saturating_add(1);
            }
            Term::Return(v) => uses[v as usize] = uses[v as usize].saturating_add(1),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &blk.entry_state {
            for &(_, u) in regs {
                uses[u as usize] = uses[u as usize].saturating_add(1);
            }
        }
    }
    if !allow_fs {
        for st in &f.states {
            st.for_each_val(|u| {
                uses[u as usize] = uses[u as usize].saturating_add(1);
            });
        }
    }

    let whole = whole_in_states(f);
    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut deleted: Vec<bool> = vec![false; nv];
    let mut any = false;
    for (bi, blk) in f.blocks.iter().enumerate() {
        for &u in &blk.insts {
            let Op::TaggedToI32(gi) = f.insts[u as usize].op else {
                continue;
            };
            if uses[gi as usize] != 1
                || unmodeled_fs[gi as usize]
                || whole[gi as usize]
                || f.insts[gi as usize].rep != Rep::Tagged
            {
                continue;
            }
            if f.insts[gi as usize].block != bi as B {
                continue;
            }
            if matches!(
                f.insts[gi as usize].op,
                Op::GetIndex {
                    ta: Some(_),
                    keyed: None,
                    inlined,
                    f64_ok,
                    ..
                } if inlined || f64_ok
            ) {
                f.insts[gi as usize].rep = Rep::I32;
                subst[u as usize] = gi;
                deleted[u as usize] = true;
                any = true;
            }
        }
    }
    if !any {
        return;
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|&v| !deleted[v as usize]);
        for &v in &blk.insts {
            let op = &mut f.insts[v as usize].op;
            match op {
                Op::Phi(ins) => {
                    for u in ins.iter_mut() {
                        *u = subst[*u as usize];
                    }
                }
                _ => op.map_operands(|u| subst[u as usize]),
            }
        }
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = subst[*cond as usize],
            Term::Switch { val, .. } => *val = subst[*val as usize],
            Term::Return(v) => *v = subst[*v as usize],
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = subst[*u as usize];
            }
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| {
            *u = subst[*u as usize];
        });
    }
}

#[inline]
fn is_exact_nonnegzero_i32_f64(c: f64) -> bool {
    c.is_finite()
        && c.fract() == 0.0
        && c >= i32::MIN as f64
        && c <= i32::MAX as f64
        && !(c == 0.0 && c.is_sign_negative())
}

#[inline]
fn ecma_to_int32_const(c: f64) -> i32 {
    if !c.is_finite() || c == 0.0 {
        return 0;
    }
    (c.trunc().rem_euclid(4_294_967_296.0) as u32) as i32
}

fn push_const_i32_b0(f: &mut Func, k: i32) -> V {
    let v = f.insts.len() as V;
    f.insts.push(super::build::Inst {
        op: Op::ConstI32(k),
        rep: Rep::I32,
        fs: None,
        block: 0,
    });
    f.blocks[0].insts.insert(0, v);
    v
}

/// Narrow `Rep::F64` phis whose non-self inputs are exclusively `I32ToF64` and
/// `ConstF64` (at least one `I32ToF64`) to `Rep::I32` (Step 49B):
/// - Exact case (every `ConstF64` fits signed `i32` and is not `-0.0`): allowed
///   when every real use is `F64ToI32`, `Box`, or `CmpF` against an `I32ToF64` /
///   exact `ConstF64` (lowering `CmpF` to `CmpI`). Lossless for all `FrameState`s.
/// - Bitwise-only case (e.g. `let c = 0xffffffff` in CRC-32/hash loops): allowed
///   when every real use is `F64ToI32` (only emitted by `Builder::i32` for
///   `Bitwise`/`BitNot`/`Math.imul`) and no unmodeled exit
///   (`BailOnly`/`Throw`/`JumpFinally`) captures the phi, nor any state it must
///   be whole in (`whole_in_states`). `blk.entry_state` is
///   only a LICM snapshot (LICM already ran) and never escapes as a non-`ToInt32`
///   observation.
fn narrow_f64_i32_phis(f: &mut Func) {
    let nv = f.insts.len();
    let mut real_uses = vec![0u32; nv];
    let mut f2i_uses = vec![0u32; nv];
    let mut box_uses = vec![0u32; nv];
    let mut cmp_uses = vec![0u32; nv];
    let mut in_unmodeled_fs = vec![false; nv];

    let is_i32_f64_atom = |u: V, insts: &[super::build::Inst]| -> bool {
        match insts[u as usize].op {
            Op::I32ToF64(x) => insts[x as usize].rep == Rep::I32,
            Op::ConstF64(c) => is_exact_nonnegzero_i32_f64(c),
            _ => false,
        }
    };

    for blk in &f.blocks {
        for &v in &blk.insts {
            let inst = &f.insts[v as usize];
            match &inst.op {
                Op::Phi(ins) => {
                    for &u in ins {
                        if u != v {
                            real_uses[u as usize] = real_uses[u as usize].saturating_add(1);
                        }
                    }
                }
                Op::F64ToI32(a) => {
                    real_uses[*a as usize] = real_uses[*a as usize].saturating_add(1);
                    f2i_uses[*a as usize] = f2i_uses[*a as usize].saturating_add(1);
                }
                Op::Box(a) => {
                    real_uses[*a as usize] = real_uses[*a as usize].saturating_add(1);
                    box_uses[*a as usize] = box_uses[*a as usize].saturating_add(1);
                }
                Op::CmpF(_, a, b) => {
                    real_uses[*a as usize] = real_uses[*a as usize].saturating_add(1);
                    real_uses[*b as usize] = real_uses[*b as usize].saturating_add(1);
                    if a != b {
                        if is_i32_f64_atom(*b, &f.insts) {
                            cmp_uses[*a as usize] = cmp_uses[*a as usize].saturating_add(1);
                        }
                        if is_i32_f64_atom(*a, &f.insts) {
                            cmp_uses[*b as usize] = cmp_uses[*b as usize].saturating_add(1);
                        }
                    }
                }
                op => {
                    op.for_each_operand(|u| {
                        real_uses[u as usize] = real_uses[u as usize].saturating_add(1);
                    });
                }
            }
            if matches!(
                inst.op,
                Op::BailOnly { .. } | Op::Throw { .. } | Op::JumpFinally { .. }
            ) {
                if let Some(sid) = inst.fs {
                    f.states[sid as usize].for_each_val(|u| {
                        in_unmodeled_fs[u as usize] = true;
                    });
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => {
                real_uses[cond as usize] = real_uses[cond as usize].saturating_add(1);
            }
            Term::Switch { val, .. } => {
                real_uses[val as usize] = real_uses[val as usize].saturating_add(1);
            }
            Term::Return(v) => {
                real_uses[v as usize] = real_uses[v as usize].saturating_add(1);
            }
            Term::Jump(_) | Term::Exit => {}
        }
    }

    let whole = whole_in_states(f);
    let mut narrowed = vec![false; nv];
    let mut to_narrow: Vec<(V, Vec<V>)> = Vec::new();
    for v in 0..nv as V {
        if f.insts[v as usize].rep != Rep::F64 || real_uses[v as usize] == 0 {
            continue;
        }
        let Op::Phi(ref ins) = f.insts[v as usize].op else {
            continue;
        };
        if ins.is_empty() {
            continue;
        }
        let mut has_i2f = false;
        let mut all_ok = true;
        let mut all_exact = true;
        for &u in ins {
            if u == v {
                continue;
            }
            match f.insts[u as usize].op {
                Op::I32ToF64(x) if f.insts[x as usize].rep == Rep::I32 => {
                    has_i2f = true;
                }
                Op::ConstF64(c) => {
                    if !is_exact_nonnegzero_i32_f64(c) {
                        all_exact = false;
                    }
                }
                _ => {
                    all_ok = false;
                    break;
                }
            }
        }
        if !all_ok || !has_i2f {
            continue;
        }
        let ru = real_uses[v as usize];
        let eligible = if all_exact {
            ru == f2i_uses[v as usize] + box_uses[v as usize] + cmp_uses[v as usize]
        } else {
            ru == f2i_uses[v as usize] && !in_unmodeled_fs[v as usize] && !whole[v as usize]
        };
        if eligible {
            narrowed[v as usize] = true;
            to_narrow.push((v, ins.clone()));
        }
    }
    if to_narrow.is_empty() {
        return;
    }

    let mut const_cache: Vec<(i32, V)> = Vec::new();
    let mut get_ci32 = |f: &mut Func, k: i32| -> V {
        if let Some(&(_, cv)) = const_cache.iter().find(|&&(ck, _)| ck == k) {
            return cv;
        }
        let cv = push_const_i32_b0(f, k);
        const_cache.push((k, cv));
        cv
    };

    for (v, old_ins) in to_narrow {
        let mut new_ins = Vec::with_capacity(old_ins.len());
        for u in old_ins {
            if u == v {
                new_ins.push(v);
            } else {
                match f.insts[u as usize].op {
                    Op::I32ToF64(x) => new_ins.push(x),
                    Op::ConstF64(c) => new_ins.push(get_ci32(f, ecma_to_int32_const(c))),
                    _ => unreachable!(),
                }
            }
        }
        f.insts[v as usize].op = Op::Phi(new_ins);
        f.insts[v as usize].rep = Rep::I32;
    }

    let nv_after_phi = f.insts.len();
    let mut subst: Vec<V> = (0..nv_after_phi as V).collect();
    let mut deleted = vec![false; nv_after_phi];
    let mut cmp_rewrites: Vec<(V, super::build::Cmp, V, V)> = Vec::new();
    for blk in &f.blocks {
        for &v in &blk.insts {
            if (v as usize) >= nv {
                continue;
            }
            match f.insts[v as usize].op {
                Op::F64ToI32(a) if (a as usize) < nv && narrowed[a as usize] => {
                    subst[v as usize] = a;
                    deleted[v as usize] = true;
                }
                Op::CmpF(cmp, a, b)
                    if ((a as usize) < nv && narrowed[a as usize])
                        || ((b as usize) < nv && narrowed[b as usize]) =>
                {
                    cmp_rewrites.push((v, cmp, a, b));
                }
                _ => {}
            }
        }
    }
    for (v, cmp, a, b) in cmp_rewrites {
        let ai = if (a as usize) < nv && narrowed[a as usize] {
            a
        } else {
            match f.insts[a as usize].op {
                Op::I32ToF64(x) => x,
                Op::ConstF64(c) => get_ci32(f, ecma_to_int32_const(c)),
                _ => unreachable!(),
            }
        };
        let bi = if (b as usize) < nv && narrowed[b as usize] {
            b
        } else {
            match f.insts[b as usize].op {
                Op::I32ToF64(x) => x,
                Op::ConstF64(c) => get_ci32(f, ecma_to_int32_const(c)),
                _ => unreachable!(),
            }
        };
        f.insts[v as usize].op = Op::CmpI(cmp, ai, bi);
    }

    let subst_len = subst.len();
    let map_u = |u: V| -> V {
        if (u as usize) < subst_len {
            subst[u as usize]
        } else {
            u
        }
    };
    for blk in &mut f.blocks {
        blk.insts
            .retain(|&v| (v as usize) >= subst_len || !deleted[v as usize]);
        for &v in &blk.insts {
            let op = &mut f.insts[v as usize].op;
            match op {
                Op::Phi(ins) => {
                    for u in ins.iter_mut() {
                        *u = map_u(*u);
                    }
                }
                _ => op.map_operands(map_u),
            }
        }
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = map_u(*cond),
            Term::Switch { val, .. } => *val = map_u(*val),
            Term::Return(v) => *v = map_u(*v),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = map_u(*u);
            }
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| {
            *u = map_u(*u);
        });
    }
}

/// Narrow single-preheader 2-input `Rep::Tagged` loop-induction phis
/// `Phi([init, Box(step: I32)])` to `Rep::I32` when every real use accepts an
/// exact `i32` (`TaggedToI32Exact`, `TaggedToI32`, `TaggedToF64`, or non-keyed
/// `GetIndex`/`SetIndex` key; Step 49B). Speculates `TaggedToI32Exact(init)` in
/// the preheader (blaming the loop's existing `TaggedToI32Exact(phi)` site so
/// non-integer starts poison `SPEC_I32_BIT` cleanly with zero deopt loops) and
/// lowers `CmpF(TaggedToF64(phi), rhs)` to `CmpI` when `rhs` is an exact `i32`
/// constant, `I32ToF64`, or `b0`/`pre`-defined `TaggedToF64(end)`.
fn narrow_tagged_i32_loop_phis(f: &mut Func) {
    let nv = f.insts.len();
    let mut real_uses = vec![0u32; nv];
    let mut bad_use = vec![false; nv];
    let mut t2i_exact_why: Vec<Option<u32>> = vec![None; nv];

    for blk in &f.blocks {
        for &v in &blk.insts {
            let inst = &f.insts[v as usize];
            match &inst.op {
                Op::Phi(ins) => {
                    for &u in ins {
                        if u != v {
                            real_uses[u as usize] = real_uses[u as usize].saturating_add(1);
                            bad_use[u as usize] = true;
                        }
                    }
                }
                Op::TaggedToI32Exact(a) => {
                    real_uses[*a as usize] = real_uses[*a as usize].saturating_add(1);
                    if t2i_exact_why[*a as usize].is_none() {
                        if let Some(sid) = inst.fs {
                            t2i_exact_why[*a as usize] = Some(f.states[sid as usize].why);
                        }
                    }
                }
                Op::TaggedToI32(a) | Op::TaggedToF64(a) => {
                    real_uses[*a as usize] = real_uses[*a as usize].saturating_add(1);
                }
                Op::GetIndex {
                    obj,
                    key,
                    keyed: None,
                    ..
                } => {
                    real_uses[*obj as usize] = real_uses[*obj as usize].saturating_add(1);
                    bad_use[*obj as usize] = true;
                    real_uses[*key as usize] = real_uses[*key as usize].saturating_add(1);
                }
                Op::SetIndex {
                    obj,
                    key,
                    val,
                    keyed: None,
                    ..
                } => {
                    real_uses[*obj as usize] = real_uses[*obj as usize].saturating_add(1);
                    bad_use[*obj as usize] = true;
                    real_uses[*key as usize] = real_uses[*key as usize].saturating_add(1);
                    real_uses[*val as usize] = real_uses[*val as usize].saturating_add(1);
                    bad_use[*val as usize] = true;
                }
                op => {
                    op.for_each_operand(|u| {
                        real_uses[u as usize] = real_uses[u as usize].saturating_add(1);
                        bad_use[u as usize] = true;
                    });
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => {
                real_uses[cond as usize] = real_uses[cond as usize].saturating_add(1);
                bad_use[cond as usize] = true;
            }
            Term::Switch { val, .. } => {
                real_uses[val as usize] = real_uses[val as usize].saturating_add(1);
                bad_use[val as usize] = true;
            }
            Term::Return(v) => {
                real_uses[v as usize] = real_uses[v as usize].saturating_add(1);
                bad_use[v as usize] = true;
            }
            Term::Jump(_) | Term::Exit => {}
        }
    }

    enum InitPlan {
        Ready(V),
        ConstInt(i32),
        Speculate { raw: V, hdr_fs: u32, why: u32 },
    }
    struct Cand {
        phi: V,
        bi: usize,
        pre: usize,
        pre_idx: usize,
        step: V,
        init: InitPlan,
        pre_spec_fs: Option<(u32, u32)>,
    }

    let dom_pre = |u: V, pre: usize, insts: &[super::build::Inst]| -> bool {
        let b = insts[u as usize].block as usize;
        b == 0 || b == pre
    };

    let build_pre_fs = |f: &Func, bi: usize, pre_idx: usize, hdr_fs: u32, why: u32| -> Option<super::build::FrameState> {
        let mut st = f.states[hdr_fs as usize].clone();
        st.why = why;
        let mut remap_ok = true;
        st.for_each_val_mut(|u| {
            let inst = &f.insts[*u as usize];
            if inst.block as usize == bi {
                if let Op::Phi(ref ins) = inst.op {
                    if let Some(&pv) = ins.get(pre_idx) {
                        *u = pv;
                        if f.insts[pv as usize].block as usize == bi {
                            remap_ok = false;
                        }
                    } else {
                        remap_ok = false;
                    }
                } else {
                    remap_ok = false;
                }
            }
        });
        remap_ok.then_some(st)
    };

    let mut cands: Vec<Cand> = Vec::new();
    let mut narrowed = vec![false; nv];
    for bi in 1..f.blocks.len() {
        let preds = &f.blocks[bi].preds;
        if preds.len() != 2 {
            continue;
        }
        let (pre_idx, pre, latch_idx) =
            if (preds[0] as usize) < bi && (preds[1] as usize) >= bi {
                (0usize, preds[0] as usize, 1usize)
            } else if (preds[1] as usize) < bi && (preds[0] as usize) >= bi {
                (1usize, preds[1] as usize, 0usize)
            } else {
                continue;
            };
        if !matches!(f.blocks[pre].term, Term::Jump(t) if t as usize == bi) {
            continue;
        }
        // Find the first non-Phi header instruction with a `FrameState` before
        // any mutating/calling op so preheader speculation never precedes an effect.
        let mut first_hdr_fs: Option<u32> = None;
        for &hv in &f.blocks[bi].insts {
            let hinst = &f.insts[hv as usize];
            if matches!(hinst.op, Op::Phi(_)) {
                continue;
            }
            if let Some(sid) = hinst.fs {
                first_hdr_fs = Some(sid);
                break;
            }
            if !super::emit::d3_op_never_deopts_pub(&hinst.op) {
                break;
            }
        }
        for &v in &f.blocks[bi].insts {
            let inst = &f.insts[v as usize];
            if inst.rep != Rep::Tagged || bad_use[v as usize] || real_uses[v as usize] == 0 {
                continue;
            }
            let Op::Phi(ref ins) = inst.op else {
                continue;
            };
            if ins.len() != 2 {
                continue;
            }
            let init_v = ins[pre_idx];
            let back_v = ins[latch_idx];
            let Op::Box(step) = f.insts[back_v as usize].op else {
                continue;
            };
            if f.insts[step as usize].rep != Rep::I32 || step == v {
                continue;
            }
            let pre_spec_fs = first_hdr_fs
                .zip(t2i_exact_why[v as usize])
                .filter(|&(sid, why)| build_pre_fs(f, bi, pre_idx, sid, why).is_some());
            let init_plan = match f.insts[init_v as usize].op {
                Op::Box(x) if f.insts[x as usize].rep == Rep::I32 && x != v => InitPlan::Ready(x),
                Op::ConstTagged(bits) if crate::Value::from_bits(bits).is_int() => {
                    InitPlan::ConstInt(crate::Value::from_bits(bits).as_int())
                }
                _ if dom_pre(init_v, pre, &f.insts) => {
                    let Some((sid, why)) = pre_spec_fs else {
                        continue;
                    };
                    InitPlan::Speculate {
                        raw: init_v,
                        hdr_fs: sid,
                        why,
                    }
                }
                _ => continue,
            };
            narrowed[v as usize] = true;
            cands.push(Cand {
                phi: v,
                bi,
                pre,
                pre_idx,
                step,
                init: init_plan,
                pre_spec_fs,
            });
        }
    }
    if cands.is_empty() {
        return;
    }

    // Track single-use `TaggedToF64(phi)` instructions eligible for `CmpF -> CmpI`.
    let mut t2f_phi_info: Vec<Option<(V, usize, usize, usize, Option<(u32, u32)>)>> =
        vec![None; nv];
    let mut cand_map: Vec<Option<usize>> = vec![None; nv];
    for (ci, c) in cands.iter().enumerate() {
        cand_map[c.phi as usize] = Some(ci);
    }

    // Materialize preheader `init_i32` values BEFORE modifying any `Phi` so
    // `build_pre_fs` sees original preheader phi inputs cleanly.
    let mut built_states: Vec<Option<u32>> = vec![None; cands.len()];
    let mut new_inits: Vec<V> = Vec::with_capacity(cands.len());
    let mut const_cache: Vec<(i32, V)> = Vec::new();
    let mut get_ci32 = |f: &mut Func, k: i32| -> V {
        if let Some(&(_, cv)) = const_cache.iter().find(|&&(ck, _)| ck == k) {
            return cv;
        }
        let cv = push_const_i32_b0(f, k);
        const_cache.push((k, cv));
        cv
    };

    for (ci, c) in cands.iter().enumerate() {
        let iv = match c.init {
            InitPlan::Ready(x) => x,
            InitPlan::ConstInt(k) => get_ci32(f, k),
            InitPlan::Speculate { raw, hdr_fs, why } => {
                let st = build_pre_fs(f, c.bi, c.pre_idx, hdr_fs, why).expect("pre-checked");
                let sid = f.states.len() as u32;
                f.states.push(st);
                built_states[ci] = Some(sid);
                let nv_id = f.insts.len() as V;
                f.insts.push(super::build::Inst {
                    op: Op::TaggedToI32Exact(raw),
                    rep: Rep::I32,
                    fs: Some(sid),
                    block: c.pre as B,
                });
                f.blocks[c.pre].insts.push(nv_id);
                nv_id
            }
        };
        new_inits.push(iv);
    }

    // Lower `CmpF(TaggedToF64(phi), rhs)` -> `CmpI(phi, rhs_i)` where safe.
    for blk in &f.blocks {
        for &v in &blk.insts {
            if (v as usize) >= nv {
                continue;
            }
            if let Op::TaggedToF64(p) = f.insts[v as usize].op {
                if (p as usize) < nv {
                    if let Some(ci) = cand_map[p as usize] {
                        let c = &cands[ci];
                        t2f_phi_info[v as usize] =
                            Some((p, c.bi, c.pre, c.pre_idx, c.pre_spec_fs));
                    }
                }
            }
        }
    }

    let mut end_spec_cache: Vec<(usize, V, V)> = Vec::new();
    let mut cmp_edits: Vec<(V, super::build::Cmp, V, V)> = Vec::new();
    let mut t2f_lowered = vec![0u32; nv];
    for bi in 0..f.blocks.len() {
        let insts_copy = f.blocks[bi].insts.clone();
        for v in insts_copy {
            if (v as usize) >= nv {
                continue;
            }
            let Op::CmpF(cmp, a, b) = f.insts[v as usize].op else {
                continue;
            };
            if a == b {
                continue;
            }
            let a_info = (a as usize) < nv
                && t2f_phi_info[a as usize].is_some();
            let b_info = (b as usize) < nv
                && t2f_phi_info[b as usize].is_some();
            if a_info == b_info {
                continue;
            }
            let (t2f_v, other, phi_is_lhs) = if a_info { (a, b, true) } else { (b, a, false) };
            let (phi, hdr_bi, pre, pre_idx, pre_spec_fs) = t2f_phi_info[t2f_v as usize].unwrap();
            let ci = cand_map[phi as usize].unwrap();
            let other_i = match f.insts[other as usize].op {
                Op::I32ToF64(x) if f.insts[x as usize].rep == Rep::I32 => Some(x),
                Op::ConstF64(c) if is_exact_nonnegzero_i32_f64(c) => {
                    Some(get_ci32(f, ecma_to_int32_const(c)))
                }
                Op::TaggedToF64(end_raw)
                    if dom_pre(end_raw, pre, &f.insts)
                        && matches!(
                            f.insts[end_raw as usize].op,
                            Op::Param(_) | Op::Length { .. } | Op::LenOf { .. }
                        ) =>
                {
                    if let Some(&(_, _, cached)) = end_spec_cache
                        .iter()
                        .find(|&&(p, er, _)| p == pre && er == end_raw)
                    {
                        Some(cached)
                    } else if let Some(sid) = built_states[ci].or_else(|| {
                        let (hdr_fs, why) = pre_spec_fs?;
                        let st = build_pre_fs(f, hdr_bi, pre_idx, hdr_fs, why)?;
                        let s = f.states.len() as u32;
                        f.states.push(st);
                        built_states[ci] = Some(s);
                        Some(s)
                    }) {
                        let ev = f.insts.len() as V;
                        f.insts.push(super::build::Inst {
                            op: Op::TaggedToI32Exact(end_raw),
                            rep: Rep::I32,
                            fs: Some(sid),
                            block: pre as B,
                        });
                        f.blocks[pre].insts.push(ev);
                        end_spec_cache.push((pre, end_raw, ev));
                        Some(ev)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(oi) = other_i {
                let (lhs, rhs) = if phi_is_lhs { (phi, oi) } else { (oi, phi) };
                cmp_edits.push((v, cmp, lhs, rhs));
                t2f_lowered[t2f_v as usize] += 1;
            }
        }
    }

    for (ci, c) in cands.iter().enumerate() {
        let mut ins = [0 as V; 2];
        ins[c.pre_idx] = new_inits[ci];
        ins[1 - c.pre_idx] = c.step;
        f.insts[c.phi as usize].op = Op::Phi(ins.to_vec());
        f.insts[c.phi as usize].rep = Rep::I32;
    }
    for (v, cmp, lhs, rhs) in cmp_edits {
        f.insts[v as usize].op = Op::CmpI(cmp, lhs, rhs);
    }

    let mut subst: Vec<V> = (0..nv as V).collect();
    let mut deleted = vec![false; nv];
    for blk in &f.blocks {
        for &v in &blk.insts {
            if (v as usize) >= nv {
                continue;
            }
            match f.insts[v as usize].op {
                Op::TaggedToI32Exact(a) | Op::TaggedToI32(a)
                    if (a as usize) < nv && narrowed[a as usize] =>
                {
                    subst[v as usize] = a;
                    deleted[v as usize] = true;
                }
                Op::TaggedToF64(a) if (a as usize) < nv && narrowed[a as usize] => {
                    if real_uses[v as usize] == t2f_lowered[v as usize] {
                        subst[v as usize] = a;
                        deleted[v as usize] = true;
                    } else {
                        f.insts[v as usize].op = Op::I32ToF64(a);
                        f.insts[v as usize].fs = None;
                    }
                }
                _ => {}
            }
        }
    }

    let map_u = |u: V| -> V {
        if (u as usize) < nv {
            subst[u as usize]
        } else {
            u
        }
    };
    for blk in &mut f.blocks {
        blk.insts
            .retain(|&v| (v as usize) >= nv || !deleted[v as usize]);
        for &v in &blk.insts {
            let op = &mut f.insts[v as usize].op;
            match op {
                Op::Phi(ins) => {
                    for u in ins.iter_mut() {
                        *u = map_u(*u);
                    }
                }
                _ => op.map_operands(map_u),
            }
        }
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = map_u(*cond),
            Term::Switch { val, .. } => *val = map_u(*val),
            Term::Return(v) => *v = map_u(*v),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = map_u(*u);
            }
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| {
            *u = map_u(*u);
        });
    }
}

/// For functions whose only barrier to `D3Kind::CommitTailMut` is a guard or
/// second `SetPropShape` appearing after an earlier `StoreSlot`/`SetPropShape`
/// in a commit block (e.g. `prev.next = next; next.prev = prev;`), hoist pure
/// pre-store guards and split trailing `SetPropShape`s into hoisted `ShapeVals`
/// + tail `StoreSlot`s sharing the pre-first-store `FrameState`.
///
/// Sound because `StoreSlot` only overwrites an existing own-data slot (never
/// alters any object's shape, `vals` pointer, class, or tags), and if any
/// hoisted guard fails before the first store runs, deopting to `s0` replays
/// every store in exact JS order with zero prior mutations.
fn hoist_commit_tail_guards(f: &mut Func) {
    if !super::emit::d3_ops_eligible_for_commit_tail(f) {
        return;
    }
    let nb = f.blocks.len();
    // Compute which blocks have any successor that can deopt (conservative).
    let block_has_deopt: Vec<bool> = f
        .blocks
        .iter()
        .map(|b| {
            b.insts.iter().any(|&v| {
                let inst = &f.insts[v as usize];
                inst.fs.is_some() || !super::emit::d3_op_never_deopts_pub(&inst.op)
            })
        })
        .collect();
    let mut can_deopt = block_has_deopt;
    let succ_deopts = |term: &Term, cd: &[bool]| -> bool {
        match term {
            Term::Jump(t) => cd[*t as usize],
            Term::Branch { t, f, .. } => cd[*t as usize] || cd[*f as usize],
            Term::Switch { targets, default, .. } => {
                cd[*default as usize] || targets.iter().flatten().any(|&t| cd[t as usize])
            }
            Term::Return(_) | Term::Exit => false,
        }
    };
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            if !can_deopt[b] && succ_deopts(&f.blocks[b].term, &can_deopt) {
                can_deopt[b] = true;
                changed = true;
            }
        }
    }

    for bi in 0..nb {
        if succ_deopts(&f.blocks[bi].term, &can_deopt) {
            continue;
        }
        let first_mut = f.blocks[bi].insts.iter().position(|&v| {
            matches!(
                f.insts[v as usize].op,
                Op::StoreSlot { .. } | Op::SetPropShape { .. }
            )
        });
        let Some(first_mut) = first_mut else {
            continue;
        };
        // Only rewrite if there is a deopting op AFTER `first_mut`.
        let has_post_deopt = f.blocks[bi].insts[first_mut + 1..].iter().any(|&v| {
            let inst = &f.insts[v as usize];
            inst.fs.is_some() || !super::emit::d3_op_never_deopts_pub(&inst.op)
        });
        if !has_post_deopt {
            continue;
        }
        // Recover the exact pre-first-store FrameState `s0`.
        let v_first = f.blocks[bi].insts[first_mut];
        let pre_fs: Option<u32> = match f.insts[v_first as usize].op {
            Op::SetPropShape { .. } => f.insts[v_first as usize].fs,
            Op::StoreSlot { vals, .. } => {
                let mut found = None;
                let mut clean = true;
                for &pv in f.blocks[bi].insts[..first_mut].iter().rev() {
                    if pv == vals {
                        if matches!(f.insts[pv as usize].op, Op::ShapeVals { .. }) {
                            found = f.insts[pv as usize].fs;
                        }
                        break;
                    }
                    let pop = &f.insts[pv as usize].op;
                    if pop.may_reshape()
                        || matches!(
                            pop,
                            Op::StoreSlot { .. }
                                | Op::StoreGlobal { .. }
                                | Op::CellSet { .. }
                                | Op::UpvalSet(..)
                                | Op::CalleeUpvalSet { .. }
                        )
                    {
                        clean = false;
                        break;
                    }
                }
                if clean { found } else { None }
            }
            _ => None,
        };
        let Some(s0) = pre_fs else {
            continue;
        };

        let suffix: Vec<V> = f.blocks[bi].insts[first_mut..].to_vec();
        let mut post_defs: FxHashSet<V> = FxHashSet::default();
        for &v in &suffix {
            post_defs.insert(v);
        }
        let mut hoisted_avail: FxHashSet<V> = FxHashSet::default();
        let is_avail = |u: V, post: &FxHashSet<V>, havail: &FxHashSet<V>| -> bool {
            !post.contains(&u) || havail.contains(&u)
        };

        enum HoistAction {
            KeepHoisted(V, bool),
            SplitSetProp {
                store_v: V,
                obj: V,
                val: V,
                shape: u32,
                slot: u32,
            },
            KeepStore(V),
        }

        let mut actions: Vec<HoistAction> = Vec::with_capacity(suffix.len());
        let mut stored_slots: Vec<u32> = Vec::new();
        let mut ok = true;
        for &v in &suffix {
            let inst = &f.insts[v as usize];
            match inst.op {
                Op::StoreSlot { vals, obj, val, slot } => {
                    if !is_avail(vals, &post_defs, &hoisted_avail)
                        || !is_avail(obj, &post_defs, &hoisted_avail)
                        || !is_avail(val, &post_defs, &hoisted_avail)
                    {
                        ok = false;
                        break;
                    }
                    stored_slots.push(slot);
                    actions.push(HoistAction::KeepStore(v));
                }
                Op::SetPropShape {
                    obj,
                    val,
                    shape,
                    slot,
                    ..
                } => {
                    if !is_avail(obj, &post_defs, &hoisted_avail)
                        || !is_avail(val, &post_defs, &hoisted_avail)
                    {
                        ok = false;
                        break;
                    }
                    stored_slots.push(slot);
                    actions.push(HoistAction::SplitSetProp {
                        store_v: v,
                        obj,
                        val,
                        shape,
                        slot,
                    });
                }
                Op::ShapeVals { .. }
                | Op::ShapeValsAny { .. }
                | Op::TryShapeVals { .. }
                | Op::HotVals(_)
                | Op::GuardClass { .. }
                | Op::GuardConstObj { .. }
                | Op::PrivOnce { .. }
                | Op::StaticVals { .. }
                | Op::GuardBits { .. }
                | Op::GuardFid { .. }
                | Op::ConstI32(_)
                | Op::ConstF64(_)
                | Op::ConstBool(_)
                | Op::ConstTagged(_)
                | Op::I32ToF64(_)
                | Op::F64ToI32(_)
                | Op::TaggedToI32(_)
                | Op::TaggedToI32Exact(_)
                | Op::TaggedToF64(_)
                | Op::Box(_)
                | Op::AddF(..)
                | Op::SubF(..)
                | Op::MulF(..)
                | Op::DivF(..)
                | Op::NegF(_)
                | Op::AddI(..)
                | Op::SubI(..)
                | Op::ModI(..)
                | Op::AddIK(..)
                | Op::Bit(..)
                | Op::BitNotI(_)
                | Op::ImulI(..)
                | Op::UshrI(..)
                | Op::UshrF(..)
                | Op::CmpF(..)
                | Op::CmpI(..)
                | Op::InRangeI(..)
                | Op::InBitmaskI(..)
                | Op::CmpB(..)
                | Op::NotB(_)
                | Op::StrictEqT(..)
                | Op::StrictEqBits(..)
                | Op::IsNullish { .. }
                | Op::F64Truthy(_)
                | Op::I32Truthy(_)
                | Op::ClassConst { .. } => {
                    let mut ops_ok = true;
                    inst.op.for_each_operand(|u| {
                        if !is_avail(u, &post_defs, &hoisted_avail) {
                            ops_ok = false;
                        }
                    });
                    if !ops_ok {
                        ok = false;
                        break;
                    }
                    hoisted_avail.insert(v);
                    actions.push(HoistAction::KeepHoisted(v, inst.fs.is_some()));
                }
                Op::UpvalGet(_) if f.upval_vals => {
                    hoisted_avail.insert(v);
                    actions.push(HoistAction::KeepHoisted(v, inst.fs.is_some()));
                }
                Op::LoadSlot { vals, slot } if !stored_slots.contains(&slot) => {
                    if !is_avail(vals, &post_defs, &hoisted_avail) {
                        ok = false;
                        break;
                    }
                    hoisted_avail.insert(v);
                    actions.push(HoistAction::KeepHoisted(v, inst.fs.is_some()));
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }

        let mut hoisted_insts: Vec<V> = Vec::new();
        let mut tail_insts: Vec<V> = Vec::new();
        for act in actions {
            match act {
                HoistAction::KeepHoisted(v, rewrite_fs) => {
                    if rewrite_fs {
                        f.insts[v as usize].fs = Some(s0);
                    }
                    hoisted_insts.push(v);
                }
                HoistAction::SplitSetProp {
                    store_v,
                    obj,
                    val,
                    shape,
                    slot,
                } => {
                    let vals_v = f.insts.len() as V;
                    f.insts.push(Inst {
                        op: Op::ShapeVals { obj, shape },
                        rep: Rep::Raw,
                        fs: Some(s0),
                        block: bi as B,
                    });
                    f.insts[store_v as usize].op = Op::StoreSlot {
                        vals: vals_v,
                        obj,
                        val,
                        slot,
                    };
                    f.insts[store_v as usize].fs = None;
                    hoisted_insts.push(vals_v);
                    tail_insts.push(store_v);
                }
                HoistAction::KeepStore(v) => {
                    tail_insts.push(v);
                }
            }
        }
        f.blocks[bi].insts.truncate(first_mut);
        f.blocks[bi].insts.extend(hoisted_insts);
        f.blocks[bi].insts.extend(tail_insts);
    }
}

/// Conservative predicate: ops whose `FrameState` is used only on cold bail /
/// deopt (or cold miss inside `GetIndex`), never by a hot-path `write_state(s)`
/// that continues in Tier O. Scalar-replaced cells and closures are only
/// permitted in `FrameState`s attached exclusively to these ops.
fn op_allows_virt_fs(op: &Op) -> bool {
    matches!(
        op,
        Op::Length { pure_deopt: true, .. }
            | Op::CharCodeStr(_)
            | Op::GuardCharCodeStr(_)
            | Op::GuardStrFn(..)
            | Op::StrHas { .. }
            | Op::CharCodeAt { .. }
            | Op::DvIntrinsic { .. }
            | Op::DvBase(_)
            | Op::DvLen { .. }
            | Op::DvGet { .. }
            | Op::DvSet { .. }
            | Op::TaBase { .. }
            | Op::TaLen { .. }
            | Op::TaGet { .. }
            | Op::TaSet { .. }
            | Op::ArrBase(_)
            | Op::GuardArrIter
            | Op::GuardArrProto(_)
            | Op::GuardArr(_)
            | Op::GuardArrayFn(_)
            | Op::GuardNotSame(..)
            | Op::ArrPush { .. }
            | Op::ArrPop(_)
            | Op::ArrPut { .. }
            | Op::ArrLen { .. }
            | Op::ArrGet { .. }
            | Op::ArrSet { .. }
            | Op::AddI(..)
            | Op::SubI(..)
            | Op::ModI(..)
            | Op::AddIK(..)
            | Op::TaggedToI32(_)
            | Op::TaggedToI32Exact(_)
            | Op::TaggedToF64(_)
            | Op::F64ToI32(_)
            | Op::GuardFid { .. }
            | Op::GuardClass { .. }
            | Op::GuardConstObj { .. }
            | Op::PrivOnce { .. }
            | Op::StaticVals { .. }
            | Op::GuardSuper { .. }
            | Op::GuardBits { .. }
            | Op::MathGuard { .. }
            | Op::ShapeVals { .. }
            | Op::ShapeValsAny { .. }
            | Op::LoadSlot { .. }
            | Op::GetPropShape {
                slow: PropSlow::Deopt | PropSlow::InlineMega { .. },
                ..
            }
            | Op::GetPropPoly {
                slow: PropSlow::Deopt | PropSlow::InlineMega { .. },
                ..
            }
            | Op::InlineMegaGetProp { .. }
            | Op::GetIndex { inlined: true, .. }
            | Op::GetIndex { ta: Some(_), .. }
            | Op::LoadGlobal(_)
            | Op::RouteGuard
            | Op::LoadGlobalOrUndef(_)
            | Op::CellGet { .. }
            | Op::UpvalGet(_)
            | Op::CalleeUpvalGet { .. }
            | Op::CalleeThis { .. }
            | Op::CheckCoercible { .. }
            | Op::ThisCheck { .. }
            | Op::Throw { .. }
            | Op::BailOnly { .. }
            | Op::TailCallGuard { .. }
            | Op::LooseEq { inlined: true, .. }
            | Op::IsNullish { inlined: true, .. }
            | Op::IsArray { inlined: true, .. }
            | Op::HasProp { inlined: true, .. }
            | Op::StrCase { inlined: true, .. }
            | Op::StringFromChar { inlined: true, .. }
            | Op::Literal { inlined: true, .. }
            | Op::NewArrayLit { inlined: true, .. }
            | Op::NewObject { inlined: true, .. }
            | Op::TaggedTruthy(_)
    )
}

/// Phase 1: Specialize `GuardFid`, `CalleeUpvalGet`, `CalleeUpvalSet`, and
/// `CalleeThis` on statically-known local `MakeClosure`/`MakeFunc` values
/// (lowering `CalleeUpvalGet`/`CalleeUpvalSet` directly to `CellGet`/`CellSet`
/// or the captured immutable value).
///
/// Phase 2: Scalar-replace non-escaping local `MakeClosure`/`MakeFunc` and
/// `MakeCell` allocations into pure SSA values and `Op::Phi`s, moving their
/// cold bail recovery into `FrameState::{virt_cells, virt_closures}`. Eliminates
/// per-call cell/closure allocations and unlocks `D3Kind::Pure` for helpers like
/// `crcUpdate`.
fn scalarize_local_closures_and_cells(f: &mut Func) -> Option<EntryVirts> {
    if !super::opt_local_closure_sroa_enabled() {
        return None;
    }
    let mut has_candidate = false;
    for blk in &f.blocks {
        for &v in &blk.insts {
            if matches!(
                f.insts[v as usize].op,
                Op::MakeClosure { .. }
                    | Op::MakeFunc { .. }
                    | Op::MakeCell { .. }
                    | Op::CalleeUpvalGet { .. }
                    | Op::CalleeUpvalSet { .. }
                    | Op::CalleeThis { .. }
            ) {
                has_candidate = true;
                break;
            }
        }
        if has_candidate {
            break;
        }
    }
    if !has_candidate {
        return None;
    }

    let mut changed = false;

    // ── Phase 1: Specialize guards & inlined upvalue/this ops on local closures ──
    {
        let nv = f.insts.len();
        let mut subst: Vec<V> = (0..nv as V).collect();
        let mut dead = vec![false; nv];
        let mut phase1_any = false;
        for bi in 0..f.blocks.len() {
            let insts_copy = f.blocks[bi].insts.clone();
            for v in insts_copy {
                let op = f.insts[v as usize].op.clone();
                let fs = f.insts[v as usize].fs;
                match op {
                    Op::GuardFid { v: cv, fid } => {
                        let proven = match f.insts[cv as usize].op {
                            Op::MakeClosure {
                                ip, inlined_plan, ..
                            } => f
                                .plain_closure_plan(ip, inlined_plan)
                                .is_some_and(|p| p.child == fid),
                            Op::MakeFunc { ip } => f.plain_makefunc.get(&ip) == Some(&fid),
                            _ => false,
                        };
                        if proven {
                            dead[v as usize] = true;
                            phase1_any = true;
                        }
                    }
                    Op::CalleeUpvalGet { callee, idx, .. } => {
                        if let Op::MakeClosure {
                            ip: mc_ip,
                            ref captures,
                            inlined_plan,
                            ..
                        } = f.insts[callee as usize].op
                        {
                            if let Some(plan) = f.plain_closure_plan(mc_ip, inlined_plan) {
                                match plan.upvalues.get(idx as usize).copied() {
                                    Some(crate::bytecode::UpvalSource::ParentLocal(pr)) => {
                                        if let Some(&(_, cell_v)) =
                                            captures.iter().find(|&&(r, _)| r == pr)
                                        {
                                            let call_ip = fs.map_or(0, |s| f.states[s as usize].ip);
                                            f.insts[v as usize].op = Op::CellGet {
                                                cell: cell_v,
                                                ip: call_ip,
                                            };
                                            phase1_any = true;
                                        }
                                    }
                                    Some(crate::bytecode::UpvalSource::ParentLocalVal(pr)) => {
                                        if let Some(&(_, val_v)) =
                                            captures.iter().find(|&&(r, _)| r == pr)
                                        {
                                            if f.insts[val_v as usize].rep == Rep::Tagged {
                                                subst[v as usize] = val_v;
                                                dead[v as usize] = true;
                                            } else {
                                                f.insts[v as usize].op = Op::Box(val_v);
                                                f.insts[v as usize].fs = None;
                                            }
                                            phase1_any = true;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Op::CalleeUpvalSet { callee, idx, val, .. } => {
                        if let Op::MakeClosure {
                            ip: mc_ip,
                            ref captures,
                            inlined_plan,
                            ..
                        } = f.insts[callee as usize].op
                        {
                            if let Some(plan) = f.plain_closure_plan(mc_ip, inlined_plan) {
                                if let Some(crate::bytecode::UpvalSource::ParentLocal(pr)) =
                                    plan.upvalues.get(idx as usize).copied()
                                {
                                    if let Some(&(_, cell_v)) =
                                        captures.iter().find(|&&(r, _)| r == pr)
                                    {
                                        let call_ip = fs.map_or(0, |s| f.states[s as usize].ip);
                                        f.insts[v as usize].op = Op::CellSet {
                                            cell: cell_v,
                                            src: val,
                                            checked: false,
                                            ip: call_ip,
                                        };
                                        f.insts[v as usize].fs = None;
                                        phase1_any = true;
                                    }
                                }
                            }
                        }
                    }
                    Op::CalleeThis { callee } => {
                        if let Op::MakeClosure {
                            ip: mc_ip,
                            ref captures,
                            inlined_plan,
                            ..
                        } = f.insts[callee as usize].op
                        {
                            if let Some(plan) = f.plain_closure_plan(mc_ip, inlined_plan) {
                                if let Some(tr) = plan.this_reg {
                                    if let Some(&(_, this_v)) =
                                        captures.iter().find(|&&(r, _)| r == tr)
                                    {
                                        if f.insts[this_v as usize].rep == Rep::Tagged {
                                            subst[v as usize] = this_v;
                                            dead[v as usize] = true;
                                        } else {
                                            f.insts[v as usize].op = Op::Box(this_v);
                                            f.insts[v as usize].fs = None;
                                        }
                                        phase1_any = true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if phase1_any {
            changed = true;
            for blk in &mut f.blocks {
                blk.insts.retain(|&v| !dead[v as usize]);
                for &v in &blk.insts {
                    if let Op::Phi(ins) = &mut f.insts[v as usize].op {
                        for u in ins.iter_mut() {
                            *u = resolve(&subst, *u);
                        }
                    } else {
                        f.insts[v as usize].op.map_operands(|u| resolve(&subst, u));
                    }
                }
                match &mut blk.term {
                    Term::Branch { cond, .. } => *cond = resolve(&subst, *cond),
                    Term::Switch { val, .. } => *val = resolve(&subst, *val),
                    Term::Return(v) => *v = resolve(&subst, *v),
                    Term::Jump(_) | Term::Exit => {}
                }
                if let Some((_, regs)) = &mut blk.entry_state {
                    for (_, u) in regs.iter_mut() {
                        *u = resolve(&subst, *u);
                    }
                }
            }
            for st in &mut f.states {
                st.for_each_val_mut(|u| *u = resolve(&subst, *u));
            }
        }
    }

    // ── Phase 2: Non-escaping local MakeClosure/MakeFunc and MakeCell SROA ──
    let nv = f.insts.len();
    let nb = f.blocks.len();
    let idom = compute_idom(f);
    let make_cell_helper = crate::vm::jit_make_cell as *const () as u64;
    let mut has_mark_cell_const = false;
    let mut fs_users: Vec<Vec<(usize, usize, V)>> = vec![Vec::new(); f.states.len()];
    let mut inst_uses = vec![0u32; nv];

    for (bi, blk) in f.blocks.iter().enumerate() {
        for (pos, &v) in blk.insts.iter().enumerate() {
            let inst = &f.insts[v as usize];
            if matches!(inst.op, Op::AllocOut { helper, .. } if helper == make_cell_helper) {
                has_mark_cell_const = true;
            }
            if let Some(sid) = inst.fs {
                let sidx = sid as usize;
                fs_users[sidx].push((bi, pos, v));
            }
            inst.op.for_each_operand(|u| {
                inst_uses[u as usize] = inst_uses[u as usize].saturating_add(1);
            });
            if let Op::Phi(ins) = &inst.op {
                for &u in ins {
                    inst_uses[u as usize] = inst_uses[u as usize].saturating_add(1);
                }
            }
        }
        match blk.term {
            Term::Branch { cond, .. } => {
                inst_uses[cond as usize] = inst_uses[cond as usize].saturating_add(1);
            }
            Term::Switch { val, .. } => {
                inst_uses[val as usize] = inst_uses[val as usize].saturating_add(1);
            }
            Term::Return(v) => {
                inst_uses[v as usize] = inst_uses[v as usize].saturating_add(1);
            }
            Term::Jump(_) | Term::Exit => {}
        }
    }

    // Collect non-escaping dead MakeClosure / MakeFunc values (zero runtime uses).
    #[derive(Clone)]
    struct VirtClosInfo {
        mc_ip: u32,
        def_b: usize,
        def_pos: usize,
        /// All `(reg, val_v)` captures: `ParentLocal`, `ParentLocalVal`, and `this_reg`.
        captures: Vec<(u16, V)>,
        /// Subset of captures that are `ParentLocal(cell_reg)` pointing at a cell `V`.
        cell_caps: Vec<(u16, V)>,
    }
    let mut virt_clos: FxHashMap<V, VirtClosInfo> = FxHashMap::default();
    for (bi, blk) in f.blocks.iter().enumerate() {
        for (pos, &v) in blk.insts.iter().enumerate() {
            if inst_uses[v as usize] != 0 {
                continue;
            }
            let info = match f.insts[v as usize].op {
                Op::MakeClosure {
                    ip: mc_ip,
                    ref captures,
                    inlined_plan: None,
                    ..
                } => {
                    let Some(plan) = f.plain_closures.get(&mc_ip) else {
                        continue;
                    };
                    if !plan.upvalues.iter().all(|s| {
                        matches!(
                            s,
                            crate::bytecode::UpvalSource::ParentLocal(_)
                                | crate::bytecode::UpvalSource::ParentLocalVal(_)
                        )
                    }) {
                        continue;
                    }
                    let mut cell_caps = Vec::new();
                    let mut cap_ok = true;
                    for src in &plan.upvalues {
                        if let crate::bytecode::UpvalSource::ParentLocal(pr) = *src {
                            if let Some(&(_, cv)) = captures.iter().find(|&&(r, _)| r == pr) {
                                cell_caps.push((pr, cv));
                            } else {
                                cap_ok = false;
                                break;
                            }
                        }
                    }
                    if !cap_ok {
                        continue;
                    }
                    // Reject duplicate capture regs with conflicting values.
                    let mut conflict = false;
                    for i in 0..captures.len() {
                        for j in (i + 1)..captures.len() {
                            if captures[i].0 == captures[j].0 && captures[i].1 != captures[j].1 {
                                conflict = true;
                                break;
                            }
                        }
                    }
                    if conflict {
                        continue;
                    }
                    VirtClosInfo {
                        mc_ip,
                        def_b: bi,
                        def_pos: pos,
                        captures: captures.clone(),
                        cell_caps,
                    }
                }
                Op::MakeFunc { ip: mc_ip } => {
                    if !f.plain_makefunc.contains_key(&mc_ip) {
                        continue;
                    }
                    VirtClosInfo {
                        mc_ip,
                        def_b: bi,
                        def_pos: pos,
                        captures: Vec::new(),
                        cell_caps: Vec::new(),
                    }
                }
                _ => continue,
            };
            virt_clos.insert(v, info);
        }
    }

    // Fixed-point prune `virt_clos`: ignore FrameState users that are themselves
    // dead closures in `virt_clos` (e.g. `const inc = ...; const mul = ...;`),
    // and drop any closure whose remaining live FrameStates are hot, undominated,
    // or have conflicting capture-register bindings.
    loop {
        let mut drop_clos: FxHashSet<V> = FxHashSet::default();
        for (&v, info) in &virt_clos {
            let mut ok = true;
            for (sid, st) in f.states.iter().enumerate() {
                if !st.regs.iter().any(|&(_, u)| u == v) {
                    continue;
                }
                let mut has_live_user = false;
                for &(ubi, upos, uv) in &fs_users[sid] {
                    if virt_clos.contains_key(&uv) {
                        continue;
                    }
                    has_live_user = true;
                    if !op_allows_virt_fs(&f.insts[uv as usize].op)
                        || !dominates(info.def_b, ubi, &idom)
                        || (ubi == info.def_b && upos <= info.def_pos)
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
                if has_live_user {
                    for &(cap_r, cap_v) in &info.captures {
                        if st.regs.iter().any(|&(rr, uv)| rr == cap_r && uv != cap_v) {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
            }
            if !ok {
                drop_clos.insert(v);
            }
        }
        if virt_clos.len() >= 2 {
            for (sid, st) in f.states.iter().enumerate() {
                if fs_users[sid].iter().all(|&(_, _, uv)| virt_clos.contains_key(&uv)) {
                    continue;
                }
                let live_vc: Vec<V> = st
                    .regs
                    .iter()
                    .filter_map(|&(_, u)| virt_clos.contains_key(&u).then_some(u))
                    .collect();
                if live_vc.len() < 2 {
                    continue;
                }
                let mut seen_cap: FxHashMap<u16, V> = FxHashMap::default();
                for &vc in &live_vc {
                    for &(cr, cv) in &virt_clos[&vc].captures {
                        if let Some(&prev) = seen_cap.get(&cr) {
                            if prev != cv {
                                for &x in &live_vc {
                                    drop_clos.insert(x);
                                }
                                break;
                            }
                        } else {
                            seen_cap.insert(cr, cv);
                        }
                    }
                }
            }
        }
        if drop_clos.is_empty() {
            break;
        }
        for vc in drop_clos {
            virt_clos.remove(&vc);
        }
    }

    // Collect non-escaping MakeCell candidates (only used by CellGet, unchecked CellSet,
    // and closures in `virt_clos`).
    struct VirtCellCand {
        v_cell: V,
        cell_reg: u16,
        def_b: usize,
        def_pos: usize,
        init: Option<V>,
        tdz: bool,
    }
    let mut cell_cands: Vec<VirtCellCand> = Vec::new();
    if !has_mark_cell_const {
        // Count non-eligible uses of every V (excluding CellGet, unchecked CellSet,
        // and dead MakeClosures in `virt_clos`).
        let mut bad_cell_use = vec![false; nv];
        for blk in &f.blocks {
            for &v in &blk.insts {
                if virt_clos.contains_key(&v) {
                    continue;
                }
                let inst = &f.insts[v as usize];
                match inst.op {
                    Op::CellGet { .. } => {}
                    Op::CellSet {
                        cell: _,
                        src,
                        checked: false,
                        ..
                    } => {
                        bad_cell_use[src as usize] = true;
                    }
                    Op::Phi(ref ins) => {
                        for &u in ins {
                            bad_cell_use[u as usize] = true;
                        }
                    }
                    _ => {
                        inst.op.for_each_operand(|u| bad_cell_use[u as usize] = true);
                    }
                }
            }
            match blk.term {
                Term::Branch { cond, .. } => bad_cell_use[cond as usize] = true,
                Term::Switch { val, .. } => bad_cell_use[val as usize] = true,
                Term::Return(v) => bad_cell_use[v as usize] = true,
                Term::Jump(_) | Term::Exit => {}
            }
        }
        for (bi, blk) in f.blocks.iter().enumerate() {
            for (pos, &v) in blk.insts.iter().enumerate() {
                let Op::MakeCell {
                    reg,
                    init,
                    tdz,
                    fn_name: false,
                    ..
                } = f.insts[v as usize].op
                else {
                    continue;
                };
                if bad_cell_use[v as usize] {
                    continue;
                }
                // Check all CellGet/CellSet uses are dominated by (bi, pos).
                let mut ok = true;
                for (ubi, ublk) in f.blocks.iter().enumerate() {
                    for (upos, &uv) in ublk.insts.iter().enumerate() {
                        let uses_this = match f.insts[uv as usize].op {
                            Op::CellGet { cell, .. } => cell == v,
                            Op::CellSet {
                                cell,
                                checked: false,
                                ..
                            } => cell == v,
                            _ => false,
                        };
                        if uses_this && (!dominates(bi, ubi, &idom) || (ubi == bi && upos <= pos)) {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
                if !ok {
                    continue;
                }
                // Check all FrameStates mentioning `v` (directly or via a `virt_clos`
                // capturing `v`) are pure-bail-only, dominated by `(bi, pos)`, and have
                // no conflicting register binding at `reg`.
                for (sid, st) in f.states.iter().enumerate() {
                    let direct = st.regs.iter().any(|&(_, u)| u == v);
                    let via_clos = st.regs.iter().any(|&(_, u)| {
                        virt_clos
                            .get(&u)
                            .is_some_and(|ci| ci.cell_caps.iter().any(|&(_, cv)| cv == v))
                    });
                    if !direct && !via_clos {
                        continue;
                    }
                    // Ignore FrameStates whose ONLY users are dead `virt_clos`
                    // allocations (or this cell's own ops), since those ops are
                    // deleted when scalarized.
                    let mut live_bad = false;
                    let mut live_dom_ok = true;
                    for &(ubi, upos, uv) in &fs_users[sid] {
                        if uv == v || virt_clos.contains_key(&uv) {
                            continue;
                        }
                        if matches!(
                            f.insts[uv as usize].op,
                            Op::CellGet { cell, .. } | Op::CellSet { cell, checked: false, .. } if cell == v
                        ) {
                            continue;
                        }
                        if !op_allows_virt_fs(&f.insts[uv as usize].op) {
                            live_bad = true;
                            break;
                        }
                        if !dominates(bi, ubi, &idom) || (ubi == bi && upos <= pos) {
                            live_dom_ok = false;
                            break;
                        }
                    }
                    if live_bad || !live_dom_ok {
                        ok = false;
                        break;
                    }
                    if st.regs.iter().any(|&(rr, uv)| rr == reg && uv != v) {
                        ok = false;
                        break;
                    }
                    if st.regs.iter().any(|&(rr, uv)| uv == v && rr != reg) {
                        // Cell value also copied to a second register (rare alias): skip.
                        ok = false;
                        break;
                    }
                }
                if ok {
                    cell_cands.push(VirtCellCand {
                        v_cell: v,
                        cell_reg: reg,
                        def_b: bi,
                        def_pos: pos,
                        init,
                        tdz,
                    });
                }
            }
        }
    }

    if virt_clos.is_empty() && cell_cands.is_empty() {
        return changed.then(EntryVirts::default);
    }

    // ── SSA Construction for each candidate MakeCell ──
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CellVal {
        Uninit,
        Init,
        Val(V),
        Phi(usize),
    }
    struct SolvedCell {
        v_cell: V,
        def_b: usize,
        init: Option<V>,
        tdz: bool,
        phi_blocks: Vec<usize>,
        in_val: Vec<Option<CellVal>>,
        out_val: Vec<Option<CellVal>>,
        get_vals: Vec<(V, CellVal)>,
        set_insts: Vec<V>,
        /// For every live instruction `u` whose `fs` needs this cell: `u -> CellVal`.
        inst_fs_vals: FxHashMap<V, CellVal>,
    }

    let mut solved_cells: Vec<SolvedCell> = Vec::new();
    let mut solved_cell_map: FxHashMap<V, usize> = FxHashMap::default();
    let mut used_cell_regs_per_fs: Vec<FxHashSet<u16>> = vec![FxHashSet::default(); f.states.len()];

    for cand in cell_cands {
        let def_b = cand.def_b;
        let v_cell = cand.v_cell;
        // Pre-compute which FrameStates need this cell (directly or via virt_clos).
        let mut fs_needs = vec![false; f.states.len()];
        let mut reg_clash = false;
        for (sid, st) in f.states.iter().enumerate() {
            let needs = st.regs.iter().any(|&(_, u)| u == v_cell)
                || st.regs.iter().any(|&(_, u)| {
                    virt_clos
                        .get(&u)
                        .is_some_and(|ci| ci.cell_caps.iter().any(|&(_, cv)| cv == v_cell))
                });
            if needs {
                if used_cell_regs_per_fs[sid].contains(&cand.cell_reg) {
                    reg_clash = true;
                    break;
                }
                fs_needs[sid] = true;
            }
        }
        if reg_clash {
            continue;
        }
        let mut dom_blocks = Vec::new();
        let mut is_dom = vec![false; nb];
        for b in def_b..nb {
            if dominates(def_b, b, &idom) {
                is_dom[b] = true;
                dom_blocks.push(b);
            }
        }
        let mut phi_blocks = Vec::new();
        let mut has_phi = vec![false; nb];
        for &b in &dom_blocks {
            if b != def_b && f.blocks[b].preds.len() >= 2 {
                has_phi[b] = true;
                phi_blocks.push(b);
            }
        }

        let mut in_val: Vec<Option<CellVal>> = vec![None; nb];
        let mut out_val: Vec<Option<CellVal>> = vec![None; nb];
        let mut get_vals: Vec<(V, CellVal)> = Vec::new();
        let mut set_insts: Vec<V> = Vec::new();
        let mut inst_fs_vals: FxHashMap<V, CellVal> = FxHashMap::default();
        let mut ok = true;

        for &b in &dom_blocks {
            let mut cur = if b == def_b {
                CellVal::Uninit
            } else if has_phi[b] {
                CellVal::Phi(b)
            } else {
                let Some(&p) = f.blocks[b].preds.first() else {
                    ok = false;
                    break;
                };
                let Some(pv) = out_val[p as usize] else {
                    ok = false;
                    break;
                };
                pv
            };
            if b != def_b {
                in_val[b] = Some(cur);
            }
            let start_pos = if b == def_b { cand.def_pos } else { 0 };
            for (pos, &u) in f.blocks[b].insts.iter().enumerate().skip(start_pos) {
                if b == def_b && pos == cand.def_pos {
                    cur = if cand.tdz {
                        CellVal::Uninit
                    } else {
                        CellVal::Init
                    };
                    continue;
                }
                if let Some(sid) = f.insts[u as usize].fs {
                    if fs_needs[sid as usize] {
                        inst_fs_vals.insert(u, cur);
                    }
                }
                match f.insts[u as usize].op {
                    Op::CellGet { cell, .. } if cell == v_cell => {
                        if cur == CellVal::Uninit {
                            ok = false;
                            break;
                        }
                        get_vals.push((u, cur));
                    }
                    Op::CellSet {
                        cell,
                        src,
                        checked: false,
                        ..
                    } if cell == v_cell => {
                        set_insts.push(u);
                        cur = CellVal::Val(src);
                    }
                    _ => {}
                }
            }
            if !ok {
                break;
            }
            out_val[b] = Some(cur);
        }
        if !ok {
            continue;
        }
        // Verify every Phi predecessor is in `dom_blocks` and initialized (no TDZ into a merge).
        for &b in &phi_blocks {
            for &p in &f.blocks[b].preds {
                match out_val[p as usize] {
                    Some(CellVal::Uninit) | None => {
                        ok = false;
                        break;
                    }
                    Some(_) => {}
                }
            }
            if !ok {
                break;
            }
        }
        if !ok {
            continue;
        }
        for (sid, &needs) in fs_needs.iter().enumerate() {
            if needs {
                used_cell_regs_per_fs[sid].insert(cand.cell_reg);
            }
        }
        let idx = solved_cells.len();
        solved_cell_map.insert(v_cell, idx);
        solved_cells.push(SolvedCell {
            v_cell,
            def_b,
            init: cand.init,
            tdz: cand.tdz,
            phi_blocks,
            in_val,
            out_val,
            get_vals,
            set_insts,
            inst_fs_vals,
        });
    }

    if virt_clos.is_empty() && solved_cells.is_empty() {
        return changed.then(EntryVirts::default);
    }

    // ── Commit Phase ──
    changed = true;
    let mut dead_set: FxHashSet<V> = FxHashSet::default();
    let mut subst_map: FxHashMap<V, V> = FxHashMap::default();
    let mut uninit_const: Option<V> = None;
    let mut get_uninit = |f: &mut Func| -> V {
        if let Some(c) = uninit_const {
            return c;
        }
        let c = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ConstTagged(Value::UNINITIALIZED.bits()),
            rep: Rep::Tagged,
            fs: None,
            block: 0,
        });
        f.blocks[0].insts.insert(0, c);
        uninit_const = Some(c);
        c
    };

    // Materialize SSA Phis and initial Box (if needed) for each solved cell.
    let mut cell_init_v: Vec<Option<V>> = vec![None; solved_cells.len()];
    let mut cell_phi_v: Vec<FxHashMap<usize, V>> = vec![FxHashMap::default(); solved_cells.len()];
    for (ci, sc) in solved_cells.iter().enumerate() {
        if !sc.tdz {
            let iv = sc.init.expect("non-tdz MakeCell has init");
            let boxed = if f.insts[iv as usize].rep == Rep::Tagged {
                iv
            } else {
                let bv = f.insts.len() as V;
                f.insts.push(Inst {
                    op: Op::Box(iv),
                    rep: Rep::Tagged,
                    fs: None,
                    block: sc.def_b as B,
                });
                let ins_pos = f.blocks[sc.def_b]
                    .insts
                    .iter()
                    .position(|&x| x == sc.v_cell)
                    .map_or(0, |p| p + 1);
                f.blocks[sc.def_b].insts.insert(ins_pos, bv);
                bv
            };
            cell_init_v[ci] = Some(boxed);
        }
        for &pb in &sc.phi_blocks {
            let pv = f.insts.len() as V;
            let npreds = f.blocks[pb].preds.len();
            f.insts.push(Inst {
                op: Op::Phi(vec![0; npreds]),
                rep: Rep::Tagged,
                fs: None,
                block: pb as B,
            });
            f.blocks[pb].insts.insert(0, pv);
            cell_phi_v[ci].insert(pb, pv);
        }
    }

    let mut resolve_cell_val = |ci: usize,
                            cv: CellVal,
                            f: &mut Func,
                            cell_init_v: &[Option<V>],
                            cell_phi_v: &[FxHashMap<usize, V>]|
     -> V {
        match cv {
            CellVal::Uninit => get_uninit(f),
            CellVal::Init => cell_init_v[ci].expect("init boxed"),
            CellVal::Val(v) => v,
            CellVal::Phi(b) => cell_phi_v[ci][&b],
        }
    };

    for (ci, sc) in solved_cells.iter().enumerate() {
        for &pb in &sc.phi_blocks {
            let pv = cell_phi_v[ci][&pb];
            let preds = f.blocks[pb].preds.clone();
            let mut ins = Vec::with_capacity(preds.len());
            for p in preds {
                let cv = sc.out_val[p as usize].expect("verified phi pred");
                ins.push(resolve_cell_val(ci, cv, f, &cell_init_v, &cell_phi_v));
            }
            f.insts[pv as usize].op = Op::Phi(ins);
        }
        for &(gv, cv) in &sc.get_vals {
            let rv = resolve_cell_val(ci, cv, f, &cell_init_v, &cell_phi_v);
            subst_map.insert(gv, rv);
            dead_set.insert(gv);
        }
        for &sv in &sc.set_insts {
            dead_set.insert(sv);
        }
        dead_set.insert(sc.v_cell);
    }
    for &vc in virt_clos.keys() {
        dead_set.insert(vc);
    }

    // Rewrite FrameStates per live instruction (cloning if two ops share a `sid`
    // with different live cell values).
    let orig_states = f.states.clone();
    let mut sid_in_place_key: Vec<Option<(Vec<(u16, V)>, Vec<(u16, u32, Vec<(u16, V)>)>)>> =
        vec![None; orig_states.len()];
    let mut sid_clones: FxHashMap<(u32, Vec<(u16, V)>, Vec<(u16, u32, Vec<(u16, V)>)>), u32> =
        FxHashMap::default();

    for bi in 0..f.blocks.len() {
        let insts_copy = f.blocks[bi].insts.clone();
        for u in insts_copy {
            if dead_set.contains(&u) {
                continue;
            }
            let Some(sid) = f.insts[u as usize].fs else {
                continue;
            };
            let orig = &orig_states[sid as usize];
            let touches = orig
                .regs
                .iter()
                .any(|&(_, v)| solved_cell_map.contains_key(&v) || virt_clos.contains_key(&v));
            if !touches {
                continue;
            }
            let mut new_regs = Vec::with_capacity(orig.regs.len());
            let mut new_vcells: Vec<(u16, V)> = orig.virt_cells.clone();
            let mut new_vclos: Vec<(u16, u32, Vec<(u16, V)>)> = orig.virt_closures.clone();
            let mut added_cell_regs: FxHashSet<u16> =
                new_vcells.iter().map(|&(r, _)| r).collect();

            for &(r, v) in &orig.regs {
                if let Some(&ci) = solved_cell_map.get(&v) {
                    let cv = solved_cells[ci].inst_fs_vals[&u];
                    let lv = resolve_cell_val(ci, cv, f, &cell_init_v, &cell_phi_v);
                    if added_cell_regs.insert(r) {
                        new_vcells.push((r, lv));
                    }
                } else if let Some(info) = virt_clos.get(&v) {
                    let mut caps = Vec::new();
                    for &(cap_r, cap_v) in &info.captures {
                        if let Some(&ci) = solved_cell_map.get(&cap_v) {
                            let cv = solved_cells[ci].inst_fs_vals[&u];
                            let lv = resolve_cell_val(ci, cv, f, &cell_init_v, &cell_phi_v);
                            if added_cell_regs.insert(cap_r) {
                                new_vcells.push((cap_r, lv));
                            }
                        } else {
                            caps.push((cap_r, cap_v));
                        }
                    }
                    new_vclos.push((r, info.mc_ip, caps));
                } else {
                    new_regs.push((r, v));
                }
            }

            let key = (new_vcells.clone(), new_vclos.clone());
            match &sid_in_place_key[sid as usize] {
                None => {
                    f.states[sid as usize].regs = new_regs;
                    f.states[sid as usize].virt_cells = new_vcells;
                    f.states[sid as usize].virt_closures = new_vclos;
                    sid_in_place_key[sid as usize] = Some(key);
                }
                Some(prev) if *prev == key => {}
                Some(_) => {
                    let full_key = (sid, key.0, key.1);
                    let new_sid = *sid_clones.entry(full_key).or_insert_with(|| {
                        let id = f.states.len() as u32;
                        f.states.push(FrameState {
                            ip: orig.ip,
                            why: orig.why,
                            regs: new_regs,
                            virt_cells: new_vcells,
                            virt_closures: new_vclos,
                            virt_objs: Vec::new(),
                        });
                        id
                    });
                    f.insts[u as usize].fs = Some(new_sid);
                }
            }
        }
    }

    // Rewrite loop-header `entry_state`s into `entry_virts` so a post-SROA `licm`
    // pass can hoist loop-invariant guards (`Length`, `LoadGlobal`, `CharCodeStr`)
    // that were previously blocked by `CellSet` / `GetIndex`.
    let mut entry_virts: EntryVirts = EntryVirts::default();
    for bi in 0..f.blocks.len() {
        let Some((ip, orig_regs)) = f.blocks[bi].entry_state.take() else {
            continue;
        };
        let mut new_regs = Vec::with_capacity(orig_regs.len());
        let mut new_vcells: Vec<(u16, V)> = Vec::new();
        let mut new_vclos: Vec<(u16, u32, Vec<(u16, V)>)> = Vec::new();
        let mut added_cell_regs: FxHashSet<u16> = FxHashSet::default();
        let mut entry_valid = true;
        for &(r, v) in &orig_regs {
            if let Some(&ci) = solved_cell_map.get(&v) {
                let Some(cv) = solved_cells[ci].in_val[bi] else {
                    entry_valid = false;
                    break;
                };
                let lv = resolve_cell_val(ci, cv, f, &cell_init_v, &cell_phi_v);
                if added_cell_regs.insert(r) {
                    new_vcells.push((r, lv));
                }
            } else if let Some(info) = virt_clos.get(&v) {
                let mut caps = Vec::new();
                for &(cap_r, cap_v) in &info.captures {
                    if let Some(&ci) = solved_cell_map.get(&cap_v) {
                        let Some(cv) = solved_cells[ci].in_val[bi] else {
                            entry_valid = false;
                            break;
                        };
                        let lv = resolve_cell_val(ci, cv, f, &cell_init_v, &cell_phi_v);
                        if added_cell_regs.insert(cap_r) {
                            new_vcells.push((cap_r, lv));
                        }
                    } else {
                        caps.push((cap_r, cap_v));
                    }
                }
                if !entry_valid {
                    break;
                }
                new_vclos.push((r, info.mc_ip, caps));
            } else {
                new_regs.push((r, v));
            }
        }
        if entry_valid {
            f.blocks[bi].entry_state = Some((ip, new_regs));
            if !new_vcells.is_empty() || !new_vclos.is_empty() {
                entry_virts.insert(bi, (new_vcells, new_vclos));
            }
        }
    }

    // Apply `subst_map` transitively (e.g. a CellSet storing the value of an earlier CellGet).
    let mut full_subst: Vec<V> = (0..f.insts.len() as V).collect();
    for (&k, &v) in &subst_map {
        full_subst[k as usize] = v;
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|v| !dead_set.contains(v));
        if let Some((_, regs)) = &mut blk.entry_state {
            for (_, u) in regs.iter_mut() {
                *u = resolve(&full_subst, *u);
            }
        }
        for &v in &blk.insts {
            if let Op::Phi(ins) = &mut f.insts[v as usize].op {
                for u in ins.iter_mut() {
                    *u = resolve(&full_subst, *u);
                }
            } else {
                f.insts[v as usize]
                    .op
                    .map_operands(|u| resolve(&full_subst, u));
            }
        }
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = resolve(&full_subst, *cond),
            Term::Switch { val, .. } => *val = resolve(&full_subst, *val),
            Term::Return(v) => *v = resolve(&full_subst, *v),
            Term::Jump(_) | Term::Exit => {}
        }
    }
    for (vcells, vclos) in entry_virts.values_mut() {
        for (_, u) in vcells.iter_mut() {
            *u = resolve(&full_subst, *u);
        }
        for (_, _, caps) in vclos.iter_mut() {
            for (_, u) in caps.iter_mut() {
                *u = resolve(&full_subst, *u);
            }
        }
    }
    // Clear any FrameStates no longer referenced by any live instruction so
    // later passes don't observe removed `MakeCell` / `MakeClosure` IDs.
    let mut fs_live = vec![false; f.states.len()];
    for blk in &f.blocks {
        for &v in &blk.insts {
            if let Some(sid) = f.insts[v as usize].fs {
                fs_live[sid as usize] = true;
            }
        }
    }
    for (sid, st) in f.states.iter_mut().enumerate() {
        if !fs_live[sid] {
            st.regs.clear();
            st.virt_cells.clear();
            st.virt_closures.clear();
            st.virt_objs.clear();
        }
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| *u = resolve(&full_subst, *u));
    }

    let _ = changed;
    Some(entry_virts)
}

env_off_switch! {
    /// `ZIPP_NO_OPT_LOCAL_OBJECTS=1`: a body makes every object its code does,
    /// also those that never leave it (`scalarize_local_objects`).
    fn local_objects_enabled() = "ZIPP_NO_OPT_LOCAL_OBJECTS"
}

/// What an op does to an object of known fields, to the one that object is.
#[cfg(not(feature = "safe-sandbox"))]
#[derive(Clone, Copy)]
enum ObjUse {
    /// Nothing that is needed once the fields are values: a proven guard, or
    /// the pointer a read or a write of a field goes through.
    None,
    Load(usize),
    Store(usize, V),
    /// A test with this answer.
    Is(bool),
    /// Its length, this.
    Len(usize),
    /// A test of the instance's class, which its construction proved.
    Class,
}

/// Whether the frame state of `op` reaches the window only where the op fails
/// or takes its slow path: an object that is not made is made there, for the
/// interpreter or, unseen by any code, for as long as the slow path runs.
#[cfg(not(feature = "safe-sandbox"))]
fn op_allows_unmade_objects(op: &Op) -> bool {
    op_allows_virt_fs(op)
        || matches!(
            op,
            Op::GuardNew { .. }
                | Op::GuardGlobalSet(_)
                | Op::GuardCallee { .. }
                | Op::GuardArrIter
                | Op::ClassConst { .. }
                | Op::LoadProtoSlot { .. }
                | Op::TaggedTruthy(_)
                | Op::CmpT(..)
                | Op::BigCmp(..)
                | Op::StrictEqT(..)
                | Op::ToNum { .. }
                | Op::PrivIn { .. }
                | Op::CellSet { .. }
                | Op::StoreGlobal(..)
                | Op::LooseEq { .. }
                | Op::IsNullish { .. }
                | Op::IsArray { .. }
                | Op::Literal { .. }
                | Op::NewInst { .. }
                | Op::NewArrayLit { .. }
                | Op::GetPropShape { .. }
                | Op::GetPropPoly { .. }
                | Op::LoadSlotOrSlow { .. }
        )
}

/// The object `op` is about, one of `objs` or behind a pointer taken from one
/// (`raw_of`), and what it does to it: `None` where it needs the object made.
#[cfg(not(feature = "safe-sandbox"))]
fn object_use(f: &Func, op: &Op, make: &[Option<VirtMake>], raw_of: &[V]) -> Option<(V, Option<ObjUse>)> {
    let about = |obj: V, then: &dyn Fn(VirtMake) -> Option<ObjUse>| {
        make.get(obj as usize).copied().flatten().map(|m| (obj, then(m)))
    };
    // A field through a pointer taken from this very object.
    let through = |vals: V, obj: V, what: ObjUse| about(obj, &|_| (raw_of[vals as usize] == obj).then_some(what));
    let way = |ways: &[(u32, u32)], m: VirtMake| ways.iter().find(|w| w.0 == m.shape()).map(|w| w.1 as usize);
    // The element a constant key names.
    let at = |key: V, m: VirtMake| match (m, &f.insts[key as usize].op) {
        (VirtMake::Array(n), &Op::ConstI32(k)) => usize::try_from(k).ok().filter(|&k| k < n),
        _ => None,
    };
    let array = |m: VirtMake| matches!(m, VirtMake::Array(_));
    match *op {
        Op::ShapeVals { obj, shape } | Op::TryShapeVals { obj, shape } => {
            about(obj, &|m| (m.shape() == shape).then_some(ObjUse::None))
        }
        Op::ShapeValsAny { obj, ref set } => about(obj, &|m| set.contains(&m.shape()).then_some(ObjUse::None)),
        Op::HotVals(obj) => about(obj, &|m| (!array(m)).then_some(ObjUse::None)),
        Op::ArrBase(obj) | Op::GuardArrProto(obj) | Op::GuardArr(obj) => about(obj, &|m| array(m).then_some(ObjUse::None)),
        Op::ArrLen { obj, base } => through(base, obj, ObjUse::None),
        Op::ArrGet { obj, base, len, key, .. } => about(obj, &|m| {
            at(key, m).filter(|_| raw_of[base as usize] == obj && raw_of[len as usize] == obj).map(ObjUse::Load)
        }),
        Op::ArrSet { obj, base, len, key, val } => about(obj, &|m| {
            at(key, m)
                .filter(|_| raw_of[base as usize] == obj && raw_of[len as usize] == obj)
                .map(|k| ObjUse::Store(k, val))
        }),
        Op::GetIndex { obj, key, .. } => about(obj, &|m| at(key, m).map(ObjUse::Load)),
        Op::SetIndex { obj, key, val, .. } => about(obj, &|m| at(key, m).map(|k| ObjUse::Store(k, val))),
        Op::Length { obj, .. } => about(obj, &|m| match m {
            VirtMake::Array(n) => Some(ObjUse::Len(n)),
            _ => None,
        }),
        Op::IsArray { val, .. } => about(val, &|m| Some(ObjUse::Is(array(m)))),
        Op::LoadSlot { vals, slot } if raw_of[vals as usize] != V::MAX => {
            Some((raw_of[vals as usize], Some(ObjUse::Load(slot as usize))))
        }
        Op::LoadSlotOrSlow { vals, obj, slot, .. } => through(vals, obj, ObjUse::Load(slot as usize)),
        Op::GetPropShape { obj, shape, slot, .. } => {
            about(obj, &|m| (m.shape() == shape).then_some(ObjUse::Load(slot as usize)))
        }
        Op::GetPropPoly { obj, ref ways, .. } => about(obj, &|m| way(ways, m).map(ObjUse::Load)),
        Op::StoreSlot { vals, obj, val, slot } | Op::StoreSlotOrSlow { vals, obj, val, slot, .. } => {
            through(vals, obj, ObjUse::Store(slot as usize, val))
        }
        Op::SetPropShape { obj, val, shape, slot, .. } => {
            about(obj, &|m| (m.shape() == shape).then_some(ObjUse::Store(slot as usize, val)))
        }
        Op::SetPropPoly { obj, val, ref ways, .. } => {
            about(obj, &|m| way(ways, m).map(|slot| ObjUse::Store(slot, val)))
        }
        Op::TaggedTruthy(obj) => about(obj, &|_| Some(ObjUse::Is(true))),
        Op::TruthyShape { obj, shape } => about(obj, &|m| (m.shape() == shape).then_some(ObjUse::Is(true))),
        Op::TruthyVals { obj, vals } => through(vals, obj, ObjUse::Is(true)),
        Op::IsNullish { is_ne, a, .. } => about(a, &|_| Some(ObjUse::Is(is_ne))),
        Op::StrictEqBits(eq, a, bits) => {
            about(a, &|_| (!Value::from_bits(bits).is_heap()).then_some(ObjUse::Is(!eq)))
        }
        Op::CheckCoercible { src, .. } => about(src, &|_| Some(ObjUse::None)),
        Op::GuardClass { obj, recv_shape, class, ver, epoch } => about(obj, &|m| match m {
            VirtMake::Inst(p) => (p.shape == recv_shape
                && p.class == Some(class)
                && Value::from_bits(p.callee_bits).heap_index() == class
                && p.callee_ver == ver
                && p.epoch == epoch)
                .then_some(ObjUse::Class),
            VirtMake::Literal { .. } | VirtMake::Array(_) => None,
        }),
        _ => None,
    }
}

/// Destructuring (`const [a, b] = pair()`) of an Array this body made: the
/// Array itself, while Arrays iterate as built in.
#[cfg(not(feature = "safe-sandbox"))]
fn local_array_lists(f: &mut Func, generic: Option<&FxHashSet<u32>>) {
    if !local_objects_enabled() || f.heap.is_none_or(|h| h.arr_iter_witness.is_none()) {
        return;
    }
    let mut subst: Vec<V> = Vec::new();
    for bi in 0..f.blocks.len() {
        for idx in 0..f.blocks[bi].insts.len() {
            let v = f.blocks[bi].insts[idx];
            let Op::IterToArray { src, packed, .. } = f.insts[v as usize].op else { continue };
            let src = subst.get(src as usize).copied().unwrap_or(src);
            // An argument list asks more of the Array (`Op::IterToArray`).
            let list = (packed >> 16) as u32 == crate::bytecode::ITER_LIST;
            let failed = f.insts[v as usize].fs.is_none_or(|s| {
                generic.is_some_and(|g| g.contains(&f.states[s as usize].why) || g.contains(&super::build::ALL_SITES))
            });
            if list || failed || !matches!(f.insts[src as usize].op, Op::NewArrayLit { .. }) {
                continue;
            }
            if subst.is_empty() {
                subst = (0..f.insts.len() as V).collect();
            }
            subst[v as usize] = src;
            f.insts[v as usize].op = Op::GuardArrIter;
            f.insts[v as usize].rep = Rep::Void;
        }
    }
    if !subst.is_empty() {
        apply_subst(f, &subst);
    }
}

/// Keep the fields of an object that never leaves the body as values of their
/// own, and do not make it: a literal or an instance only read, written and
/// tested here, also where one of several is (`c ? {a, b} : {a, b}`, `acc =
/// {n: acc.n + 1}`). A bail out of the body makes the ones that are live
/// there (`FrameState::virt_objs`).
///
/// The objects that reach the same phis are one variable, which holds one of
/// them at a time, and so each of their fields is a variable too: an
/// allocation sets them all, a write one, and the values they have at each
/// read and bail are found as for any variable.
#[cfg(not(feature = "safe-sandbox"))]
fn scalarize_local_objects(f: &mut Func) -> bool {
    const MAX_FIELDS: usize = 16;
    const MAX_OBJECTS: usize = 64;
    if !local_objects_enabled() || !crate::heap::thin_alloc_enabled() || !crate::bytecode::plan_borrow_enabled() {
        return false;
    }
    let nv = f.insts.len();
    // ── The objects, and the phis of nothing else ──
    let mut make: Vec<Option<VirtMake>> = Vec::new();
    let mut phis = Vec::new();
    let mut objs = 0;
    for &v in f.blocks.iter().flat_map(|b| &b.insts) {
        let (made, n) = match f.insts[v as usize].op {
            Op::Literal { plan_ptr, shape, count, ref vals, .. } => {
                // SAFETY: a literal's plan belongs to the bytecode, which
                // outlives its bodies.
                let plan = unsafe { &*(plan_ptr as *const crate::bytecode::StaticKeyPlan) };
                let known = shape != crate::shape::DICT
                    && vals.len() == count as usize
                    && plan.len() == vals.len()
                    && plan.runtime_valid()
                    && !plan.has_element_key();
                (known.then_some(VirtMake::Literal { plan_ptr, shape }), vals.len())
            }
            Op::NewInst { ref vals, plan, .. } => {
                ((plan.names.len() == vals.len()).then_some(VirtMake::Inst(plan)), vals.len())
            }
            Op::NewArrayLit { ref vals, .. } => {
                let hole = |v: V| matches!(f.insts[v as usize].op, Op::ConstTagged(b) if b == Value::HOLE.bits());
                let full = !vals.iter().any(|&v| hole(v));
                (full.then_some(VirtMake::Array(vals.len())), vals.len())
            }
            Op::Phi(_) => {
                phis.push(v);
                continue;
            }
            _ => continue,
        };
        if made.is_some() && (1..=MAX_FIELDS).contains(&n) && objs < MAX_OBJECTS {
            make.resize(nv, None);
            make[v as usize] = made;
            objs += 1;
        }
    }
    if objs == 0 {
        return false;
    }
    // Each object's group, by its first member.
    let mut group: Vec<V> = (0..nv as V).collect();
    fn root(group: &mut [V], mut v: V) -> V {
        while group[v as usize] != v {
            group[v as usize] = group[group[v as usize] as usize];
            v = group[v as usize];
        }
        v
    }
    let mut kept = vec![true; nv];
    loop {
        let mut grew = false;
        for &p in &phis {
            let Op::Phi(ref ins) = f.insts[p as usize].op else { continue };
            for &u in ins.iter().filter(|&&u| u != p) {
                let Some(m) = make[u as usize] else { continue };
                if make[p as usize].is_none() {
                    make[p as usize] = Some(m);
                    grew = true;
                }
                let (a, b) = (root(&mut group, u), root(&mut group, p));
                if a != b {
                    group[a.max(b) as usize] = a.min(b);
                    kept[a.min(b) as usize] &= make[u as usize] == make[p as usize];
                }
            }
        }
        if !grew {
            break;
        }
    }
    let members: Vec<V> = (0..nv as V).filter(|&v| make[v as usize].is_some()).collect();
    if members.len() > MAX_OBJECTS {
        return false;
    }
    for &v in &members {
        let r = root(&mut group, v);
        group[v as usize] = r;
    }
    for &v in &members {
        let r = group[v as usize];
        kept[r as usize] &= make[v as usize] == make[r as usize];
    }
    // The pointers to their values.
    let mut raw_of = vec![V::MAX; nv];
    for &v in f.blocks.iter().flat_map(|b| &b.insts) {
        if let Op::ShapeVals { obj, .. }
        | Op::ShapeValsAny { obj, .. }
        | Op::TryShapeVals { obj, .. }
        | Op::HotVals(obj)
        | Op::ArrBase(obj)
        | Op::ArrLen { obj, .. } = f.insts[v as usize].op
        {
            if make[obj as usize].is_some() {
                raw_of[v as usize] = obj;
            }
        }
    }
    // ── Those that stay here ──
    let fields = |f: &Func, v: V| match f.insts[v as usize].op {
        Op::Literal { ref vals, .. } | Op::NewInst { ref vals, .. } | Op::NewArrayLit { ref vals, .. } => vals.len(),
        _ => unreachable!("a group has an allocation"),
    };
    let mut count = vec![0; nv];
    for &v in &members {
        if !matches!(f.insts[v as usize].op, Op::Phi(_)) {
            count[group[v as usize] as usize] = fields(f, v);
        }
    }
    let say = crate::jitlog_enabled();
    let at = std::cell::Cell::new(0);
    loop {
        let mut lost: Vec<V> = Vec::new();
        {
            let mut leaves = |v: V| {
                let obj = if make[v as usize].is_some() { v } else { raw_of[v as usize] };
                if obj != V::MAX && kept[group[obj as usize] as usize] {
                    if say && !lost.contains(&group[obj as usize]) {
                        eprintln!("[obj] fn{} v{obj} is made for {:?}", f.func_id, f.insts[at.get() as usize].op);
                    }
                    lost.push(group[obj as usize]);
                }
            };
            for blk in &f.blocks {
                for &v in &blk.insts {
                    let inst = &f.insts[v as usize];
                    at.set(v);
                    let about = object_use(f, &inst.op, &make, &raw_of);
                    let gone = match about {
                        Some((obj, Some(what))) => {
                            let g = group[obj as usize];
                            match what {
                                ObjUse::Load(k) if k >= count[g as usize] => leaves(obj),
                                ObjUse::Store(k, val) => {
                                    if k >= count[g as usize] {
                                        leaves(obj);
                                    }
                                    leaves(val);
                                }
                                _ => {}
                            }
                            kept[g as usize]
                        }
                        Some((obj, None)) => {
                            leaves(obj);
                            inst.op.for_each_operand(&mut leaves);
                            false
                        }
                        None => {
                            if let Op::Phi(ref ins) = inst.op {
                                if make[v as usize].is_none() {
                                    ins.iter().copied().for_each(&mut leaves);
                                } else if !ins.iter().all(|&u| make[u as usize].is_some()) {
                                    leaves(v);
                                }
                            }
                            inst.op.for_each_operand(&mut leaves);
                            make[v as usize].is_some() && kept[group[v as usize] as usize]
                        }
                    };
                    let Some(sid) = inst.fs else { continue };
                    let st = &f.states[sid as usize];
                    let inner = st.virt_cells.iter().map(|&(_, u)| u);
                    inner
                        .chain(st.virt_closures.iter().flat_map(|(_, _, caps)| caps.iter().map(|&(_, u)| u)))
                        .for_each(&mut leaves);
                    // (An op of an object that is not made is not run.)
                    if !gone && !op_allows_unmade_objects(&inst.op) {
                        let outer = st.virt_objs.iter().flat_map(|o| &o.vals);
                        st.regs.iter().map(|(_, u)| u).chain(outer).for_each(|&u| leaves(u));
                    }
                }
                match blk.term {
                    Term::Branch { cond: u, .. } | Term::Switch { val: u, .. } | Term::Return(u) => leaves(u),
                    Term::Jump(_) | Term::Exit => {}
                }
            }
        }
        if lost.is_empty() {
            // Of a group, one at a time.
            lost = object_overlaps(f, &members, &group, &kept, &make, &raw_of);
        }
        if lost.is_empty() {
            break;
        }
        for g in lost {
            kept[g as usize] = false;
        }
    }
    let live = |v: V| make.get(v as usize).is_some_and(|m| m.is_some()) && kept[group[v as usize] as usize];
    if !members.iter().any(|&v| live(v)) {
        return false;
    }
    if say {
        eprintln!("[obj] fn{} keeps {} apart", f.func_id, members.iter().filter(|&&v| live(v)).count());
    }
    // ── Their fields at each read and bail ──
    let live_in = object_live_in(f, &members, &make, &raw_of).0;
    let mut groups: Vec<V> = members.iter().filter(|&&v| live(v)).map(|&v| group[v as usize]).collect();
    groups.sort_unstable();
    groups.dedup();
    let nb = f.blocks.len();
    // A read, and the value it reads; what each bail holds of each group.
    let mut reads: FxHashMap<V, V> = FxHashMap::default();
    let mut held: FxHashMap<(V, V), Vec<V>> = FxHashMap::default();
    // The phis of the fields: block, field values' place in `outs`, phi.
    let mut new_phis: Vec<(usize, V, Vec<V>)> = Vec::new();
    for &g in &groups {
        let mine = |v: V| v != V::MAX && make.get(v as usize).is_some_and(|m| m.is_some()) && group[v as usize] == g;
        let mut outs: Vec<Option<Vec<V>>> = vec![None; nb];
        for b in 0..nb {
            let is_live = members.iter().enumerate().any(|(i, &v)| live_in[b] >> i & 1 != 0 && mine(v))
                || f.blocks[b].insts.iter().take_while(|&&v| matches!(f.insts[v as usize].op, Op::Phi(_))).any(|&v| mine(v));
            let mut cur = if !is_live {
                None
            } else if let [p] = f.blocks[b].preds[..] {
                if p as usize >= b {
                    return false;
                }
                outs[p as usize].clone()
            } else {
                let vals: Vec<V> = (0..count[g as usize])
                    .map(|_| {
                        f.insts.push(Inst { op: Op::Phi(Vec::new()), rep: Rep::Tagged, fs: None, block: b as B });
                        f.insts.len() as V - 1
                    })
                    .collect();
                new_phis.push((b, g, vals.clone()));
                Some(vals)
            };
            for idx in 0..f.blocks[b].insts.len() {
                let v = f.blocks[b].insts[idx];
                let inst = &f.insts[v as usize];
                if let Some(sid) = inst.fs {
                    let st = &f.states[sid as usize];
                    let outer = st.virt_objs.iter().flat_map(|o| &o.vals);
                    if st.regs.iter().map(|(_, u)| u).chain(outer).any(|&u| mine(u)) {
                        let Some(ref vals) = cur else { return false };
                        held.insert((v, g), vals.clone());
                    }
                }
                if mine(v) {
                    if let Op::Literal { ref vals, .. } | Op::NewInst { ref vals, .. } | Op::NewArrayLit { ref vals, .. } =
                        inst.op
                    {
                        cur = Some(vals.clone());
                    }
                    continue;
                }
                match object_use(f, &inst.op, &make, &raw_of) {
                    Some((obj, Some(ObjUse::Load(k)))) if mine(obj) => {
                        let Some(ref vals) = cur else { return false };
                        reads.insert(v, vals[k]);
                    }
                    Some((obj, Some(ObjUse::Store(k, val)))) if mine(obj) => {
                        let Some(ref mut vals) = cur else { return false };
                        vals[k] = val;
                    }
                    _ => {}
                }
            }
            outs[b] = cur;
        }
        for (b, _, vals) in new_phis.iter().filter(|p| p.1 == g) {
            for (k, &phi) in vals.iter().enumerate() {
                let mut ins = Vec::with_capacity(f.blocks[*b].preds.len());
                for &p in &f.blocks[*b].preds {
                    let Some(ref out) = outs[p as usize] else { return false };
                    ins.push(out[k]);
                }
                f.insts[phi as usize].op = Op::Phi(ins);
            }
        }
    }
    // Nothing above has changed the body. The value of a field, unboxed where
    // it was boxed only to be put there.
    let peel = |f: &Func, mut v: V| loop {
        if let Some(&u) = reads.get(&v) {
            v = u;
        } else if let Op::Box(u) = f.insts[v as usize].op {
            v = u;
        } else {
            break v;
        }
    };
    let field_phis: Vec<V> = new_phis.iter().flat_map(|p| p.2.iter().copied()).collect();
    let mut rep: FxHashMap<V, Option<Rep>> = field_phis.iter().map(|&p| (p, None)).collect();
    loop {
        let mut moved = false;
        for &p in &field_phis {
            let Op::Phi(ref ins) = f.insts[p as usize].op else { continue };
            let mut now = rep[&p];
            for &u in ins {
                let u = peel(f, u);
                let have = rep.get(&u).copied().unwrap_or(Some(f.insts[u as usize].rep));
                now = match (now, have) {
                    (Some(a), Some(b)) => Some(Rep::join(a, b)),
                    (a, b) => a.or(b),
                };
            }
            if now != rep[&p] {
                rep.insert(p, now);
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    for (&p, r) in &rep {
        f.insts[p as usize].rep = r.unwrap_or(Rep::Tagged);
    }
    for (b, _, vals) in &new_phis {
        for &p in vals {
            let Op::Phi(mut ins) = f.insts[p as usize].op.clone() else { continue };
            let want = f.insts[p as usize].rep;
            for (pi, u) in ins.iter_mut().enumerate() {
                *u = peel(f, *u);
                let have = f.insts[*u as usize].rep;
                if have != want {
                    let op = if (have, want) == (Rep::I32, Rep::F64) { Op::I32ToF64(*u) } else { Op::Box(*u) };
                    let pred = f.blocks[*b].preds[pi];
                    *u = f.insts.len() as V;
                    f.insts.push(Inst { op, rep: want, fs: None, block: pred });
                    f.blocks[pred as usize].insts.push(*u);
                }
            }
            f.insts[p as usize].op = Op::Phi(ins);
        }
    }
    // ── The bails ──
    let orig = f.states.clone();
    let undefined = f.insts.len() as V;
    f.insts.push(Inst { op: Op::ConstTagged(Value::UNDEFINED.bits()), rep: Rep::Tagged, fs: None, block: 0 });
    let mut clones: FxHashMap<(u32, Vec<V>), u32> = FxHashMap::default();
    for blk in &f.blocks {
        for &v in &blk.insts {
            let Some(sid) = f.insts[v as usize].fs else { continue };
            let st = &orig[sid as usize];
            let outer = st.virt_objs.iter().flat_map(|o| &o.vals);
            if !st.regs.iter().map(|(_, u)| u).chain(outer).any(|&u| live(u)) {
                continue;
            }
            let mut virt_objs: Vec<VirtObj> = Vec::new();
            let mut key = Vec::new();
            let mut of: Vec<V> = Vec::new();
            let mut unmade = |u: V, r: Option<u16>| {
                let g = group[u as usize];
                let at = of.iter().position(|&o| o == g).unwrap_or_else(|| {
                    let vals: Vec<V> = held[&(v, g)].iter().map(|&u| peel(f, u)).collect();
                    key.extend_from_slice(&vals);
                    of.push(g);
                    let make = make[g as usize].expect("a group's object");
                    virt_objs.push(VirtObj { regs: Vec::new(), make, vals, inner: Vec::new() });
                    virt_objs.len() - 1
                });
                virt_objs[at].regs.extend(r);
                at as u16
            };
            for &(r, u) in st.regs.iter().filter(|&&(_, u)| live(u)) {
                unmade(u, Some(r));
            }
            // The ones before, which may hold one of these, come after them.
            let mut outer = st.virt_objs.clone();
            let mut found: Vec<(usize, u8, u16)> = Vec::new();
            for (k, o) in outer.iter_mut().enumerate() {
                for (slot, u) in o.vals.iter_mut().enumerate().filter(|(_, u)| live(**u)) {
                    found.push((k, slot as u8, unmade(*u, None)));
                    *u = undefined;
                }
            }
            for i in outer.iter_mut().flat_map(|o| &mut o.inner) {
                i.1 += virt_objs.len() as u16;
            }
            for (k, slot, at) in found {
                outer[k].inner.push((slot, at));
            }
            virt_objs.append(&mut outer);
            let new = *clones.entry((sid, key)).or_insert_with(|| {
                f.states.push(FrameState {
                    ip: st.ip,
                    why: st.why,
                    regs: st.regs.iter().copied().filter(|&(_, u)| !live(u)).collect(),
                    virt_cells: st.virt_cells.clone(),
                    virt_closures: st.virt_closures.clone(),
                    virt_objs,
                });
                f.states.len() as u32 - 1
            });
            f.insts[v as usize].fs = Some(new);
        }
    }
    // ── The ops ──
    let mut subst: Vec<V> = (0..f.insts.len() as V).collect();
    let mut dead = vec![false; f.insts.len()];
    // Boxes made for the op they stand before.
    let mut boxes: Vec<(usize, V, V)> = Vec::new();
    for bi in 0..nb {
        for idx in 0..f.blocks[bi].insts.len() {
            let v = f.blocks[bi].insts[idx];
            if live(v) {
                dead[v as usize] = true;
                continue;
            }
            let Some((obj, Some(what))) = object_use(f, &f.insts[v as usize].op, &make, &raw_of) else { continue };
            if !live(obj) {
                continue;
            }
            match what {
                ObjUse::None | ObjUse::Store(..) => dead[v as usize] = true,
                ObjUse::Load(_) => {
                    let u = peel(f, v);
                    let (have, want) = (f.insts[u as usize].rep, f.insts[v as usize].rep);
                    let mut boxed = |f: &mut Func| match have {
                        Rep::Tagged => u,
                        _ => {
                            f.insts.push(Inst { op: Op::Box(u), rep: Rep::Tagged, fs: None, block: bi as B });
                            boxes.push((bi, v, f.insts.len() as V - 1));
                            f.insts.len() as V - 1
                        }
                    };
                    let (op, fails) = match (have, want) {
                        (a, b) if a == b => {
                            subst[v as usize] = u;
                            dead[v as usize] = true;
                            continue;
                        }
                        (_, Rep::Tagged) => (Op::Box(u), false),
                        (Rep::I32, Rep::F64) => (Op::I32ToF64(u), false),
                        // An element read as the Number it has always been.
                        (_, Rep::F64) => (Op::TaggedToF64(boxed(f)), true),
                        _ => (Op::TaggedToI32Exact(boxed(f)), true),
                    };
                    f.insts[v as usize].op = op;
                    if !fails {
                        f.insts[v as usize].fs = None;
                    }
                }
                ObjUse::Len(n) => {
                    let inst = &mut f.insts[v as usize];
                    inst.op = match inst.rep {
                        Rep::Tagged => Op::ConstTagged(Value::int(n as i32).bits()),
                        _ => Op::ConstI32(n as i32),
                    };
                    inst.fs = None;
                }
                ObjUse::Is(yes) => {
                    let inst = &mut f.insts[v as usize];
                    inst.op = match inst.rep {
                        Rep::Tagged => Op::ConstTagged(Value::bool(yes).bits()),
                        _ => Op::ConstBool(yes),
                    };
                    inst.fs = None;
                }
                ObjUse::Class => {
                    let Some(VirtMake::Inst(plan)) = make[obj as usize] else { unreachable!("an instance's class") };
                    f.insts[v as usize].op = Op::GuardNew { callee: None, plan };
                }
            }
        }
    }
    for (b, before, v) in boxes {
        let at = f.blocks[b].insts.iter().position(|&u| u == before).expect("an op of the block");
        f.blocks[b].insts.insert(at, v);
    }
    subst.extend(subst.len() as V..f.insts.len() as V);
    dead.resize(f.insts.len(), false);
    for (b, _, vals) in &new_phis {
        f.blocks[*b].insts.splice(0..0, vals.iter().copied());
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|&v| !dead[v as usize]);
        if blk.entry_state.as_ref().is_some_and(|(_, regs)| regs.iter().any(|&(_, u)| live(u))) {
            blk.entry_state = None;
        }
    }
    // (The states of before name objects that are not made.)
    let mut used = vec![false; f.states.len()];
    for sid in f.blocks.iter().flat_map(|b| &b.insts).filter_map(|&v| f.insts[v as usize].fs) {
        used[sid as usize] = true;
    }
    for (st, _) in f.states.iter_mut().zip(used).filter(|(_, used)| !used) {
        st.regs.clear();
        st.virt_cells.clear();
        st.virt_closures.clear();
        st.virt_objs.clear();
    }
    apply_subst(f, &subst);
    fold_unboxing(f);
    simplify_phis(f);
    if unbox_phis(f) {
        fold_unboxing(f);
        simplify_phis(f);
    }
    true
}

/// Keep a phi of values that are all boxed Numbers or booleans, and that some
/// op unboxes, as one of what is in the boxes, and box it after the phi for
/// what reads it as it was.
#[cfg(not(feature = "safe-sandbox"))]
fn unbox_phis(f: &mut Func) -> bool {
    let inside = |f: &Func, v: V| match f.insts[v as usize].op {
        Op::Box(u) => u,
        _ => v,
    };
    let mut rep: FxHashMap<V, Option<Rep>> = FxHashMap::default();
    let mut phis = Vec::new();
    let mut wanted: FxHashSet<V> = FxHashSet::default();
    for (b, blk) in f.blocks.iter().enumerate() {
        for &v in &blk.insts {
            match f.insts[v as usize].op {
                Op::Phi(_) if f.insts[v as usize].rep == Rep::Tagged => {
                    phis.push((b, v));
                    rep.insert(v, None);
                }
                Op::TaggedToF64(a) | Op::TaggedToI32(a) | Op::TaggedToI32Exact(a) | Op::TaggedTruthy(a) => {
                    wanted.insert(a);
                }
                _ => {}
            }
        }
    }
    loop {
        let mut moved = false;
        for &(_, p) in &phis {
            let Op::Phi(ref ins) = f.insts[p as usize].op else { continue };
            let mut now = rep[&p];
            for &u in ins {
                let u = inside(f, u);
                let have = rep.get(&u).copied().unwrap_or(Some(f.insts[u as usize].rep));
                now = match (now, have) {
                    (Some(a), Some(b)) => Some(Rep::join(a, b)),
                    (a, b) => a.or(b),
                };
            }
            moved |= now != rep[&p];
            rep.insert(p, now);
            // What a phi that is unboxed reads is, too.
            if wanted.contains(&p) {
                for &u in ins {
                    moved |= rep.contains_key(&u) && wanted.insert(u);
                }
            }
        }
        if !moved {
            break;
        }
    }
    phis.retain(|(_, p)| wanted.contains(p) && matches!(rep[p], Some(Rep::I32 | Rep::F64 | Rep::Bool)));
    if phis.is_empty() {
        return false;
    }
    let mut subst: Vec<V> = (0..f.insts.len() as V).collect();
    let mut boxed = Vec::new();
    for &(b, p) in &phis {
        f.insts[p as usize].rep = rep[&p].expect("retained");
        let v = f.insts.len() as V;
        f.insts.push(Inst { op: Op::Box(p), rep: Rep::Tagged, fs: None, block: b as B });
        subst[p as usize] = v;
        boxed.push((b, v, p));
    }
    subst.extend(subst.len() as V..f.insts.len() as V);
    let raw: Vec<(V, Vec<V>)> = phis
        .iter()
        .map(|&(_, p)| {
            let Op::Phi(ref ins) = f.insts[p as usize].op else { unreachable!("a phi") };
            (p, ins.iter().map(|&u| inside(f, u)).collect())
        })
        .collect();
    apply_subst(f, &subst);
    for &(_, v, p) in &boxed {
        f.insts[v as usize].op = Op::Box(p);
    }
    for (p, mut ins) in raw {
        let want = f.insts[p as usize].rep;
        let b = f.insts[p as usize].block as usize;
        for (pi, u) in ins.iter_mut().enumerate() {
            let have = f.insts[*u as usize].rep;
            if have != want {
                debug_assert!((have, want) == (Rep::I32, Rep::F64));
                let pred = f.blocks[b].preds[pi];
                f.insts.push(Inst { op: Op::I32ToF64(*u), rep: want, fs: None, block: pred });
                *u = f.insts.len() as V - 1;
                f.blocks[pred as usize].insts.push(*u);
            }
        }
        f.insts[p as usize].op = Op::Phi(ins);
    }
    for &(b, v, _) in &boxed {
        let at = f.blocks[b].insts.iter().take_while(|&&u| matches!(f.insts[u as usize].op, Op::Phi(_))).count();
        f.blocks[b].insts.insert(at, v);
    }
    // A bail boxes by itself.
    let back: FxHashMap<V, V> = boxed.iter().map(|&(_, v, p)| (v, p)).collect();
    for st in &mut f.states {
        st.for_each_val_mut(|u| *u = back.get(u).copied().unwrap_or(*u));
    }
    true
}

/// The objects of `members` live at each block's start and end, as bits by
/// place. One is read where a pointer to its values is.
#[cfg(not(feature = "safe-sandbox"))]
fn object_live_in(f: &Func, members: &[V], make: &[Option<VirtMake>], raw_of: &[V]) -> (Vec<u64>, Vec<u64>) {
    let nb = f.blocks.len();
    let mut place = vec![u8::MAX; make.len()];
    for (i, &v) in members.iter().enumerate() {
        place[v as usize] = i as u8;
    }
    let bit = |v: V| match place.get(v as usize) {
        Some(&p) if p != u8::MAX => 1u64 << p,
        _ => 0,
    };
    // Read before any definition here, defined here, and read by the phis of
    // the blocks after.
    let (mut reads, mut defs, mut ends) = (vec![0u64; nb], vec![0u64; nb], vec![0u64; nb]);
    for (b, blk) in f.blocks.iter().enumerate() {
        for &v in &blk.insts {
            reads[b] |= object_reads(f, v, raw_of, &bit) & !defs[b];
            defs[b] |= bit(v);
            if let Op::Phi(ref ins) = f.insts[v as usize].op {
                for (&u, &p) in ins.iter().zip(&blk.preds) {
                    ends[p as usize] |= bit(u);
                }
            }
        }
    }
    let (mut live_in, mut live_out) = (reads.clone(), ends.clone());
    loop {
        let mut grew = false;
        for b in (0..nb).rev() {
            let out = f.blocks[b].term.succs().fold(ends[b], |out, s| out | live_in[s as usize]);
            let now = reads[b] | (out & !defs[b]);
            grew |= out != live_out[b] || now != live_in[b];
            (live_out[b], live_in[b]) = (out, now);
        }
        if !grew {
            return (live_in, live_out);
        }
    }
}

/// The objects the op `v` reads, itself or in its frame state.
#[cfg(not(feature = "safe-sandbox"))]
fn object_reads(f: &Func, v: V, raw_of: &[V], bit: &impl Fn(V) -> u64) -> u64 {
    let inst = &f.insts[v as usize];
    let mut seen = 0;
    let mut read = |u: V| {
        seen |= bit(u);
        if let Some(&obj) = raw_of.get(u as usize).filter(|&&obj| obj != V::MAX) {
            seen |= bit(obj);
        }
    };
    inst.op.for_each_operand(&mut read);
    if let Some(sid) = inst.fs {
        f.states[sid as usize].for_each_val(&mut read);
    }
    seen
}

/// The groups two of whose objects are live at once, or one of whose is made
/// while another is still read: no variable holds them in turn.
#[cfg(not(feature = "safe-sandbox"))]
fn object_overlaps(
    f: &Func,
    members: &[V],
    group: &[V],
    kept: &[bool],
    make: &[Option<VirtMake>],
    raw_of: &[V],
) -> Vec<V> {
    let mut place = vec![u8::MAX; make.len()];
    // By place, the others of its group.
    let mut others = vec![0u64; members.len()];
    for (i, &v) in members.iter().enumerate() {
        place[v as usize] = i as u8;
        for (j, &u) in members.iter().enumerate() {
            if i != j && group[u as usize] == group[v as usize] && kept[group[v as usize] as usize] {
                others[i] |= 1 << j;
            }
        }
    }
    if others.iter().all(|&o| o == 0) {
        return Vec::new();
    }
    let bit = |v: V| match place.get(v as usize) {
        Some(&p) if p != u8::MAX => 1u64 << p,
        _ => 0,
    };
    let (live_in, live_out) = object_live_in(f, members, make, raw_of);
    let mut lost = Vec::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        let mut live = live_out[b];
        for &v in blk.insts.iter().rev() {
            if let Some(&p) = place.get(v as usize).filter(|&&p| p != u8::MAX) {
                // The phis of a block are all made at its start.
                let with = if matches!(f.insts[v as usize].op, Op::Phi(_)) {
                    let phis = blk.insts.iter().take_while(|&&u| matches!(f.insts[u as usize].op, Op::Phi(_)));
                    live_in[b] | live | phis.fold(0, |m, &u| m | bit(u))
                } else {
                    live
                };
                if with & others[p as usize] != 0 {
                    lost.push(group[v as usize]);
                }
                live &= !(1 << p);
            }
            live |= object_reads(f, v, raw_of, &bit);
        }
    }
    lost
}

/// Read each value through `subst`, everywhere.
#[cfg(not(feature = "safe-sandbox"))]
fn apply_subst(f: &mut Func, subst: &[V]) {
    for blk in &mut f.blocks {
        match &mut blk.term {
            Term::Branch { cond, .. } => *cond = resolve(subst, *cond),
            Term::Switch { val, .. } => *val = resolve(subst, *val),
            Term::Return(v) => *v = resolve(subst, *v),
            Term::Jump(_) | Term::Exit => {}
        }
        if let Some((_, regs)) = &mut blk.entry_state {
            regs.iter_mut().for_each(|(_, u)| *u = resolve(subst, *u));
        }
    }
    for inst in &mut f.insts {
        inst.op.map_operands(|u| resolve(subst, u));
    }
    for st in &mut f.states {
        st.for_each_val_mut(|u| *u = resolve(subst, *u));
    }
}

/// Unbox what was boxed in this very body: the value itself.
#[cfg(not(feature = "safe-sandbox"))]
fn fold_unboxing(f: &mut Func) {
    let mut subst: Vec<V> = (0..f.insts.len() as V).collect();
    let mut dead = vec![false; f.insts.len()];
    for bi in 0..f.blocks.len() {
        for idx in 0..f.blocks[bi].insts.len() {
            let v = f.blocks[bi].insts[idx];
            let (Op::TaggedToF64(a) | Op::TaggedToI32(a) | Op::TaggedToI32Exact(a) | Op::TaggedTruthy(a)) =
                f.insts[v as usize].op
            else {
                continue;
            };
            let Op::Box(x) = f.insts[resolve(&subst, a) as usize].op else { continue };
            let x = resolve(&subst, x);
            let have = f.insts[x as usize].rep;
            // The op it is of the value itself, and whether that can fail.
            let (op, fails) = match (&f.insts[v as usize].op, have) {
                (Op::TaggedToF64(_), Rep::F64)
                | (Op::TaggedToI32(_) | Op::TaggedToI32Exact(_), Rep::I32)
                | (Op::TaggedTruthy(_), Rep::Bool) => {
                    subst[v as usize] = x;
                    dead[v as usize] = true;
                    continue;
                }
                (Op::TaggedToF64(_), Rep::I32) => (Op::I32ToF64(x), false),
                (Op::TaggedToI32(_), Rep::F64) => (Op::F64ToI32(x), false),
                (Op::TaggedTruthy(_), Rep::F64) => (Op::F64Truthy(x), false),
                (Op::TaggedTruthy(_), Rep::I32) => (Op::I32Truthy(x), false),
                _ => continue,
            };
            let inst = &mut f.insts[v as usize];
            inst.op = op;
            if !fails {
                inst.fs = None;
            }
        }
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|&v| !dead[v as usize]);
    }
    apply_subst(f, &subst);
}

/// Specialize non-escaping single-element `NewArrayLit` branches that feed a
/// short `for (let i = 0; i < arr.length; i++)` / `while (++i < arr.length)`
/// search loop (`if (typeof x === 'string') x = [x]; ... arr.includes(x[i])` or
/// `Array.isArray(x) ? x : [x]`).
///
/// On the singleton branch, probes `Op::TryArrSearch` (zero-FFI `<stub:arr_search>`)
/// directly on the unwrapped scalar element `v_elem`, avoiding the array literal
/// allocation, length/index checks, and loop completely. On any speculative miss
/// (non-Array receiver, sparse array/hole, patched `Array.prototype`), branches
/// to the untouched original `NewArrayLit` block so exact JS semantics are preserved.
fn specialize_singleton_array_phi(f: &mut Func) {
    if !super::opt_singleton_arr_peel_enabled() || f.blocks.len() < 4 {
        return;
    }
    let Some(heap) = f.heap else {
        return;
    };
    if heap.arr_proto_ver == u32::MAX {
        return;
    }
    let inc_slot = super::super::emit_misc::arr_proto_fast_index("includes")
        .map(|k| heap.arr_proto_slot_ptrs[k])
        .unwrap_or(0);
    let idx_slot = super::super::emit_misc::arr_proto_fast_index("indexOf")
        .map(|k| heap.arr_proto_slot_ptrs[k])
        .unwrap_or(0);
    let has_inc = inc_slot != 0 && heap.arr_includes_intrinsic_bits != 0;
    let has_idx = idx_slot != 0 && heap.arr_index_of_intrinsic_bits != 0;
    if !has_inc && !has_idx {
        return;
    }

    use super::build::MethodIntr;

    let idom = compute_idom(f);
    let orig_nb = f.blocks.len();
    let mut changed = false;

    let eval_cmp_i32 = |c: Cmp, a: i32, b: i32| -> bool {
        match c {
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Gt => a > b,
            Cmp::Ge => a >= b,
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
        }
    };

    let get_i32 = |f: &Func, known: &FxHashMap<V, i32>, u: V| -> Option<i32> {
        if let Some(&k) = known.get(&u) {
            return Some(k);
        }
        match f.insts[u as usize].op {
            Op::ConstI32(k) => Some(k),
            _ => None,
        }
    };

    let get_bool = |f: &Func, known: &FxHashMap<V, bool>, u: V| -> Option<bool> {
        if let Some(&b) = known.get(&u) {
            return Some(b);
        }
        match f.insts[u as usize].op {
            Op::ConstBool(b) => Some(b),
            _ => None,
        }
    };

    let resolve_val = |map: &FxHashMap<V, V>, mut u: V| -> V {
        for _ in 0..8 {
            if let Some(&next) = map.get(&u) {
                if next == u {
                    break;
                }
                u = next;
            } else {
                break;
            }
        }
        u
    };

    let dom_alloc = |f: &Func, u: V, b_alloc: usize| -> bool {
        let def_b = f.insts[u as usize].block as usize;
        def_b == 0 || (def_b < orig_nb && dominates(def_b, b_alloc, &idom))
    };

    for b_alloc in 1..orig_nb {
        if f.blocks[b_alloc].preds.is_empty() || f.blocks[b_alloc].insts.len() != 1 {
            continue;
        }
        let Term::Jump(b_merge_b) = f.blocks[b_alloc].term else {
            continue;
        };
        let b_merge = b_merge_b as usize;
        if b_merge <= b_alloc || b_merge >= orig_nb || f.blocks[b_merge].preds.len() < 2 {
            continue;
        }
        let v_arr = f.blocks[b_alloc].insts[0];
        let v_elem = match f.insts[v_arr as usize].op {
            Op::NewArrayLit { ref vals, .. } if vals.len() == 1 => vals[0],
            _ => continue,
        };
        if f.insts[v_elem as usize].rep == Rep::F64 {
            continue;
        }
        let Some(pred_idx) = f.blocks[b_merge].preds.iter().position(|&p| p as usize == b_alloc) else {
            continue;
        };

        // Find the unique Phi in `b_merge` receiving `v_arr` along `b_alloc -> b_merge`.
        let mut v_phi_opt: Option<V> = None;
        let mut val_map: FxHashMap<V, V> = FxHashMap::default();
        let mut multi_arr_phi = false;
        for &v in &f.blocks[b_merge].insts {
            if let Op::Phi(ref ins) = f.insts[v as usize].op {
                let incoming = ins[pred_idx];
                if incoming == v_arr {
                    if v_phi_opt.is_some() {
                        multi_arr_phi = true;
                        break;
                    }
                    v_phi_opt = Some(v);
                } else {
                    val_map.insert(v, incoming);
                }
            }
        }
        let Some(v_phi) = v_phi_opt.filter(|_| !multi_arr_phi) else {
            continue;
        };

        // Walk the pure prefix from `b_merge` under the singleton assumption
        // (`Truthy(v_phi) == true`, `Length(v_phi) == 1`) until reaching a 2-pred loop header.
        let mut known_i32: FxHashMap<V, i32> = FxHashMap::default();
        let mut known_bool: FxHashMap<V, bool> = FxHashMap::default();
        let mut cur = b_merge;
        let mut prev = b_alloc;
        let mut loop_hdr: Option<(usize, usize, usize)> = None; // (b_hdr, b_pre, b_latch)
        let mut prefix_ok = true;
        for step in 0..8 {
            if step > 0
                && f.blocks[cur].preds.len() == 2
                && f.blocks[cur].preds.iter().any(|&p| p as usize >= cur)
            {
                let Some(latch) = f.blocks[cur]
                    .preds
                    .iter()
                    .copied()
                    .find(|&p| p as usize != prev && p as usize >= cur)
                else {
                    prefix_ok = false;
                    break;
                };
                loop_hdr = Some((cur, prev, latch as usize));
                break;
            }
            for &v in &f.blocks[cur].insts {
                match f.insts[v as usize].op {
                    Op::Phi(ref ins) => {
                        if cur == b_merge && v == v_phi {
                            continue;
                        }
                        let Some(pi) = f.blocks[cur].preds.iter().position(|&p| p as usize == prev) else {
                            prefix_ok = false;
                            break;
                        };
                        let inc = resolve_val(&val_map, ins[pi]);
                        if inc != v_phi {
                            val_map.insert(v, inc);
                        } else {
                            val_map.insert(v, v_phi);
                        }
                    }
                    Op::TaggedTruthy(x) if resolve_val(&val_map, x) == v_phi => {
                        known_bool.insert(v, true);
                    }
                    Op::Length { obj, .. } if resolve_val(&val_map, obj) == v_phi => {
                        known_i32.insert(v, 1);
                    }
                    Op::ConstI32(k) => {
                        known_i32.insert(v, k);
                    }
                    Op::ConstBool(b) => {
                        known_bool.insert(v, b);
                    }
                    Op::ConstTagged(_) => {}
                    Op::NotB(c) => {
                        let c = resolve_val(&val_map, c);
                        let Some(b) = get_bool(f, &known_bool, c) else {
                            prefix_ok = false;
                            break;
                        };
                        known_bool.insert(v, !b);
                    }
                    Op::CmpI(cmp, a, b) => {
                        let a = resolve_val(&val_map, a);
                        let b = resolve_val(&val_map, b);
                        let (Some(ai), Some(bi)) = (get_i32(f, &known_i32, a), get_i32(f, &known_i32, b)) else {
                            prefix_ok = false;
                            break;
                        };
                        known_bool.insert(v, eval_cmp_i32(cmp, ai, bi));
                    }
                    _ => {
                        prefix_ok = false;
                        break;
                    }
                }
            }
            if !prefix_ok {
                break;
            }
            match f.blocks[cur].term {
                Term::Jump(t) if (t as usize) > cur && (t as usize) < orig_nb => {
                    prev = cur;
                    cur = t as usize;
                }
                Term::Branch { cond, t, f: fb } => {
                    let c = resolve_val(&val_map, cond);
                    let Some(b) = get_bool(f, &known_bool, c) else {
                        prefix_ok = false;
                        break;
                    };
                    let nxt = if b { t as usize } else { fb as usize };
                    if nxt <= cur || nxt >= orig_nb {
                        prefix_ok = false;
                        break;
                    }
                    prev = cur;
                    cur = nxt;
                }
                _ => {
                    prefix_ok = false;
                    break;
                }
            }
        }
        let Some((b_hdr, b_pre, b_latch)) = loop_hdr.filter(|_| prefix_ok) else {
            continue;
        };

        // Verify loop header `b_hdr`: single IV phi (`0` or `-1`), `idx < Length(v_phi)`.
        let Some(pre_pi) = f.blocks[b_hdr].preds.iter().position(|&p| p as usize == b_pre) else {
            continue;
        };
        let latch_pi = 1 - pre_pi;
        let mut v_iv_info: Option<(V, i32, V)> = None; // (v_iv, init, v_back)
        let mut hdr_ok = true;
        let mut v_idx_opt: Option<V> = None;
        let mut v_len_opt: Option<V> = None;
        let mut v_cmp_opt: Option<V> = None;
        for &v in &f.blocks[b_hdr].insts {
            match f.insts[v as usize].op {
                Op::Phi(ref ins) => {
                    if v_iv_info.is_some() {
                        hdr_ok = false;
                        break;
                    }
                    let init_v = resolve_val(&val_map, ins[pre_pi]);
                    let Some(init_k) = get_i32(f, &known_i32, init_v) else {
                        hdr_ok = false;
                        break;
                    };
                    if init_k != 0 && init_k != -1 {
                        hdr_ok = false;
                        break;
                    }
                    v_iv_info = Some((v, init_k, ins[latch_pi]));
                    if init_k == 0 {
                        v_idx_opt = Some(v);
                    }
                }
                Op::AddIK(a, 1, _) if v_iv_info.is_some_and(|(iv, init, back)| init == -1 && a == iv && back == v) => {
                    v_idx_opt = Some(v);
                }
                Op::Length { obj, .. } if resolve_val(&val_map, obj) == v_phi => {
                    v_len_opt = Some(v);
                }
                Op::CmpI(Cmp::Lt, a, b)
                    if v_idx_opt == Some(a)
                        && (v_len_opt == Some(b) || get_i32(f, &known_i32, resolve_val(&val_map, b)) == Some(1)) =>
                {
                    v_cmp_opt = Some(v);
                }
                Op::CmpI(Cmp::Gt, a, b)
                    if v_idx_opt == Some(b)
                        && (v_len_opt == Some(a) || get_i32(f, &known_i32, resolve_val(&val_map, a)) == Some(1)) =>
                {
                    v_cmp_opt = Some(v);
                }
                Op::ConstI32(_) | Op::ConstBool(_) | Op::ConstTagged(_) => {}
                _ => {
                    hdr_ok = false;
                    break;
                }
            }
        }
        let (Some((v_iv, init_k, v_back)), Some(v_idx), Some(v_cmp)) = (v_iv_info, v_idx_opt, v_cmp_opt) else {
            continue;
        };
        if !hdr_ok {
            continue;
        }
        let Term::Branch { cond, t, f: fb } = f.blocks[b_hdr].term else {
            continue;
        };
        if cond != v_cmp {
            continue;
        }
        let (b_body, b_exit) = (t as usize, fb as usize);
        if b_body >= orig_nb || b_exit >= orig_nb || f.blocks[b_body].preds != [b_hdr as B] {
            continue;
        }
        // `b_exit` must be a pure return block returning a value dominating `b_alloc`.
        let exit_pure = f.blocks[b_exit].insts.iter().all(|&v| {
            matches!(
                f.insts[v as usize].op,
                Op::ConstI32(_) | Op::ConstF64(_) | Op::ConstBool(_) | Op::ConstTagged(_)
            )
        });
        let Term::Return(r_miss) = f.blocks[b_exit].term else {
            continue;
        };
        let r_miss = resolve_val(&val_map, r_miss);
        if !exit_pure || r_miss == v_phi || r_miss == v_arr || !dom_alloc(f, r_miss, b_alloc) {
            continue;
        }

        // Verify `b_latch` jumps back to `b_hdr` and performs only the IV step (when `init == 0`).
        let Term::Jump(latch_tgt) = f.blocks[b_latch].term else {
            continue;
        };
        if latch_tgt as usize != b_hdr {
            continue;
        }
        let latch_ok = if init_k == -1 {
            f.blocks[b_latch].insts.is_empty()
        } else {
            f.blocks[b_latch].insts.len() == 1
                && f.blocks[b_latch].insts[0] == v_back
                && matches!(f.insts[v_back as usize].op, Op::AddIK(a, 1, _) if a == v_iv)
        };
        if !latch_ok {
            continue;
        }

        // Verify `b_body` matches `arr.includes(v_phi[v_idx])` or `arr.indexOf(v_phi[v_idx]) !== -1`.
        let mut body_ok = true;
        let mut v_prop_opt: Option<(V, V, bool)> = None; // (v_prop, v_recv, is_includes)
        let mut v_get_opt: Option<V> = None;
        let mut v_call_opt: Option<(V, V, bool)> = None; // (v_call, v_recv, is_includes)
        let mut v_cond_opt: Option<(V, bool)> = None; // (cond_v, invert_branch)
        for &v in &f.blocks[b_body].insts {
            match f.insts[v as usize].op {
                Op::CallOut {
                    lane: CallLane::Prop { obj_v, arr_slot_ptr, .. },
                    ..
                } if arr_slot_ptr != 0 && v_prop_opt.is_none() && v_call_opt.is_none() => {
                    let is_inc = if has_inc && arr_slot_ptr == inc_slot {
                        Some(true)
                    } else if has_idx && arr_slot_ptr == idx_slot {
                        Some(false)
                    } else {
                        None
                    };
                    if let Some(is_inc) = is_inc {
                        v_prop_opt = Some((v, resolve_val(&val_map, obj_v), is_inc));
                    } else {
                        body_ok = false;
                        break;
                    }
                }
                Op::GetIndex { obj, key, .. }
                    if resolve_val(&val_map, obj) == v_phi && key == v_idx && v_get_opt.is_none() =>
                {
                    v_get_opt = Some(v);
                }
                Op::CallOut {
                    argc: 1,
                    lane:
                        CallLane::Plain {
                            callee_v,
                            this_v: Some(tv),
                            args_v: [Some(a0), ..],
                            ..
                        },
                    ..
                } if v_call_opt.is_none() => {
                    let Some((vp, recv, is_inc)) = v_prop_opt else {
                        body_ok = false;
                        break;
                    };
                    if callee_v == vp && resolve_val(&val_map, tv) == recv && v_get_opt == Some(a0) {
                        v_call_opt = Some((v, recv, is_inc));
                    } else {
                        body_ok = false;
                        break;
                    }
                }
                // A standalone property read before a direct method call
                // could invoke an unrelated getter. Only a split call above
                // can consume a preceding property read.
                Op::CallOut {
                    argc: 1,
                    lane:
                        CallLane::Method {
                            obj_v,
                            args_v: [Some(a0), ..],
                            intr: Some(m),
                            ..
                        },
                    ..
                } if v_prop_opt.is_none() && v_call_opt.is_none() && v_get_opt == Some(a0) => {
                    let is_inc = match m {
                        MethodIntr::IndexOf if has_idx => Some(false),
                        MethodIntr::StrArrBuiltin(p) => match ((p >> 16) & 0xff) as u8 {
                            3 if has_idx => Some(false),
                            4 if has_inc => Some(true),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(is_inc) = is_inc {
                        v_call_opt = Some((v, resolve_val(&val_map, obj_v), is_inc));
                    } else {
                        body_ok = false;
                        break;
                    }
                }
                Op::TaggedTruthy(x)
                    if v_call_opt.is_some_and(|(vc, _, is_inc)| is_inc && vc == x) && v_cond_opt.is_none() =>
                {
                    v_cond_opt = Some((v, false));
                }
                Op::StrictEqBits(eq, x, bits)
                    if v_call_opt.is_some_and(|(vc, _, is_inc)| !is_inc && vc == x)
                        && bits == Value::int(-1).bits()
                        && v_cond_opt.is_none() =>
                {
                    v_cond_opt = Some((v, eq));
                }
                Op::NotB(c) if v_cond_opt.is_some_and(|(cv, _)| cv == c) => {
                    let (_, inv) = v_cond_opt.expect("checked");
                    v_cond_opt = Some((v, !inv));
                }
                Op::ConstI32(_) | Op::ConstBool(_) | Op::ConstTagged(_) => {}
                _ => {
                    body_ok = false;
                    break;
                }
            }
        }
        let (Some((_, v_recv, is_includes)), Some((v_body_cond, invert))) = (v_call_opt, v_cond_opt) else {
            continue;
        };
        if !body_ok
            || v_recv == v_phi
            || v_recv == v_arr
            || f.insts[v_recv as usize].rep != Rep::Tagged
            || !dom_alloc(f, v_recv, b_alloc)
        {
            continue;
        }
        let Term::Branch { cond: bcond, t: bt, f: bf } = f.blocks[b_body].term else {
            continue;
        };
        if bcond != v_body_cond {
            continue;
        }
        let (b_hit, b_cont) = if invert {
            (bf as usize, bt as usize)
        } else {
            (bt as usize, bf as usize)
        };
        if b_cont != b_latch || b_hit >= orig_nb {
            continue;
        }
        let hit_pure = f.blocks[b_hit].insts.iter().all(|&v| {
            matches!(
                f.insts[v as usize].op,
                Op::ConstI32(_) | Op::ConstF64(_) | Op::ConstBool(_) | Op::ConstTagged(_)
            )
        });
        let Term::Return(r_hit) = f.blocks[b_hit].term else {
            continue;
        };
        let r_hit = resolve_val(&val_map, r_hit);
        if !hit_pure || r_hit == v_phi || r_hit == v_arr || !dom_alloc(f, r_hit, b_alloc) {
            continue;
        }

        // Rewrite `b_alloc` into a speculative zero-alloc `TryArrSearch` probe:
        // - hit  -> `b_fast_hit` (returns directly with zero allocation)
        // - miss -> `b_fb` (original `NewArrayLit` -> `b_merge`, 100% exact fallback)
        let b_fb = f.blocks.len() as B;
        f.insts[v_arr as usize].block = b_fb;
        f.blocks.push(Block {
            insts: vec![v_arr],
            term: Term::Jump(b_merge as B),
            preds: vec![b_alloc as B],
            entry_state: None,
        });
        f.blocks[b_merge].preds[pred_idx] = b_fb;

        let v_res = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::TryArrSearch {
                arr: v_recv,
                needle: v_elem,
                is_includes,
                any: false,
            },
            rep: Rep::Tagged,
            fs: None,
            block: b_alloc as B,
        });
        let v_miss = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::StrictEqBits(true, v_res, Value::UNINITIALIZED.bits()),
            rep: Rep::Bool,
            fs: None,
            block: b_alloc as B,
        });

        let b_fast_hit = f.blocks.len() as B;
        let direct_bool_ret = is_includes
            && matches!(f.insts[r_hit as usize].op, Op::ConstTagged(b) if b == Value::TRUE.bits())
            && matches!(f.insts[r_miss as usize].op, Op::ConstTagged(b) if b == Value::FALSE.bits());
        if direct_bool_ret {
            f.blocks.push(Block {
                insts: Vec::new(),
                term: Term::Return(v_res),
                preds: vec![b_alloc as B],
                entry_state: None,
            });
        } else {
            let v_hit_cond = f.insts.len() as V;
            f.insts.push(Inst {
                op: if is_includes {
                    Op::StrictEqBits(true, v_res, Value::TRUE.bits())
                } else {
                    Op::StrictEqBits(false, v_res, Value::int(-1).bits())
                },
                rep: Rep::Bool,
                fs: None,
                block: b_fast_hit,
            });
            let b_ret_hit = b_fast_hit + 1;
            let b_ret_miss = b_fast_hit + 2;
            f.blocks.push(Block {
                insts: vec![v_hit_cond],
                term: Term::Branch {
                    cond: v_hit_cond,
                    t: b_ret_hit,
                    f: b_ret_miss,
                },
                preds: vec![b_alloc as B],
                entry_state: None,
            });
            f.blocks.push(Block {
                insts: Vec::new(),
                term: Term::Return(r_hit),
                preds: vec![b_fast_hit],
                entry_state: None,
            });
            f.blocks.push(Block {
                insts: Vec::new(),
                term: Term::Return(r_miss),
                preds: vec![b_fast_hit],
                entry_state: None,
            });
        }

        f.blocks[b_alloc].insts = vec![v_res, v_miss];
        f.blocks[b_alloc].term = Term::Branch {
            cond: v_miss,
            t: b_fb,
            f: b_fast_hit,
        };
        changed = true;

        // The actual array arm can also skip the entire membership loop.
        // Probe at its preheader, *after* the original empty checks. The
        // singleton analysis above can substitute phis and assume length 1,
        // neither of which is valid here. Require the actual length bound,
        // constant initial index, and no such substitutions.
        if direct_bool_ret
            && super::opt_arr_intersect_enabled()
            && val_map.is_empty()
            && f.insts[v_phi as usize].rep == Rep::Tagged
            && matches!(f.blocks[b_pre].term, Term::Jump(t) if t as usize == b_hdr)
            && matches!(&f.insts[v_iv as usize].op, Op::Phi(ins)
                if matches!(f.insts[ins[pre_pi] as usize].op, Op::ConstI32(k) if k == init_k))
            && matches!(f.insts[v_cmp as usize].op,
                Op::CmpI(Cmp::Lt, _, len) | Op::CmpI(Cmp::Gt, len, _) if Some(len) == v_len_opt)
        {
            let result = f.insts.len() as V;
            f.insts.push(Inst {
                op: Op::TryArrSearch { arr: v_recv, needle: v_phi, is_includes: true, any: true },
                rep: Rep::Tagged,
                fs: None,
                block: b_pre as B,
            });
            let decline = f.insts.len() as V;
            f.insts.push(Inst {
                op: Op::StrictEqBits(true, result, Value::UNINITIALIZED.bits()),
                rep: Rep::Bool,
                fs: None,
                block: b_pre as B,
            });
            let done = f.blocks.len() as B;
            f.blocks.push(Block {
                insts: Vec::new(),
                term: Term::Return(result),
                preds: vec![b_pre as B],
                entry_state: None,
            });
            f.blocks[b_pre].insts.extend([result, decline]);
            f.blocks[b_pre].term = Term::Branch { cond: decline, t: b_hdr as B, f: done };
        }
    }

    if changed {
        rebuild_rpo(f);
    }
}

/// Step 27B (`ZIPP_NO_OPT_STACK_LIT_SROA`): scalarize non-escaping local LIFO
/// stack arrays whose elements are all homogeneous fixed-shape `Op::Literal`s
/// (`1 <= count <= 4`, non-DICT, no element keys) into flat stride-`count`
/// interleaved `HeapObj::Array`s (`[f0, f1, f0, f1, ...]`).
///
/// The array retains its exact `heap_index` in the register window so GC traces
/// every stored element without extra root machinery. Any Tier O bail exit
/// expands live flat arrays back into finalized objects in place via
/// `jit_opt_materialize_obj_stack` (`Func::virt_obj_stacks`).
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) fn scalarize_stack_lits(f: &mut Func) {
    use super::build::MethodIntr;
    if !crate::heap::ready_objects_enabled()
        || !crate::bytecode::plan_borrow_enabled()
        || crate::heap::array_layout().is_none()
    {
        return;
    }
    let Some(heap) = f.heap else {
        return;
    };
    if heap.arr_proto_ver == u32::MAX
        || heap.push_intrinsic_bits == 0
        || heap.pop_intrinsic_bits == 0
    {
        return;
    }
    let Some(push_idx) = super::super::emit_misc::arr_proto_fast_index("push") else {
        return;
    };
    let Some(pop_idx) = super::super::emit_misc::arr_proto_fast_index("pop") else {
        return;
    };
    let push_slot_ptr = heap.arr_proto_slot_ptrs[push_idx];
    let pop_slot_ptr = heap.arr_proto_slot_ptrs[pop_idx];
    if push_slot_ptr == 0 || pop_slot_ptr == 0 {
        return;
    }
    // Fast early-out before allocating `op_uses`/`fs_refs` vectors (~99.8% of Tier-O bodies).
    let has_arr_lit = f
        .insts
        .iter()
        .any(|i| matches!(i.op, Op::NewArrayLit { .. }));
    let has_pop = has_arr_lit
        && f.insts.iter().any(|i| {
            matches!(
                i.op,
                Op::CallOut {
                    lane: CallLane::Method {
                        intr: Some(MethodIntr::Pop),
                        ..
                    },
                    ..
                }
            )
        });
    if !has_pop {
        return;
    }

    let n_vals = f.insts.len();
    // Collect exact non-FrameState uses (`v -> Vec<(block, pos, user_v_or_none_for_term)>`)
    // and FrameState references (`v -> Vec<fs_id>`).
    let mut op_uses: Vec<Vec<(usize, usize, Option<V>)>> = vec![Vec::new(); n_vals];
    let mut fs_refs: Vec<Vec<u32>> = vec![Vec::new(); n_vals];
    for (bi, b) in f.blocks.iter().enumerate() {
        for (pos, &v) in b.insts.iter().enumerate() {
            f.insts[v as usize].op.for_each_operand(|u| {
                if (u as usize) < n_vals {
                    op_uses[u as usize].push((bi, pos, Some(v)));
                }
            });
            if let Op::Phi(ref ins) = f.insts[v as usize].op {
                for &u in ins {
                    if (u as usize) < n_vals {
                        op_uses[u as usize].push((bi, pos, Some(v)));
                    }
                }
            }
        }
        let tpos = b.insts.len();
        match b.term {
            Term::Branch { cond, .. } if (cond as usize) < n_vals => {
                op_uses[cond as usize].push((bi, tpos, None));
            }
            Term::Switch { val, .. } if (val as usize) < n_vals => {
                op_uses[val as usize].push((bi, tpos, None));
            }
            Term::Return(rv) if (rv as usize) < n_vals => {
                op_uses[rv as usize].push((bi, tpos, None));
            }
            _ => {}
        }
    }
    let mut fs_user_count = vec![0u32; f.states.len()];
    for b in &f.blocks {
        for &v in &b.insts {
            if let Some(s) = f.insts[v as usize].fs {
                fs_user_count[s as usize] += 1;
            }
        }
    }
    for (sid, st) in f.states.iter().enumerate() {
        if fs_user_count[sid] == 0 {
            continue;
        }
        st.for_each_val(|u| {
            if (u as usize) < n_vals {
                fs_refs[u as usize].push(sid as u32);
            }
        });
    }

    let is_zero_i32 = |insts: &[Inst], v: V| -> bool {
        matches!(insts.get(v as usize).map(|i| &i.op), Some(Op::ConstI32(0)))
    };

    let plan_ok = |plan_ptr: u64, count: u16| -> bool {
        if plan_ptr == 0 || count == 0 || count > 4 {
            return false;
        }
        // SAFETY: `plan_ptr` comes from `FuncProto::static_key_plans`, which outlives `Func`.
        let plan = unsafe { &*(plan_ptr as usize as *const crate::bytecode::StaticKeyPlan) };
        plan.runtime_valid() && plan.len() == count as usize && !plan.has_element_key()
    };

    struct PopSite {
        v_pop: V,
        v_sv: V,
        loads: Vec<V>,
    }
    struct PushSite {
        v_prop: Option<V>,
        v_lit: V,
        v_push: V,
        plan_ptr: u64,
        vals: Vec<V>,
        arg_reg: u16,
    }
    struct Plan {
        v_arr: V,
        init_fs: u32,
        init_lits: Vec<V>,
        init_flat_vals: Vec<V>,
        shape: u32,
        count: u16,
        plan_ptr: u64,
        pops: Vec<PopSite>,
        pushes: Vec<PushSite>,
    }

    let mut plans: Vec<Plan> = Vec::new();
    let mut claimed_vals: FxHashSet<V> = FxHashSet::default();

    for b in &f.blocks {
        for (pos, &v_arr) in b.insts.iter().enumerate() {
            let init_vals = match f.insts[v_arr as usize].op {
                Op::NewArrayLit { ref vals, .. } if vals.len() <= 4 => vals.clone(),
                _ => continue,
            };
            let Some(arr_fs) = f.insts[v_arr as usize].fs else {
                continue;
            };
            if op_uses[v_arr as usize].is_empty() {
                continue;
            }
            // Validate initial element literals: contiguous right before `v_arr`.
            let n_init = init_vals.len();
            if pos < n_init {
                continue;
            }
            let mut elem_spec: Option<(u32, u16, u64)> = None;
            let mut init_flat_vals: Vec<V> = Vec::new();
            let mut init_fs_set: FxHashSet<u32> = FxHashSet::default();
            init_fs_set.insert(arr_fs);
            for &v_lit in &init_vals {
                if let Some(lfs) = f.insts[v_lit as usize].fs {
                    init_fs_set.insert(lfs);
                }
            }
            let mut init_ok = true;
            let mut init_fs = arr_fs;
            for (k, &v_lit) in init_vals.iter().enumerate() {
                if b.insts[pos - n_init + k] != v_lit || claimed_vals.contains(&v_lit) {
                    init_ok = false;
                    break;
                }
                let Some(lfs) = f.insts[v_lit as usize].fs else {
                    init_ok = false;
                    break;
                };
                if k == 0 {
                    init_fs = lfs;
                }
                if op_uses[v_lit as usize].len() != 1
                    || op_uses[v_lit as usize][0].2 != Some(v_arr)
                {
                    init_ok = false;
                    break;
                }
                // `v_lit` may only appear in FrameStates of the discarded init sequence itself.
                if fs_refs[v_lit as usize]
                    .iter()
                    .any(|sid| !init_fs_set.contains(sid) || fs_user_count[*sid as usize] > 1)
                {
                    init_ok = false;
                    break;
                }
                match f.insts[v_lit as usize].op {
                    Op::Literal {
                        plan_ptr,
                        shape,
                        count,
                        ref vals,
                        ..
                    } if shape != crate::shape::DICT
                        && plan_ok(plan_ptr, count)
                        && vals.len() == count as usize
                        && vals.iter().all(|&u| f.insts[u as usize].rep != Rep::Raw) =>
                    {
                        match elem_spec {
                            None => elem_spec = Some((shape, count, plan_ptr)),
                            Some((sh, cnt, _)) if sh == shape && cnt == count => {}
                            _ => {
                                init_ok = false;
                                break;
                            }
                        }
                        init_flat_vals.extend_from_slice(vals);
                    }
                    _ => {
                        init_ok = false;
                        break;
                    }
                }
            }
            if !init_ok || init_flat_vals.len() > 16 {
                continue;
            }
            // Reject duplicate init literals or any init_fs referencing an init_lit.
            if n_init > 1 {
                let uniq: FxHashSet<V> = init_vals.iter().copied().collect();
                if uniq.len() != n_init {
                    continue;
                }
            }
            if init_vals.iter().any(|vl| fs_refs[*vl as usize].contains(&init_fs)) {
                continue;
            }
            if f.states[init_fs as usize].has_virtuals() {
                continue;
            }

            // Classify every non-FrameState use of `v_arr`.
            let mut pops: Vec<PopSite> = Vec::new();
            let mut prop_to_push: FxHashMap<V, (usize, usize, u32)> = FxHashMap::default();
            let mut raw_pushes: Vec<(usize, usize, V)> = Vec::new();
            let mut all_ok = true;

            for &(ubi, upos, uopt) in &op_uses[v_arr as usize] {
                let Some(uv) = uopt else {
                    all_ok = false;
                    break;
                };
                if claimed_vals.contains(&uv) {
                    all_ok = false;
                    break;
                }
                match f.insts[uv as usize].op {
                    Op::Length {
                        obj,
                        pure_deopt: true,
                        ..
                    } if obj == v_arr => {
                        if !fs_refs[uv as usize].is_empty() {
                            all_ok = false;
                            break;
                        }
                        for &(_, _, lu_opt) in &op_uses[uv as usize] {
                            let Some(lu) = lu_opt else {
                                all_ok = false;
                                break;
                            };
                            let zok = match f.insts[lu as usize].op {
                                Op::CmpI(Cmp::Gt | Cmp::Eq | Cmp::Ne, a, c)
                                    if a == uv && is_zero_i32(&f.insts, c) =>
                                {
                                    true
                                }
                                Op::CmpI(Cmp::Lt | Cmp::Eq | Cmp::Ne, a, c)
                                    if c == uv && is_zero_i32(&f.insts, a) =>
                                {
                                    true
                                }
                                Op::I32Truthy(a) if a == uv => true,
                                _ => false,
                            };
                            if !zok {
                                all_ok = false;
                                break;
                            }
                        }
                    }
                    Op::CallOut {
                        argc: 0,
                        lane:
                            CallLane::Method {
                                obj_v,
                                intr: Some(MethodIntr::Pop),
                                ..
                            },
                        ..
                    } if obj_v == v_arr => {
                        let Some(pop_fs) = f.insts[uv as usize].fs else {
                            all_ok = false;
                            break;
                        };
                        if f.states[pop_fs as usize].has_virtuals() {
                            all_ok = false;
                            break;
                        }
                        // Require unique immediate `ShapeVals` user followed only by `LoadSlot`s.
                        if op_uses[uv as usize].len() != 1 {
                            all_ok = false;
                            break;
                        }
                        let (sv_bi, sv_pos, sv_opt) = op_uses[uv as usize][0];
                        let Some(v_sv) = sv_opt else {
                            all_ok = false;
                            break;
                        };
                        if sv_bi != ubi || sv_pos != upos + 1 || claimed_vals.contains(&v_sv) {
                            all_ok = false;
                            break;
                        }
                        let (sv_shape, sv_fs) = match (&f.insts[v_sv as usize].op, f.insts[v_sv as usize].fs) {
                            (&Op::ShapeVals { obj, shape }, Some(s)) if obj == uv => (shape, s),
                            _ => {
                                all_ok = false;
                                break;
                            }
                        };
                        if let Some((sh, _, _)) = elem_spec {
                            if sh != sv_shape {
                                all_ok = false;
                                break;
                            }
                        }
                        // `uv` (`v_pop`) may only appear in `v_sv`'s discarded FrameState.
                        if fs_refs[uv as usize]
                            .iter()
                            .any(|&sid| sid != sv_fs || fs_user_count[sid as usize] > 1)
                        {
                            all_ok = false;
                            break;
                        }
                        if !fs_refs[v_sv as usize].is_empty() || op_uses[v_sv as usize].is_empty() {
                            all_ok = false;
                            break;
                        }
                        let mut loads: Vec<(usize, V)> = Vec::new();
                        for &(lbi, lpos, lopt) in &op_uses[v_sv as usize] {
                            let Some(lv) = lopt else {
                                all_ok = false;
                                break;
                            };
                            if lbi != ubi || lpos <= sv_pos {
                                all_ok = false;
                                break;
                            }
                            match f.insts[lv as usize].op {
                                Op::LoadSlot { vals, slot } if vals == v_sv && slot < 4 => {
                                    if let Some((_, cnt, _)) = elem_spec {
                                        if slot >= u32::from(cnt) {
                                            all_ok = false;
                                            break;
                                        }
                                    }
                                    loads.push((lpos, lv));
                                }
                                _ => {
                                    all_ok = false;
                                    break;
                                }
                            }
                        }
                        if !all_ok {
                            break;
                        }
                        loads.sort_unstable_by_key(|&(lp, _)| lp);
                        let max_lpos = loads.last().expect("non-empty loads").0;
                        // Require strictly contiguous `LoadSlot`s right after `ShapeVals` so
                        // the returned raw slice pointer dies before any call/alloc/push/pop.
                        for p in (sv_pos + 1)..=max_lpos {
                            let iv = f.blocks[ubi].insts[p];
                            if !matches!(f.insts[iv as usize].op, Op::LoadSlot { vals, .. } if vals == v_sv)
                            {
                                all_ok = false;
                                break;
                            }
                        }
                        if !all_ok {
                            break;
                        }
                        pops.push(PopSite {
                            v_pop: uv,
                            v_sv,
                            loads: loads.into_iter().map(|(_, lv)| lv).collect(),
                        });
                    }
                    Op::CallOut {
                        argc: 0,
                        lane:
                            CallLane::Prop {
                                obj_v,
                                arr_slot_ptr,
                                ..
                            },
                        ..
                    } if obj_v == v_arr && arr_slot_ptr == push_slot_ptr => {
                        let Some(pfs) = f.insts[uv as usize].fs else {
                            all_ok = false;
                            break;
                        };
                        if f.states[pfs as usize].has_virtuals() {
                            all_ok = false;
                            break;
                        }
                        if op_uses[uv as usize].len() != 1 {
                            all_ok = false;
                            break;
                        }
                        prop_to_push.insert(uv, (ubi, upos, 0));
                    }
                    Op::CallOut {
                        argc: 1,
                        lane:
                            CallLane::Plain {
                                this_v: Some(tv),
                                args_v: [Some(_), ..],
                                ..
                            },
                        ..
                    } if tv == v_arr => {
                        raw_pushes.push((ubi, upos, uv));
                    }
                    Op::CallOut {
                        argc: 1,
                        lane:
                            CallLane::Method {
                                obj_v,
                                intr: Some(MethodIntr::Push),
                                args_v: [Some(_), ..],
                                ..
                            },
                        ..
                    } if obj_v == v_arr => {
                        raw_pushes.push((ubi, upos, uv));
                    }
                    _ => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if !all_ok || pops.is_empty() || raw_pushes.is_empty() {
                continue;
            }

            // Validate every push site and verify every `prop_to_push` is matched 1:1.
            let mut matched_props: FxHashSet<V> = FxHashSet::default();
            let mut pushes: Vec<PushSite> = Vec::new();
            for (pbi, ppos, v_push) in raw_pushes {
                if !op_uses[v_push as usize].is_empty() || !fs_refs[v_push as usize].is_empty() {
                    all_ok = false;
                    break;
                }
                let Some(push_fs) = f.insts[v_push as usize].fs else {
                    all_ok = false;
                    break;
                };
                if f.states[push_fs as usize].has_virtuals() {
                    all_ok = false;
                    break;
                }
                let (v_prop, push_ip, arg_reg, v_lit) =
                    match f.insts[v_push as usize].op {
                        Op::CallOut {
                            ip,
                            lane:
                                CallLane::Plain {
                                    callee,
                                    callee_v,
                                    arg_base,
                                    args_v: [Some(vl), ..],
                                    ..
                                },
                            ..
                        } => {
                            let Some(&(pr_bi, pr_pos, _)) = prop_to_push.get(&callee_v) else {
                                all_ok = false;
                                break;
                            };
                            if pr_bi != pbi || pr_pos >= ppos || !matched_props.insert(callee_v) {
                                all_ok = false;
                                break;
                            }
                            // A bail finds `push` where the state puts it.
                            if !f.states[push_fs as usize].regs.contains(&(callee, callee_v)) {
                                all_ok = false;
                                break;
                            }
                            (Some(callee_v), ip, arg_base, vl)
                        }
                        Op::CallOut {
                            ip,
                            lane:
                                CallLane::Method {
                                    arg_base,
                                    args_v: [Some(vl), ..],
                                    ..
                                },
                            ..
                        } => (None, ip, arg_base, vl),
                        _ => {
                            all_ok = false;
                            break;
                        }
                    };
                if ppos == 0
                    || f.states[push_fs as usize].ip != push_ip
                    || f.blocks[pbi].insts[ppos - 1] != v_lit
                    || claimed_vals.contains(&v_lit)
                    || (v_prop.is_none() && f.insts[v_lit as usize].fs.is_none())
                {
                    all_ok = false;
                    break;
                }
                if op_uses[v_lit as usize].len() != 1
                    || op_uses[v_lit as usize][0].2 != Some(v_push)
                {
                    all_ok = false;
                    break;
                }
                if fs_refs[v_lit as usize].iter().any(|&sid| sid != push_fs) {
                    all_ok = false;
                    break;
                }
                // In `push_fs`, `v_lit` may only reside in `arg_reg`.
                if f.states[push_fs as usize]
                    .regs
                    .iter()
                    .any(|&(r, u)| u == v_lit && r != arg_reg)
                {
                    all_ok = false;
                    break;
                }
                match f.insts[v_lit as usize].op {
                    Op::Literal {
                        plan_ptr,
                        shape,
                        count,
                        ref vals,
                        ..
                    } if shape != crate::shape::DICT
                        && plan_ok(plan_ptr, count)
                        && vals.len() == count as usize
                        && vals.iter().all(|&u| f.insts[u as usize].rep != Rep::Raw) =>
                    {
                        match elem_spec {
                            None => elem_spec = Some((shape, count, plan_ptr)),
                            Some((sh, cnt, _)) if sh == shape && cnt == count => {}
                            _ => {
                                all_ok = false;
                                break;
                            }
                        }
                        pushes.push(PushSite {
                            v_prop,
                            v_lit,
                            v_push,
                            plan_ptr,
                            vals: vals.clone(),
                            arg_reg,
                        });
                    }
                    _ => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if !all_ok || matched_props.len() != prop_to_push.len() {
                continue;
            }
            let Some((shape, count, plan_ptr)) = elem_spec else {
                continue;
            };
            // Re-check all pops against the finalized `(shape, count)` (needed when `init_vals` was empty).
            for ps in &pops {
                if !matches!(f.insts[ps.v_sv as usize].op, Op::ShapeVals { shape: sh, .. } if sh == shape) {
                    all_ok = false;
                    break;
                }
                for &lv in &ps.loads {
                    if !matches!(f.insts[lv as usize].op, Op::LoadSlot { slot, .. } if slot < u32::from(count)) {
                        all_ok = false;
                        break;
                    }
                }
                if !all_ok {
                    break;
                }
            }
            if !all_ok {
                continue;
            }
            // Reject if any candidate literal/pop/push references another candidate's values.
            claimed_vals.insert(v_arr);
            for &vl in &init_vals {
                claimed_vals.insert(vl);
            }
            for ps in &pops {
                claimed_vals.insert(ps.v_pop);
                claimed_vals.insert(ps.v_sv);
            }
            for pu in &pushes {
                if let Some(vp) = pu.v_prop {
                    claimed_vals.insert(vp);
                }
                claimed_vals.insert(pu.v_lit);
                claimed_vals.insert(pu.v_push);
            }
            plans.push(Plan {
                v_arr,
                init_fs,
                init_lits: init_vals,
                init_flat_vals,
                shape,
                count,
                plan_ptr,
                pops,
                pushes,
            });
        }
    }

    if plans.is_empty() {
        return;
    }

    let mut const_push_v: Option<V> = None;
    let mut get_const_push = |f: &mut Func| -> V {
        if let Some(cv) = const_push_v {
            return cv;
        }
        let cv = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::ConstTagged(heap.push_intrinsic_bits),
            rep: Rep::Tagged,
            fs: None,
            block: 0,
        });
        f.blocks[0].insts.insert(0, cv);
        const_push_v = Some(cv);
        cv
    };

    let mut dead_insts: FxHashSet<V> = FxHashSet::default();
    let mut fs_replace: FxHashMap<V, V> = FxHashMap::default();
    let mut insert_before: FxHashMap<V, V> = FxHashMap::default();
    let mut stacks: Vec<(V, u16)> = Vec::new();

    for plan in plans {
        let stack_slot = f.virt_obj_stacks.len() as u16;
        stacks.push((plan.v_arr, stack_slot));
        f.virt_obj_stacks.push(super::build::VirtObjStack {
            plan_ptr: plan.plan_ptr,
            shape: plan.shape,
            count: plan.count,
        });
        for vl in plan.init_lits {
            dead_insts.insert(vl);
        }
        f.insts[plan.v_arr as usize].op = Op::NewFlatArray {
            vals: plan.init_flat_vals,
            stack_slot,
        };
        f.insts[plan.v_arr as usize].fs = Some(plan.init_fs);

        for ps in plan.pops {
            f.insts[ps.v_pop as usize].op = Op::ArrPopFlat {
                arr: plan.v_arr,
                count: plan.count as u8,
                slot_ptr: pop_slot_ptr,
                want_bits: heap.pop_intrinsic_bits,
            };
            f.insts[ps.v_pop as usize].rep = Rep::Raw;
            for lv in ps.loads {
                if let Op::LoadSlot { ref mut vals, .. } = f.insts[lv as usize].op {
                    *vals = ps.v_pop;
                }
            }
            dead_insts.insert(ps.v_sv);
        }

        for pu in plan.pushes {
            dead_insts.insert(pu.v_lit);
            let old_pfs = f.insts[pu.v_push as usize].fs.expect("validated push fs");
            let new_pfs = if fs_user_count[old_pfs as usize] > 1 {
                let mut cloned = f.states[old_pfs as usize].clone();
                cloned.regs.retain(|&(_, u)| u != pu.v_lit);
                let sid = f.states.len() as u32;
                f.states.push(cloned);
                fs_user_count.push(1);
                sid
            } else {
                f.states[old_pfs as usize].regs.retain(|&(_, u)| u != pu.v_lit);
                old_pfs
            };
            if let Some(vp) = pu.v_prop {
                f.insts[vp as usize].op = Op::GuardArrPush {
                    slot_ptr: push_slot_ptr,
                    want_bits: heap.push_intrinsic_bits,
                };
                f.insts[vp as usize].rep = Rep::Void;
                let cv = get_const_push(f);
                fs_replace.insert(vp, cv);
            } else {
                if let Some(lit_fs) = f.insts[pu.v_lit as usize].fs {
                    let gv = f.insts.len() as V;
                    let blk = f.insts[pu.v_push as usize].block;
                    f.insts.push(Inst {
                        op: Op::GuardArrPush {
                            slot_ptr: push_slot_ptr,
                            want_bits: heap.push_intrinsic_bits,
                        },
                        rep: Rep::Void,
                        fs: Some(lit_fs),
                        block: blk,
                    });
                    insert_before.insert(pu.v_push, gv);
                }
            }
            f.insts[pu.v_push as usize].op = Op::ArrPushFlat {
                arr: plan.v_arr,
                vals: pu.vals,
                plan_ptr: pu.plan_ptr,
                shape: plan.shape,
                arg_reg: pu.arg_reg,
            };
            f.insts[pu.v_push as usize].rep = Rep::Void;
            f.insts[pu.v_push as usize].fs = Some(new_pfs);
            f.flat_push_states.insert(new_pfs, pu.v_push);
        }
    }

    if !fs_replace.is_empty() {
        for st in &mut f.states {
            st.for_each_val_mut(|u| {
                if let Some(&rep_v) = fs_replace.get(u) {
                    *u = rep_v;
                }
            });
        }
    }

    for b in &mut f.blocks {
        let mut next = Vec::with_capacity(b.insts.len());
        for &v in &b.insts {
            if dead_insts.contains(&v) {
                continue;
            }
            if let Some(&gv) = insert_before.get(&v) {
                next.push(gv);
            }
            next.push(v);
        }
        b.insts = next;
    }
    for (arr, stack_slot) in stacks {
        clear_dead_flat_array(f, arr, stack_slot);
    }
}

/// Clear a flat stack's slot wherever the array dies. A bail expands the
/// array every set slot names, but only a live one is still in the window: the
/// collector may free a dead one and give its heap index to an array of the
/// program's, which the bail would then rewrite.
#[cfg(not(feature = "safe-sandbox"))]
fn clear_dead_flat_array(f: &mut Func, arr: V, stack_slot: u16) {
    // Ordinary operands and frame states are its only readers: the plan
    // above rejects an array a phi or a terminator reads.
    let last_read: Vec<Option<usize>> = f
        .blocks
        .iter()
        .map(|b| {
            b.insts.iter().rposition(|&v| {
                let inst = &f.insts[v as usize];
                let mut read = v == arr;
                inst.op.for_each_operand(|u| read |= u == arr);
                if let Some(s) = inst.fs {
                    f.states[s as usize].for_each_val(|u| read |= u == arr);
                }
                read
            })
        })
        .collect();
    let nb = f.blocks.len();
    let mut live_in = vec![false; nb];
    let mut live_out = vec![false; nb];
    let made_in = |f: &Func, b: usize| f.blocks[b].insts.contains(&arr);
    let mut work: Vec<usize> = (0..nb).filter(|&b| last_read[b].is_some() && !made_in(f, b)).collect();
    while let Some(b) = work.pop() {
        if std::mem::replace(&mut live_in[b], true) {
            continue;
        }
        for &p in &f.blocks[b].preds {
            live_out[p as usize] = true;
            if !made_in(f, p as usize) {
                work.push(p as usize);
            }
        }
    }
    for b in 0..nb {
        let at = match last_read[b] {
            _ if live_out[b] => continue,
            Some(last) => last + 1,
            None if f.blocks[b].preds.iter().any(|&p| live_out[p as usize]) => f.blocks[b]
                .insts
                .iter()
                .position(|&v| !matches!(f.insts[v as usize].op, Op::Phi(_)))
                .unwrap_or(f.blocks[b].insts.len()),
            None => continue,
        };
        let dead = f.insts.len() as V;
        f.insts.push(Inst {
            op: Op::FlatArrayDead { stack_slot },
            rep: Rep::Void,
            fs: None,
            block: b as B,
        });
        f.blocks[b].insts.insert(at, dead);
    }
}

/// Step 29A (`ZIPP_NO_OPT_PURE_FACTORY_MEMO`): redirect non-escaping, call-only
/// 1-arg `Op::CallOut` sites whose target was statically proven to be a pure
/// closure factory (`pure_factory_ips`) to `jit_call_pure_factory_memo`.
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) fn rewrite_pure_factory_calls(
    f: &mut Func,
    pure_factory_ips: &rustc_hash::FxHashSet<usize>,
) {
    use super::build::MethodIntr;
    let cross_helper = crate::vm::jit_call_ic_cross as *const () as u64;
    let memo_helper = crate::vm::jit_call_pure_factory_memo as *const () as u64;
    let mut cands: Vec<V> = Vec::new();
    for b in &f.blocks {
        for &v in &b.insts {
            if let Op::CallOut {
                helper,
                ip,
                argc: 1,
                lane: CallLane::Plain { this: None, .. },
                ..
            } = f.insts[v as usize].op
            {
                if helper == cross_helper && pure_factory_ips.contains(&(ip as usize)) {
                    cands.push(v);
                }
            }
        }
    }
    if cands.is_empty() {
        return;
    }
    let n_vals = f.insts.len();
    let mut uses: Vec<Vec<Option<V>>> = vec![Vec::new(); n_vals];
    for b in &f.blocks {
        for &v in &b.insts {
            f.insts[v as usize].op.for_each_operand(|u| {
                if (u as usize) < n_vals {
                    uses[u as usize].push(Some(v));
                }
            });
            if let Op::Phi(ref ins) = f.insts[v as usize].op {
                for &u in ins {
                    if (u as usize) < n_vals {
                        uses[u as usize].push(Some(v));
                    }
                }
            }
        }
        match b.term {
            Term::Branch { cond, .. } if (cond as usize) < n_vals => {
                uses[cond as usize].push(None);
            }
            Term::Return(rv) if (rv as usize) < n_vals => {
                uses[rv as usize].push(None);
            }
            Term::Switch { val, .. } if (val as usize) < n_vals => {
                uses[val as usize].push(None);
            }
            _ => {}
        }
    }
    for cv in cands {
        let mut work = vec![cv];
        let mut seen = rustc_hash::FxHashSet::default();
        let mut call_only = true;
        while let Some(cur) = work.pop() {
            if !seen.insert(cur) {
                continue;
            }
            for &user in &uses[cur as usize] {
                let Some(uv) = user else {
                    call_only = false;
                    break;
                };
                match f.insts[uv as usize].op {
                    Op::Phi(_) => work.push(uv),
                    Op::CallOut {
                        lane:
                            CallLane::Plain {
                                callee_v,
                                this_v,
                                args_v,
                                ..
                            },
                        ..
                    } if callee_v == cur
                        && this_v != Some(cur)
                        && !args_v.contains(&Some(cur)) => {}
                    Op::CallOut {
                        lane:
                            CallLane::Method {
                                obj_v,
                                args_v,
                                intr: Some(MethodIntr::FnCall(_) | MethodIntr::FnApplyRest(_)),
                                ..
                            },
                        ..
                    } if obj_v == cur && !args_v.contains(&Some(cur)) => {}
                    _ => {
                        call_only = false;
                        break;
                    }
                }
            }
            if !call_only {
                break;
            }
        }
        if call_only {
            if let Op::CallOut {
                ref mut helper,
                ref mut lane,
                ..
            } = f.insts[cv as usize].op
            {
                *helper = memo_helper;
                *lane = CallLane::None;
            }
        }
    }
}

#[cfg(not(feature = "safe-sandbox"))]
env_off_switch! {
    /// Allow a fresh inline arrow as the second argument of replace.
    fn rx_lit_arrow_enabled() = "ZIPP_NO_RX_LIT_ARROW"
}

#[cfg(not(feature = "safe-sandbox"))]
struct SplitSummary {
    subject: V,
    restore: Vec<(u32, u16)>,
}

/// Prove that only the count and final string of a line split are observed.
/// An exit with the array live reconstructs it from the original subject.
/// Never expose the packed result to an ordinary operand or frame write.
#[cfg(not(feature = "safe-sandbox"))]
fn split_summary_plan(
    f: &Func,
    proto: &crate::bytecode::FuncProto,
    bi: usize,
    call: V,
    pattern: u32,
    flags: u32,
) -> Option<SplitSummary> {
    let Op::CallOut {
        argc: 1,
        lane: CallLane::Plain { this_v: Some(subject), args_v: [Some(_), None, None], .. },
        ..
    } = f.insts[call as usize].op else { return None };
    let literal = |slot: u32| {
        let value = *proto.constants.get(slot as usize)?;
        let bit = crate::vm::STRING_CONST_BIT;
        if !value.is_heap() || value.heap_index() & bit == 0 {
            return None;
        }
        proto.string_constants.get((value.heap_index() & !bit) as usize).map(String::as_str)
    };
    if !matches!(literal(pattern)?, r"\r?\n|\r" | r"\r\n|\n|\r")
        || !literal(flags)?.bytes().all(|b| b"gimsuy".contains(&b))
        || !proto.val_capture_regs.is_empty()
        || super::stress_every() != 0
    {
        return None;
    }
    let block = &f.blocks[bi];
    let start = block.insts.iter().position(|&v| v == call)?;
    let mut last = start;
    let mut tail = false;
    let mut restore = Vec::new();
    for (other, blk) in f.blocks.iter().enumerate() {
        if blk.term.succs().any(|to| to as usize <= other)
            || matches!(blk.term, Term::Branch { cond: v, .. } | Term::Switch { val: v, .. }
                | Term::Return(v) if v == call)
            || blk.entry_state.as_ref().is_some_and(|(_, regs)| regs.iter().any(|&(_, v)| v == call))
        {
            return None;
        }
        for (pos, &v) in blk.insts.iter().enumerate() {
            let inst = &f.insts[v as usize];
            if matches!(&inst.op, Op::Phi(inputs) if inputs.contains(&call)) {
                return None;
            }
            let mut reads = false;
            inst.op.for_each_operand(|u| reads |= u == call);
            if reads {
                match inst.op {
                    Op::Length { obj, pure_deopt: true, .. } if obj == call && inst.rep == Rep::I32 => {}
                    Op::GetIndex { obj, key, .. } if obj == call && !tail && inst.rep == Rep::Tagged => {
                        let Op::AddIK(len, -1, _) = f.insts[key as usize].op else { return None };
                        if !matches!(f.insts[len as usize].op, Op::Length { obj, pure_deopt: true, .. }
                            if obj == call)
                        {
                            return None;
                        }
                        tail = true;
                    }
                    _ => return None,
                }
            }
            if let Some(sid) = inst.fs {
                let state = &f.states[sid as usize];
                let mut count = 0;
                state.for_each_val(|u| count += usize::from(u == call));
                if count != 0 {
                    if count != 1 || state.has_virtuals() {
                        return None;
                    }
                    let &(reg, _) = state.regs.iter().find(|&&(_, u)| u == call)?;
                    restore.push((sid, reg));
                    reads = true;
                }
            }
            if reads {
                if other != bi || pos <= start {
                    return None;
                }
                last = pos;
            }
        }
    }
    if !tail {
        return None;
    }
    // The final captured write can bail before committing. The array must
    // already be dead at every subsequent guard, even on a sibling edge.
    for &v in &block.insts[start + 1..=last] {
        match f.insts[v as usize].op {
            Op::Length { obj, .. } | Op::GetIndex { obj, .. } if obj == call => {}
            Op::AddIK(..) | Op::AddI(..) | Op::UpvalGet(_) | Op::TaggedToI32Exact(_) | Op::Box(_) => {}
            Op::UpvalSet(..) if v == block.insts[last] => {}
            _ => return None,
        }
    }
    Some(SplitSummary { subject, restore })
}

/// Elide single-use non-escaping inline `NewRegExp` literals (`/pat/flags`)
/// passed directly as `arg0` to `str.replace`, `str.match` (all exec modes,
/// including `slice_from`), `str.matchAll` (`CountOnly`), or `str.split`
/// (`split_sites`, Step 37A). The fast path borrows a hidden main-realm
/// `HeapObj::RegExp` vehicle from `Vm::regexp_lit_cache`; on decline, either
/// a fresh `RegExp` is materialized lazily via `jit_materialize_regexp_lit`
/// or (`CountOnly`/`Spans`) the guard bails cleanly to `NewRegExp`'s `ip`.
#[cfg(not(feature = "safe-sandbox"))]
pub(crate) fn elide_regexp_literals(
    f: &mut Func,
    proto: &crate::bytecode::FuncProto,
    generic: Option<&FxHashSet<u32>>,
) {
    use crate::bytecode::{Instr, RegExpMethod as R};
    let new_re_helper = crate::vm::jit_new_regexp_ic as *const () as u64;
    let code = &proto.code;
    if code.len() < 3 {
        return;
    }
    let has_any_new_re = f.blocks.iter().any(|b| {
        b.insts.iter().any(|&iv| {
            matches!(
                f.insts[iv as usize].op,
                Op::CallOut {
                    helper,
                    argc: 0,
                    lane: CallLane::None,
                    ..
                } if helper == new_re_helper
            )
        })
    });
    if !has_any_new_re {
        return;
    }

    let mut is_target = vec![false; code.len()];
    for ins in code {
        let t_opt = match *ins {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. }
            | Instr::JumpFinally { target, .. }
            | Instr::PushFinally { target, .. } => Some(target as usize),
            Instr::PushHandler { catch_target, .. } => Some(catch_target as usize),
            _ => None,
        };
        if let Some(t) = t_opt {
            if t < is_target.len() {
                is_target[t] = true;
            }
        }
    }

    let mut use_count = vec![0u32; f.insts.len()];
    for b in &f.blocks {
        for &iv in &b.insts {
            f.insts[iv as usize].op.for_each_operand(|u| {
                if let Some(c) = use_count.get_mut(u as usize) {
                    *c = c.saturating_add(1);
                }
            });
        }
        match b.term {
            Term::Branch { cond: u, .. } | Term::Switch { val: u, .. } | Term::Return(u) => {
                if let Some(c) = use_count.get_mut(u as usize) {
                    *c = c.saturating_add(1);
                }
            }
            Term::Jump(_) | Term::Exit => {}
        }
    }

    struct ElidePlan {
        bi: usize,
        v_re: V,
        v_call: V,
        call_ip: u32,
        lit_packed: u64,
        re_fs: Option<u32>,
        arrow: Option<(V, u32)>,
        split: Option<SplitSummary>,
    }
    let mut plans: Vec<ElidePlan> = Vec::new();
    let mut claimed_calls: rustc_hash::FxHashSet<V> = rustc_hash::FxHashSet::default();

    for (bi, b) in f.blocks.iter().enumerate() {
        for (k, &v_re) in b.insts.iter().enumerate() {
            if use_count[v_re as usize] != 1 {
                continue;
            }
            let inst_re = &f.insts[v_re as usize];
            let Op::CallOut {
                helper,
                ip: ip_re,
                argc: 0,
                lane: CallLane::None,
                ..
            } = inst_re.op
            else {
                continue;
            };
            if helper != new_re_helper || ip_re < 2 {
                continue;
            }
            let Some(s_re) = inst_re.fs else {
                continue;
            };
            let ip_u = ip_re as usize;
            if is_target[ip_u] || is_target[ip_u - 1] {
                continue;
            }
            let (
                Some(&Instr::LoadConst { dst: p_d, idx: pat_c }),
                Some(&Instr::LoadConst { dst: f_d, idx: flg_c }),
                Some(&Instr::NewRegExp {
                    pattern: pt,
                    flags: ft,
                    is_construct: true,
                    ..
                }),
            ) = (code.get(ip_u - 2), code.get(ip_u - 1), code.get(ip_u))
            else {
                continue;
            };
            if p_d != pt
                || f_d != ft
                || pt == ft
                || (pat_c as usize) >= proto.constants.len()
                || (flg_c as usize) >= proto.constants.len()
            {
                continue;
            }
            let Some(lit_packed) = crate::vm::pack_rx_lit(f.func_id, pat_c, flg_c) else {
                continue;
            };

            // A noncapturing arrow can be made by the inline closure lane.
            // Its guard failure must restart at NewRegExp, never at MakeArrow
            // with a missing first argument. Keep the ordinary escape checks.
            let mut arrow = None;
            let mut matched: Option<(V, u32, u16, bool)> = None;
            for &vc in &b.insts[k + 1..] {
                let ic = &f.insts[vc as usize];
                if let Op::MakeClosure { ip, inlined_plan: None, .. } = ic.op {
                    if arrow.is_none()
                        && ip == ip_re + 1
                        && matches!(code.get(ip as usize), Some(Instr::MakeArrow { .. }))
                        && !is_target[ip as usize]
                        && use_count[vc as usize] == 1
                        && rx_lit_arrow_enabled()
                        && super::stress_every() == 0
                        && f.plain_closures.get(&ip).is_some_and(|p| p.upvalues.is_empty())
                        && super::emit::d3_make_closure_ok(f, ip, None)
                    {
                        arrow = Some(vc);
                        continue;
                    }
                }
                let hit = match ic.op {
                    Op::RegExpMethod {
                        op: R::Replace,
                        argc: 2,
                        arg_base,
                        arg0_v: Some(a0),
                        arg1_v: Some(a1),
                        this_ssa,
                        callee_v,
                        ip: call_ip,
                        ..
                    } if a0 == v_re
                        && this_ssa != v_re
                        && callee_v != v_re
                        && a1 != v_re
                        && f.insts[this_ssa as usize].rep == Rep::Tagged
                        && f.insts[callee_v as usize].rep == Rep::Tagged
                        && f.insts[a1 as usize].rep == Rep::Tagged =>
                    {
                        Some((call_ip, arg_base, false))
                    }
                    Op::RegExpMethod {
                        op: R::Match,
                        exec_mode,
                        argc: 1,
                        arg_base,
                        arg0_v: Some(a0),
                        arg1_v,
                        this_ssa,
                        callee_v,
                        ip: call_ip,
                        ..
                    } if a0 == v_re
                        && this_ssa != v_re
                        && callee_v != v_re
                        && arg1_v != Some(v_re)
                        && f.insts[this_ssa as usize].rep == Rep::Tagged
                        && f.insts[callee_v as usize].rep == Rep::Tagged =>
                    {
                        if arg1_v.is_some() {
                            // `slice_from` fusion: `s_call` must already point at
                            // or before `NewRegExp` (`slice`'s IP).
                            ic.fs
                                .filter(|&sc| f.states[sc as usize].ip <= ip_re)
                                .map(|_| (call_ip, arg_base, false))
                        } else {
                            let use_re_fs = matches!(
                                exec_mode,
                                RegExpExecMode::CountOnly | RegExpExecMode::CountNonEmpty | RegExpExecMode::Spans { .. }
                            );
                            Some((call_ip, arg_base, use_re_fs))
                        }
                    }
                    Op::RegExpMethod {
                        op: R::MatchAll,
                        exec_mode: RegExpExecMode::CountOnly,
                        argc: 1,
                        arg_base,
                        arg0_v: Some(a0),
                        this_ssa,
                        callee_v,
                        ip: call_ip,
                        ..
                    } if a0 == v_re
                        && this_ssa != v_re
                        && callee_v != v_re
                        && f.insts[this_ssa as usize].rep == Rep::Tagged
                        && f.insts[callee_v as usize].rep == Rep::Tagged =>
                    {
                        Some((call_ip, arg_base, true))
                    }
                    Op::CallOut {
                        ip: call_ip,
                        argc,
                        lane:
                            CallLane::Plain {
                                callee_v,
                                this_v: Some(tv),
                                arg_base,
                                args_v: [Some(a0), a1_opt, None],
                                ..
                            },
                        ..
                    } if (argc == 1 || argc == 2)
                        && f.split_sites.contains(&call_ip)
                        && a0 == v_re
                        && callee_v != v_re
                        && tv != v_re
                        && a1_opt != Some(v_re)
                        && f.insts[callee_v as usize].rep == Rep::Tagged
                        && f.insts[tv as usize].rep == Rep::Tagged
                        && a1_opt.is_none_or(|a1| {
                            matches!(f.insts[a1 as usize].rep, Rep::Tagged | Rep::I32)
                        }) =>
                    {
                        Some((call_ip, arg_base, false))
                    }
                    _ => None,
                };
                if let Some((call_ip, arg_base, use_re_fs)) = hit {
                    matched = Some((vc, call_ip, arg_base, use_re_fs));
                    break;
                }
                // Only skip strictly pure, non-deopting, non-mutating ops
                // between `NewRegExp` and its consumer.
                let pure_skip = ic.fs.is_none()
                    && matches!(
                        ic.op,
                        Op::ConstI32(_)
                            | Op::ConstF64(_)
                            | Op::ConstBool(_)
                            | Op::ConstTagged(_)
                            | Op::Param(_)
                            | Op::I32ToF64(_)
                            | Op::Box(_)
                            | Op::UpvalGet(_)
                    );
                if !pure_skip {
                    break;
                }
            }
            let Some((v_call, call_ip, arg_base, use_re_fs)) = matched else {
                continue;
            };
            if let Some(cb) = arrow {
                if call_ip != ip_re + 2
                    || is_target.get(call_ip as usize) != Some(&false)
                    || !matches!(
                        f.insts[v_call as usize].op,
                        Op::RegExpMethod {
                            op: R::Replace, exec_mode: RegExpExecMode::Normal,
                            arg1_v: Some(a1), ..
                        } if a1 == cb
                    )
                {
                    continue;
                }
            }
            if claimed_calls.contains(&v_call) {
                continue;
            }
            let Some(s_call) = f.insts[v_call as usize].fs else {
                continue;
            };
            let split = if f.split_sites.contains(&call_ip) && call_ip == ip_re + 1
                && !generic.is_some_and(|g| g.contains(&call_ip) || g.contains(&super::build::ALL_SITES))
                && crate::vm::split_summary_enabled()
            {
                split_summary_plan(f, proto, bi, v_call, pat_c, flg_c)
            } else {
                None
            };
            let use_re_fs = use_re_fs || split.is_some();
            // A forced deopt runs before the call's slow path can materialize
            // the literal. Keep it live if the interpreter would resume after
            // NewRegExp with the elided argument still set to undefined.
            if !use_re_fs && f.states[s_call as usize].ip > ip_re && super::stress_every() != 0 {
                continue;
            }
            if use_re_fs || arrow.is_some() {
                if f.states[s_re as usize].ip != ip_re {
                    continue;
                }
                let mut in_re_fs = false;
                f.states[s_re as usize].for_each_val(|u| {
                    if u == v_re {
                        in_re_fs = true;
                    }
                });
                if in_re_fs {
                    continue;
                }
            }

            // Ensure `v_re` never escapes into any `entry_state` or any live
            // `FrameState` other than `(arg_base, v_re)` in `v_call`'s own
            // `FrameState` `s_call`.
            let mut escapes = false;
            'fs_check: for blk in &f.blocks {
                if let Some((_, ref regs)) = blk.entry_state {
                    if regs.iter().any(|&(_, u)| u == v_re) {
                        escapes = true;
                        break 'fs_check;
                    }
                }
                for &iv in &blk.insts {
                    let Some(sid) = f.insts[iv as usize].fs else {
                        continue;
                    };
                    if Some(iv) == arrow {
                        // This one state is replaced by the verified pre-literal state.
                        continue;
                    }
                    let st = &f.states[sid as usize];
                    if iv == v_call && sid == s_call {
                        if st.regs.iter().any(|&(r, u)| u == v_re && r != arg_base)
                            || st.virt_cells.iter().any(|&(_, u)| u == v_re)
                            || st
                                .virt_closures
                                .iter()
                                .any(|(_, _, caps)| caps.iter().any(|&(_, u)| u == v_re))
                            || st.virt_objs.iter().any(|o| o.vals.contains(&v_re))
                        {
                            escapes = true;
                            break 'fs_check;
                        }
                    } else {
                        st.for_each_val(|u| {
                            if u == v_re {
                                escapes = true;
                            }
                        });
                        if escapes {
                            break 'fs_check;
                        }
                    }
                }
            }
            if escapes {
                continue;
            }

            claimed_calls.insert(v_call);
            plans.push(ElidePlan {
                bi,
                v_re,
                v_call,
                call_ip,
                lit_packed,
                re_fs: use_re_fs.then_some(s_re),
                arrow: arrow.map(|v| (v, s_re)),
                split,
            });
        }
    }

    for p in plans {
        if let Some(split) = p.split {
            f.split_summary.insert(p.v_call);
            for (sid, reg) in split.restore {
                for (r, value) in &mut f.states[sid as usize].regs {
                    if *r == reg {
                        *value = split.subject;
                    }
                }
                f.split_materialize.insert(sid, reg);
            }
        }
        if let Some((cb, s_re)) = p.arrow {
            // Use the same no-helper allocation and pre-effect bail as an
            // inlined callback. The normal call fallback materializes a fresh
            // RegExp and passes this exact closure to any observable method.
            let make = &mut f.insts[cb as usize];
            if let Op::MakeClosure { ip, ref mut inlined_plan, .. } = make.op {
                *inlined_plan = Some(f.inlined_closures.len() as u32);
                f.inlined_closures.push(f.plain_closures[&ip].clone());
                make.fs = Some(s_re);
            }
        }
        if let Some(s_re) = p.re_fs {
            let mut cloned = f.states[s_re as usize].clone();
            cloned.why = p.call_ip;
            let new_sid = f.states.len() as u32;
            f.states.push(cloned);
            f.insts[p.v_call as usize].fs = Some(new_sid);
        }
        f.insts[p.v_re as usize].op = Op::ConstTagged(crate::value::Value::UNDEFINED.bits());
        f.insts[p.v_re as usize].fs = None;
        f.blocks[p.bi].insts.retain(|&iv| iv != p.v_re);
        f.rx_lit_arg0.insert(p.v_call, p.lit_packed);
        f.rx_lit_ips.insert(p.call_ip);
    }
}

/// Normalize `Op::CmpI` into either `(x, true, lo)` meaning `x >= lo` or
/// `(x, false, hi)` meaning `x <= hi` when one operand is `Op::ConstI32`.
fn norm_i32_bound(f: &Func, v: V) -> Option<(V, bool, i32)> {
    let Op::CmpI(cmp, a, b) = f.insts[v as usize].op else {
        return None;
    };
    let k_b = match f.insts[b as usize].op {
        Op::ConstI32(k) => Some(k),
        _ => None,
    };
    let k_a = match f.insts[a as usize].op {
        Op::ConstI32(k) => Some(k),
        _ => None,
    };
    if let Some(k) = k_b {
        return match cmp {
            Cmp::Ge => Some((a, true, k)),
            Cmp::Gt => k.checked_add(1).map(|lo| (a, true, lo)),
            Cmp::Le => Some((a, false, k)),
            Cmp::Lt => k.checked_sub(1).map(|hi| (a, false, hi)),
            _ => None,
        };
    }
    if let Some(k) = k_a {
        return match cmp {
            Cmp::Le => Some((b, true, k)),
            Cmp::Lt => k.checked_add(1).map(|lo| (b, true, lo)),
            Cmp::Ge => Some((b, false, k)),
            Cmp::Gt => k.checked_sub(1).map(|hi| (b, false, hi)),
            _ => None,
        };
    }
    None
}

/// Make `f`, the body of a function that iterations call as an iterator's
/// `next`, give them each step without its result object: where it returns
/// the literal `{value, done}` it returns the value, and `Op::IterDone` tells
/// the caller of `done`. Nothing else can see such a literal, and no code runs
/// when its two own data properties are read. Another result is returned as
/// it is (`ITER_RAW`). Whether `f` returns such a literal at all.
pub(super) fn iter_results(f: &mut Func) -> bool {
    use crate::codegen::ITER_RAW;
    // A block that only returns the phi of its predecessors' results
    // (`return c ? {...} : {...}`): each returns its own.
    let mut b = 0;
    while b < f.blocks.len() {
        let inputs = match (&f.blocks[b].term, f.blocks[b].insts.as_slice()) {
            (&Term::Return(v), &[only]) if v == only && !f.blocks[b].preds.is_empty() => match &f.insts[v as usize].op {
                Op::Phi(inputs) if inputs.len() == f.blocks[b].preds.len() => inputs.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let jump_here = |p: &B| matches!(f.blocks[*p as usize].term, Term::Jump(t) if t as usize == b);
        if inputs.is_empty() || !f.blocks[b].preds.iter().all(jump_here) {
            b += 1;
            continue;
        }
        let preds = std::mem::take(&mut f.blocks[b].preds);
        for (p, v) in preds.into_iter().zip(inputs) {
            f.blocks[p as usize].term = Term::Return(v);
        }
        f.blocks[b].insts.clear();
        f.blocks[b].term = Term::Exit;
        // An earlier block may return only a phi now.
        b = 0;
    }
    let uses = count_ssa_and_fs_uses(f);
    let mut any = false;
    for b in 0..f.blocks.len() {
        let Term::Return(result) = f.blocks[b].term else { continue };
        let add = |f: &mut Func, op: Op, rep: Rep| -> V {
            let v = f.insts.len() as V;
            f.insts.push(Inst { op, rep, fs: None, block: b as B });
            f.blocks[b].insts.push(v);
            v
        };
        let step = (uses[result as usize] == 1).then(|| iter_literal(f, b, result)).flatten();
        let Some((value, done)) = step else {
            let raw = add(f, Op::ConstI32(i32::from(ITER_RAW)), Rep::I32);
            add(f, Op::IterDone(raw), Rep::Void);
            continue;
        };
        any = true;
        f.blocks[b].insts.retain(|&v| v != result);
        let done = match done {
            Ok(v) => v,
            Err(k) => add(f, Op::ConstBool(k), Rep::Bool),
        };
        let value = match value {
            Some(v) if f.insts[v as usize].rep == Rep::Tagged => v,
            Some(v) => add(f, Op::Box(v), Rep::Tagged),
            None => add(f, Op::ConstTagged(Value::UNDEFINED.bits()), Rep::Tagged),
        };
        add(f, Op::IterDone(done), Rep::Void);
        f.blocks[b].term = Term::Return(value);
    }
    f.iter_result = any;
    any
}

/// The value and the `done` (a Bool, or known) of `v`, if it is a literal
/// `{value, done}` that block `b` makes. One without a `value` is read only
/// when `done` is false.
fn iter_literal(f: &Func, b: usize, v: V) -> Option<(Option<V>, Result<V, bool>)> {
    let Op::Literal { plan_ptr, vals, .. } = &f.insts[v as usize].op else { return None };
    if !f.blocks[b].insts.contains(&v) {
        return None;
    }
    // SAFETY: a literal's plan belongs to the bytecode, which outlives its bodies.
    let plan = unsafe { &*(*plan_ptr as *const crate::bytecode::StaticKeyPlan) };
    let (mut value, mut done) = (None, None);
    for (key, &v) in plan.keys().iter().zip(vals) {
        match key.as_str() {
            "value" => value = Some(v),
            "done" => done = Some(v),
            _ => return None,
        }
    }
    let done = done?;
    let done = match f.insts[done as usize].op {
        Op::ConstBool(k) => Err(k),
        Op::ConstTagged(bits) if bits == Value::TRUE.bits() => Err(true),
        Op::ConstTagged(bits) if bits == Value::FALSE.bits() => Err(false),
        Op::Box(c) if f.insts[c as usize].rep == Rep::Bool => Ok(c),
        _ if f.insts[done as usize].rep == Rep::Bool => Ok(done),
        _ => return None,
    };
    (value.is_some() || done == Err(true)).then_some((value, done))
}

fn count_ssa_and_fs_uses(f: &Func) -> Vec<u32> {
    let mut uses = vec![0u32; f.insts.len()];
    for b in &f.blocks {
        if let Some((_, ref regs)) = b.entry_state {
            for &(_, u) in regs {
                if let Some(c) = uses.get_mut(u as usize) {
                    *c = c.saturating_add(1);
                }
            }
        }
        for &iv in &b.insts {
            let inst = &f.insts[iv as usize];
            // for_each_operand excludes phi inputs, which are read on the
            // predecessor edges. A comparison feeding a phi is still live.
            if let Op::Phi(ins) = &inst.op {
                for &u in ins {
                    uses[u as usize] = uses[u as usize].saturating_add(1);
                }
            }
            inst.op.for_each_operand(|u| {
                if let Some(c) = uses.get_mut(u as usize) {
                    *c = c.saturating_add(1);
                }
            });
            if let Some(sid) = inst.fs {
                f.states[sid as usize].for_each_val(|u| {
                    if let Some(c) = uses.get_mut(u as usize) {
                        *c = c.saturating_add(1);
                    }
                });
            }
        }
        match b.term {
            Term::Branch { cond: u, .. } | Term::Switch { val: u, .. } | Term::Return(u) => {
                if let Some(c) = uses.get_mut(u as usize) {
                    *c = c.saturating_add(1);
                }
            }
            Term::Jump(_) | Term::Exit => {}
        }
    }
    uses
}

/// Fold signed integer range diamonds (`x >= lo && x <= hi` -> `Op::InRangeI(x, lo, hi)`)
/// and prepend a single bounding-box guard `Op::InRangeI(x, min_lo, max_hi)` ahead of
/// chains of `>= 3` OR-ed ranges outside ASCII (`min_lo > 127 || max_hi < 0`, Step 38A).
pub(crate) fn fold_int_ranges(f: &mut Func) {
    let nb = f.blocks.len();
    if nb < 3 {
        return;
    }
    let uses = count_ssa_and_fs_uses(f);
    let mut folded_any = false;
    // Pass 1: fuse 2-block `(x >= lo && x <= hi)` (or `(x <= hi && x >= lo)`) diamonds.
    for bi in 0..nb {
        let Term::Branch {
            cond: c1,
            t: b_mid,
            f: b_miss,
        } = f.blocks[bi].term
        else {
            continue;
        };
        let (mi, miss_i) = (b_mid as usize, b_miss as usize);
        if mi == bi || mi == miss_i || uses[c1 as usize] != 1 {
            continue;
        }
        let Some((x1, is_lo1, k1)) = norm_i32_bound(f, c1) else {
            continue;
        };
        if f.blocks[mi].preds.as_slice() != [bi as u32]
            || f.blocks[mi].entry_state.is_some()
            || f.blocks[mi].insts.len() != 1
        {
            continue;
        }
        let c2 = f.blocks[mi].insts[0];
        if uses[c2 as usize] != 1 {
            continue;
        }
        let Some((x2, is_lo2, k2)) = norm_i32_bound(f, c2) else {
            continue;
        };
        if x1 != x2 || is_lo1 == is_lo2 || f.insts[x1 as usize].rep != Rep::I32 {
            continue;
        }
        let (lo, hi) = if is_lo1 { (k1, k2) } else { (k2, k1) };
        if lo > hi {
            continue;
        }
        // An inlined predicate can return the short-circuit boolean itself:
        //   branch c1 ? mid : join    mid: c2; jump join
        //   join: phi(false, c2)
        // Keep the phi's SSA id for all its consumers. Only remove the two
        // pure comparisons, never a conversion, guard or other effect.
        if let Term::Jump(to) = f.blocks[mi].term {
            let join = &f.blocks[miss_i];
            if to != b_miss || !(bi < mi && mi < miss_i)
                || join.entry_state.is_some() || join.preds.len() != 2
                || f.blocks[bi].insts.last() != Some(&c1)
                || f.insts[c1 as usize].fs.is_some() || f.insts[c2 as usize].fs.is_some()
            {
                continue;
            }
            let &[phi] = join.insts.as_slice() else { continue };
            let inst = &f.insts[phi as usize];
            let Op::Phi(ins) = &inst.op else { continue };
            let Some(skip) = join.preds.iter().position(|&p| p == bi as B) else { continue };
            if join.preds[1 - skip] != b_mid || inst.rep != Rep::Bool || inst.fs.is_some()
                || ins.len() != 2 || ins[1 - skip] != c2
                || !matches!(f.insts[ins[skip] as usize].op, Op::ConstBool(false))
            {
                continue;
            }
            f.insts[phi as usize].op = Op::InRangeI(x1, lo, hi);
            f.blocks[bi].insts.pop();
            f.blocks[bi].term = Term::Jump(b_miss);
            f.blocks[miss_i].preds.remove(1 - skip);
            f.blocks[mi].preds.clear();
            f.blocks[mi].insts.clear();
            f.blocks[mi].term = Term::Exit;
            folded_any = true;
            continue;
        }
        let Term::Branch {
            cond: c2_term,
            t: b_hit,
            f: b_miss2,
        } = f.blocks[mi].term
        else {
            continue;
        };
        let hit_i = b_hit as usize;
        if c2_term != c2 || b_miss2 != b_miss || hit_i == mi || hit_i == miss_i {
            continue;
        }
        if f.blocks[hit_i].preds.contains(&(bi as u32)) {
            continue;
        }
        let Some(p_bi_in_miss) = f.blocks[miss_i].preds.iter().position(|&p| p == bi as u32) else {
            continue;
        };
        let Some(p_mi_in_miss) = f.blocks[miss_i].preds.iter().position(|&p| p == b_mid) else {
            continue;
        };
        let phis_match = f.blocks[miss_i].insts.iter().all(|&iv| match &f.insts[iv as usize].op {
            Op::Phi(ins) => ins[p_bi_in_miss] == ins[p_mi_in_miss],
            _ => true,
        });
        if !phis_match {
            continue;
        }
        f.insts[c1 as usize].op = Op::InRangeI(x1, lo, hi);
        f.blocks[bi].term = Term::Branch {
            cond: c1,
            t: b_hit,
            f: b_miss,
        };
        for p in &mut f.blocks[hit_i].preds {
            if *p == b_mid {
                *p = bi as u32;
            }
        }
        f.blocks[miss_i].preds.remove(p_mi_in_miss);
        for &iv in &f.blocks[miss_i].insts {
            if let Op::Phi(ins) = &mut f.insts[iv as usize].op {
                ins.remove(p_mi_in_miss);
            }
        }
        f.blocks[mi].preds.clear();
        f.blocks[mi].insts.clear();
        f.blocks[mi].term = Term::Exit;
        folded_any = true;
    }
    if !folded_any {
        return;
    }

    // Pass 2: prepend one bounding-box guard ahead of >= 3 consecutive OR-ed
    // `InRangeI(x, lo_k, hi_k)` blocks all outside ASCII (`min_lo > 127 || max_hi < 0`).
    let uses = count_ssa_and_fs_uses(f);
    let orig_nb = f.blocks.len();
    let mut visited = vec![false; orig_nb];
    for b0 in 0..orig_nb {
        if visited[b0] || (b0 != 0 && f.blocks[b0].preds.is_empty()) {
            continue;
        }
        let Term::Branch {
            cond: c0,
            t: b_hit,
            f: mut cur,
        } = f.blocks[b0].term
        else {
            continue;
        };
        let Op::InRangeI(x, lo0, hi0) = f.insts[c0 as usize].op else {
            continue;
        };
        if uses[c0 as usize] != 1 || f.blocks[b0].insts.last().copied() != Some(c0) {
            continue;
        }
        let mut chain = vec![b0];
        let mut min_lo = lo0;
        let mut max_hi = hi0;
        let mut last_b = b0 as u32;
        while (cur as usize) < orig_nb && !visited[cur as usize] && cur != b_hit {
            let ci = cur as usize;
            if chain.contains(&ci)
                || f.blocks[ci].preds.as_slice() != [last_b]
                || f.blocks[ci].entry_state.is_some()
                || f.blocks[ci].insts.len() != 1
            {
                break;
            }
            let ck = f.blocks[ci].insts[0];
            let Op::InRangeI(xk, lok, hik) = f.insts[ck as usize].op else {
                break;
            };
            let Term::Branch {
                cond: ck_t,
                t: hit_k,
                f: next_b,
            } = f.blocks[ci].term
            else {
                break;
            };
            if xk != x || ck_t != ck || hit_k != b_hit || uses[ck as usize] != 1 {
                break;
            }
            chain.push(ci);
            min_lo = min_lo.min(lok);
            max_hi = max_hi.max(hik);
            last_b = cur;
            cur = next_b;
        }
        if chain.len() < 3 || !(min_lo > 127 || max_hi < 0) {
            continue;
        }
        let b_miss = cur;
        let miss_i = b_miss as usize;
        if b_miss == b_hit
            || chain.contains(&miss_i)
            || f.blocks[miss_i].preds.contains(&(b0 as u32))
        {
            continue;
        }
        let Some(p_last_in_miss) = f.blocks[miss_i].preds.iter().position(|&p| p == last_b) else {
            continue;
        };
        for &cb in &chain {
            visited[cb] = true;
        }
        let b1 = chain[1];
        let b_first_id = f.blocks.len() as u32;
        let c_bbox = f.insts.len() as V;
        f.insts.push(super::build::Inst {
            op: Op::InRangeI(x, min_lo, max_hi),
            rep: Rep::Bool,
            fs: None,
            block: b0 as u32,
        });
        f.blocks[b0].insts.pop();
        f.blocks[b0].insts.push(c_bbox);
        f.blocks[b0].term = Term::Branch {
            cond: c_bbox,
            t: b_first_id,
            f: b_miss,
        };
        f.insts[c0 as usize].block = b_first_id;
        f.blocks.push(super::build::Block {
            insts: vec![c0],
            term: Term::Branch {
                cond: c0,
                t: b_hit,
                f: b1 as u32,
            },
            preds: vec![b0 as u32],
            entry_state: None,
        });
        for p in &mut f.blocks[b_hit as usize].preds {
            if *p == b0 as u32 {
                *p = b_first_id;
            }
        }
        f.blocks[b1].preds[0] = b_first_id;
        f.blocks[miss_i].preds.push(b0 as u32);
        for &iv in &f.blocks[miss_i].insts {
            if let Op::Phi(ins) = &mut f.insts[iv as usize].op {
                let dup = ins[p_last_in_miss];
                ins.push(dup);
            }
        }
    }
}

/// Extract `(operand, is_tagged, is_eq, int_const)` from an equality/inequality
/// compare against a constant `i32` (`Op::CmpI(Eq|Ne, ..)` on `Rep::I32` or
/// `Op::StrictEqBits(eq, ..)` against a `Value::int(k)` on `Rep::Tagged`).
fn eq_int_const(f: &Func, v: V) -> Option<(V, bool, bool, i32)> {
    match f.insts[v as usize].op {
        Op::CmpI(cmp @ (Cmp::Eq | Cmp::Ne), a, b) => {
            let is_eq = cmp == Cmp::Eq;
            if let Op::ConstI32(k) = f.insts[b as usize].op {
                (f.insts[a as usize].rep == Rep::I32).then_some((a, false, is_eq, k))
            } else if let Op::ConstI32(k) = f.insts[a as usize].op {
                (f.insts[b as usize].rep == Rep::I32).then_some((b, false, is_eq, k))
            } else {
                None
            }
        }
        Op::StrictEqBits(is_eq, a, bits) => {
            let val = crate::value::Value::from_bits(bits);
            (val.is_int() && f.insts[a as usize].rep == Rep::Tagged)
                .then_some((a, true, is_eq, val.as_int()))
        }
        _ => None,
    }
}

/// Fold chains of `>= 3` equality tests against `i32` constants spanning at most
/// 64 values (`max_k - min_k <= 63`) into a single `Op::InBitmaskI(x, min_k, mask)`
/// test (Step 39A). Handles both direct common-target branch chains
/// (e.g. `isWhitespace`: `c === 32 || c === 9 || c === 10 || c === 12 || c === 13`)
/// and short-circuit `Phi([true, ..., last_cmp])` merge diamonds (`parse5` `_emitCodePoint`).
pub(crate) fn fold_int_bitmasks(f: &mut Func) {
    let nb = f.blocks.len();
    if nb < 3 {
        return;
    }
    let uses = count_ssa_and_fs_uses(f);
    let mut dead = vec![false; nb];

    for bi in 0..nb {
        if dead[bi] {
            continue;
        }
        let Term::Branch {
            cond: c0,
            t: t0,
            f: f0,
        } = f.blocks[bi].term
        else {
            continue;
        };
        if uses[c0 as usize] != 1 {
            continue;
        }
        let Some((x, is_tagged, eq0, k0)) = eq_int_const(f, c0) else {
            continue;
        };
        let (b_hit, mut next) = if eq0 { (t0, f0) } else { (f0, t0) };
        if b_hit == bi as u32 || next == bi as u32 || b_hit == next {
            continue;
        }

        // Collect chain of `(block_idx, cond_v, const_k)` testing the same `x`.
        let mut chain: Vec<(usize, V, i32)> = vec![(bi, c0, k0)];
        let mut min_k = k0;
        let mut max_k = k0;
        let mut phi_tail: Option<(usize, V, bool, i32)> = None;
        let mut prev = bi as u32;

        loop {
            let ni = next as usize;
            if ni >= nb || dead[ni] || ni == b_hit as usize || chain.iter().any(|&(b, _, _)| b == ni) {
                break;
            }
            let blk = &f.blocks[ni];
            if blk.preds.as_slice() != [prev] || blk.insts.len() != 1 {
                break;
            }
            let ck = blk.insts[0];
            if uses[ck as usize] != 1 {
                break;
            }
            let Some((xk, tag_k, eq_k, kk)) = eq_int_const(f, ck) else {
                break;
            };
            if xk != x || tag_k != is_tagged {
                break;
            }
            let nmin = min_k.min(kk);
            let nmax = max_k.max(kk);
            if i64::from(nmax) - i64::from(nmin) > 63 {
                break;
            }
            match blk.term {
                Term::Branch { cond, t, f: fb } if cond == ck => {
                    let (hk, nk) = if eq_k { (t, fb) } else { (fb, t) };
                    if hk != b_hit || nk == next || nk == b_hit {
                        break;
                    }
                    min_k = nmin;
                    max_k = nmax;
                    chain.push((ni, ck, kk));
                    prev = next;
                    next = nk;
                }
                Term::Jump(jt) if jt == b_hit && eq_k == eq0 => {
                    min_k = nmin;
                    phi_tail = Some((ni, ck, eq_k, kk));
                    break;
                }
                _ => break,
            }
        }

        // Case A: short-circuit Phi merge (`b0..b_{m-2}` branch to `b_hit`,
        // `b_{m-1}` computes `ck` and jumps to `b_hit`, `b_hit` holds only
        // `v_phi = Phi([const_hit, ..., ck])`).
        if let Some((tail_i, tail_ck, tail_eq, tail_k)) = phi_tail {
            let total_len = chain.len() + 1;
            if total_len >= 3 {
                let hi = b_hit as usize;
                let hb = &f.blocks[hi];
                if !dead[hi] && hb.preds.len() == total_len && hb.insts.len() == 1 {
                    let phi_v = hb.insts[0];
                    if let Op::Phi(ref ins) = f.insts[phi_v as usize].op {
                        let want_const = tail_eq;
                        let mut slots_ok = true;
                        for &(cb, _, _) in &chain {
                            let Some(pos) = hb.preds.iter().position(|&p| p == cb as u32) else {
                                slots_ok = false;
                                break;
                            };
                            if !matches!(f.insts[ins[pos] as usize].op, Op::ConstBool(b) if b == want_const) {
                                slots_ok = false;
                                break;
                            }
                        }
                        if slots_ok {
                            let tail_ok = hb
                                .preds
                                .iter()
                                .position(|&p| p == tail_i as u32)
                                .is_some_and(|pos| ins[pos] == tail_ck);
                            if tail_ok {
                                let mut mask = 0u64;
                                for &(_, _, k) in &chain {
                                    mask |= 1u64 << ((i64::from(k) - i64::from(min_k)) as u32);
                                }
                                mask |= 1u64 << ((i64::from(tail_k) - i64::from(min_k)) as u32);
                                if let Term::Branch {
                                    cond: bc,
                                    t: rt,
                                    f: rf,
                                } = hb.term
                                {
                                    if bc == phi_v
                                        && uses[phi_v as usize] == 1
                                        && rt != rf
                                        && rt != b_hit
                                        && rf != b_hit
                                        && !f.blocks[rt as usize].preds.contains(&(bi as u32))
                                        && !f.blocks[rf as usize].preds.contains(&(bi as u32))
                                    {
                                        f.insts[c0 as usize].op = Op::InBitmaskI(x, min_k, mask);
                                        let (new_t, new_f) = if tail_eq { (rt, rf) } else { (rf, rt) };
                                        f.blocks[bi].term = Term::Branch {
                                            cond: c0,
                                            t: new_t,
                                            f: new_f,
                                        };
                                        for &tgt in &[rt as usize, rf as usize] {
                                            for p in &mut f.blocks[tgt].preds {
                                                if *p == b_hit {
                                                    *p = bi as u32;
                                                }
                                            }
                                        }
                                        for &(cb, _, _) in &chain[1..] {
                                            dead[cb] = true;
                                            f.blocks[cb].preds.clear();
                                            f.blocks[cb].insts.clear();
                                            f.blocks[cb].entry_state = None;
                                            f.blocks[cb].term = Term::Exit;
                                        }
                                        dead[tail_i] = true;
                                        f.blocks[tail_i].preds.clear();
                                        f.blocks[tail_i].insts.clear();
                                        f.blocks[tail_i].entry_state = None;
                                        f.blocks[tail_i].term = Term::Exit;
                                        dead[hi] = true;
                                        f.blocks[hi].preds.clear();
                                        f.blocks[hi].insts.clear();
                                        f.blocks[hi].entry_state = None;
                                        f.blocks[hi].term = Term::Exit;
                                        continue;
                                    }
                                }
                                // Non-branch phi consumer (e.g. `return c === 32 || c === 9 || ...`):
                                // only fold when `tail_eq == true` (`InBitmaskI` returns true on match).
                                if tail_eq {
                                    f.insts[c0 as usize].op = Op::InBitmaskI(x, min_k, mask);
                                    f.blocks[bi].term = Term::Jump(b_hit);
                                    f.blocks[hi].preds = vec![bi as u32];
                                    f.blocks[hi].entry_state = None;
                                    f.insts[phi_v as usize].op = Op::Phi(vec![c0]);
                                    for &(cb, _, _) in &chain[1..] {
                                        dead[cb] = true;
                                        f.blocks[cb].preds.clear();
                                        f.blocks[cb].insts.clear();
                                        f.blocks[cb].entry_state = None;
                                        f.blocks[cb].term = Term::Exit;
                                    }
                                    dead[tail_i] = true;
                                    f.blocks[tail_i].preds.clear();
                                    f.blocks[tail_i].insts.clear();
                                    f.blocks[tail_i].entry_state = None;
                                    f.blocks[tail_i].term = Term::Exit;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            // Fall through to Case B if `chain` alone already has >= 3 branch blocks
            // (recompute `min_k` without `tail_k`).
            min_k = chain.iter().map(|&(_, _, k)| k).min().unwrap_or(k0);
        }

        // Case B: direct common-target branch chain of `>= 3` blocks.
        if chain.len() < 3 {
            continue;
        }
        let hi = b_hit as usize;
        let miss_i = next as usize;
        let last_b = chain.last().unwrap().0 as u32;
        if dead[hi]
            || miss_i >= nb
            || dead[miss_i]
            || f.blocks[miss_i].preds.contains(&(bi as u32))
            || !f.blocks[miss_i].preds.contains(&last_b)
        {
            continue;
        }
        let Some(p_bi_in_hit) = f.blocks[hi].preds.iter().position(|&p| p == bi as u32) else {
            continue;
        };
        let mut rm_positions: Vec<usize> = Vec::with_capacity(chain.len() - 1);
        let mut all_in_hit = true;
        for &(cb, _, _) in &chain[1..] {
            if let Some(pos) = f.blocks[hi].preds.iter().position(|&p| p == cb as u32) {
                rm_positions.push(pos);
            } else {
                all_in_hit = false;
                break;
            }
        }
        if !all_in_hit {
            continue;
        }
        let phis_match = f.blocks[hi].insts.iter().all(|&iv| match &f.insts[iv as usize].op {
            Op::Phi(ins) => {
                let want = ins[p_bi_in_hit];
                rm_positions.iter().all(|&pos| ins[pos] == want)
            }
            _ => true,
        });
        if !phis_match {
            continue;
        }
        let mut mask = 0u64;
        for &(_, _, k) in &chain {
            mask |= 1u64 << ((i64::from(k) - i64::from(min_k)) as u32);
        }
        f.insts[c0 as usize].op = Op::InBitmaskI(x, min_k, mask);
        f.blocks[bi].term = Term::Branch {
            cond: c0,
            t: b_hit,
            f: next,
        };
        for p in &mut f.blocks[miss_i].preds {
            if *p == last_b {
                *p = bi as u32;
            }
        }
        rm_positions.sort_unstable_by(|a, b| b.cmp(a));
        for pos in rm_positions {
            f.blocks[hi].preds.remove(pos);
            for &iv in &f.blocks[hi].insts {
                if let Op::Phi(ins) = &mut f.insts[iv as usize].op {
                    ins.remove(pos);
                }
            }
        }
        for &(cb, _, _) in &chain[1..] {
            dead[cb] = true;
            f.blocks[cb].preds.clear();
            f.blocks[cb].insts.clear();
            f.blocks[cb].term = Term::Exit;
        }
    }
}
