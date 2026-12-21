//! Delay private, rarely referenced function declarations until the first
//! direct call. Keep the cache in the ordinary binding, so deoptimization,
//! re-entry and the interpreter all see the same per-activation value.
use super::*;
use std::cell::Cell;

env_off_switch! {
    /// Always instantiate local function declarations at entry.
    fn enabled() = "ZIPP_NO_OPT_DEFER_LOCAL_CLOSURE"
}

pub(super) fn eligible(fc: &FnCompiler<'_>) -> bool {
    // Focus on groups of helpers with a straight-line initialization prefix.
    fc.code.len() >= 4
        && fc.code.len() <= 128
        && fc.next_reg <= 256
        && fc.cx.in_strict
        && !fc.is_script
        && !fc.box_all_locals
        && !fc.in_generator
        && !fc.in_async
        && fc.spill_reg.is_none()
        && fc.call_sites.is_empty()
        && fc
            .code
            .iter()
            .filter(|i| matches!(i, Instr::MakeClosure { .. }))
            .nth(3)
            .is_some()
        && fc.code.iter().all(|i| {
            matches!(
                i,
                Instr::MakeCell { .. }
                    | Instr::MakeCellTdz { .. }
                    | Instr::Move { .. }
                    | Instr::MakeClosure { .. }
                    | Instr::CellSet { .. }
            )
        })
        && enabled()
}

fn target(i: &mut Instr) -> Option<&mut u32> {
    match i {
        Instr::Jump { target }
        | Instr::JumpIfTrue { target, .. }
        | Instr::JumpIfFalse { target, .. }
        | Instr::JumpIfNotLt { target, .. }
        | Instr::JumpIfNotLe { target, .. } => Some(target),
        _ => None,
    }
}

pub(super) fn local_calls(fc: &mut FnCompiler<'_>, params: usize, start: usize, scratch: Reg) {
    if fc.uses_arguments
        || fc.arguments_lengths
        || !fc.eval_sites.is_empty()
        || !fc.eval_calls.is_empty()
        || !fc.typeof_alias_defs.is_empty()
        || fc.code.len() > 8192
        || fc.spill_reg.is_some()
        || fc.spill_new_at.is_some()
    {
        return;
    }
    // All deferred bindings and their cells are permanent registers below
    // scratch. In particular, argument windows start above these registers.
    let n = scratch as usize;
    let mut init = vec![None; n];
    let mut cells = vec![None; n];
    let mut calls = vec![0usize; n];
    let invalid = vec![Cell::new(false); n];
    let reject = |reg: Reg| {
        if let Some(slot) = invalid.get(reg as usize) {
            slot.set(true);
        }
        reg
    };
    let mut branched = false;
    for (ip, mut ins) in fc.code.iter().copied().enumerate() {
        match ins {
            Instr::PushHandler { .. }
            | Instr::PushFinally { .. }
            | Instr::JumpFinally { .. }
            | Instr::MakeClass { .. } => return,
            Instr::MakeClosure { func_id, .. } | Instr::MakeArrow { func_id, .. } => {
                // Captures are implicit operands. A captured function must
                // exist before its sibling or descendant can observe it.
                for &src in &fc.cx.functions[func_id as usize].upvalues {
                    if let UpvalSource::ParentLocal(r) | UpvalSource::ParentLocalVal(r) = src {
                        if (r as usize) < n && cells[r as usize].is_none() {
                            reject(r);
                        }
                    }
                }
            }
            _ => {}
        }
        match ins {
            Instr::MakeClosure { dst, func_id } if ip < start && dst < scratch => {
                let r = dst as usize;
                if r <= params
                    || fc.arguments_reg == Some(dst)
                    || cells[r].is_some()
                    || init[r].replace((ip, func_id)).is_some()
                {
                    reject(dst);
                }
            }
            Instr::MakeCell { reg } | Instr::MakeCellTdz { reg } if ip < start && reg < scratch => {
                cells[reg as usize] = Some(ip);
            }
            Instr::Move { dst, src }
                if ip < start && dst < scratch && cells[dst as usize].is_none() =>
            {
                if init[dst as usize].is_some() {
                    reject(dst);
                }
                reject(src);
            }
            Instr::CellGet { cell, dst: other }
            | Instr::CellSet { cell, src: other }
            | Instr::CellSetChecked { cell, src: other }
                if cell < scratch && cells[cell as usize].is_some() =>
            {
                reject(other);
            }
            Instr::Call {
                callee,
                dst,
                arg_base,
                ..
            } if branched && callee < scratch => {
                calls[callee as usize] += 1;
                reject(dst);
                reject(arg_base);
            }
            _ => {
                if let Some(t) = target(&mut ins) {
                    if (*t as usize) < start || (*t as usize) > fc.code.len() {
                        return;
                    }
                    branched = true;
                }
                // Any other operand, including a write, escape, or fresh
                // iteration cell, disqualifies that register.
                remap::remap_regs(&mut ins, &reject);
            }
        }
    }
    let mut extra = 0;
    for (r, entry) in init.iter_mut().enumerate() {
        let Some((ip, id)) = *entry else { continue };
        let captures = &fc.cx.functions[id as usize].upvalues;
        // More call sites usually mean a hot helper. Keep those eager and
        // preserve the optimizer's single, dominating closure definition.
        if invalid[r].get()
            || cells[r].is_some()
            || !(1..=2).contains(&calls[r])
            || !captures.iter().all(|s| {
                matches!(*s, UpvalSource::ParentLocal(c)
                if c < scratch && !invalid[c as usize].get()
                    && cells[c as usize].is_some_and(|at| at < ip))
            })
        {
            *entry = None;
            continue;
        }
        fc.code[ip] = Instr::LoadUndefined { dst: r as Reg };
        extra += calls[r] * 2;
    }
    if extra == 0 {
        return;
    }
    // Map a branch to the guard, including jumps directly to a call. Source
    // spans are half-open and use the same mapping for both endpoints.
    let mut map = Vec::with_capacity(fc.code.len() + 1);
    let mut code = Vec::with_capacity(fc.code.len() + extra);
    for &ins in &fc.code {
        let here = code.len() as u32;
        map.push(here);
        if let Instr::Call { callee, .. } = ins {
            if let Some(&Some((_, func_id))) = init.get(callee as usize) {
                code.push(Instr::JumpIfTrue {
                    cond: callee,
                    target: here + 2,
                });
                code.push(Instr::MakeClosure {
                    dst: callee,
                    func_id,
                });
            }
        }
        code.push(ins);
    }
    map.push(code.len() as u32);
    for (original, &at) in fc.code.iter().zip(&map) {
        if matches!(original, Instr::Call { .. }) {
            continue; // A newly inserted guard already has its final target.
        }
        if let Some(t) = target(&mut code[at as usize]) {
            *t = map[*t as usize];
        }
    }
    for (lo, hi, _) in &mut fc.call_sites {
        *lo = map[*lo as usize];
        *hi = map[*hi as usize];
    }
    fc.code = code;
}
