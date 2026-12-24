//! Delay allocation of private helpers and scratch arrays until first use.
//! Keep the value in the ordinary binding so deoptimization, re-entry and
//! the interpreter all see the same per-activation value.
use super::*;
use std::cell::Cell;

env_off_switch! {
    /// Always instantiate local function declarations at entry.
    fn enabled() = "ZIPP_NO_OPT_DEFER_LOCAL_CLOSURE"
}

env_off_switch! {
    /// Keep captured helper declarations eager.
    fn pairs_enabled() = "ZIPP_NO_OPT_DEFER_HELPER_PAIR"
}

#[derive(Clone, Copy, Default)]
struct CellUses {
    captured_at: Option<usize>,
    read: bool,
    shared_or_written: bool,
}

#[derive(Clone, Copy)]
struct Initializer {
    first: usize,
    last: usize,
    guard: Reg,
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

/// Each old instruction maps to the first instruction of its replacement,
/// including any first-use guard. Only original branches need relocation.
fn install(fc: &mut FnCompiler<'_>, mut code: Vec<Instr>, mut map: Vec<u32>) {
    map.push(code.len() as u32);
    for (ins, &at) in fc.code.iter_mut().zip(&map) {
        if let Some(t) = target(ins) {
            *target(&mut code[at as usize]).unwrap() = map[*t as usize];
        }
    }
    for (lo, hi, _) in &mut fc.call_sites {
        *lo = map[*lo as usize];
        *hi = map[*hi as usize];
    }
    fc.code = code;
}

env_off_switch! {
    fn defer_empty_arrays() = "ZIPP_NO_DEFER_EMPTY_ARRAY"
}

/// A private scratch stack often stays empty for the entire parse. Until
/// the first ordinary use, its own length is necessarily zero, even if
/// Array.prototype has been modified. Keep the real array after that use:
/// a method can leak its receiver or mutate the array through an alias.
pub(super) fn empty_array(fc: &mut FnCompiler<'_>, init: usize, reg: Reg) {
    if !fc.cx.in_strict
        || fc.is_script
        || fc.box_all_locals
        || fc.in_generator
        || fc.in_async
        || fc.uses_arguments
        || fc.arguments_lengths
        || fc.arguments_list
        || !fc.eval_sites.is_empty()
        || !fc.eval_calls.is_empty()
        || !fc.typeof_alias_defs.is_empty()
        || fc.spill_reg.is_some()
        || fc.spill_new_at.is_some()
        || fc.code.len() > 8192
        || fc.cell_regs.contains(&reg)
        || fc.val_capture_regs.contains(&reg)
        || !defer_empty_arrays()
    {
        return;
    }
    let mut sites = Vec::new();
    let mut lengths = 0;
    let mut branched = false;
    for (ip, mut ins) in fc.code.iter().copied().enumerate() {
        if matches!(
            ins,
            Instr::PushHandler { .. }
                | Instr::PushFinally { .. }
                | Instr::JumpFinally { .. }
                | Instr::MakeClass { .. }
        ) {
            return;
        }
        if let Some(t) = target(&mut ins) {
            if *t as usize > fc.code.len() || (ip < init && *t as usize > init) {
                return;
            }
            branched |= ip > init;
        }
        if ip <= init {
            continue;
        }
        let used = Cell::new(false);
        remap::remap_regs(&mut ins, &|r| {
            if r == reg {
                used.set(true);
            }
            r
        });
        if !used.get() {
            continue;
        }
        let length = match ins {
            Instr::GetProp { obj, dst, name } if obj == reg && dst != reg => {
                (fc.string_constants[name as usize] == "length").then_some(dst)
            }
            Instr::Move { src, dst } if src == reg && dst != reg => None,
            // Indexed lookup tables are usually populated once and read in a
            // hot loop. Keep their allocation eager so each lookup doesn't
            // need to branch around another NewArray.
            Instr::GetIndex { .. } => return,
            Instr::CallMethod { obj, dst, .. } if obj == reg && dst != reg => None,
            Instr::CallWithThis { this_v, dst, .. } if this_v == reg && dst != reg => None,
            _ => return,
        };
        if length.is_some() {
            lengths += 1;
        } else if !branched {
            return;
        }
        sites.push((ip, length));
        if sites.len() > 12 {
            return;
        }
    }
    if lengths == 0 || sites.len() == lengths {
        return;
    }
    let mut sites = sites.into_iter().peekable();
    let mut map = Vec::with_capacity(fc.code.len() + 1);
    let mut code = Vec::with_capacity(fc.code.len() + 2 * sites.len());
    for (ip, &ins) in fc.code.iter().enumerate() {
        let here = code.len() as u32;
        map.push(here);
        if ip == init {
            code.push(Instr::LoadUndefined { dst: reg });
            continue;
        }
        if let Some((_, length)) = sites.next_if(|&(at, _)| at == ip) {
            if let Some(dst) = length {
                code.push(Instr::LoadInt { dst, val: 0 });
                code.push(Instr::JumpIfFalse {
                    cond: reg,
                    target: here + 3,
                });
            } else {
                code.push(Instr::JumpIfTrue {
                    cond: reg,
                    target: here + 2,
                });
                code.push(fc.code[init]);
            }
        }
        code.push(ins);
    }
    install(fc, code, map);
}

pub(super) fn local_calls(fc: &mut FnCompiler<'_>, params: usize, start: usize, scratch: Reg) {
    if fc.uses_arguments
        || fc.arguments_lengths
        || fc.arguments_list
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
    let mut uses = vec![CellUses::default(); n];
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
                        if let Some(u) = uses.get_mut(r as usize) {
                            if cells[r as usize].is_none() {
                                reject(r);
                            } else if u.captured_at.replace(ip).is_some() {
                                u.shared_or_written = true;
                            }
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
                if cells[reg as usize].replace(ip).is_some() {
                    reject(reg);
                }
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
                let u = &mut uses[cell as usize];
                if matches!(ins, Instr::CellGet { .. }) && branched && !u.read {
                    u.read = true;
                } else {
                    u.shared_or_written = true;
                }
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
    let stable = |ip: usize, id: u32| {
        fc.cx.functions[id as usize].upvalues.iter().all(|s| {
            matches!(*s, UpvalSource::ParentLocal(c)
            if c < scratch && !invalid[c as usize].get()
                && cells[c as usize].is_some_and(|at| at < ip))
        })
    };
    // An adjacent boxed declaration can travel with its sole capturing
    // sibling. Both initializers depend only on already-created cells.
    // The sibling is private and never assigned, so it remains a reliable
    // guard even if its body later stores a falsy value in the shared cell.
    let companion = |ip: usize| {
        if ip < 2 || !pairs_enabled() {
            return None;
        }
        let Instr::MakeCell { reg } = fc.code[ip - 1] else {
            return None;
        };
        let h = reg as usize;
        let (at, id) = (*init.get(h)?)?;
        let u = uses[h];
        (at == ip - 2
            && cells[h] == Some(ip - 1)
            && !invalid[h].get()
            && calls[h] == 0
            && u.captured_at == Some(ip)
            && !u.shared_or_written
            && stable(at, id))
        .then_some(h)
    };
    let mut plans = vec![None; n];
    let mut extra = 0;
    for (r, &entry) in init.iter().enumerate() {
        let Some((ip, id)) = entry else { continue };
        if invalid[r].get() || cells[r].is_some() || calls[r] == 0 || !stable(ip, id) {
            continue;
        }
        // Allow a few more branch arms when one guard saves two closures
        // and a cell. Cap duplicate code even for large switch statements.
        let mut plan = Initializer {
            first: ip,
            last: ip,
            guard: r as Reg,
        };
        if let Some(h) = companion(ip).filter(|_| calls[r] <= 6) {
            plan.first -= 2;
            plans[h] = Some(plan);
            extra += 4 * (calls[r] + usize::from(uses[h].read));
        } else if calls[r] <= 2 {
            extra += 2 * calls[r];
        } else {
            continue;
        }
        plans[r] = Some(plan);
    }
    if extra == 0 {
        return;
    }
    // Map a branch to the guard, including jumps directly to a call. Source
    // spans are half-open and use the same mapping for both endpoints.
    let mut map = Vec::with_capacity(fc.code.len() + 1);
    let mut code = Vec::with_capacity(fc.code.len() + extra);
    for (ip, &ins) in fc.code.iter().enumerate() {
        let here = code.len() as u32;
        map.push(here);
        let planned = |reg: Reg| plans.get(reg as usize).copied().flatten();
        match ins {
            Instr::MakeClosure { dst, .. } if ip < start && planned(dst).is_some() => {
                code.push(Instr::LoadUndefined { dst });
                continue;
            }
            Instr::MakeCell { reg } if ip < start && planned(reg).is_some() => continue,
            Instr::Call { callee: reg, .. } | Instr::CellGet { cell: reg, .. } => {
                if let Some(plan) = planned(reg) {
                    let body = &fc.code[plan.first..=plan.last];
                    code.push(Instr::JumpIfTrue {
                        cond: plan.guard,
                        target: here + 1 + body.len() as u32,
                    });
                    code.extend_from_slice(body);
                }
            }
            _ => {}
        }
        code.push(ins);
    }
    install(fc, code, map);
}
