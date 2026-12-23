//! Tier O's register allocation: linear scan over one live interval per
//! SSA value.
//!
//! Positions number the blocks' values in block order (reverse postorder),
//! two apart, with a block's phis at its start position and its terminator
//! (where its phi moves run) at its end. Liveness is SSA liveness over the
//! blocks (a phi's input is read at the end of its predecessor); a value's
//! interval is the hull of everywhere it is live, which covers a loop whole
//! once a value is live across its back edge. A frame state reads every
//! value it names at its guard. Values whose interval finds no free
//! register of their class live in a stack slot for their whole interval:
//! the interval that ends last is the one spilled.

use super::build::{Func, Op, Rep, V};

env_off_switch! {
    /// Require saved registers even for calls on disjoint branches.
    fn branch_call_liveness() = "ZIPP_NO_OPT_BRANCH_CALL_LIVENESS"
}

env_off_switch! {
    /// Prefer the register a value is to be moved to, or was in.
    fn reg_hints_enabled() = "ZIPP_NO_OPT_REG_HINTS"
}

/// Where a value lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Loc {
    Gpr(u8),
    Xmm(u8),
    /// A stack slot, by index.
    Slot(u32),
    /// A read-only parameter (`Op::Param(r)`) read directly from `[rbx + 8*r]`
    /// without occupying a register or stack slot.
    Param(u16),
    /// A rematerialized compile-time constant (`ConstI32`/`ConstBool`/`ConstTagged`):
    /// consumes zero registers and zero stack slots.
    Imm,
}

