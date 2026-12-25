//! Linear-time structural validator for ZIPP register bytecode [`Program`]s.
//!
//! Validates every structural invariant the VM interpreter and JIT rely on so
//! an externally constructed or decoded [`Program`] (from an embedder frontend
//! or a `ZBC` payload) cannot trigger out-of-bounds panics, forged heap
//! handles, OOM table allocations, or invalid closure/control-flow metadata.
//!
//! Complexity is strictly linear in the total size of the program
//! (`O(|functions| + |classes| + sum(|code| + |tables|))`) and uses zero
//! `unsafe` code.

use crate::bytecode::{
    ClassDef, EvalFlags, FuncProto, Instr, OptReg, Program, Reg, UpvalSource,
    BARE_MATH_BY_NAME, FINALIZE_STAGE_SLOTS, KEY_WRITEBACK, NO_NAME, NO_REG,
};
use crate::value::Value;
use crate::{INLINE_VAL_UPVALS_CAP, STRING_CONST_BIT};

/// Conservative structural upper bound on `Program::global_count` so a
/// malformed program cannot trigger an infallible boot-time allocation OOM
/// before the VM's heap limiter runs.
const MAX_GLOBAL_COUNT: u32 = 1 << 22;

/// Conservative structural upper bound on `Program::classes.len()`.
const MAX_CLASS_COUNT: usize = 1 << 20;

/// Conservative structural upper bound on `Instr::NewSpill::count`.
const MAX_SPILL_SLOTS: u32 = 1 << 20;

/// Precomputed `O(1)` upvalue requirements for a [`FuncProto`] or [`ClassDef`]
/// so `MakeClosure` / `MakeArrow` / `MakeClass` / `ClassAddMember` validate
/// against their defining frame in `O(1)` time (preventing quadratic blowups
/// if a function repeatedly materializes a closure or class with many entries).
#[derive(Clone, Copy, Default)]
struct UpvalReq {
    is_empty: bool,
    is_vals: bool,
    max_parent_local: Option<Reg>,
    max_parent_upval: Option<u16>,
    needs_parent_vals: bool,
    needs_parent_cells: bool,
}

impl UpvalReq {
    fn from_func(fn_idx: usize, f: &FuncProto) -> Result<Self, String> {
        if f.upvalues.is_empty() {
            return Ok(Self {
                is_empty: true,
                ..Self::default()
            });
        }
        let mut any_cell = false;
        let mut any_val = false;
        let mut max_local: Option<Reg> = None;
        let mut max_upval: Option<u16> = None;
        let mut needs_parent_vals = false;
        let mut needs_parent_cells = false;
        for &src in &f.upvalues {
            match src {
                UpvalSource::ParentLocal(r) => {
                    any_cell = true;
                    max_local = Some(max_local.map_or(r, |m| m.max(r)));
                }
                UpvalSource::ParentUpval(i) => {
                    any_cell = true;
                    needs_parent_cells = true;
                    max_upval = Some(max_upval.map_or(i, |m| m.max(i)));
                }
                UpvalSource::ParentLocalVal(r) => {
                    any_val = true;
                    max_local = Some(max_local.map_or(r, |m| m.max(r)));
                }
                UpvalSource::ParentUpvalVal(i) => {
                    any_val = true;
                    needs_parent_vals = true;
                    max_upval = Some(max_upval.map_or(i, |m| m.max(i)));
                }
            }
        }
        if any_cell && any_val {
            return Err(format!(
                "function {fn_idx}: upvalues mix cell and direct-value captures"
            ));
        }
        if any_val && f.upvalues.len() > INLINE_VAL_UPVALS_CAP {
            return Err(format!(
                "function {fn_idx}: direct-value upvalue count {} exceeds cap {INLINE_VAL_UPVALS_CAP}",
                f.upvalues.len()
            ));
        }
        Ok(Self {
            is_empty: false,
            is_vals: any_val,
            max_parent_local: max_local,
            max_parent_upval: max_upval,
            needs_parent_vals,
            needs_parent_cells,
        })
    }

    fn merge(&mut self, other: Self) {
        self.is_empty &= other.is_empty;
        self.is_vals |= other.is_vals;
        if let Some(r) = other.max_parent_local {
            self.max_parent_local = Some(self.max_parent_local.map_or(r, |m| m.max(r)));
        }
        if let Some(i) = other.max_parent_upval {
            self.max_parent_upval = Some(self.max_parent_upval.map_or(i, |m| m.max(i)));
        }
        self.needs_parent_vals |= other.needs_parent_vals;
        self.needs_parent_cells |= other.needs_parent_cells;
    }

    fn check_against_parent(
        self,
        parent_idx: usize,
        ip: usize,
        parent: &FuncProto,
        parent_req: UpvalReq,
        context: &str,
    ) -> Result<(), String> {
        if let Some(r) = self.max_parent_local {
            if r >= parent.reg_count {
                return Err(format!(
                    "function {parent_idx} ip {ip}: {context} captures parent local reg {r} >= reg_count {}",
                    parent.reg_count
                ));
            }
        }
        if let Some(i) = self.max_parent_upval {
            if (i as usize) >= parent.upvalues.len() {
                return Err(format!(
                    "function {parent_idx} ip {ip}: {context} captures parent upvalue {i} >= upvalues.len() {}",
                    parent.upvalues.len()
                ));
            }
        }
        if self.needs_parent_vals && !parent_req.is_vals {
            return Err(format!(
                "function {parent_idx} ip {ip}: {context} expects value-captured parent upvalues"
            ));
        }
        if self.needs_parent_cells && parent_req.is_vals {
            return Err(format!(
                "function {parent_idx} ip {ip}: {context} expects cell-captured parent upvalues"
            ));
        }
        Ok(())
    }
}

/// Validate a constant-pool [`Value`] slot.
///
/// Rejects forged raw heap indices (any `TAG_HEAP` without `STRING_CONST_BIT`),
/// out-of-bounds string constant indices, internal VM sentinels
/// (`UNINITIALIZED`, `HOLE`, `PROP_HOLE`), noncanonical NaNs and malformed tagged payloads.
fn validate_const_value(
    fn_idx: usize,
    slot: usize,
    v: Value,
    str_count: usize,
) -> Result<(), String> {
    if v.is_double() {
        // The JIT uses otherwise impossible NaN payloads as control results.
        // External bytecode must obey the same invariant as Value::num.
        if v.as_f64().is_nan() && v != Value::num(f64::NAN) {
            return Err(format!(
                "function {fn_idx}: constant {slot} has a noncanonical NaN payload"
            ));
        }
        return Ok(());
    }
    if v.is_int() {
        if v.bits() != Value::int(v.as_int()).bits() {
            return Err(format!(
                "function {fn_idx}: constant {slot} has malformed Int payload {:#x}",
                v.bits()
            ));
        }
        return Ok(());
    }
    if v.is_bool() {
        if v != Value::TRUE && v != Value::FALSE {
            return Err(format!(
                "function {fn_idx}: constant {slot} has malformed Bool payload {:#x}",
                v.bits()
            ));
        }
        return Ok(());
    }
    if v.is_null() || v.is_small_bigint() {
        return Ok(());
    }
    if v.is_undefined() {
        // Only exact `Value::UNDEFINED` is allowed (never `UNINITIALIZED`, `HOLE`, `PROP_HOLE`).
        return Ok(());
    }
    if v.is_heap() {
        let idx = v.heap_index();
        if v.bits() != Value::heap(idx).bits() {
            return Err(format!(
                "function {fn_idx}: constant {slot} has malformed Heap payload {:#x}",
                v.bits()
            ));
        }
        if (idx & STRING_CONST_BIT) == 0 {
            return Err(format!(
                "function {fn_idx}: constant {slot} contains raw heap handle {idx} without STRING_CONST_BIT"
            ));
        }
        let si = (idx & !STRING_CONST_BIT) as usize;
        if si >= str_count {
            return Err(format!(
                "function {fn_idx}: constant {slot} string index {si} >= string_constants.len() {str_count}"
            ));
        }
        return Ok(());
    }
    Err(format!(
        "function {fn_idx}: constant {slot} has invalid or internal sentinel bits {:#x}",
        v.bits()
    ))
}