/// The registers the allocator hands out. The emitter keeps rax, rcx, rdx,
/// r10 and r11 (and xmm0-xmm3) for its own sequences and spilled operands;
/// rbx and rdi hold the window and the VM (the bail word lives in a frame
/// slot, freeing rsi as a sixth callee-saved GPR).
pub(crate) const GPRS: [u8; 8] = [8, 9, 6, 12, 13, 14, 15, 5];
pub(crate) const XMMS: [u8; 12] = [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

pub(crate) struct Alloc {
    pub(crate) loc: Vec<Loc>,
    /// Stack slots used.
    pub(crate) slots: u32,
}

fn is_xmm(r: Rep) -> bool {
    r == Rep::F64
}

pub(crate) fn allocate(f: &Func, d3_can_ret: Option<&[bool]>) -> Alloc {
    let d3_mode = d3_can_ret.is_some();
    let kept = |bi: usize| d3_can_ret.is_none_or(|c| c[bi]);
    let nv = f.insts.len();
    // ── positions ── only instructions still present in live CFG blocks get
    // intervals; values eliminated by `hoist.rs` (`dce_pure`, `dom_gvn`,
    // `simplify_phis`) stay `in_cfg = false` so they never occupy registers,
    // spill slots, or callee-saved saves.
    let mut pos = vec![0u32; nv];
    let mut in_cfg = vec![false; nv];
    let mut block_pos = vec![(0u32, 0u32); f.blocks.len()];
    let mut p = 0u32;
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept(bi) {
            continue;
        }
        let start = p;
        for &v in &b.insts {
            in_cfg[v as usize] = true;
            pos[v as usize] = if matches!(f.insts[v as usize].op, Op::Phi(_)) {
                start
            } else {
                p += 2;
                p
            };
        }
        p += 2;
        block_pos[bi] = (start, p);
        p += 2;
    }
    // ── SSA liveness ── flat bitsets + precomputed block summaries so the
    // fixed-point loop executes pure `u64` bitwise ops without re-walking
    // instructions, frame states, or phi predecessor lists on every iteration.
    let nb = f.blocks.len();
    let words = nv.div_ceil(64).max(1);
    let total_words = nb * words;
    let mut block_use = vec![0u64; total_words];
    let mut block_def = vec![0u64; total_words];
    let mut succ_phi_use = vec![0u64; total_words];
    let set = |s: &mut [u64], v: V| s[v as usize / 64] |= 1 << (v % 64);
    let clr = |s: &mut [u64], v: V| s[v as usize / 64] &= !(1 << (v % 64));
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept(bi) {
            continue;
        }
        let base = bi * words;
        let use_b = &mut block_use[base..base + words];
        let def_b = &mut block_def[base..base + words];
        match b.term {
            super::build::Term::Branch { cond, .. } => set(use_b, cond),
            super::build::Term::Switch { val, .. } => set(use_b, val),
            super::build::Term::Return(v) => set(use_b, v),
            super::build::Term::Jump(_) | super::build::Term::Exit => {}
        }
        for &v in b.insts.iter().rev() {
            clr(use_b, v);
            set(def_b, v);
            let i = &f.insts[v as usize];
            if !matches!(i.op, Op::Phi(_)) {
                i.op.for_each_operand(|u| set(use_b, u));
                if !d3_mode {
                    if let Some(s) = i.fs {
                        f.states[s as usize].for_each_val(|u| set(use_b, u));
                    }
                }
            }
        }
        let phi_b = &mut succ_phi_use[base..base + words];
        for s in b.term.succs() {
            if !kept(s as usize) {
                continue;
            }
            let sb = &f.blocks[s as usize];
            let k = sb
                .preds
                .iter()
                .position(|&q| q as usize == bi)
                .expect("a successor lists its predecessor");
            for &phi in &sb.insts {
                if let Op::Phi(ins) = &f.insts[phi as usize].op {
                    set(phi_b, ins[k]);
                }
            }
        }
    }
    let mut live_in = block_use.clone();
    let mut live_out = vec![0u64; total_words];
    let mut live = vec![0u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        for bi in (0..nb).rev() {
            if !kept(bi) {
                continue;
            }
            let base = bi * words;
            live.copy_from_slice(&succ_phi_use[base..base + words]);
            for s in f.blocks[bi].term.succs() {
                if !kept(s as usize) {
                    continue;
                }
                let sbase = s as usize * words;
                for wi in 0..words {
                    live[wi] |= live_in[sbase + wi];
                }
            }
            let out_b = &mut live_out[base..base + words];
            if live.as_slice() != out_b {
                out_b.copy_from_slice(&live);
                changed = true;
            }
            let use_b = &block_use[base..base + words];
            let def_b = &block_def[base..base + words];
            let in_b = &mut live_in[base..base + words];
            for wi in 0..words {
                let new_in = use_b[wi] | (live[wi] & !def_b[wi]);
                if new_in != in_b[wi] {
                    in_b[wi] = new_in;
                    changed = true;
                }
            }
        }
    }
    // ── intervals ── the hull of the value's def, its reads and the blocks
    // it is live into or out of.
    // Positions are two apart. For emitters which finish all reads and
    // bailouts before their destination write, end the input half a step
    // earlier. This lets the result take a dying operand's register or slot.
    // Keep calls, phis and operations with late exits on their original
    // lifetimes. CharCodeStr, for example, can need its input after a write.
    let reads_first = |op: &Op| matches!(op,
        Op::TaggedToI32(_) | Op::TaggedToI32Exact(_) | Op::Box(_)
        | Op::AddI(..) | Op::AddIK(..) | Op::SubI(..) | Op::ModI(..) | Op::ImulI(..)
        | Op::Bit(..) | Op::BitNotI(_) | Op::UshrI(..)
        | Op::CmpI(..) | Op::I32Truthy(_) | Op::CmpB(..) | Op::NotB(_)
        | Op::InRangeI(..) | Op::InBitmaskI(..) | Op::StrictEqBits(..)
        | Op::ShapeVals { .. } | Op::StaticVals { .. } | Op::TryShapeVals { .. }
        | Op::HotVals(_) | Op::LoadSlot { .. } | Op::TryD3Target(_)
        | Op::AddF(..) | Op::SubF(..) | Op::MulF(..) | Op::DivF(..) | Op::NegF(_)
    );
    let mut start = pos.clone();
    let mut end = pos.clone();
    // On a forward-only CFG a value crosses a call only if a later
    // read in that block (including a post-call frame state), or a live
    // outgoing edge, needs it. Calls in sibling arms can be inside the
    // interval hull without ever seeing this value live. Keep the hull
    // for interference, and for D3's pruned CFG and loop-carried values.
    let precise = !d3_mode && nb > 1 && branch_call_liveness()
        && f.blocks.iter().enumerate().all(|(bi, b)| b.term.succs().all(|s| (s as usize) > bi));
    let mut across = vec![false; if precise { nv } else { 0 }];
    #[inline(always)]
    fn extend(v: usize, at: u32, start: &mut [u32], end: &mut [u32]) {
        start[v] = start[v].min(at);
        end[v] = end[v].max(at);
    }
    #[inline]
    fn extend_bitset(bits: &[u64], mut visit: impl FnMut(usize)) {
        for (wi, &w) in bits.iter().enumerate() {
            let mut m = w;
            let base = wi * 64;
            while m != 0 {
                let v = base + m.trailing_zeros() as usize;
                visit(v);
                m &= m - 1;
            }
        }
    }
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept(bi) {
            continue;
        }
        let (bs, be) = block_pos[bi];
        let base = bi * words;
        extend_bitset(&live_in[base..base + words], |v| extend(v, bs, &mut start, &mut end));
        let mut last_call = 0;
        let mut read_at = |v: usize, at: u32, call: u32| {
            extend(v, at, &mut start, &mut end);
            if precise && pos[v] < call {
                across[v] = true;
            }
        };
        for &v in &b.insts {
            let i = &f.insts[v as usize];
            if !matches!(i.op, Op::Phi(_)) {
                let pv = pos[v as usize];
                let read = if reads_first(&i.op) { pv - 1 } else { pv };
                i.op.for_each_operand(|u| read_at(u as usize, read, last_call));
                let before = last_call;
                if precise && i.op.calls() {
                    last_call = pv;
                }
                if !d3_mode {
                    if let Some(s) = i.fs {
                        // A state written after a native call is read after it.
                        #[cfg(not(feature = "safe-sandbox"))]
                        let split_after = matches!(
                            i.op,
                            Op::CallOut { ip, .. } if f.split_sites.contains(&ip)
                        );
                        #[cfg(feature = "safe-sandbox")]
                        let split_after = false;
                        let at = if i.op.state_after_call() || split_after { pv + 1 } else { read };
                        let call = if at > pv { last_call } else { before };
                        f.states[s as usize].for_each_val(|u| read_at(u as usize, at, call));
                    }
                }
            }
        }
        extend_bitset(&live_out[base..base + words], |v| read_at(v, be, last_call));
        match b.term {
            super::build::Term::Branch { cond, .. } => read_at(cond as usize, be, last_call),
            super::build::Term::Switch { val, .. } => read_at(val as usize, be, last_call),
            super::build::Term::Return(v) => read_at(v as usize, be, last_call),
            super::build::Term::Jump(_) | super::build::Term::Exit => {}
        }
    }
    // ── linear scan ── a value live across a call-out (a call position
    // strictly inside its interval) takes a callee-saved register, which
    // the native callee preserves, or a slot.
    let mut calls = Vec::new();
    if !precise {
        calls.extend((0..nv).filter(|&v| in_cfg[v] && f.insts[v].op.calls()).map(|v| pos[v]));
        calls.sort_unstable();
    }
    let crosses = |v: usize| {
        if precise {
            return across[v];
        }
        let s = start[v];
        let e = end[v];
        if s + 1 >= e {
            return false;
        }
        let k = calls.partition_point(|&c| c <= s);
        k < calls.len() && calls[k] < e
    };
    // ── loop depth & use weights ── estimate dynamic hotness per SSA value
    // from RPO back-edges (`s <= bi`) so inner-loop values stay in registers
    // while cold/single-use outer values spill first. Frame-state uses are
    // cold (only read on deopt/bail) and do not inflate hotness weights.
    let mut loop_depth = vec![0u8; nb];
    let mut in_loop = vec![false; nb];
    let mut work: Vec<usize> = Vec::new();
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept(bi) {
            continue;
        }
        for s in b.term.succs() {
            let h = s as usize;
            if h <= bi && kept(h) {
                in_loop.fill(false);
                in_loop[h] = true;
                if bi != h {
                    in_loop[bi] = true;
                    work.push(bi);
                    while let Some(u) = work.pop() {
                        for &p in &f.blocks[u].preds {
                            let pi = p as usize;
                            if pi >= h && kept(pi) && !in_loop[pi] {
                                in_loop[pi] = true;
                                work.push(pi);
                            }
                        }
                    }
                }
                for (k, &m) in in_loop.iter().enumerate() {
                    if m {
                        loop_depth[k] = loop_depth[k].saturating_add(1);
                    }
                }
            }
        }
    }
    let blk_weight = |bi: usize| -> u32 { 10u32.pow(u32::from(loop_depth[bi].min(4))) };
    let mut weight = vec![0u32; nv];
    for (bi, b) in f.blocks.iter().enumerate() {
        if !kept(bi) {
            continue;
        }
        let w = blk_weight(bi);
        for &v in &b.insts {
            let i = &f.insts[v as usize];
            weight[v as usize] = weight[v as usize].saturating_add(w);
            if let Op::Phi(ins) = &i.op {
                for (pi, &u) in ins.iter().enumerate() {
                    let pred = b.preds[pi] as usize;
                    if kept(pred) {
                        let pw = blk_weight(pred);
                        weight[u as usize] = weight[u as usize].saturating_add(pw);
                    }
                }
            } else {
                i.op.for_each_operand(|u| {
                    weight[u as usize] = weight[u as usize].saturating_add(w);
                });
            }
        }
        match b.term {
            super::build::Term::Branch { cond, .. } => {
                weight[cond as usize] = weight[cond as usize].saturating_add(w);
            }
            super::build::Term::Switch { val, .. } => {
                weight[val as usize] = weight[val as usize].saturating_add(w);
            }
            super::build::Term::Return(v) => {
                weight[v as usize] = weight[v as usize].saturating_add(w);
            }
            super::build::Term::Jump(_) | super::build::Term::Exit => {}
        }
    }
    let mut d3_param_used = vec![false; nv];
    if d3_mode {
        for (bi, b) in f.blocks.iter().enumerate() {
            if !kept(bi) {
                continue;
            }
            for &v in &b.insts {
                let i = &f.insts[v as usize];
                if let Op::Phi(ins) = &i.op {
                    for (pi, &u) in ins.iter().enumerate() {
                        if b.preds.get(pi).is_some_and(|&p| kept(p as usize)) {
                            d3_param_used[u as usize] = true;
                        }
                    }
                } else {
                    i.op.for_each_operand(|u| d3_param_used[u as usize] = true);
                }
            }
            match b.term {
                super::build::Term::Branch { cond, .. } => d3_param_used[cond as usize] = true,
                super::build::Term::Switch { val, .. } => d3_param_used[val as usize] = true,
                super::build::Term::Return(v) => d3_param_used[v as usize] = true,
                super::build::Term::Jump(_) | super::build::Term::Exit => {}
            }
        }
    }
    let mut order: Vec<usize> = (0..nv)
        .filter(|&v| {
            in_cfg[v]
                && f.insts[v].rep != Rep::Void
                && !f.insts[v].op.is_imm()
                && !(d3_mode && matches!(f.insts[v].op, Op::Param(_)) && !d3_param_used[v])
        })
        .collect();
    order.sort_by_key(|&v| (start[v], v));
    let mut loc = vec![Loc::Slot(u32::MAX); nv];
    for v in 0..nv {
        if f.insts[v].op.is_imm() {
            loc[v] = Loc::Imm;
        }
    }
    // The value whose register each would best have: that of the loop's phi
    // it is the next value of, else of a phi it goes into, and for a phi, that
    // of what it starts as. Free then, it saves the move on that edge.
    let mut wants = vec![V::MAX; nv];
    if reg_hints_enabled() {
        for (bi, b) in f.blocks.iter().enumerate() {
            for &p in &b.insts {
                let Op::Phi(ins) = &f.insts[p as usize].op else { continue };
                for (&u, &pred) in ins.iter().zip(&b.preds) {
                    if u == p || f.insts[u as usize].op.is_imm() {
                        continue;
                    }
                    if pred as usize >= bi {
                        wants[u as usize] = p;
                    } else if wants[p as usize] == V::MAX {
                        wants[p as usize] = u;
                    }
                    if wants[u as usize] == V::MAX {
                        wants[u as usize] = p;
                    }
                }
            }
        }
    }
    let mut slot_end: Vec<u32> = Vec::new();
    let readonly_param_reg = |v: usize| -> Option<u16> {
        if d3_mode {
            return None;
        }
        match f.insts[v].op {
            Op::Param(r) if f.readonly_param.get(r as usize).copied().unwrap_or(false) => Some(r),
            _ => None,
        }
    };
    let saved = |class: usize, r: u8| if class == 1 { r >= 6 } else { r != 8 && r != 9 };
    // Per class: the active intervals (value) and the free registers,
    // caller-saved and callee-saved.
    let mut active: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
    let mut free_vol: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    let mut free_sav: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    for (class, regs) in [&GPRS[..], &XMMS[..]].into_iter().enumerate() {
        for &r in regs.iter().rev() {
            if saved(class, r) {
                free_sav[class].push(r);
            } else {
                free_vol[class].push(r);
            }
        }
    }
    for &v in &order {
        // Low-weight read-only parameters (used at most once outside loops)
        // stay in `[rbx + 8*r]` without occupying a register or callee-saved push.
        if let Some(pr) = readonly_param_reg(v) {
            if weight[v] <= 2 {
                loc[v] = Loc::Param(pr);
                continue;
            }
        }
        let class = usize::from(is_xmm(f.insts[v].rep));
        // Expire the intervals that ended before this one starts.
        let mut k = 0;
        while k < active[class].len() {
            let a = active[class][k];
            if end[a] < start[v] {
                active[class].swap_remove(k);
                if let Loc::Gpr(r) | Loc::Xmm(r) = loc[a] {
                    if saved(class, r) {
                        free_sav[class].push(r);
                    } else {
                        free_vol[class].push(r);
                    }
                }
            } else {
                k += 1;
            }
        }
        let cross = crosses(v);
        let wanted = wants.get(wants[v] as usize).and_then(|_| match loc[wants[v] as usize] {
            Loc::Gpr(r) if class == 0 => Some(r),
            Loc::Xmm(r) if class == 1 => Some(r),
            _ => None,
        });
        let pick = if let Some(r) = wanted.filter(|&r| {
            // Out of the free ones, if it is there.
            let from = if saved(class, r) { &mut free_sav[class] } else { &mut free_vol[class] };
            let at = from.iter().position(|&x| x == r).filter(|_| !cross || saved(class, r));
            at.map(|at| from.remove(at)).is_some()
        }) {
            Some(r)
        } else if cross {
            free_sav[class].pop()
        } else {
            free_vol[class].pop().or_else(|| free_sav[class].pop())
        };
        if let Some(r) = pick {
            loc[v] = if class == 1 { Loc::Xmm(r) } else { Loc::Gpr(r) };
            active[class].push(v);
            continue;
        }
        // Spill the lowest-weight active interval (breaking ties by furthest
        // end) among those whose register `v` may take.
        let victim = active[class]
            .iter()
            .enumerate()
            .filter(|&(_, &a)| match loc[a] {
                Loc::Gpr(r) | Loc::Xmm(r) => !cross || saved(class, r),
                Loc::Slot(_) | Loc::Param(_) | Loc::Imm => false,
            })
            .max_by_key(|&(_, &a)| (std::cmp::Reverse(weight[a]), end[a]))
            .map(|(ki, &a)| (ki, a));
        // A spilled interval (`target`, which may be an earlier-started `victim`
        // moved retroactively out of a register) can only reuse a slot whose
        // previous occupant ended strictly before `start[target]`.
        let mut assign_spill = |target: usize, loc: &mut [Loc]| {
            if let Some(pr) = readonly_param_reg(target) {
                loc[target] = Loc::Param(pr);
            } else {
                let st = start[target];
                let en = end[target];
                let s = if let Some(idx) = slot_end.iter().position(|&e| e < st) {
                    slot_end[idx] = en;
                    idx as u32
                } else {
                    let idx = slot_end.len() as u32;
                    slot_end.push(en);
                    idx
                };
                loc[target] = Loc::Slot(s);
            }
        };
        match victim {
            Some((ki, victim))
                if weight[victim] < weight[v]
                    || (weight[victim] == weight[v] && end[victim] > end[v]) =>
            {
                loc[v] = loc[victim];
                assign_spill(victim, &mut loc);
                active[class][ki] = v;
            }
            _ => {
                assign_spill(v, &mut loc);
            }
        }
    }
    Alloc {
        loc,
        slots: slot_end.len() as u32,
    }
}