/// Validate a [`Program`] structurally in linear time before booting a VM.
///
/// Checks program metadata, class tables, every function's frame layout,
/// constant pools, upvalue invariants, eval tables, control-flow termination,
/// and every operand of every bytecode instruction.
pub fn validate_program(program: &Program) -> Result<(), String> {
    let fn_count = program.functions.len();
    if fn_count == 0 {
        return Err("program has no functions (missing entry function 0)".into());
    }
    if u32::try_from(fn_count).is_err() {
        return Err(format!("program function count {fn_count} exceeds u32::MAX"));
    }

    let global_count = program.global_count;
    if global_count > MAX_GLOBAL_COUNT {
        return Err(format!(
            "program global_count {global_count} exceeds maximum {MAX_GLOBAL_COUNT}"
        ));
    }
    if program.global_names.len() > global_count as usize {
        return Err(format!(
            "program global_names.len() {} exceeds global_count {global_count}",
            program.global_names.len()
        ));
    }

    let check_global_list = |label: &str, slots: &[u32]| -> Result<(), String> {
        for &slot in slots {
            if slot >= global_count {
                return Err(format!(
                    "program {label} contains global slot {slot} >= global_count {global_count}"
                ));
            }
        }
        Ok(())
    };
    check_global_list("hoisted_globals", &program.hoisted_globals)?;
    check_global_list("decl_globals", &program.decl_globals)?;
    check_global_list("lexical_globals", &program.lexical_globals)?;
    check_global_list("const_globals", &program.const_globals)?;
    check_global_list("module_decl_globals", &program.module_decl_globals)?;
    for (i, imp) in program.module_imports.iter().enumerate() {
        if imp.local_slot != u32::MAX && imp.local_slot >= global_count {
            return Err(format!(
                "program module_imports[{i}].local_slot {} >= global_count {global_count}",
                imp.local_slot
            ));
        }
    }

    let class_count = program.classes.len();
    if class_count > MAX_CLASS_COUNT {
        return Err(format!(
            "program classes.len() {class_count} exceeds maximum {MAX_CLASS_COUNT}"
        ));
    }

    // Pass 1: per-function metadata, pools, and upvalue summary (strictly linear).
    let mut fn_upvals = Vec::with_capacity(fn_count);
    for (fn_idx, f) in program.functions.iter().enumerate() {
        let req = UpvalReq::from_func(fn_idx, f)?;
        if fn_idx == 0 && !req.is_empty {
            return Err("entry function 0 cannot capture upvalues".into());
        }
        if let Some(slot) = f.name_global {
            if slot >= global_count {
                return Err(format!(
                    "function {fn_idx}: name_global {slot} >= global_count {global_count}"
                ));
            }
            if !req.is_empty {
                return Err(format!(
                    "function {fn_idx}: hoisted global function cannot capture upvalues"
                ));
            }
        }
        validate_func_header(fn_idx, f)?;
        fn_upvals.push(req);
    }

    // Pass 2: validate ClassDefs and precompute their combined upvalue requirements.
    let mut class_upvals = Vec::with_capacity(class_count);
    for (cid, cd) in program.classes.iter().enumerate() {
        class_upvals.push(validate_class_def(cid, cd, fn_count, &fn_upvals)?);
    }

    // Pass 3: validate every instruction of every function.
    for (fn_idx, f) in program.functions.iter().enumerate() {
        validate_func_code(program, fn_idx, f, &fn_upvals, &class_upvals)?;
    }

    Ok(())
}

fn validate_func_header(fn_idx: usize, f: &FuncProto) -> Result<(), String> {
    if f.code.is_empty() {
        return Err(format!("function {fn_idx}: empty instruction list"));
    }
    if u32::try_from(f.code.len()).is_err() {
        return Err(format!(
            "function {fn_idx}: instruction count {} exceeds u32::MAX",
            f.code.len()
        ));
    }
    if !matches!(
        f.code.last(),
        Some(
            Instr::Return { .. }
                | Instr::ReturnUndefined
                | Instr::Throw { .. }
                | Instr::Jump { .. }
        )
    ) {
        return Err(format!(
            "function {fn_idx}: code must end with an unconditional terminator (Return, ReturnUndefined, Throw, or Jump)"
        ));
    }
    if f.reg_count == 0 {
        return Err(format!(
            "function {fn_idx}: reg_count must be at least 1 (slot 0 holds `this`)"
        ));
    }
    let min_regs = 1usize + f.param_count as usize;
    if (f.reg_count as usize) < min_regs {
        return Err(format!(
            "function {fn_idx}: reg_count {} < 1 + param_count ({min_regs})",
            f.reg_count
        ));
    }
    if let Some(rr) = f.rest_reg {
        if rr >= f.reg_count {
            return Err(format!(
                "function {fn_idx}: rest_reg {rr} >= reg_count {}",
                f.reg_count
            ));
        }
    }
    if let Some(ar) = f.arguments_reg {
        if ar >= f.reg_count {
            return Err(format!(
                "function {fn_idx}: arguments_reg {ar} >= reg_count {}",
                f.reg_count
            ));
        }
    }
    for &r in f.val_capture_regs.iter() {
        if r >= f.reg_count {
            return Err(format!(
                "function {fn_idx}: val_capture_regs entry {r} >= reg_count {}",
                f.reg_count
            ));
        }
    }

    let str_count = f.string_constants.len();
    for (slot, &v) in f.constants.iter().enumerate() {
        validate_const_value(fn_idx, slot, v, str_count)?;
    }

    let mut prev_wtf8: Option<u32> = None;
    for &si in f.wtf8_consts.iter() {
        if (si as usize) >= str_count {
            return Err(format!(
                "function {fn_idx}: wtf8_consts index {si} >= string_constants.len() {str_count}"
            ));
        }
        if let Some(prev) = prev_wtf8 {
            if si < prev {
                return Err(format!(
                    "function {fn_idx}: wtf8_consts is not sorted ({prev} > {si})"
                ));
            }
        }
        prev_wtf8 = Some(si);
    }

    for (site_idx, (bindings, _, _)) in f.eval_sites.iter().enumerate() {
        for (b_idx, (_, kind, idx)) in bindings.iter().enumerate() {
            match *kind {
                0 | 3 => {
                    if *idx >= f.reg_count {
                        return Err(format!(
                            "function {fn_idx}: eval_sites[{site_idx}][{b_idx}] reg {idx} >= reg_count {}",
                            f.reg_count
                        ));
                    }
                }
                1 | 2 => {
                    if (*idx as usize) >= f.upvalues.len() {
                        return Err(format!(
                            "function {fn_idx}: eval_sites[{site_idx}][{b_idx}] upval {idx} >= upvalues.len() {}",
                            f.upvalues.len()
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "function {fn_idx}: eval_sites[{site_idx}][{b_idx}] has invalid binding kind {other}"
                    ));
                }
            }
        }
    }

    Ok(())
}

fn validate_class_def(
    cid: usize,
    cd: &ClassDef,
    fn_count: usize,
    fn_upvals: &[UpvalReq],
) -> Result<UpvalReq, String> {
    let mut combined = UpvalReq {
        is_empty: true,
        ..UpvalReq::default()
    };
    let mut check_member = |label: &str, fid: u32, allow_placeholder: bool| -> Result<(), String> {
        if allow_placeholder && fid == u32::MAX {
            return Ok(());
        }
        if (fid as usize) >= fn_count {
            return Err(format!(
                "class {cid}: {label} func_id {fid} >= functions.len() {fn_count}"
            ));
        }
        let req = fn_upvals[fid as usize];
        if req.is_vals {
            return Err(format!(
                "class {cid}: {label} func_id {fid} uses direct-value upvalues (class members must use cell upvalues)"
            ));
        }
        combined.merge(req);
        Ok(())
    };

    if let Some(fid) = cd.ctor {
        check_member("ctor", fid, false)?;
    }
    if let Some(fid) = cd.field_thunk {
        check_member("field_thunk", fid, false)?;
    }
    for (_, fid) in &cd.methods {
        check_member("method", *fid, true)?;
    }
    for (_, fid) in &cd.getters {
        check_member("getter", *fid, true)?;
    }
    for (_, fid) in &cd.setters {
        check_member("setter", *fid, true)?;
    }
    for (_, fid) in &cd.statics {
        check_member("static", *fid, false)?;
    }
    for (_, fid) in &cd.static_getters {
        check_member("static_getter", *fid, true)?;
    }
    for (_, fid) in &cd.static_setters {
        check_member("static_setter", *fid, true)?;
    }

    if let Some(plan) = cd.dec_plan.as_ref() {
        for (i, elem) in plan.elements.iter().enumerate() {
            if elem.kind > 4 {
                return Err(format!(
                    "class {cid}: dec_plan.elements[{i}] has invalid kind {}",
                    elem.kind
                ));
            }
        }
    }

    Ok(combined)
}

fn validate_func_code(
    program: &Program,
    fn_idx: usize,
    f: &FuncProto,
    fn_upvals: &[UpvalReq],
    class_upvals: &[UpvalReq],
) -> Result<(), String> {
    let reg_count = f.reg_count;
    let code_len = f.code.len();
    let const_count = f.constants.len();
    let str_count = f.string_constants.len();
    let bigint_count = f.bigint_consts.len();
    let upval_count = f.upvalues.len();
    let global_count = program.global_count;
    let fn_count = program.functions.len();
    let class_count = program.classes.len();
    let self_req = fn_upvals[fn_idx];

    for (ip, instr) in f.code.iter().enumerate() {
        let reg = |r: Reg| -> Result<(), String> {
            if r >= reg_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: register {r} >= reg_count {reg_count}"
                ));
            }
            Ok(())
        };
        let opt_reg = |r: Option<Reg>| -> Result<(), String> {
            if let Some(r) = r {
                reg(r)?;
            }
            Ok(())
        };
        let opt_reg_compact = |r: OptReg| -> Result<(), String> {
            if let Some(r) = r.get() {
                reg(r)?;
            }
            Ok(())
        };
        let reg_range = |base: Reg, count: u16| -> Result<(), String> {
            let end = (base as usize).checked_add(count as usize);
            if end.is_none_or(|e| e > reg_count as usize) {
                return Err(format!(
                    "function {fn_idx} ip {ip}: register range {base}..+{count} exceeds reg_count {reg_count}"
                ));
            }
            Ok(())
        };
        let reg_pair_range = |base: Reg, pairs: u16| -> Result<(), String> {
            let total = (pairs as usize).checked_mul(2);
            let end = total.and_then(|n| (base as usize).checked_add(n));
            if end.is_none_or(|e| e > reg_count as usize) {
                return Err(format!(
                    "function {fn_idx} ip {ip}: decorator pair register range {base}..+2*{pairs} exceeds reg_count {reg_count}"
                ));
            }
            Ok(())
        };
        let target = |t: u32| -> Result<(), String> {
            if (t as usize) >= code_len {
                return Err(format!(
                    "function {fn_idx} ip {ip}: jump target {t} >= code.len() {code_len}"
                ));
            }
            Ok(())
        };
        let const_idx = |idx: u32| -> Result<(), String> {
            if (idx as usize) >= const_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: constant index {idx} >= constants.len() {const_count}"
                ));
            }
            Ok(())
        };
        let str_idx = |idx: u32| -> Result<(), String> {
            if (idx as usize) >= str_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: string constant index {idx} >= string_constants.len() {str_count}"
                ));
            }
            Ok(())
        };
        let str_range = |start: u32, count: u16| -> Result<(), String> {
            let end = (start as usize).checked_add(count as usize);
            if end.is_none_or(|e| e > str_count) {
                return Err(format!(
                    "function {fn_idx} ip {ip}: string constant range {start}..+{count} exceeds string_constants.len() {str_count}"
                ));
            }
            Ok(())
        };
        let bigint_idx = |idx: u32| -> Result<(), String> {
            if (idx as usize) >= bigint_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: bigint constant index {idx} >= bigint_consts.len() {bigint_count}"
                ));
            }
            Ok(())
        };
        let global_idx = |idx: u32| -> Result<(), String> {
            if idx >= global_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: global slot {idx} >= global_count {global_count}"
                ));
            }
            Ok(())
        };
        let func_idx = |fid: u32| -> Result<(), String> {
            if (fid as usize) >= fn_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: func_id {fid} >= functions.len() {fn_count}"
                ));
            }
            Ok(())
        };
        let class_idx = |cid: u32| -> Result<(), String> {
            if (cid as usize) >= class_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: class_id {cid} >= classes.len() {class_count}"
                ));
            }
            Ok(())
        };
        let upval_idx = |idx: u16| -> Result<(), String> {
            if (idx as usize) >= upval_count {
                return Err(format!(
                    "function {fn_idx} ip {ip}: upvalue index {idx} >= upvalues.len() {upval_count}"
                ));
            }
            Ok(())
        };
        let dec_elem = |cid: u32, elem: u16| -> Result<(), String> {
            class_idx(cid)?;
            let plan = program.classes[cid as usize].dec_plan.as_ref().ok_or_else(|| {
                format!("function {fn_idx} ip {ip}: decorator op references class {cid} without dec_plan")
            })?;
            if (elem as usize) >= plan.elements.len() {
                return Err(format!(
                    "function {fn_idx} ip {ip}: decorator element {elem} >= class {cid} dec_plan.elements.len() {}",
                    plan.elements.len()
                ));
            }
            Ok(())
        };

        // Exhaustive match over EVERY `Instr` variant (no catch-all wildcard):
        // adding a new bytecode instruction forces explicit validation here.
        match *instr {
            Instr::LoadConst { dst, idx } => {
                reg(dst)?;
                const_idx(idx)?;
            }
            Instr::LoadInt { dst, val: _ }
            | Instr::LoadUndefined { dst }
            | Instr::LoadNewTarget { dst }
            | Instr::LoadCallee { dst }
            | Instr::LoadHole { dst }
            | Instr::LoadNull { dst }
            | Instr::LoadBool { dst, val: _ }
            | Instr::NewObject { dst, hint: _ }
            | Instr::LoadBigInt { dst, value: _ }
            | Instr::ImportMeta { dst }
            | Instr::OpenUsingScope { dst }
            | Instr::TemplateGetCached { dst, site: _ } => {
                reg(dst)?;
            }
            Instr::NewSpill { dst, count } => {
                reg(dst)?;
                if count > MAX_SPILL_SLOTS {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: NewSpill count {count} exceeds maximum {MAX_SPILL_SLOTS}"
                    ));
                }
            }
            Instr::LoadClassValue { dst, class_id }
            | Instr::SuperCtorFetch {
                dst,
                home_class_id: class_id,
            }
            | Instr::SuperBase {
                dst,
                home_class_id: class_id,
            } => {
                reg(dst)?;
                class_idx(class_id)?;
            }
            Instr::Move { dst, src }
            | Instr::Neg { dst, a: src }
            | Instr::ToNum { dst, a: src }
            | Instr::BitNot { dst, a: src }
            | Instr::AddInt {
                dst,
                a: src,
                imm: _,
                upd: _,
            }
            | Instr::Pad2Concat {
                dst,
                src,
                zero: _,
            }
            | Instr::Pad2Conditional { dst, src }
            | Instr::Not { dst, a: src }
            | Instr::ToStr { dst, a: src }
            | Instr::TypeOf { dst, a: src }
            | Instr::TypeOfIs {
                dst,
                a: src,
                code: _,
                neg: _,
            }
            | Instr::ArrayAppend {
                arr: dst,
                val: src,
                spread: _,
            }
            | Instr::ArrayRest {
                dst,
                src,
                start: _,
            }
            | Instr::ObjectSpread { target: dst, src }
            | Instr::Yield { dst, val: src }
            | Instr::Await { dst, val: src }
            | Instr::IterPrime { dst, iter: src }
            | Instr::IterCloseFinally {
                iter: dst,
                kind_reg: src,
            }
            | Instr::SetHomeObject {
                method: dst,
                home: src,
            }
            | Instr::SuperGetObjComputed { dst, key: src }
            | Instr::SuperSetObjComputed { key: dst, val: src }
            | Instr::PushFieldKey {
                class: dst,
                key: src,
            }
            | Instr::NewWeakRef {
                dst,
                target: src,
            }
            | Instr::NewFinalizationRegistry {
                dst,
                cleanup: src,
            }
            | Instr::NewPromise {
                dst,
                executor: src,
            }
            | Instr::CellGet { dst, cell: src }
            | Instr::CellSet { cell: dst, src }
            | Instr::CellSetChecked { cell: dst, src }
            | Instr::LoadSpill {
                dst,
                vec: src,
                idx: _,
            }
            | Instr::StoreSpill {
                vec: dst,
                idx: _,
                src,
            }
            | Instr::ToObject { dst, src }
            | Instr::BigIntFrom { dst, arg: src }
            | Instr::ForInKeys { dst, obj: src }
            | Instr::LenOf { dst, obj: src }
            | Instr::ArgsObject {
                args: dst,
                kind: _,
                f: src,
            }
            | Instr::ToConcatKey { dst, src }
            | Instr::SetLiteralProto { obj: dst, val: src }
            | Instr::EndFinally {
                kind_reg: dst,
                val_reg: src,
            }
            | Instr::RegisterDisposable {
                scope: dst,
                val: src,
            }
            | Instr::RegisterAsyncDisposable {
                scope: dst,
                val: src,
            }
            | Instr::SetRaw { arr: dst, raw: src }
            | Instr::DateParse { dst, src }
            | Instr::GetIterator { dst, src }
            | Instr::GetIteratorObj { dst, src }
            | Instr::IterToArray {
                dst,
                src,
                count: _,
            } => {
                reg(dst)?;
                reg(src)?;
            }
            Instr::LoadGlobal { dst, idx }
            | Instr::LoadGlobalOrUndefined { dst, idx }
            | Instr::LoadGlobalDyn { dst, idx }
            | Instr::LoadGlobalOrUndefinedDyn { dst, idx }
            | Instr::EvalScopeHas { dst, idx }
            | Instr::DeleteGlobal { dst, slot: idx } => {
                reg(dst)?;
                global_idx(idx)?;
            }
            Instr::StoreGlobal { idx, src }
            | Instr::StoreGlobalStrict { idx, src }
            | Instr::StoreGlobalResolved { idx, src }
            | Instr::StoreGlobalDyn { idx, src }
            | Instr::EvalScopeSet { idx, src } => {
                global_idx(idx)?;
                reg(src)?;
            }
            Instr::CheckGlobalResolvable { idx } => {
                global_idx(idx)?;
            }
            Instr::Add { dst, a, b }
            | Instr::Sub { dst, a, b }
            | Instr::Mul { dst, a, b }
            | Instr::Div { dst, a, b }
            | Instr::Mod { dst, a, b }
            | Instr::Bitwise { dst, a, b, op: _ }
            | Instr::Pow { dst, a, b }
            | Instr::StrConcat { dst, a, b }
            | Instr::StrAppendInPlace { dst, a, b }
            | Instr::StrConcatChain { dst, a, b }
            | Instr::Lt { dst, a, b }
            | Instr::Le { dst, a, b }
            | Instr::Gt { dst, a, b }
            | Instr::Ge { dst, a, b }
            | Instr::Eq { dst, a, b }
            | Instr::Ne { dst, a, b }
            | Instr::LooseEq { dst, a, b }
            | Instr::LooseNe { dst, a, b }
            | Instr::TypeOfSame {
                dst,
                a,
                b,
                neg: _,
            }
            | Instr::AsyncYieldDelegate {
                mode_dst: dst,
                val_dst: a,
                val: b,
            }
            | Instr::YieldDelegate {
                mode_dst: dst,
                val_dst: a,
                val: b,
            }
            | Instr::GetAsyncIterator {
                dst,
                src: a,
                sync_dst: b,
            }
            | Instr::CallSpread {
                dst,
                callee: a,
                args: b,
            }
            | Instr::NewSpread {
                dst,
                callee: a,
                args: b,
            }
            | Instr::InstanceOfDyn {
                dst,
                val: a,
                ctor: b,
            }
            | Instr::HasProp {
                dst,
                key: a,
                obj: b,
                brand: _,
            }
            | Instr::NewRegExp {
                dst,
                pattern: a,
                flags: b,
                is_construct: _,
            }
            | Instr::GetIndex {
                dst,
                obj: a,
                key: b,
            }
            | Instr::SetIndex {
                obj: dst,
                key: a,
                val: b,
            }
            | Instr::ClassStaticField {
                class: dst,
                key: a,
                val: b,
            }
            | Instr::ToPropKey {
                dst,
                obj: a,
                src: b,
            }
            | Instr::DefineAccessor {
                obj: dst,
                key: a,
                func: b,
                is_setter: _,
            }
            | Instr::InitDataPropDyn {
                obj: dst,
                key: a,
                val: b,
            }
            | Instr::DeleteIndex {
                dst,
                obj: a,
                key: b,
                strict: _,
            }
            | Instr::DisposeScope {
                scope: dst,
                kind_reg: a,
                val_reg: b,
            }
            | Instr::AsyncDisposeNext {
                scope: dst,
                res: a,
                done: b,
            }
            | Instr::MergeDispose {
                kind_reg: dst,
                val_reg: a,
                err: b,
            } => {
                reg(dst)?;
                reg(a)?;
                reg(b)?;
            }
            Instr::AddRightPair {
                dst,
                a,
                b,
                c,
                in_place: _,
            }
            | Instr::IsArray {
                dst,
                a,
                callee: b,
                this_v: c,
            }
            | Instr::ForInLive {
                dst,
                obj: a,
                key: b,
                recv: c,
            }
            | Instr::JsonParse {
                dst,
                a,
                callee: b,
                this_v: c,
            }
            | Instr::CallWithThisSpread {
                dst,
                callee: a,
                this_v: b,
                args: c,
            }
            | Instr::CallMethodComputedSpread {
                dst,
                obj: a,
                key: b,
                args: c,
            }
            | Instr::MathSpread {
                dst,
                op: _,
                callee: a,
                this_v: b,
                args: c,
            }
            | Instr::ObjectKeys {
                dst,
                obj: a,
                callee: b,
                this_v: c,
            }
            | Instr::ObjectValues {
                dst,
                obj: a,
                callee: b,
                this_v: c,
            }
            | Instr::ObjectEntries {
                dst,
                obj: a,
                callee: b,
                this_v: c,
            } => {
                reg(dst)?;
                reg(a)?;
                reg(b)?;
                reg(c)?;
            }
            Instr::StrAppendIndex {
                dst,
                a,
                obj,
                key,
                scratch,
            }
            | Instr::JsonStringify {
                dst,
                val: a,
                space: obj,
                callee: key,
                this_v: scratch,
            }
            | Instr::AsyncIterThrowStep {
                dst,
                has_dst: a,
                iter: obj,
                exc: key,
                sync: scratch,
            }
            | Instr::ForAwaitNext {
                dst,
                iter: a,
                idx: obj,
                next: key,
                sync: scratch,
            }
            | Instr::AsyncIterReturnStep {
                dst,
                has_dst: a,
                iter: obj,
                ret: key,
                sync: scratch,
            }
            | Instr::ArrayFrom {
                dst,
                src: a,
                mapfn: obj,
                callee: key,
                this_v: scratch,
                argc: _,
            } => {
                reg(dst)?;
                reg(a)?;
                reg(obj)?;
                reg(key)?;
                reg(scratch)?;
            }
            Instr::IterNext {
                value_dst,
                done_dst,
                iter,
                idx,
                next,
                pair: _,
            } => {
                reg(value_dst)?;
                reg(done_dst)?;
                reg(iter)?;
                reg(idx)?;
                if next != NO_REG {
                    reg(next)?;
                }
            }
            Instr::AsyncIterNextStep { dst, iter, idx, sent, next_fn, sync } => {
                for r in [dst, iter, idx, sent, next_fn, sync] {
                    reg(r)?;
                }
            }
            Instr::IterDelegate {
                value_dst,
                done_dst,
                ret_dst,
                iter,
                mode,
                sent,
            } => {
                reg(value_dst)?;
                reg(done_dst)?;
                reg(ret_dst)?;
                reg(iter)?;
                reg(mode)?;
                reg(sent)?;
            }
            Instr::ObjectRest {
                dst,
                src,
                exclude_start,
                exclude_count,
            } => {
                reg(dst)?;
                reg(src)?;
                str_range(exclude_start, exclude_count)?;
            }
            Instr::ObjectRestDyn {
                dst,
                src,
                keys_base,
                n,
            } => {
                reg(dst)?;
                reg(src)?;
                reg_range(keys_base, n)?;
            }
            Instr::DecKey {
                class,
                elem,
                key,
                class_id,
            } => {
                reg(class)?;
                reg(key)?;
                dec_elem(class_id, elem)?;
            }
            Instr::DecElem {
                class,
                elem,
                arg_base,
                argc,
                class_id,
            } => {
                reg(class)?;
                reg_pair_range(arg_base, argc)?;
                dec_elem(class_id, elem)?;
            }
            Instr::DecClass {
                class,
                arg_base,
                argc,
            } => {
                reg(class)?;
                reg_pair_range(arg_base, argc)?;
            }
            Instr::DecInits {
                class_id,
                which,
                elem,
                recv,
            } => {
                reg(recv)?;
                if which > 3 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: DecInits has invalid `which` {which}"
                    ));
                }
                if which == 3 {
                    dec_elem(class_id, elem)?;
                } else {
                    class_idx(class_id)?;
                }
            }
            Instr::DecField {
                class_id,
                elem,
                val,
                recv,
            } => {
                reg(val)?;
                reg(recv)?;
                dec_elem(class_id, elem)?;
            }
            Instr::MakeClass {
                dst,
                class_id,
                parent,
            } => {
                reg(dst)?;
                opt_reg(parent)?;
                class_idx(class_id)?;
                class_upvals[class_id as usize].check_against_parent(
                    fn_idx,
                    ip,
                    f,
                    self_req,
                    "MakeClass",
                )?;
            }
            Instr::ThisCheck { src }
            | Instr::RequireObject { val: src }
            | Instr::IterClose { iter: src }
            | Instr::IterCloseQuiet { iter: src }
            | Instr::MakeCell { reg: src }
            | Instr::MakeCellTdz { reg: src }
            | Instr::MakeCellFnName { reg: src }
            | Instr::MarkCellConst { reg: src }
            | Instr::CheckCoercible { src }
            | Instr::Throw { src }
            | Instr::TemplateSetCached { site: _, src }
            | Instr::Return { src } => {
                reg(src)?;
            }
            Instr::GenStart
            | Instr::PopHandler
            | Instr::PopFinally
            | Instr::ReturnUndefined => {}
            Instr::SuperCtor {
                ctor,
                home_class_id,
                arg_base,
                argc,
            } => {
                reg(ctor)?;
                class_idx(home_class_id)?;
                reg_range(arg_base, argc)?;
            }
            Instr::SuperCtorSpread {
                ctor,
                home_class_id,
                args,
            } => {
                reg(ctor)?;
                class_idx(home_class_id)?;
                reg(args)?;
            }
            Instr::SuperMethod {
                dst,
                home_class_id,
                base,
                name,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                reg(base)?;
                str_idx(name as u32)?;
                reg_range(arg_base, argc)?;
            }
            Instr::SuperGet {
                dst,
                home_class_id,
                name,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                str_idx(name)?;
            }
            Instr::SuperGetComputed {
                dst,
                home_class_id,
                key,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                reg(key)?;
            }
            Instr::SuperGetRef {
                dst,
                home_class_id,
                name,
                receiver,
                is_static: _,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                str_idx(name)?;
                reg(receiver)?;
            }
            Instr::SuperGetRefComputed {
                dst,
                home_class_id,
                key,
                receiver,
                is_static: _,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                reg(key)?;
                reg(receiver)?;
            }
            Instr::SuperMethodComputed {
                dst,
                home_class_id,
                base,
                key,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                reg(base)?;
                reg(key)?;
                reg_range(arg_base, argc)?;
            }
            Instr::SuperSet {
                base,
                home_class_id,
                name,
                val,
            } => {
                reg(base)?;
                class_idx(home_class_id)?;
                str_idx(name)?;
                reg(val)?;
            }
            Instr::SuperSetComputed {
                base,
                home_class_id,
                key,
                val,
            } => {
                reg(base)?;
                class_idx(home_class_id)?;
                reg(key)?;
                reg(val)?;
            }
            Instr::SuperGetObj { dst, name } => {
                reg(dst)?;
                str_idx(name)?;
            }
            Instr::SuperSetObj { name, val } => {
                str_idx(name)?;
                reg(val)?;
            }
            Instr::SuperMethodObj {
                dst,
                name,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                str_idx(name)?;
                reg_range(arg_base, argc)?;
            }
            Instr::SuperMethodObjComputed {
                dst,
                key,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg(key)?;
                reg_range(arg_base, argc)?;
            }
            Instr::New {
                dst,
                callee,
                arg_base,
                argc,
            }
            | Instr::GlobalFn {
                dst,
                op: _,
                callee,
                arg_base,
                argc,
            }
            | Instr::Call {
                dst,
                callee,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg(callee)?;
                reg_range(arg_base, argc)?;
            }
            Instr::FieldInit {
                key_index: _,
                val,
                class_id,
                named: _,
            } => {
                reg(val)?;
                if class_id != u32::MAX {
                    class_idx(class_id)?;
                }
            }
            Instr::ArrayCtor {
                dst,
                callee,
                arg_base,
                argc,
                is_construct: _,
            } => {
                reg(dst)?;
                opt_reg(callee)?;
                reg_range(arg_base, argc)?;
            }
            Instr::NewMap { dst, src }
            | Instr::NewSet { dst, src }
            | Instr::NewWeakMap { dst, src }
            | Instr::NewWeakSet { dst, src }
            | Instr::MakeSymbol { dst, desc: src } => {
                reg(dst)?;
                opt_reg(src)?;
            }
            Instr::NewBox { dst, kind, arg } => {
                reg(dst)?;
                opt_reg(arg)?;
                if kind > 2 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: NewBox has invalid kind {kind}"
                    ));
                }
            }
            Instr::CallMethodSpread {
                dst,
                obj,
                name,
                args,
            } => {
                reg(dst)?;
                reg(obj)?;
                str_idx(name)?;
                reg(args)?;
            }
            Instr::SuperMethodSpread {
                dst,
                home_class_id,
                name,
                args,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                str_idx(name)?;
                reg(args)?;
            }
            Instr::SuperMethodComputedSpread {
                dst,
                home_class_id,
                key,
                args,
            } => {
                reg(dst)?;
                class_idx(home_class_id)?;
                reg(key)?;
                reg(args)?;
            }
            Instr::MathOp {
                dst,
                op: _,
                callee,
                this_v,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg_range(arg_base, argc)?;
                if callee == NO_REG {
                    if this_v != BARE_MATH_BY_NAME {
                        global_idx(this_v as u32)?;
                    }
                } else {
                    reg(callee)?;
                    reg(this_v)?;
                }
            }
            Instr::StaticFn {
                dst,
                op: _,
                callee,
                this_v,
                arg_base,
                argc,
            }
            | Instr::RegExpMethod {
                dst,
                op: _,
                callee,
                this_v,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg(callee)?;
                reg(this_v)?;
                reg_range(arg_base, argc)?;
            }
            Instr::WithHas { dst, obj, name }
            | Instr::WithGet {
                dst,
                obj,
                name,
                strict: _,
            }
            | Instr::GetProp { dst, obj, name }
            | Instr::DeleteProp {
                dst,
                obj,
                name,
                strict: _,
            } => {
                reg(dst)?;
                reg(obj)?;
                str_idx(name)?;
            }
            Instr::WithSet {
                obj,
                name,
                val,
                strict: _,
            }
            | Instr::SetProp {
                obj,
                name,
                val,
                strict: _,
            }
            | Instr::SetPrivate { obj, name, val }
            | Instr::InitDataProp { obj, name, val }
            | Instr::AppendDataProp { obj, name, val }
            | Instr::DefineField { obj, name, val } => {
                reg(obj)?;
                str_idx(name)?;
                reg(val)?;
            }
            Instr::Jump { target: t } | Instr::JumpFinally { target: t, floor: _ } => {
                target(t)?;
            }
            Instr::JumpIfFalse { cond, target: t } | Instr::JumpIfTrue { cond, target: t } => {
                reg(cond)?;
                target(t)?;
            }
            Instr::JumpIfNotLt { a, b, target: t } | Instr::JumpIfNotLe { a, b, target: t } => {
                reg(a)?;
                reg(b)?;
                target(t)?;
            }
            Instr::MakeFunc { dst, func_id } => {
                reg(dst)?;
                func_idx(func_id)?;
                if !fn_upvals[func_id as usize].is_empty {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: MakeFunc targets closure func_id {func_id} with upvalues"
                    ));
                }
            }
            Instr::MakeClosure { dst, func_id } => {
                reg(dst)?;
                func_idx(func_id)?;
                fn_upvals[func_id as usize].check_against_parent(
                    fn_idx,
                    ip,
                    f,
                    self_req,
                    "MakeClosure",
                )?;
            }
            Instr::MakeArrow {
                dst,
                func_id,
                this_reg,
            } => {
                reg(dst)?;
                reg(this_reg)?;
                func_idx(func_id)?;
                fn_upvals[func_id as usize].check_against_parent(
                    fn_idx,
                    ip,
                    f,
                    self_req,
                    "MakeArrow",
                )?;
            }
            Instr::UpvalGet { dst, idx } => {
                reg(dst)?;
                upval_idx(idx)?;
            }
            Instr::UpvalSet { idx, src } => {
                upval_idx(idx)?;
                reg(src)?;
                if self_req.is_vals {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: UpvalSet in value-captured closure"
                    ));
                }
            }
            Instr::LoadUpvalDyn { dst, idx, name } => {
                reg(dst)?;
                upval_idx(idx)?;
                global_idx(name)?;
            }
            Instr::StoreUpvalDyn { idx, src, name } => {
                upval_idx(idx)?;
                reg(src)?;
                global_idx(name)?;
                if self_req.is_vals {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: StoreUpvalDyn in value-captured closure"
                    ));
                }
            }
            Instr::NewArray {
                dst,
                arg_base,
                argc,
            }
            | Instr::DateNew {
                dst,
                arg_base,
                argc,
            }
            | Instr::DateUTC {
                dst,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg_range(arg_base, argc)?;
            }
            Instr::NewPlannedObject { dst, plan } => {
                reg(dst)?;
                let p = f.static_key_plans.get(plan as usize).ok_or_else(|| {
                    format!(
                        "function {fn_idx} ip {ip}: static_key_plan {plan} >= static_key_plans.len() {}",
                        f.static_key_plans.len()
                    )
                })?;
                if !p.runtime_valid() || p.len() > 256 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: invalid static_key_plan {plan}"
                    ));
                }
            }
            Instr::FinalizeObject {
                dst,
                plan,
                val_base,
                count,
            } => {
                reg(dst)?;
                reg_range(val_base, count)?;
                let p = f.static_key_plans.get(plan as usize).ok_or_else(|| {
                    format!(
                        "function {fn_idx} ip {ip}: static_key_plan {plan} >= static_key_plans.len() {}",
                        f.static_key_plans.len()
                    )
                })?;
                if !p.runtime_valid()
                    || p.is_empty()
                    || p.len() > FINALIZE_STAGE_SLOTS
                    || p.len() != count as usize
                {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: FinalizeObject plan {plan} mismatch (len={}, count={count})",
                        p.len()
                    ));
                }
            }
            Instr::FinalizeObjectKeyed {
                dst,
                key_base,
                count,
                computed,
            } => {
                reg(dst)?;
                reg_pair_range(key_base, count)?;
                if count == 0
                    || count as usize > FINALIZE_STAGE_SLOTS
                    || computed == 0
                    || computed > count
                {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: FinalizeObjectKeyed with count {count}, computed {computed}"
                    ));
                }
            }
            Instr::NewError {
                dst,
                kind,
                arg,
                opts,
                errors,
            } => {
                reg(dst)?;
                opt_reg_compact(arg)?;
                opt_reg_compact(opts)?;
                opt_reg_compact(errors)?;
                if kind > 7 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: NewError has invalid kind {kind}"
                    ));
                }
            }
            Instr::LoadBigIntBig { dst, idx } => {
                reg(dst)?;
                bigint_idx(idx)?;
            }
            Instr::RegExpLitProbe {
                dst,
                pattern,
                flags,
            } => {
                reg(dst)?;
                const_idx(pattern)?;
                const_idx(flags)?;
            }
            Instr::RegExpLitTest {
                dst,
                arg,
                pattern,
                flags,
            } => {
                reg(dst)?;
                reg(arg)?;
                const_idx(pattern)?;
                const_idx(flags)?;
            }
            Instr::GetIndexConcat {
                dst,
                obj,
                name,
                key,
            }
            | Instr::DeleteIndexConcat {
                dst,
                obj,
                name,
                key,
                strict: _,
            } => {
                reg(dst)?;
                reg(obj)?;
                str_idx(name)?;
                reg(key)?;
            }
            Instr::SetIndexConcat {
                obj,
                name,
                key,
                val,
            } => {
                reg(obj)?;
                str_idx(name)?;
                reg(key)?;
                reg(val)?;
            }
            Instr::ImportCall {
                dst,
                spec,
                phase,
                opts,
            } => {
                reg(dst)?;
                reg(spec)?;
                opt_reg(opts)?;
                if phase > 2 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: ImportCall has invalid phase {phase}"
                    ));
                }
            }
            Instr::SetFnNameFromKey { func, key, prefix } => {
                reg(func)?;
                reg(key)?;
                if prefix > 2 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: SetFnNameFromKey has invalid prefix {prefix}"
                    ));
                }
            }
            Instr::TailCall {
                callee,
                arg_base,
                argc,
            } => {
                reg(callee)?;
                reg_range(arg_base, argc)?;
            }
            Instr::TailCallWithThis {
                callee,
                this_v,
                arg_base,
                argc,
            } => {
                reg(callee)?;
                reg(this_v)?;
                reg_range(arg_base, argc)?;
            }
            Instr::CallWithThis {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                name,
            } => {
                reg(dst)?;
                reg(callee)?;
                reg(this_v)?;
                reg_range(arg_base, argc)?;
                if name != NO_NAME {
                    str_idx(name)?;
                }
            }
            Instr::DirectEval {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                this_reg,
                call,
            } => {
                reg(dst)?;
                reg(callee)?;
                reg(this_v)?;
                reg(this_reg)?;
                let ec = f.eval_calls.get(call as usize).ok_or_else(|| {
                    format!(
                        "function {fn_idx} ip {ip}: DirectEval call {call} >= eval_calls.len() {}",
                        f.eval_calls.len()
                    )
                })?;
                if ec.flags.has(EvalFlags::ARGS_ARRAY) {
                    reg(arg_base)?;
                    if argc != 0 {
                        return Err(format!(
                            "function {fn_idx} ip {ip}: DirectEval with ARGS_ARRAY must have argc == 0 (got {argc})"
                        ));
                    }
                } else {
                    reg_range(arg_base, argc)?;
                }
                if ec.home_class != u32::MAX {
                    class_idx(ec.home_class)?;
                }
                if ec.site != u16::MAX && (ec.site as usize) >= f.eval_sites.len() {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: DirectEval site {} >= eval_sites.len() {}",
                        ec.site,
                        f.eval_sites.len()
                    ));
                }
            }
            Instr::CallMethod {
                dst,
                obj,
                name,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg(obj)?;
                str_idx(name)?;
                reg_range(arg_base, argc)?;
            }
            Instr::CallMethodComputed {
                dst,
                obj,
                key,
                arg_base,
                argc,
            } => {
                reg(dst)?;
                reg(obj)?;
                reg(key)?;
                reg_range(arg_base, argc)?;
            }
            Instr::PushHandler {
                catch_target,
                catch_reg,
            } => {
                target(catch_target)?;
                reg(catch_reg)?;
            }
            Instr::PushFinally {
                target: t,
                kind_reg,
                val_reg,
            } => {
                target(t)?;
                reg(kind_reg)?;
                reg(val_reg)?;
            }
            Instr::ClassAddMember {
                class,
                key,
                func,
                kind,
            } => {
                reg(class)?;
                reg(key)?;
                func_idx(func)?;
                let base_kind = kind & !KEY_WRITEBACK;
                if base_kind > 5 {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: ClassAddMember has invalid kind {kind}"
                    ));
                }
                let child_req = fn_upvals[func as usize];
                if child_req.is_vals {
                    return Err(format!(
                        "function {fn_idx} ip {ip}: ClassAddMember func {func} uses direct-value upvalues"
                    ));
                }
                child_req.check_against_parent(fn_idx, ip, f, self_req, "ClassAddMember")?;
            }

            // ── Python frontend fast-path opcodes ──────────────────────────
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyArith {
                op: _,
                dst,
                a,
                b,
                slow,
            }
            | Instr::PyCompare {
                op: _,
                dst,
                a,
                b,
                slow,
            }
            | Instr::PyStrItem {
                dst,
                s: a,
                k: b,
                slow,
            }
            | Instr::PyGenNext {
                dst,
                next: a,
                this: b,
                slow,
            }
            | Instr::PyLen {
                dst,
                v: a,
                rt: b,
                slow,
            }
            | Instr::PyTruth {
                dst,
                v: a,
                rt: b,
                slow,
            }
            | Instr::PySeq {
                dst,
                items: a,
                rt: b,
                tuple: _,
                slow,
            }
            | Instr::PyUnpack {
                dst,
                v: a,
                rt: b,
                n: _,
                slow,
            } => {
                reg(dst)?;
                reg(a)?;
                reg(b)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyAddImm {
                dst,
                a,
                imm: _,
                slow,
            }
            | Instr::PyClassOf { dst, obj: a, slow }
            | Instr::PyStrLen { dst, s: a, slow } => {
                reg(dst)?;
                reg(a)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyJumpCompare {
                op: _,
                a,
                b,
                when: _,
                target: t,
                slow,
            } => {
                reg(a)?;
                reg(b)?;
                target(t)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyDictGet {
                dst,
                obj,
                key,
                absent: _,
                slow,
            }
            | Instr::PyGetAttr {
                dst,
                obj,
                key,
                slow,
            }
            | Instr::PyAttrFn {
                dst,
                obj,
                key,
                set: _,
                slow,
            }
            | Instr::PyClassAttr {
                dst,
                obj,
                key,
                slow,
            } => {
                reg(dst)?;
                reg(obj)?;
                const_idx(key)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyDictSet {
                obj,
                key,
                val,
                slow,
            }
            | Instr::PySetAttr {
                obj,
                key,
                val,
                slow,
            } => {
                reg(obj)?;
                reg(val)?;
                const_idx(key)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyCallEntry { dst, f: fr, name, slow } => {
                reg(dst)?;
                reg(fr)?;
                str_idx(name)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyGetItem {
                dst,
                o,
                k,
                seq,
                dict,
                slow,
                absent,
            } => {
                reg(dst)?;
                reg(o)?;
                reg(k)?;
                reg(seq)?;
                reg(dict)?;
                target(slow as u32)?;
                target(absent as u32)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PySetItem {
                o,
                k,
                v,
                seq,
                dict,
                slow,
            } => {
                reg(o)?;
                reg(k)?;
                reg(v)?;
                reg(seq)?;
                reg(dict)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyGlobal {
                dst,
                globals,
                rt,
                key,
                slow,
            }
            | Instr::PyModGet {
                dst,
                obj: globals,
                rt,
                key,
                slow,
            } => {
                reg(dst)?;
                reg(globals)?;
                reg(rt)?;
                const_idx(key)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyMethod {
                dst,
                obj,
                rt,
                key,
                gb,
                slow,
            } => {
                reg(dst)?;
                reg(obj)?;
                reg(rt)?;
                const_idx(key as u32)?;
                str_idx(gb as u32)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyIsInstance {
                dst,
                v,
                t,
                rt,
                slow,
            }
            | Instr::PyCaught {
                dst,
                e: v,
                line: t,
                rt,
                slow,
            }
            | Instr::PyMakeExc {
                dst,
                cls: v,
                args: t,
                rt,
                slow,
            } => {
                reg(dst)?;
                reg(v)?;
                reg(t)?;
                reg(rt)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyRaise { e, rt, slow, catch } => {
                reg(e)?;
                reg(rt)?;
                target(slow)?;
                if catch != u32::MAX {
                    target(catch)?;
                }
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyDictLookup {
                dst,
                d,
                k,
                rt,
                absent,
                slow,
            } => {
                reg(dst)?;
                reg(d)?;
                reg(k)?;
                reg(rt)?;
                target(absent as u32)?;
                target(slow as u32)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyExcPop { rt, slow } => {
                reg(rt)?;
                target(slow)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyNew {
                dst,
                entry,
                this_f,
                cls,
                rt,
                n: _,
                slow,
            } => {
                reg(dst)?;
                reg(entry)?;
                reg(this_f)?;
                reg(cls)?;
                reg(rt)?;
                target(slow as u32)?;
            }
            #[cfg(not(feature = "wasm-lite"))]
            Instr::PyCall {
                dst,
                f: fr,
                arg_base,
                argc,
                slow,
            } => {
                reg(dst)?;
                reg(fr)?;
                reg_range(arg_base, argc)?;
                target(slow)?;
            }

            // ── Internal-only VM instructions (never valid in FuncProto::code) ──
            Instr::FuseAddIntMove { .. }
            | Instr::FuseLoadGlobal2 { .. }
            | Instr::FuseUpvalGetMove { .. }
            | Instr::FuseMove2 { .. }
            | Instr::FuseLoadIntBitwise { .. }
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
            | Instr::FuseAddLoadInt { .. }
            | Instr::FuseAddIntJump { .. }
            | Instr::FusePopHandlerJump { .. }
            | Instr::FuseLoadGlobalAddInt { .. }
            | Instr::FuseAddReturn { .. }
            | Instr::FuseGlobalIntCmpJump { .. }
            | Instr::FuseGlobalIncJump { .. }
            | Instr::FuseGlobalInc { .. }
            | Instr::FuseIntBitwiseStoreGlobal { .. }
            | Instr::FuseGlobalIntBitwise { .. }
            | Instr::GetPropDv { .. }
            | Instr::CallMethodDv { .. }
            | Instr::CallWithThisDv { .. }
            | Instr::LazyCompile => {
                return Err(format!(
                    "function {fn_idx} ip {ip}: internal-only VM instruction is not valid in FuncProto::code"
                ));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{placeholder, StaticKeyPlan};

    fn minimal_program(code: Vec<Instr>, reg_count: u16) -> Program {
        let mut entry = placeholder("<script>");
        entry.code = code;
        entry.reg_count = reg_count;
        Program {
            functions: vec![entry].into(),
            global_count: 0,
            classes: Vec::new(),
            global_names: Vec::new(),
            hoisted_globals: Vec::new(),
            decl_globals: Vec::new(),
            lexical_globals: Vec::new(),
            const_globals: Vec::new(),
            eval_dynamic_names: Vec::new(),
            module_exports: Vec::new(),
            module_reexports: Vec::new(),
            module_star_reexports: Vec::new(),
            module_ns_reexports: Vec::new(),
            module_imports: Vec::new(),
            module_decl_globals: Vec::new(),
            python_natives: false,
            python_lazy: None,
            php_natives: false,
            php_ctx: None,
            rust_natives: false,
            rust_ctx: None,
        }
    }

    #[test]
    fn accepts_minimal_valid_program() {
        let prog = minimal_program(
            vec![
                Instr::LoadInt { dst: 1, val: 42 },
                Instr::Return { src: 1 },
            ],
            2,
        );
        assert!(validate_program(&prog).is_ok());
    }

    #[test]
    fn rejects_empty_functions_and_empty_code() {
        let mut prog = minimal_program(vec![Instr::ReturnUndefined], 1);
        prog.functions.clear();
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(vec![], 1);
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn rejects_unterminated_code() {
        let prog = minimal_program(vec![Instr::LoadInt { dst: 0, val: 1 }], 1);
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn rejects_zero_reg_count_or_too_small_for_params() {
        let prog = minimal_program(vec![Instr::ReturnUndefined], 0);
        assert!(validate_program(&prog).is_err());

        let mut prog = minimal_program(vec![Instr::ReturnUndefined], 2);
        prog.functions[0].param_count = 2; // needs 1 + 2 = 3 regs
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn rejects_oob_register_and_arg_window() {
        let prog = minimal_program(
            vec![
                Instr::LoadInt { dst: 2, val: 1 },
                Instr::ReturnUndefined,
            ],
            2,
        );
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(
            vec![
                Instr::Call {
                    dst: 1,
                    callee: 1,
                    arg_base: 2,
                    argc: 2,
                },
                Instr::ReturnUndefined,
            ],
            3,
        );
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn rejects_oob_jump_and_handler_targets() {
        let prog = minimal_program(vec![Instr::Jump { target: 1 }], 1);
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(
            vec![
                Instr::PushHandler {
                    catch_target: 5,
                    catch_reg: 0,
                },
                Instr::ReturnUndefined,
            ],
            1,
        );
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn constant_pool_requires_canonical_nan() {
        for bits in [u64::MAX - 5, u64::MAX - 4, 0x7FFE_DEAD_BEEF_0000, 0x7FF0_0000_0000_0001] {
            assert!(validate_const_value(0, 0, Value::from_bits(bits), 0).is_err());
        }
        for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, 1.25] {
            assert!(validate_const_value(0, 0, Value::num(n), 0).is_ok());
        }
    }

    #[test]
    fn rejects_forged_heap_constant_and_internal_sentinels() {
        let mut prog = minimal_program(
            vec![
                Instr::LoadConst { dst: 1, idx: 0 },
                Instr::Return { src: 1 },
            ],
            2,
        );
        // Raw heap handle without STRING_CONST_BIT must be rejected.
        prog.functions[0].constants.push(Value::heap(5));
        assert!(validate_program(&prog).is_err());

        // Internal sentinels must be rejected.
        for bad in [Value::UNINITIALIZED, Value::HOLE, Value::PROP_HOLE] {
            prog.functions[0].constants[0] = bad;
            assert!(validate_program(&prog).is_err());
        }

        // Valid STRING_CONST_BIT with OOB string index must be rejected.
        prog.functions[0].constants[0] = Value::heap(STRING_CONST_BIT | 0);
        assert!(validate_program(&prog).is_err());

        // Adding the backing string makes it valid.
        prog.functions[0].string_constants.push("hello".into());
        assert!(validate_program(&prog).is_ok());
    }

    #[test]
    fn rejects_oob_global_func_upval_and_internal_ops() {
        let prog = minimal_program(
            vec![
                Instr::LoadGlobal { dst: 0, idx: 0 },
                Instr::ReturnUndefined,
            ],
            1,
        );
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(
            vec![
                Instr::MakeFunc { dst: 0, func_id: 1 },
                Instr::ReturnUndefined,
            ],
            1,
        );
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(
            vec![
                Instr::UpvalGet { dst: 0, idx: 0 },
                Instr::ReturnUndefined,
            ],
            1,
        );
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(vec![Instr::LazyCompile], 1);
        assert!(validate_program(&prog).is_err());

        let prog = minimal_program(
            vec![
                Instr::FuseMove2 {
                    dst: 0,
                    src: 0,
                    dst2: 0,
                    src2: 0,
                },
                Instr::ReturnUndefined,
            ],
            1,
        );
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn validates_closure_upvalue_bounds_and_homogeneity() {
        let mut child = placeholder("child");
        child.reg_count = 2;
        child.code = vec![
            Instr::UpvalGet { dst: 1, idx: 0 },
            Instr::Return { src: 1 },
        ];
        child.upvalues = vec![UpvalSource::ParentLocal(5)]; // parent only has 2 regs!

        let mut prog = minimal_program(
            vec![
                Instr::MakeClosure { dst: 1, func_id: 1 },
                Instr::Return { src: 1 },
            ],
            2,
        );
        prog.functions.push(child);
        assert!(validate_program(&prog).is_err());

        // Fix parent local reg to 1 -> valid!
        prog.functions[1].upvalues = vec![UpvalSource::ParentLocal(1)];
        assert!(validate_program(&prog).is_ok());

        // MakeFunc targeting a function with upvalues must be rejected.
        prog.functions[0].code[0] = Instr::MakeFunc { dst: 1, func_id: 1 };
        assert!(validate_program(&prog).is_err());

        // Mixed cell/value upvalues must be rejected.
        prog.functions[0].code[0] = Instr::MakeClosure { dst: 1, func_id: 1 };
        prog.functions[1].upvalues = vec![
            UpvalSource::ParentLocal(1),
            UpvalSource::ParentLocalVal(1),
        ];
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn validates_finalize_object_plan_and_count() {
        let mut prog = minimal_program(
            vec![
                Instr::FinalizeObject {
                    dst: 0,
                    plan: 0,
                    val_base: 1,
                    count: 2,
                },
                Instr::Return { src: 0 },
            ],
            3,
        );
        prog.functions[0]
            .static_key_plans
            .push(StaticKeyPlan::new(vec!["a".into(), "b".into()]));
        assert!(validate_program(&prog).is_ok());

        // Mismatched count rejected.
        prog.functions[0].code[0] = Instr::FinalizeObject {
            dst: 0,
            plan: 0,
            val_base: 1,
            count: 1,
        };
        assert!(validate_program(&prog).is_err());

        // Duplicate keys in StaticKeyPlan rejected.
        prog.functions[0].static_key_plans[0] = StaticKeyPlan::new(vec!["a".into(), "a".into()]);
        prog.functions[0].code[0] = Instr::FinalizeObject {
            dst: 0,
            plan: 0,
            val_base: 1,
            count: 2,
        };
        assert!(validate_program(&prog).is_err());
    }

    #[test]
    fn accepts_bare_math_op_and_no_reg_iter_next() {
        let mut prog = minimal_program(
            vec![
                Instr::MathOp {
                    dst: 1,
                    op: crate::bytecode::MathFn::Abs,
                    callee: NO_REG,
                    this_v: 0, // global slot 0
                    arg_base: 1,
                    argc: 1,
                },
                Instr::MathOp {
                    dst: 1,
                    op: crate::bytecode::MathFn::Abs,
                    callee: NO_REG,
                    this_v: BARE_MATH_BY_NAME,
                    arg_base: 1,
                    argc: 1,
                },
                Instr::IterNext {
                    value_dst: 1,
                    done_dst: 1,
                    iter: 1,
                    idx: 1,
                    next: NO_REG,
                    pair: false,
                },
                Instr::Return { src: 1 },
            ],
            2,
        );
        prog.global_count = 1;
        prog.global_names.push("Math".into());
        assert!(validate_program(&prog).is_ok());

        // Bare MathOp with out-of-bounds global slot rejected.
        prog.global_count = 0;
        prog.global_names.clear();
        assert!(validate_program(&prog).is_err());
    }
}
