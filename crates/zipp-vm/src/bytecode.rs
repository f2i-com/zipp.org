//! Register bytecode re-export + VM-specific interpreter fusion & plan handles.
//!
//! Core bytecode types (`Instr`, `FuncProto`, `Program`, etc.) live in the shared
//! `zipp-bytecode` crate so modular language plugins compile directly to `ZBC`
//! with zero VM duplication.

pub use zipp_bytecode::bytecode::*;

/// VM-only interpreter superinstruction fusion & switch-table helpers on [`FusedCode`].
pub(crate) trait FusedCodeExt {
    #[cfg(feature = "census")]
    fn census_bytes(&self) -> (usize, usize, usize);
    fn entered(&self, code: &[Instr], strings: &[String]) -> Option<&[Instr]>;
    #[cfg(any(not(feature = "meter-only"), test))]
    fn str_switch(&self, f: &FuncProto, ip: usize) -> Option<&StrSwitch>;
    #[cfg(any(not(feature = "meter-only"), test))]
    fn int_switch(&self, f: &FuncProto, ip: usize) -> Option<&IntSwitch>;
    fn step_site(&self, f: &FuncProto, ip: usize) -> bool;
}

impl FusedCodeExt for FusedCode {
    #[cfg(feature = "census")]
    fn census_bytes(&self) -> (usize, usize, usize) {
        (
            self.code.get().map_or(0, |c| std::mem::size_of_val(&**c)),
            self.steps.get().map_or(0, |s| std::mem::size_of_val(&**s)),
            self.switches.get().map_or(0, |s| {
                std::mem::size_of::<SwitchTables>() + std::mem::size_of_val(&*s.strs) + std::mem::size_of_val(&*s.ints)
            }),
        )
    }

    #[inline]
    fn entered(&self, code: &[Instr], strings: &[String]) -> Option<&[Instr]> {
        match self.code.get() {
            Some(c) => (!c.is_empty()).then_some(&**c),
            None => build_fused(self, code, strings),
        }
    }

    #[cfg(any(not(feature = "meter-only"), test))]
    #[inline]
    fn str_switch(&self, f: &FuncProto, ip: usize) -> Option<&StrSwitch> {
        let all = &switch_tables(self, f).strs;
        all.binary_search_by_key(&(ip as u32), |s| s.ip)
            .ok()
            .map(|i| &all[i])
    }

    #[cfg(any(not(feature = "meter-only"), test))]
    #[inline]
    fn int_switch(&self, f: &FuncProto, ip: usize) -> Option<&IntSwitch> {
        let all = &switch_tables(self, f).ints;
        all.binary_search_by_key(&(ip as u32), |s| s.ip)
            .ok()
            .map(|i| &all[i])
    }

    #[inline]
    fn step_site(&self, f: &FuncProto, ip: usize) -> bool {
        self.steps
            .get_or_init(|| step_call_sites(f))
            .binary_search(&(ip as u32))
            .is_ok()
    }
}

#[cold]
#[inline(never)]
fn build_fused<'a>(fused: &'a FusedCode, code: &[Instr], strings: &[String]) -> Option<&'a [Instr]> {
    fused.code.get_or_init(|| fuse_with_names(code, strings).unwrap_or_default());
    fused.get()
}

#[cfg(any(not(feature = "meter-only"), test))]
#[inline]
fn switch_tables<'a>(fused: &'a FusedCode, f: &FuncProto) -> &'a SwitchTables {
    fused.switches.get_or_init(|| {
        let code = fused.get().unwrap_or(&[]);
        Box::new(SwitchTables {
            strs: str_switches(f, code),
            ints: int_switches(&f.code, code),
        })
    })
}


/// The argument-less `Call`s of `f` that write a loose for-of loop's step
/// register: `!(_step = _iterator()).done`, then `_step.value` in the body.
/// A register qualifies when every write to it is such a call followed at
/// once by a `GetProp` of `done` from it (or a load of `undefined`), and every
/// read a `GetProp` of `done` or `value`. It is then the only holder of what
/// those calls return, so a step result the interpreter made there itself
/// can be rewritten in place by the next step instead of allocated anew
/// (`Vm::bound_step_call`).
///
/// Any other mention of the register (`compile::remap::remap_regs` lists
/// every register operand of every instruction) disqualifies it. An argument
/// window is listed by its base only, but every slot of one is written by
/// the argument code right before the call, and a call result that lands in
/// a slot is not followed by a `done` read of that slot. A generator or
/// async function (whose frame is saved), one with an `arguments` object
/// (which aliases parameter registers) or one that direct-evals has none.
pub(crate) fn step_call_sites(f: &FuncProto) -> Box<[u32]> {
    if f.is_generator || f.is_async || f.arguments_reg.is_some() || !f.eval_sites.is_empty() {
        return Box::default();
    }
    // A name is a string-constant index, and a function keeps one entry per
    // use, so each loop of a function names `done` through its own index.
    let named = |name: u32, key: &str| f.string_constants.get(name as usize).is_some_and(|s| s == key);
    let code = &f.code;
    // Candidate `(call_ip, dst_reg)` pairs in ascending `call_ip` order.
    let mut pairs: Vec<(u32, Reg)> = Vec::new();
    let mut max_reg: usize = 0;
    for (i, pair) in code.windows(2).enumerate() {
        if let (Instr::Call { dst, argc: 0, .. }, Instr::GetProp { obj, name, .. }) = (pair[0], pair[1]) {
            if obj == dst && named(name, "done") {
                pairs.push((i as u32, dst));
                max_reg = max_reg.max(dst as usize);
            }
        }
    }
    if pairs.is_empty() {
        return Box::default();
    }
    // 0 = not a candidate register, 1 = candidate, 2 = disqualified.
    let mut state: Vec<u8> = vec![0; (f.reg_count as usize).max(max_reg + 1)];
    for &(_, dst) in &pairs {
        state[dst as usize] = 1;
    }
    let cells = std::cell::Cell::from_mut(state.as_mut_slice()).as_slice_of_cells();
    let read = |name: u32| named(name, "done") || named(name, "value");
    let mut pi = 0usize;
    for (i, ins) in code.iter().enumerate() {
        let iu = i as u32;
        while pi < pairs.len() && pairs[pi].0 < iu {
            pi += 1;
        }
        match *ins {
            Instr::Call { dst, callee, argc: 0, .. }
                if pi < pairs.len() && pairs[pi] == (iu, dst) =>
            {
                if let Some(c) = cells.get(callee as usize) {
                    if c.get() == 1 {
                        c.set(2);
                    }
                }
                continue;
            }
            Instr::GetProp { dst, obj, name }
                if cells.get(obj as usize).is_some_and(|c| c.get() != 0) && read(name) =>
            {
                if let Some(c) = cells.get(dst as usize) {
                    if c.get() == 1 {
                        c.set(2);
                    }
                }
                continue;
            }
            Instr::LoadUndefined { dst }
                if cells.get(dst as usize).is_some_and(|c| c.get() != 0) =>
            {
                continue;
            }
            _ => {}
        }
        let mut copy = *ins;
        crate::compile::remap::remap_regs(&mut copy, &|r| {
            if let Some(c) = cells.get(r as usize) {
                if c.get() == 1 {
                    c.set(2);
                }
            }
            r
        });
    }
    pairs
        .into_iter()
        .filter(|&(_, r)| state[r as usize] == 1)
        .map(|(ip, _)| ip)
        .collect::<Vec<u32>>()
        .into_boxed_slice()
}

/// The tables of the `FuseStrSwitch` positions of `fused`, the copy of
/// `f.code`. A case qualifies when its constant is a string literal stored as
/// its own ASCII text (no lone-surrogate markers), so the text's bytes are
/// the string's; one that does not leaves its position without an index.
#[cfg(any(not(feature = "meter-only"), test))]
fn str_switches(f: &FuncProto, fused: &[Instr]) -> Box<[StrSwitch]> {
    let literal = |idx: u32| -> Option<&str> {
        let raw = *f.constants.get(idx as usize)?;
        let bit = crate::vm::STRING_CONST_BIT;
        if !raw.is_heap() || raw.heap_index() & bit == 0 {
            return None;
        }
        let si = raw.heap_index() & !bit;
        if f.wtf8_consts.binary_search(&si).is_ok() {
            return None;
        }
        f.string_constants
            .get(si as usize)
            .map(String::as_str)
            .filter(|t| t.is_ascii())
    };
    let mut out = Vec::new();
    for (ip, ins) in fused.iter().enumerate() {
        let Instr::FuseStrSwitch { n, .. } = *ins else {
            continue;
        };
        let mut cases = Vec::with_capacity(n as usize);
        let mut index: Option<rustc_hash::FxHashMap<Box<[u8]>, u32>> = Some(Default::default());
        for k in 0..n as usize {
            let at = ip + 3 * k;
            let (Some(&Instr::LoadConst { idx, .. }), Some(&Instr::JumpIfTrue { target, .. })) =
                (f.code.get(at), f.code.get(at + 2))
            else {
                index = None;
                break;
            };
            cases.push((idx, target));
            match (literal(idx), index.as_mut()) {
                (Some(text), Some(map)) => {
                    map.entry(text.as_bytes().into()).or_insert(k as u32);
                }
                _ => index = None,
            }
        }
        // A lexer's character switch compares interned one-character strings,
        // each a bits test: there the cases beat the lookup.
        if index.as_ref().is_some_and(|map| map.keys().all(|k| k.len() <= 1)) {
            index = None;
        }
        out.push(StrSwitch {
            ip: ip as u32,
            after: (ip + 3 * n as usize) as u32,
            cases: cases.into_boxed_slice(),
            index,
        });
    }
    out.into_boxed_slice()
}

/// The tables of the `FuseIntSwitch` positions of `fused`, the copy of
/// `f.code`: each case's literal and target from the original triples.
#[cfg(any(not(feature = "meter-only"), test))]
fn int_switches(code: &[Instr], fused: &[Instr]) -> Box<[IntSwitch]> {
    let mut out = Vec::new();
    for (ip, ins) in fused.iter().enumerate() {
        let Instr::FuseIntSwitch { n, .. } = *ins else {
            continue;
        };
        let mut cases = Vec::with_capacity(n as usize);
        for k in 0..n as usize {
            let at = ip + 3 * k;
            if let (Some(&Instr::LoadInt { val, .. }), Some(&Instr::JumpIfTrue { target, .. })) =
                (code.get(at), code.get(at + 2))
            {
                cases.push((val, target));
            }
        }
        debug_assert_eq!(cases.len(), n as usize, "FuseIntSwitch stands for integer cases");
        let min = cases.iter().map(|c| c.0).min().unwrap_or(0);
        let max = cases.iter().map(|c| c.0).max().unwrap_or(0);
        let span = (max as i64 - min as i64 + 1) as usize;
        let (mut dense, mut sparse) = (Vec::new(), rustc_hash::FxHashMap::default());
        if span <= 8 * cases.len() && span <= 4096 {
            dense = vec![u16::MAX; span];
            for (k, &(val, _)) in cases.iter().enumerate() {
                let slot = &mut dense[(val as i64 - min as i64) as usize];
                if *slot == u16::MAX {
                    *slot = k as u16;
                }
            }
        } else {
            for (k, &(val, _)) in cases.iter().enumerate() {
                sparse.entry(val as u32).or_insert(k as u32);
            }
        }
        out.push(IntSwitch {
            ip: ip as u32,
            after: (ip + 3 * n as usize) as u32,
            cases: cases.into_boxed_slice(),
            min,
            dense: dense.into_boxed_slice(),
            sparse,
        });
    }
    out.into_boxed_slice()
}

/// Whether `code[at..at + 3]` is a `LoadInt { dst: ldst }`,
/// `Eq { dst, a, b: ldst }`, forward `JumpIfTrue { cond: dst }` case.
fn int_case_at(code: &[Instr], at: usize, ldst: Reg, a: Reg, dst: Reg) -> bool {
    matches!(
        code.get(at..at + 3),
        Some(&[Instr::LoadInt { dst: l, .. }, Instr::Eq { dst: d, a: x, b: y }, Instr::JumpIfTrue { cond, target }])
            if l == ldst && d == dst && x == a && y == ldst && cond == dst && target as usize > at + 2
    )
}

/// How many such cases run in a row from `i`.
fn int_switch_run(code: &[Instr], i: usize, ldst: Reg, a: Reg, dst: Reg) -> usize {
    let mut n = 0;
    while n < u16::MAX as usize && int_case_at(code, i + 3 * n, ldst, a, dst) {
        n += 1;
    }
    n
}

/// Cases in a row that become one [`Instr::FuseStrSwitch`] or
/// [`Instr::FuseIntSwitch`]; fewer stay a compare each.
const STR_SWITCH_MIN_CASES: usize = 4;

/// Whether `code[at..at + 3]` is a `LoadConst { dst: ldst }`,
/// `Eq { dst, a, b: ldst }`, forward `JumpIfTrue { cond: dst }` case.
fn str_case_at(code: &[Instr], at: usize, ldst: Reg, a: Reg, dst: Reg) -> bool {
    matches!(
        code.get(at..at + 3),
        Some(&[Instr::LoadConst { dst: l, .. }, Instr::Eq { dst: d, a: x, b: y }, Instr::JumpIfTrue { cond, target }])
            if l == ldst && d == dst && x == a && y == ldst && cond == dst && target as usize > at + 2
    )
}

/// How many such cases run in a row from `i`.
fn str_switch_run(code: &[Instr], i: usize, ldst: Reg, a: Reg, dst: Reg) -> usize {
    let mut n = 0;
    while n < u16::MAX as usize && str_case_at(code, i + 3 * n, ldst, a, dst) {
        n += 1;
    }
    n
}

/// The interpreter's superinstruction copy of `code` (see [`FusedCode`]),
/// or `None` when no pair in it fuses. Pairs never overlap: after a fused
/// pair the scan resumes at the instruction after its second.
#[cfg(test)]
pub(crate) fn fuse_for_interpreter(code: &[Instr]) -> Option<Box<[Instr]>> {
    fuse_with_names(code, &[])
}

/// [`fuse_for_interpreter`] for a function whose string constants are
/// `strings`: its member sites named for a DataView accessor are marked too
/// (`overlay_view_calls`).
pub(crate) fn fuse_with_names(code: &[Instr], strings: &[String]) -> Option<Box<[Instr]>> {
    let mut out: Option<Vec<Instr>> = None;
    let mut i = 0;
    while i + 1 < code.len() {
        // `x == null` / `x != null` and the branch on it (forward, past the
        // three).
        if i + 2 < code.len() && null_jump_enabled() {
            if let (
                Instr::LoadNull { dst: ldst },
                Instr::LooseEq { dst, a, b } | Instr::LooseNe { dst, a, b },
                Instr::JumpIfTrue { cond, target } | Instr::JumpIfFalse { cond, target },
            ) = (code[i], code[i + 1], code[i + 2])
            {
                let other = if b == ldst && a != ldst {
                    Some(a)
                } else if a == ldst && b != ldst {
                    Some(b)
                } else {
                    None
                };
                if let Some(a) = other.filter(|_| cond == dst && target as usize > i + 2) {
                    let ne = matches!(code[i + 1], Instr::LooseNe { .. });
                    let when = matches!(code[i + 2], Instr::JumpIfTrue { .. });
                    out.get_or_insert_with(|| code.to_vec())[i] = Instr::FuseNullJump { ldst, a, dst, ne, when, target };
                    i += 3;
                    continue;
                }
            }
        }
        // A `switch` case or an `if (x === 0)`: a literal loaded, compared
        // with a value, and the branch on the result (forward, past the
        // three).
        if i + 2 < code.len() {
            if let (
                Instr::Eq { dst, a, b },
                Instr::JumpIfTrue { cond, target } | Instr::JumpIfFalse { cond, target },
            ) = (code[i + 1], code[i + 2])
            {
                let when = matches!(code[i + 2], Instr::JumpIfTrue { .. });
                if cond == dst && a != b && target as usize > i + 2 {
                    let triple = match code[i] {
                        Instr::LoadInt { dst: ldst, val } if b == ldst && a != ldst => Some(if when {
                            // From a run's second case, as the string cases.
                            let second = i >= 3
                                && int_case_at(code, i - 3, ldst, a, dst)
                                && !(i >= 6 && int_case_at(code, i - 6, ldst, a, dst));
                            let run = if second { int_switch_run(code, i, ldst, a, dst) } else { 0 };
                            if run >= STR_SWITCH_MIN_CASES && int_switch_enabled() {
                                Instr::FuseIntSwitch { ldst, a, dst, n: run as u16 }
                            } else {
                                Instr::FuseIntEqJump { ldst, val, a, dst, target }
                            }
                        } else {
                            Instr::FuseIntNeJump { ldst, val, a, dst, target }
                        }),
                        Instr::LoadConst { dst: ldst, idx } if b == ldst && a != ldst => {
                            // The table takes a run from its second case: the
                            // first stays a compare, all that a switch whose
                            // first case usually matches needs.
                            let second = when
                                && i >= 3
                                && str_case_at(code, i - 3, ldst, a, dst)
                                && !(i >= 6 && str_case_at(code, i - 6, ldst, a, dst));
                            let run = if second { str_switch_run(code, i, ldst, a, dst) } else { 0 };
                            if run >= STR_SWITCH_MIN_CASES {
                                Some(Instr::FuseStrSwitch { ldst, a, dst, n: run as u16 })
                            } else {
                                u16::try_from(idx)
                                    .ok()
                                    .map(|idx| Instr::FuseConstEqJump { ldst, idx, a, dst, when, target })
                            }
                        }
                        _ => None,
                    };
                    if let Some(f) = triple {
                        out.get_or_insert_with(|| code.to_vec())[i] = f;
                        i += 3;
                        continue;
                    }
                }
            }
        }
        let fused = match (code[i], code[i + 1]) {
            (Instr::AddInt { dst, a, imm, upd }, Instr::Move { dst: mdst, src: msrc }) => {
                Some(Instr::FuseAddIntMove { dst, a, imm, upd, mdst, msrc })
            }
            (Instr::LoadGlobal { dst, idx }, Instr::LoadGlobal { dst: dst2, idx: idx2 }) => {
                Some(Instr::FuseLoadGlobal2 { dst, idx, dst2, idx2 })
            }
            (Instr::UpvalGet { dst, idx }, Instr::Move { dst: mdst, src: msrc }) if move_fuse_enabled() => {
                Some(Instr::FuseUpvalGetMove { dst, idx, mdst, msrc })
            }
            (Instr::Move { dst, src }, Instr::Move { dst: dst2, src: src2 }) if move_fuse_enabled() => {
                Some(Instr::FuseMove2 { dst, src, dst2, src2 })
            }
            (Instr::LoadInt { dst: ldst, val }, Instr::Bitwise { dst, a, b, op }) => {
                Some(Instr::FuseLoadIntBitwise { ldst, val, dst, a, b, op })
            }
            // A bound compared against the value just loaded for it.
            (Instr::LoadInt { dst: ldst, val }, Instr::JumpIfNotLt { a, b, target }) if b == ldst => {
                Some(Instr::FuseIntCmpJump { ldst, val, a, le: false, target })
            }
            (Instr::LoadInt { dst: ldst, val }, Instr::JumpIfNotLe { a, b, target }) if b == ldst => {
                Some(Instr::FuseIntCmpJump { ldst, val, a, le: true, target })
            }
            (Instr::LoadGlobal { dst: gdst, idx }, Instr::JumpIfNotLt { a, b, target }) if b == gdst => {
                Some(Instr::FuseGlobalCmpJump { gdst, idx, a, le: false, target })
            }
            (Instr::LoadGlobal { dst: gdst, idx }, Instr::JumpIfNotLe { a, b, target }) if b == gdst => {
                Some(Instr::FuseGlobalCmpJump { gdst, idx, a, le: true, target })
            }
            (Instr::LoadInt { dst: ldst, val }, Instr::Add { dst, a, b }) if b == ldst => {
                Some(Instr::FuseAddLoadInt { ldst, val, dst, a })
            }
            // A counter step and the back-edge after it (backward only: the
            // fused arm does what `Jump` does at a back-edge).
            (Instr::AddInt { dst, a, imm, upd }, Instr::Jump { target }) if target as usize <= i => {
                Some(Instr::FuseAddIntJump { dst, a, imm, upd, target })
            }
            // The end of a `try` block, past its `catch` (forward only: a
            // backward `Jump` is a back-edge, which polls).
            (Instr::PopHandler, Instr::Jump { target }) if target as usize > i + 1 => {
                Some(Instr::FusePopHandlerJump { target })
            }
            (Instr::LoadGlobal { dst: gdst, idx }, Instr::AddInt { dst, a, imm, upd }) => i16::try_from(imm)
                .ok()
                .map(|imm| Instr::FuseLoadGlobalAddInt { gdst, idx, dst, a, imm, upd }),
            (Instr::Add { dst, a, b }, Instr::Return { src }) => Some(Instr::FuseAddReturn { dst, a, b, src }),
            // A compare and the branch on its result, forward only.
            (first, Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target })
                if target as usize > i + 1 =>
            {
                let when = matches!(code[i + 1], Instr::JumpIfTrue { .. });
                match first {
                    Instr::Eq { dst, a, b } if dst == cond => {
                        Some(Instr::FuseEqJump { dst, a, b, ne: false, when, target })
                    }
                    Instr::Ne { dst, a, b } if dst == cond => {
                        Some(Instr::FuseEqJump { dst, a, b, ne: true, when, target })
                    }
                    Instr::TypeOfIs { dst, a, code, neg } if dst == cond => {
                        Some(Instr::FuseTypeOfJump { dst, a, code, neg, when, target })
                    }
                    Instr::Not { dst, a } if dst == cond => Some(Instr::FuseNotJump { dst, a, when, target }),
                    _ => None,
                }
            }
            _ => None,
        };
        match fused {
            Some(f) => {
                out.get_or_insert_with(|| code.to_vec())[i] = f;
                i += 2;
            }
            None => i += 1,
        }
    }
    if global_runs_enabled() {
        overlay_global_runs(code, &mut out);
    }
    if !strings.is_empty() && view_calls_enabled() {
        overlay_view_calls(code, strings, &mut out);
    }
    out.map(Vec::into_boxed_slice)
}

/// The third pass of [`fuse_with_names`]: a member read or call whose name
/// is a numeric DataView accessor's (`getUint32`, `setFloat64`; the BigInt
/// four keep their lanes by name) becomes its `…Dv` form, at its own
/// position and only where the passes before left the original. Nothing
/// about the receiver is known here: the arms test it on every run.
fn overlay_view_calls(code: &[Instr], strings: &[String], out: &mut Option<Vec<Instr>>) {
    let slot_of = |name: u32| -> Option<u8> {
        let text = strings.get(name as usize)?;
        match crate::vm::typedarray::dataview_proto_slot(text)? {
            slot @ (0..=7 | 10..=17) => Some(slot as u8),
            _ => None,
        }
    };
    for (i, instr) in code.iter().enumerate() {
        let marked = match *instr {
            Instr::GetProp { dst, obj, name } => slot_of(name).map(|slot| Instr::GetPropDv { dst, obj, name, slot }),
            Instr::CallMethod {
                dst,
                obj,
                name,
                arg_base,
                argc,
            } => slot_of(name).map(|slot| Instr::CallMethodDv {
                dst,
                obj,
                name,
                arg_base,
                argc,
                slot,
            }),
            Instr::CallWithThis {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                name,
            } if name != NO_NAME => slot_of(name).map(|_| Instr::CallWithThisDv {
                dst,
                callee,
                this_v,
                arg_base,
                argc,
                name,
            }),
            _ => None,
        };
        let Some(marked) = marked else {
            continue;
        };
        let untouched = match out.as_ref() {
            None => true,
            Some(o) => std::mem::discriminant(&o[i]) == std::mem::discriminant(instr),
        };
        if untouched {
            out.get_or_insert_with(|| code.to_vec())[i] = marked;
        }
    }
}

/// The global slot and source register of a store to a global that, with
/// its slot initialized and nothing special about the global, is a plain
/// slot write (each of these arms' fast path).
fn plain_global_store(i: &Instr) -> Option<(u32, Reg)> {
    match *i {
        Instr::StoreGlobal { idx, src } | Instr::StoreGlobalStrict { idx, src } | Instr::StoreGlobalResolved { idx, src } => {
            Some((idx, src))
        }
        _ => None,
    }
}

/// The second pass of [`fuse_for_interpreter`]: the three- and four-
/// instruction runs over a script's globals (see `FuseGlobalIntCmpJump`),
/// each written over the first position of its run when the pair pass left
/// there the run's own first instruction or the pair that begins it.
fn overlay_global_runs(code: &[Instr], out: &mut Option<Vec<Instr>>) {
    let mut i = 0;
    while i + 2 < code.len() {
        let run = match (code[i], code[i + 1], code[i + 2]) {
            (
                Instr::LoadGlobal { dst: gdst, idx },
                Instr::LoadInt { dst: ldst, val },
                Instr::JumpIfNotLt { a, b, target },
            ) if a == gdst && b == ldst && gdst != ldst => u16::try_from(idx)
                .ok()
                .map(|idx| (Instr::FuseGlobalIntCmpJump { gdst, idx, ldst, val, target }, 3)),
            (Instr::LoadGlobal { dst: reg, idx }, Instr::AddInt { dst, a, imm, upd }, store)
                if dst == reg && a == reg && plain_global_store(&store) == Some((idx, reg)) =>
            {
                match (i16::try_from(imm).ok(), code.get(i + 3)) {
                    (Some(imm), Some(&Instr::Jump { target })) if target as usize <= i => {
                        Some((Instr::FuseGlobalIncJump { reg, idx, imm, upd, target }, 4))
                    }
                    (Some(imm), _) => Some((Instr::FuseGlobalInc { reg, idx, imm, upd }, 3)),
                    (None, _) => None,
                }
            }
            (Instr::LoadInt { dst: ldst, val }, Instr::Bitwise { dst, a, b, op }, store)
                if b == ldst && a != ldst && plain_global_store(&store).is_some_and(|(_, src)| src == dst) =>
            {
                let idx = plain_global_store(&store).map_or(0, |(idx, _)| idx);
                i16::try_from(val)
                    .ok()
                    .map(|val| (Instr::FuseIntBitwiseStoreGlobal { ldst, val, dst, a, op, idx }, 3))
            }
            (
                Instr::LoadGlobal { dst: gdst, idx },
                Instr::LoadInt { dst: ldst, val },
                Instr::Bitwise { dst, a, b, op },
            ) if a == gdst && b == ldst && gdst != ldst => i16::try_from(val)
                .ok()
                .map(|val| (Instr::FuseGlobalIntBitwise { gdst, idx, ldst, val, dst, op }, 3)),
            _ => None,
        };
        let Some((f, n)) = run else {
            i += 1;
            continue;
        };
        // Over the run's own first instruction, or the pair that begins it.
        let first_ok = match out.as_ref().map(|o| o[i]) {
            None => true,
            Some(cur) => {
                std::mem::discriminant(&cur) == std::mem::discriminant(&code[i])
                    || matches!(cur, Instr::FuseLoadGlobalAddInt { .. } | Instr::FuseLoadIntBitwise { .. })
            }
        };
        if first_ok {
            out.get_or_insert_with(|| code.to_vec())[i] = f;
            i += n;
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod fused_code_tests {
    use super::*;

    /// The spill instructions (a 32-bit slot index beside two registers) fit
    /// in the size the other variants already give `Instr`: wide access is
    /// paid for by the functions that use it, not by every dispatch. 16
    /// bytes, four to a cache line, since the few wider variants moved their
    /// rest out of line (`DirectEval`'s `EvalCall`, `LoadBigInt`'s `BigLit`)
    /// or narrowed it with a fallback where it does not fit (the fused and
    /// Python fast paths); a wider field belongs out of line too.
    #[test]
    fn spill_instructions_keep_instr_size() {
        let size = std::mem::size_of::<Instr>();
        println!("size_of::<Instr>() = {size}");
        assert!(size <= 16, "Instr grew to {size} bytes");
        assert_eq!(std::mem::align_of::<Instr>(), 4);
    }

    /// `BigLit` round-trips every `i64` and prints as the number.
    #[test]
    fn big_lit_round_trip() {
        for v in [0i64, 1, -1, i64::MIN, i64::MAX, 1 << 40, -(1 << 50) + 7] {
            assert_eq!(BigLit::new(v).get(), v as i128);
            assert_eq!(format!("{:?}", BigLit::new(v)), format!("{v:?}"));
        }
    }

    /// The copy keeps the original's length, each superinstruction sits
    /// where the first of its pair was with the second left in place, pairs
    /// never overlap, and code with nothing to fuse gets no copy.
    #[test]
    fn fused_copy_keeps_positions() {
        let code = [
            Instr::LoadGlobal { dst: 1, idx: 4 },
            Instr::LoadGlobal { dst: 2, idx: 5 },
            Instr::LoadGlobal { dst: 3, idx: 6 },
            Instr::LoadInt { dst: 4, val: 0 },
            Instr::Bitwise { dst: 5, a: 3, b: 4, op: BitwiseOp::Or },
            Instr::AddInt { dst: 6, a: 6, imm: 1, upd: true },
            Instr::Move { dst: 7, src: 6 },
            Instr::Move { dst: 8, src: 7 },
            Instr::Return { src: 8 },
        ];
        let fused = fuse_for_interpreter(&code).expect("pairs fuse");
        assert_eq!(fused.len(), code.len());
        assert!(matches!(fused[0], Instr::FuseLoadGlobal2 { dst: 1, idx: 4, dst2: 2, idx2: 5 }));
        assert!(matches!(fused[1], Instr::LoadGlobal { dst: 2, idx: 5 }));
        // The third load starts no pair: its partner would be a LoadInt. With
        // the global runs it starts the masked-global run over the next two,
        // whose pair form stays at the position after it.
        if global_runs_enabled() {
            assert!(matches!(
                fused[2],
                Instr::FuseGlobalIntBitwise { gdst: 3, idx: 6, ldst: 4, val: 0, dst: 5, op: BitwiseOp::Or }
            ));
        } else {
            assert!(matches!(fused[2], Instr::LoadGlobal { dst: 3, idx: 6 }));
        }
        assert!(matches!(fused[3], Instr::FuseLoadIntBitwise { ldst: 4, val: 0, dst: 5, a: 3, b: 4, op: BitwiseOp::Or }));
        assert!(matches!(fused[4], Instr::Bitwise { dst: 5, .. }));
        assert!(matches!(fused[5], Instr::FuseAddIntMove { dst: 6, a: 6, imm: 1, upd: true, mdst: 7, msrc: 6 }));
        assert!(matches!(fused[6], Instr::Move { dst: 7, src: 6 }));
        // Overlap is not allowed: the Move after a fused pair's Move stays.
        assert!(matches!(fused[7], Instr::Move { dst: 8, src: 7 }));
        assert!(matches!(fused[8], Instr::Return { src: 8 }));
        assert!(fuse_for_interpreter(&[Instr::Move { dst: 1, src: 2 }, Instr::Return { src: 1 }]).is_none());
        // A compare and the branch on its own result fuse when the branch
        // goes forward; a backward one, or a branch on another register,
        // does not.
        let cmp = [
            Instr::Eq { dst: 3, a: 1, b: 2 },
            Instr::JumpIfFalse { cond: 3, target: 5 },
            Instr::TypeOfIs { dst: 4, a: 1, code: 1, neg: false },
            Instr::JumpIfTrue { cond: 4, target: 0 },
            Instr::Ne { dst: 5, a: 1, b: 2 },
            Instr::JumpIfTrue { cond: 6, target: 9 },
        ];
        let fused = fuse_for_interpreter(&cmp).expect("forward compare fuses");
        assert!(matches!(fused[0], Instr::FuseEqJump { dst: 3, a: 1, b: 2, ne: false, when: false, target: 5 }));
        assert!(matches!(fused[1], Instr::JumpIfFalse { cond: 3, target: 5 }));
        assert!(matches!(fused[2], Instr::TypeOfIs { .. }));
        assert!(matches!(fused[4], Instr::Ne { .. }));
        // A holder builds on its first entry; nothing to fuse leaves it built
        // and empty.
        let holder = FusedCode::default();
        assert!(holder.entered(&code, &[]).is_some());
        assert!(holder.get().is_some());
        let none = FusedCode::default();
        assert!(none.entered(&[Instr::Return { src: 0 }], &[]).is_none());
        assert!(none.code.get().is_some() && none.get().is_none());
    }

    /// A member site named for a numeric DataView accessor takes its `…Dv`
    /// form in place (the same fields, the accessor's prototype entry), a
    /// BigInt accessor's and any other name's stay as they are, and a
    /// function with no such site gets no copy for it.
    #[test]
    fn view_call_sites_are_marked_in_place() {
        let strings: Vec<String> = ["getUint32", "setFloat64", "getBigInt64", "length", "getInt8"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let code = [
            Instr::CallMethod { dst: 1, obj: 2, name: 0, arg_base: 3, argc: 2 },
            Instr::GetProp { dst: 4, obj: 2, name: 1 },
            Instr::CallWithThis { dst: 5, callee: 4, this_v: 2, arg_base: 6, argc: 3, name: 1 },
            Instr::CallMethod { dst: 1, obj: 2, name: 2, arg_base: 3, argc: 1 },
            Instr::GetProp { dst: 4, obj: 2, name: 3 },
            Instr::CallWithThis { dst: 5, callee: 4, this_v: 2, arg_base: 6, argc: 0, name: NO_NAME },
            Instr::GetProp { dst: 4, obj: 2, name: 4 },
            Instr::Return { src: 1 },
        ];
        let fused = fuse_with_names(&code, &strings).expect("the sites are marked");
        assert_eq!(fused.len(), code.len());
        assert!(matches!(fused[0], Instr::CallMethodDv { dst: 1, obj: 2, name: 0, arg_base: 3, argc: 2, slot: 5 }));
        assert!(matches!(fused[1], Instr::GetPropDv { dst: 4, obj: 2, name: 1, slot: 17 }));
        assert!(matches!(
            fused[2],
            Instr::CallWithThisDv { dst: 5, callee: 4, this_v: 2, arg_base: 6, argc: 3, name: 1 }
        ));
        assert!(matches!(fused[3], Instr::CallMethod { name: 2, .. }));
        assert!(matches!(fused[4], Instr::GetProp { name: 3, .. }));
        assert!(matches!(fused[5], Instr::CallWithThis { name: NO_NAME, .. }));
        assert!(matches!(fused[6], Instr::GetPropDv { name: 4, slot: 0, .. }));
        // No such name, nothing else to fuse: no copy.
        let plain = [Instr::GetProp { dst: 4, obj: 2, name: 3 }, Instr::Return { src: 4 }];
        assert!(fuse_with_names(&plain, &strings).is_none());
        // Without the names nothing is marked.
        assert!(fuse_for_interpreter(&code).is_none());
    }

    /// A script's global loop: its header, a masked global, an accumulator's
    /// `| 0` store, a counter's step and the loop counter's step with its
    /// back-edge become the global runs, laid over the pairs, and the
    /// positions after each keep the pair forms a jump or a fallback runs.
    #[test]
    fn global_runs_overlay_the_pairs() {
        if !global_runs_enabled() {
            return;
        }
        let code = [
            Instr::LoadGlobal { dst: 1, idx: 7 },
            Instr::LoadInt { dst: 2, val: 100 },
            Instr::JumpIfNotLt { a: 1, b: 2, target: 16 },
            Instr::LoadGlobal { dst: 3, idx: 8 },
            Instr::LoadInt { dst: 4, val: 255 },
            Instr::Bitwise { dst: 5, a: 3, b: 4, op: BitwiseOp::And },
            Instr::LoadInt { dst: 6, val: 0 },
            Instr::Bitwise { dst: 7, a: 5, b: 6, op: BitwiseOp::Or },
            Instr::StoreGlobalStrict { idx: 9, src: 7 },
            Instr::LoadGlobal { dst: 8, idx: 10 },
            Instr::AddInt { dst: 8, a: 8, imm: 1, upd: true },
            Instr::StoreGlobal { idx: 10, src: 8 },
            Instr::LoadGlobal { dst: 9, idx: 7 },
            Instr::AddInt { dst: 9, a: 9, imm: 1, upd: true },
            Instr::StoreGlobalResolved { idx: 7, src: 9 },
            Instr::Jump { target: 0 },
            Instr::ReturnUndefined,
        ];
        let fused = fuse_for_interpreter(&code).expect("runs fuse");
        assert_eq!(fused.len(), code.len());
        assert!(matches!(fused[0], Instr::FuseGlobalIntCmpJump { gdst: 1, idx: 7, ldst: 2, val: 100, target: 16 }));
        assert!(matches!(fused[1], Instr::FuseIntCmpJump { ldst: 2, val: 100, a: 1, le: false, target: 16 }));
        assert!(matches!(
            fused[3],
            Instr::FuseGlobalIntBitwise { gdst: 3, idx: 8, ldst: 4, val: 255, dst: 5, op: BitwiseOp::And }
        ));
        assert!(matches!(fused[4], Instr::FuseLoadIntBitwise { ldst: 4, dst: 5, .. }));
        assert!(matches!(
            fused[6],
            Instr::FuseIntBitwiseStoreGlobal { ldst: 6, val: 0, dst: 7, a: 5, op: BitwiseOp::Or, idx: 9 }
        ));
        assert!(matches!(fused[7], Instr::Bitwise { .. }));
        assert!(matches!(fused[9], Instr::FuseGlobalInc { reg: 8, idx: 10, imm: 1, upd: true }));
        assert!(matches!(fused[10], Instr::AddInt { .. }) && matches!(fused[11], Instr::StoreGlobal { .. }));
        assert!(matches!(fused[12], Instr::FuseGlobalIncJump { reg: 9, idx: 7, imm: 1, upd: true, target: 0 }));
        assert!(matches!(fused[15], Instr::Jump { target: 0 }));
        // A step stored to another global, or a counter the step does not
        // write back, keeps the pair form.
        let other = [
            Instr::LoadGlobal { dst: 1, idx: 3 },
            Instr::AddInt { dst: 1, a: 1, imm: 1, upd: true },
            Instr::StoreGlobal { idx: 4, src: 1 },
            Instr::ReturnUndefined,
        ];
        let fused = fuse_for_interpreter(&other).expect("the pair fuses");
        assert!(matches!(fused[0], Instr::FuseLoadGlobalAddInt { .. }));
    }

    /// `!x` and the forward branch on it fuse, the fused op writing the
    /// `Not`'s register too (`z = !y; if (z) …` reads it again); a branch on
    /// another register, or a backward one, does not.
    #[test]
    fn not_and_its_branch_fuse() {
        let code = [
            Instr::Not { dst: 3, a: 1 },
            Instr::JumpIfFalse { cond: 3, target: 4 },
            Instr::ReturnUndefined,
            Instr::Not { dst: 4, a: 1 },
            Instr::JumpIfTrue { cond: 5, target: 6 },
            Instr::Not { dst: 6, a: 1 },
            Instr::JumpIfFalse { cond: 6, target: 0 },
        ];
        let fused = fuse_for_interpreter(&code).expect("the forward pair fuses");
        assert!(matches!(fused[0], Instr::FuseNotJump { dst: 3, a: 1, when: false, target: 4 }));
        assert!(matches!(fused[1], Instr::JumpIfFalse { cond: 3, target: 4 }));
        assert!(matches!(fused[3], Instr::Not { .. }));
        assert!(matches!(fused[5], Instr::Not { .. }));
    }

    /// The bound tests, the literal add and the counter's back-edge fuse
    /// only in the shapes their arms assume: the jump compares against the
    /// register just loaded, the add adds it, and the jump after a counter
    /// step goes backward.
    #[test]
    fn bound_and_step_pairs() {
        let code = [
            Instr::LoadInt { dst: 3, val: 10 },
            Instr::JumpIfNotLt { a: 1, b: 3, target: 12 },
            Instr::LoadGlobal { dst: 4, idx: 2 },
            Instr::JumpIfNotLe { a: 1, b: 4, target: 12 },
            Instr::LoadInt { dst: 5, val: 1 },
            Instr::Add { dst: 6, a: 2, b: 5 },
            Instr::AddInt { dst: 1, a: 1, imm: 1, upd: true },
            Instr::Jump { target: 0 },
            // The loaded register is not the one compared: no fusion.
            Instr::LoadInt { dst: 3, val: 10 },
            Instr::JumpIfNotLt { a: 3, b: 1, target: 12 },
            // A forward jump after a step: no fusion.
            Instr::AddInt { dst: 1, a: 1, imm: 1, upd: true },
            Instr::Jump { target: 12 },
            Instr::Return { src: 1 },
        ];
        let fused = fuse_for_interpreter(&code).expect("pairs fuse");
        assert!(matches!(fused[0], Instr::FuseIntCmpJump { ldst: 3, val: 10, a: 1, le: false, target: 12 }));
        assert!(matches!(fused[1], Instr::JumpIfNotLt { .. }));
        assert!(matches!(fused[2], Instr::FuseGlobalCmpJump { gdst: 4, idx: 2, a: 1, le: true, target: 12 }));
        assert!(matches!(fused[4], Instr::FuseAddLoadInt { ldst: 5, val: 1, dst: 6, a: 2 }));
        assert!(matches!(fused[6], Instr::FuseAddIntJump { dst: 1, a: 1, imm: 1, upd: true, target: 0 }));
        assert!(matches!(fused[8], Instr::LoadInt { .. }));
        assert!(matches!(fused[10], Instr::AddInt { .. }));
        // A global callee and its argument, and a sum returned.
        let call = [
            Instr::LoadGlobal { dst: 5, idx: 0 },
            Instr::AddInt { dst: 6, a: 1, imm: -1, upd: false },
            Instr::Call { dst: 4, callee: 5, arg_base: 6, argc: 1 },
            Instr::Add { dst: 3, a: 4, b: 5 },
            Instr::Return { src: 3 },
        ];
        let fused = fuse_for_interpreter(&call).expect("pairs fuse");
        assert!(matches!(fused[0], Instr::FuseLoadGlobalAddInt { gdst: 5, idx: 0, dst: 6, a: 1, imm: -1, upd: false }));
        assert!(matches!(fused[2], Instr::Call { .. }));
        assert!(matches!(fused[3], Instr::FuseAddReturn { dst: 3, a: 4, b: 5, src: 3 }));
    }

    /// A `switch` case's literal load, `===` and branch fuse as one only
    /// when the comparison reads the register just loaded, the branch tests
    /// the comparison and goes forward past the three; otherwise the pair
    /// rules apply.
    #[test]
    fn switch_case_triples() {
        let code = [
            Instr::LoadInt { dst: 4, val: 7 },
            Instr::Eq { dst: 5, a: 1, b: 4 },
            Instr::JumpIfTrue { cond: 5, target: 12 },
            Instr::LoadConst { dst: 4, idx: 3 },
            Instr::Eq { dst: 5, a: 1, b: 4 },
            Instr::JumpIfFalse { cond: 5, target: 12 },
            // The literal is the left operand: the pair rule only.
            Instr::LoadInt { dst: 4, val: 7 },
            Instr::Eq { dst: 5, a: 4, b: 1 },
            Instr::JumpIfTrue { cond: 5, target: 12 },
            // A backward branch: no fusion at all.
            Instr::LoadInt { dst: 4, val: 7 },
            Instr::Eq { dst: 5, a: 1, b: 4 },
            Instr::JumpIfTrue { cond: 5, target: 0 },
            // `if (x === -3)`: the branch past the body when unequal.
            Instr::LoadInt { dst: 4, val: -3 },
            Instr::Eq { dst: 5, a: 2, b: 4 },
            Instr::JumpIfFalse { cond: 5, target: 15 },
            Instr::Return { src: 1 },
        ];
        let fused = fuse_for_interpreter(&code).expect("cases fuse");
        assert!(matches!(fused[12], Instr::FuseIntNeJump { ldst: 4, val: -3, a: 2, dst: 5, target: 15 }));
        assert!(matches!(fused[0], Instr::FuseIntEqJump { ldst: 4, val: 7, a: 1, dst: 5, target: 12 }));
        assert!(matches!(fused[1], Instr::Eq { .. }) && matches!(fused[2], Instr::JumpIfTrue { .. }));
        assert!(matches!(fused[3], Instr::FuseConstEqJump { ldst: 4, idx: 3, a: 1, dst: 5, when: false, target: 12 }));
        assert!(matches!(fused[6], Instr::LoadInt { .. }));
        assert!(matches!(fused[7], Instr::FuseEqJump { dst: 5, a: 4, b: 1, ne: false, when: true, target: 12 }));
        assert!(matches!(fused[9], Instr::LoadInt { .. }));
        assert!(matches!(fused[10], Instr::Eq { .. }) && matches!(fused[11], Instr::JumpIfTrue { .. }));
    }

    /// Five string cases in a row on one value: the first stays a case and
    /// the other four become one switch at the second, the cases after it
    /// keeping their own form; with four in all, the three after the first
    /// stay cases.
    #[test]
    fn string_case_runs_become_a_switch() {
        let case = |idx: u32, target: u32| {
            [
                Instr::LoadConst { dst: 4, idx },
                Instr::Eq { dst: 5, a: 1, b: 4 },
                Instr::JumpIfTrue { cond: 5, target },
            ]
        };
        let mut code: Vec<Instr> = (0..5).flat_map(|k| case(k, 30)).collect();
        code.push(Instr::Jump { target: 31 });
        let fused = fuse_for_interpreter(&code).expect("cases fuse");
        assert!(matches!(fused[0], Instr::FuseConstEqJump { when: true, target: 30, .. }));
        assert!(matches!(fused[3], Instr::FuseStrSwitch { ldst: 4, a: 1, dst: 5, n: 4 }));
        for k in 2..5 {
            assert!(matches!(fused[3 * k], Instr::FuseConstEqJump { when: true, target: 30, .. }));
        }

        let four: Vec<Instr> = (0..4).flat_map(|k| case(k, 30)).collect();
        let fused = fuse_for_interpreter(&four).expect("cases fuse");
        assert!((0..4).all(|k| matches!(fused[3 * k], Instr::FuseConstEqJump { .. })));
    }

    /// Integer cases run the same way, and the table built for the switch
    /// finds each literal's first case, clustered or not.
    #[test]
    fn integer_case_runs_become_a_switch() {
        let case = |val: i32, target: u32| {
            [
                Instr::LoadInt { dst: 4, val },
                Instr::Eq { dst: 5, a: 1, b: 4 },
                Instr::JumpIfTrue { cond: 5, target },
            ]
        };
        if !int_switch_enabled() {
            return;
        }
        let mut code: Vec<Instr> = [7, 8, 9, 8, 10].iter().enumerate().flat_map(|(k, &v)| case(v, 30 + k as u32)).collect();
        code.push(Instr::Jump { target: 40 });
        let fused = fuse_for_interpreter(&code).expect("cases fuse");
        assert!(matches!(fused[0], Instr::FuseIntEqJump { val: 7, target: 30, .. }));
        assert!(matches!(fused[3], Instr::FuseIntSwitch { ldst: 4, a: 1, dst: 5, n: 4 }));
        for k in 2..5 {
            assert!(matches!(fused[3 * k], Instr::FuseIntEqJump { .. }));
        }
        let tables = int_switches(&code, &fused);
        let sw = &tables[0];
        assert_eq!((sw.ip, sw.after), (3, 15));
        assert_eq!((sw.find(8), sw.find(9), sw.find(10), sw.find(7), sw.find(11)), (Some(0), Some(1), Some(3), None, None));
        let sparse: Vec<Instr> = [1, 1000, -5, 1 << 20, i32::MIN].iter().flat_map(|&v| case(v, 30)).collect();
        let fused = fuse_for_interpreter(&sparse).expect("cases fuse");
        let tables = int_switches(&sparse, &fused);
        assert!(tables[0].dense.is_empty());
        assert_eq!((tables[0].find(-5), tables[0].find(i32::MIN), tables[0].find(1)), (Some(1), Some(3), None));
    }

    /// A program run on the interpreter builds the copies of the code that
    /// ran warm (a loop, a second call), and they hold every
    /// superinstruction: the dispatch really runs them.
    #[test]
    fn warm_code_runs_fused() {
        // A metered build never runs the copy (`Vm::interp_fuse_ok`): it
        // would charge one step for two instructions.
        if !interp_fuse_enabled() || cfg!(feature = "meter-only") {
            return;
        }
        let src = "var g = 1, h = 2, t = 0; \
                   function f(n) { var s = 0, i = 0; for (; i < n; i++) { s = (s + g + h) | 0; } return s; } \
                   for (var k = 0; k < 3; k++) { t = t + g + h + f(4); } console.log(t);";
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = crate::vm::Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(vm.output, ["45"]);
        let fused: Vec<Instr> = program
            .functions
            .iter()
            .filter_map(|f| f.fused.get())
            .flatten()
            .copied()
            .collect();
        assert!(fused.iter().any(|i| matches!(i, Instr::FuseLoadGlobal2 { .. })), "LoadGlobal pair");
        assert!(fused.iter().any(|i| matches!(i, Instr::FuseLoadIntBitwise { .. })), "LoadInt/Bitwise pair");
        // The `i++` step: with its statement value's copy where the build
        // keeps it (one with the JIT), else straight into the back-edge (a
        // build without one compiles the step in place).
        assert!(
            fused.iter().any(|i| matches!(i, Instr::FuseAddIntMove { .. } | Instr::FuseAddIntJump { .. })),
            "AddInt/Move or AddInt/Jump pair"
        );
        assert!(fused.iter().any(|i| matches!(i, Instr::FuseIntCmpJump { .. })), "literal bound");
    }
}

env_off_switch! {
    /// `ZIPP_NO_INTERP_FUSE=1` dispatches every function's original code (the
    /// same-binary A/B for [`FusedCode`]).
    #[inline]
    /// `ZIPP_NO_MOVE_FUSE=1` keeps `Move` pairs and `UpvalGet; Move` apart.
    fn move_fuse_enabled() = "ZIPP_NO_MOVE_FUSE"
}

env_off_switch! {
    /// `ZIPP_NO_NULL_JUMP=1` keeps `x == null` and its branch apart.
    fn null_jump_enabled() = "ZIPP_NO_NULL_JUMP"
}

env_off_switch! {
    /// `ZIPP_NO_INT_SWITCH=1` keeps integer case runs as a compare each.
    fn int_switch_enabled() = "ZIPP_NO_INT_SWITCH"
}

env_off_switch! {
    /// `ZIPP_NO_GLOBAL_RUNS=1` leaves a script's global runs to the pair
    /// forms (`overlay_global_runs`).
    fn global_runs_enabled() = "ZIPP_NO_GLOBAL_RUNS"
}

env_off_switch! {
    /// `ZIPP_NO_VIEW_CALLS=1` leaves the sites named for a DataView accessor
    /// as they are (`overlay_view_calls`): the lanes by name.
    fn view_calls_enabled() = "ZIPP_NO_VIEW_CALLS"
}

pub(crate) fn interp_fuse_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_INTERP_FUSE").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}


/// Retained-plan ceilings. The byte ceiling is what bounds a hostile source
/// (each site is charged at least 160 bytes, so 8 MiB admits about 52,000);
/// the site ceilings sit above what it admits. A bundled application is one
/// script and so one compiler: at the old 256 sites per compiler, Babel's
/// standalone bundle built all but its first 256 literal sites key by key,
/// 5% of its run. A live VM additionally bounds the aggregate from
/// separately-created eval/module Compilers before their FuncProtos are leaked.
pub(crate) const STATIC_KEY_PLAN_COMPILER_MAX_SITES: usize = 65_536;
pub(crate) const STATIC_KEY_PLAN_VM_MAX_SITES: usize = 65_536;
pub(crate) const STATIC_KEY_PLAN_MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;

/// What a live VM has left under its retained-plan ceilings, handed to the
/// compile of code it is about to install: an imported module, `eval`,
/// `new Function`, a script an embedder or the Node layer evaluates. The
/// compile keeps its plans within it, so the install charges them and never
/// takes one back (`Vm::admit_static_key_plans`). That is what lets installed
/// code make its literals in one step: a `FinalizeObject` site has no legacy
/// form it could be rewritten to in place once its plan is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlanBudget {
    pub(crate) sites: usize,
    pub(crate) bytes: usize,
}

/// One process-wide comparator latch shared by compilation and runtime. When
/// disabled, the compiler emits legacy NewObject bytecode and retains no plan
/// metadata; runtime checking remains for precompiled Programs.
#[inline]
pub(crate) fn static_key_plans_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_STATIC_KEY_PLANS").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// Same-binary comparator for the B209 `SetHomeObject` elision: when disabled
/// (`ZIPP_NO_HOME_ELIDE=1`), every concise method/accessor gets its
/// [[HomeObject]] wired as before, super-free or not. Compile-time only.
#[inline]
pub(crate) fn home_elide_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_HOME_ELIDE").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// Same-binary comparator for the one-step `FinalizeObject` literal lowering.
/// When disabled, the compiler emits the historical `NewPlannedObject` +
/// per-field `AppendDataProp` sequence (B167's shipped baseline); runtime
/// handling of already-compiled `FinalizeObject` bytecode is unchanged.
#[inline]
pub(crate) fn object_finalize_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_OBJECT_FINALIZE").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// Conservative retained heap charge for one plan. This deliberately prices
/// more than key text:
///
/// * 96 bytes covers the outer plan-Vec slot/slack plus the Arc allocation,
///   strong/weak counters, inner Vec header, and allocator metadata;
/// * every key pays its 24-byte String record plus 24 bytes of allocator/slack;
/// * every cloned payload pays at least one 16-byte allocation block, rounded
///   up to a 16-byte boundary.
///
/// The accounting is fixed rather than `size_of`-derived so it remains
/// conservative on 32-bit targets too.
pub(crate) fn static_key_plan_retained_charge(keys: &[String]) -> Option<usize> {
    let mut charge = 96usize;
    for key in keys {
        let payload = key.len().max(1).checked_add(15)? & !15usize;
        charge = charge.checked_add(48)?.checked_add(payload)?;
    }
    Some(charge)
}

/// Actual plan allocations retained by a set of FuncProtos. Counting the
/// pools, rather than NewPlannedObject instructions, also charges unused
/// entries supplied by a hand-built Program. Invalid metadata declines before
/// walking key payloads, so an oversize hand-built plan cannot amplify the VM
/// admission pass.
pub(crate) fn static_key_plan_usage<'a>(
    functions: impl IntoIterator<Item = &'a FuncProto>,
) -> Option<(usize, usize)> {
    let mut sites = 0usize;
    let mut bytes = 0usize;
    for plan in functions.into_iter().flat_map(|func| &func.static_key_plans) {
        if !plan.runtime_valid() {
            return None;
        }
        sites = sites.checked_add(1)?;
        bytes = bytes.checked_add(static_key_plan_retained_charge(plan.keys())?)?;
    }
    Some((sites, bytes))
}

/// `FINALIZE_STAGE_SLOTS` is re-exported from `zipp_bytecode::bytecode` above.



/// An object's hold on the key plan its keys come from (`PropKeys::Planned`).
///
/// An OWNED handle keeps one strong count on the plan, exactly as the
/// `StaticKeyPlan` it replaced. A BORROWED handle keeps none: it is minted
/// only for a plan that lives in an installed `FuncProto`'s plan table
/// (`Heap::alloc_finalized_borrowed`), and those tables belong to the
/// `Program`, the eval arena or a leaked program, all of which outlive the
/// VM and therefore its heap. A pooled object shell is refit from one literal
/// site to another on every allocation; with owned handles each such refit
/// incremented the new plan's count and decremented the old one's, two
/// atomic read-modify-writes on lines the courier thread also writes when it
/// frees shells. Borrowed handles make that swap two plain stores.
///
/// Cloning always yields an OWNED handle (one increment, what cloning a
/// `StaticKeyPlan` cost), so a copy of a map that leaves its heap holds its
/// plan alive by itself. Dropping a borrowed handle does nothing, which is why
/// the heap may drop its objects, and the courier its shells, after the
/// program is gone: neither dereferences the plan.
#[cfg(not(feature = "safe-sandbox"))]
pub struct PlanHandle {
    /// `Arc::as_ptr` of the plan's data, with bit 0 set for a borrowed
    /// handle. `StaticKeyPlanData` is 8-aligned, so bit 0 of the address
    /// itself is always clear.
    tagged: std::ptr::NonNull<StaticKeyPlanData>,
}

#[cfg(not(feature = "safe-sandbox"))]
impl PlanHandle {
    const BORROWED: usize = 1;

    /// A handle that takes over `plan`'s strong count.
    #[inline]
    pub(crate) fn owned(plan: StaticKeyPlan) -> Self {
        let raw = std::sync::Arc::into_raw(plan.0).cast_mut();
        // SAFETY: `Arc::into_raw` never returns null.
        Self {
            tagged: unsafe { std::ptr::NonNull::new_unchecked(raw) },
        }
    }

    /// A handle that holds no count on `plan`.
    ///
    /// # Safety
    ///
    /// `plan`'s allocation must stay alive for as long as the handle, or any
    /// map holding it, can still be read or cloned: in practice, `plan` is an
    /// entry of an installed `FuncProto`'s `static_key_plans` and the handle
    /// lives in that VM's heap.
    #[inline]
    pub(crate) unsafe fn borrowed(plan: &StaticKeyPlan) -> Self {
        let raw = std::sync::Arc::as_ptr(&plan.0).cast_mut();
        let tagged = raw.map_addr(|a| a | Self::BORROWED);
        // SAFETY: the tagged address is the plan's own (non-null) address
        // with bit 0 set.
        Self {
            tagged: unsafe { std::ptr::NonNull::new_unchecked(tagged) },
        }
    }

    /// A handle on a plan that lives as long as the process.
    #[inline]
    pub(crate) fn of_static(plan: &'static StaticKeyPlan) -> Self {
        if plan_borrow_enabled() {
            // SAFETY: a `'static` plan outlives every handle.
            unsafe { Self::borrowed(plan) }
        } else {
            Self::owned(plan.clone())
        }
    }

    /// The word a borrowed handle on `plan` is, for compiled code to store.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(crate) fn borrowed_bits(plan: &StaticKeyPlan) -> u64 {
        std::sync::Arc::as_ptr(&plan.0).expose_provenance() as u64 | Self::BORROWED as u64
    }

    #[inline]
    fn ptr(&self) -> *const StaticKeyPlanData {
        self.tagged.as_ptr().map_addr(|a| a & !Self::BORROWED).cast_const()
    }

    #[inline]
    pub(crate) fn is_borrowed(&self) -> bool {
        self.tagged.as_ptr().addr() & Self::BORROWED != 0
    }

    /// Copy the handle between two objects within one heap. Owned plans
    /// retain a strong count. Borrowed plans retain the heap's lifetime.
    ///
    /// # Safety
    /// A borrowed plan must outlive the copy as it does the original.
    /// Use Clone when a map can leave its heap.
    #[inline]
    pub(crate) unsafe fn copy_in_heap(&self) -> Self {
        if self.is_borrowed() {
            Self { tagged: self.tagged }
        } else {
            self.clone()
        }
    }

    #[inline]
    fn data(&self) -> &StaticKeyPlanData {
        // SAFETY: an owned handle holds a strong count; a borrowed one is
        // within `borrowed`'s contract.
        unsafe { &*self.ptr() }
    }

    /// B239: does this handle name exactly `plan`? Plans are immutable and
    /// shared, so pointer identity is a sound (if incomplete) answer to "are
    /// these key sequences identical", and the only one cheap enough to ask
    /// on every object construction.
    #[inline]
    pub(crate) fn is(&self, plan: &StaticKeyPlan) -> bool {
        std::ptr::eq(self.ptr(), std::sync::Arc::as_ptr(&plan.0))
    }

    /// The plan itself, as a new strong count.
    #[inline]
    pub(crate) fn to_plan(&self) -> StaticKeyPlan {
        let p = self.ptr();
        // SAFETY: the allocation is live (see `data`); the count taken here
        // is the returned `Arc`'s.
        unsafe {
            std::sync::Arc::increment_strong_count(p);
            StaticKeyPlan(std::sync::Arc::from_raw(p))
        }
    }

    #[inline]
    pub(crate) fn has_element_key(&self) -> bool {
        self.data().has_element_key
    }

    #[inline]
    pub(crate) fn has_sym_key(&self) -> bool {
        self.data().has_sym_key
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.data().keys.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data().keys.is_empty()
    }

    #[inline]
    pub fn keys(&self) -> &[String] {
        self.data().keys.as_slice()
    }

    #[inline]
    pub(crate) fn runtime_valid(&self) -> bool {
        self.data().runtime_valid
    }
}

#[cfg(not(feature = "safe-sandbox"))]
impl Clone for PlanHandle {
    #[inline]
    fn clone(&self) -> Self {
        Self::owned(self.to_plan())
    }
}

#[cfg(not(feature = "safe-sandbox"))]
impl Drop for PlanHandle {
    #[inline]
    fn drop(&mut self) {
        if !self.is_borrowed() {
            // SAFETY: an owned handle holds exactly one strong count, taken
            // over in `owned`.
            unsafe { std::sync::Arc::decrement_strong_count(self.ptr()) };
        }
    }
}

// SAFETY: the pointee is immutable `Send + Sync` data. An owned handle is an
// `Arc` in all but type. A borrowed one is dereferenced only while its VM
// runs, on the VM's thread or under its borrow; the courier thread only drops
// shells, and dropping a borrowed handle touches nothing.
#[cfg(not(feature = "safe-sandbox"))]
unsafe impl Send for PlanHandle {}
#[cfg(not(feature = "safe-sandbox"))]
unsafe impl Sync for PlanHandle {}

#[cfg(all(test, not(feature = "safe-sandbox")))]
mod plan_handle_tests {
    use super::*;

    fn count(plan: &StaticKeyPlan) -> usize {
        std::sync::Arc::strong_count(&plan.0)
    }

    #[test]
    fn borrowed_handles_never_count_and_clones_always_own() {
        let plan = StaticKeyPlan::new(vec!["a".into(), "b".into()]);
        let base = count(&plan);
        // SAFETY: `plan` outlives every handle below.
        let borrowed = unsafe { PlanHandle::borrowed(&plan) };
        assert_eq!(count(&plan), base);
        assert!(borrowed.is_borrowed() && borrowed.is(&plan));
        assert_eq!(borrowed.keys(), ["a", "b"]);
        assert!(borrowed.runtime_valid() && !borrowed.has_element_key());

        // SAFETY: all handles stay within the lifetime of the local plan.
        let local = unsafe { borrowed.copy_in_heap() };
        assert!(local.is_borrowed() && local.is(&plan));
        assert_eq!(count(&plan), base);
        let cloned = borrowed.clone();
        assert!(!cloned.is_borrowed() && cloned.is(&plan));
        // SAFETY: as above. An owned handle must keep its own strong count.
        let local_owned = unsafe { cloned.copy_in_heap() };
        assert!(!local_owned.is_borrowed() && local_owned.is(&plan));
        assert_eq!(count(&plan), base + 2);
        drop(local_owned);
        drop(local);
        assert_eq!(count(&plan), base + 1);
        drop(borrowed);
        assert_eq!(count(&plan), base + 1);
        drop(cloned);
        assert_eq!(count(&plan), base);

        let owned = PlanHandle::owned(plan.clone());
        assert_eq!(count(&plan), base + 1);
        let again = owned.to_plan();
        assert_eq!(count(&plan), base + 2);
        drop(owned);
        drop(again);
        assert_eq!(count(&plan), base);

        let other = StaticKeyPlan::new(vec!["a".into(), "b".into()]);
        // SAFETY: as above.
        assert!(!unsafe { PlanHandle::borrowed(&other) }.is(&plan));
    }

    #[test]
    fn a_static_plan_is_borrowed_unless_switched_off() {
        static PLAN: std::sync::OnceLock<StaticKeyPlan> = std::sync::OnceLock::new();
        let plan = PLAN.get_or_init(|| StaticKeyPlan::new(vec!["x".into()]));
        let base = count(plan);
        let h = PlanHandle::of_static(plan);
        assert_eq!(h.is_borrowed(), plan_borrow_enabled());
        drop(h);
        assert_eq!(count(plan), base);
    }
}

/// The safe-sandbox profile's handle: always owned.
#[cfg(feature = "safe-sandbox")]
#[derive(Clone)]
pub struct PlanHandle(StaticKeyPlan);

#[cfg(feature = "safe-sandbox")]
impl PlanHandle {
    #[inline]
    pub(crate) fn owned(plan: StaticKeyPlan) -> Self {
        Self(plan)
    }

    #[inline]
    pub(crate) fn of_static(plan: &'static StaticKeyPlan) -> Self {
        Self(plan.clone())
    }

    #[cfg_attr(not(feature = "python"), allow(dead_code))] // the Python records' caller
    #[inline]
    pub(crate) fn to_plan(&self) -> StaticKeyPlan {
        self.0.clone()
    }

    #[inline]
    pub(crate) fn has_element_key(&self) -> bool {
        self.0.has_element_key()
    }

    #[inline]
    pub(crate) fn has_sym_key(&self) -> bool {
        self.0.has_sym_key()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn keys(&self) -> &[String] {
        self.0.keys()
    }

    #[inline]
    pub(crate) fn runtime_valid(&self) -> bool {
        self.0.runtime_valid()
    }

    /// Whether the handle is of `plan` itself (the same allocation).
    #[inline]
    pub(crate) fn is(&self, plan: &StaticKeyPlan) -> bool {
        std::sync::Arc::ptr_eq(&self.0 .0, &plan.0)
    }
}

env_off_switch! {
    /// `ZIPP_NO_PLAN_BORROW=1` mints owned plan handles everywhere (the
    /// same-binary comparator for borrowed handles).
    #[cfg(not(feature = "safe-sandbox"))]
    #[inline(always)]
    fn plan_borrow_enabled() = "ZIPP_NO_PLAN_BORROW"
}

// The sizes are a 64-bit host's.
#[cfg(all(test, target_pointer_width = "64"))]
mod static_key_plan_layout_tests {
    use super::*;

    /// `static_key_plans` adds one empty Vec (24 bytes) to every function even
    /// when the optimization never applies, and `fused` (the interpreter's
    /// superinstruction copy, its step call sites and its boxed switch
    /// tables, `FusedCode`) another 64 until they are built, and `call_sites`
    /// (a boxed slice: 16) the source positions error stacks report. Keep
    /// that startup/many-function cost, plus the retained-charge assumptions
    /// for non-empty plans, explicit.
    #[test]
    fn func_proto_and_plan_metadata_layouts_are_pinned() {
        assert_eq!(std::mem::size_of::<StaticKeyPlan>(), 8);
        assert_eq!(std::mem::size_of::<PlanHandle>(), 8);
        assert_eq!(std::mem::size_of::<StaticKeyPlanData>(), 32);
        assert_eq!(std::mem::size_of::<FusedCode>(), 64);
        assert_eq!(std::mem::size_of::<CallSite>(), 16);
        assert_eq!(std::mem::size_of::<FuncProto>(), 368);
    }
}


/// `ZIPP_NO_RX_LIT_TEST=1` compiles `/re/.test(x)` as before, with no
/// `RegExpLitProbe`/`RegExpLitTest`: the same bytecode in every execution
/// mode either way (the variable is part of the code-cache key).
#[inline]
pub(crate) fn regexp_literal_test_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::Ordering;
    static ON: crate::EnvSwitchCell = crate::EnvSwitchCell::new(2);
    match ON.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os("ZIPP_NO_RX_LIT_TEST").is_none() as u8;
            ON.store(v, Ordering::Relaxed);
            v == 1
        }
    }
}


#[cfg(test)]
mod func_table_tests {
    use super::*;
    use crate::compile::placeholder;

    fn table(names: &[&str]) -> FuncTable {
        names.iter().map(|name| placeholder(name)).collect()
    }

    #[test]
    fn a_copy_shares_every_prototype_and_a_write_separates_only_the_one_written() {
        let seed = table(&["a", "b", "c"]);
        let mut program = seed.clone();
        for id in 0..3 {
            assert!(std::ptr::eq(&seed[id], &program[id]), "prototype {id} is shared");
        }
        program[1].reg_count = 7;
        assert_eq!((seed[1].reg_count, program[1].reg_count), (0, 7));
        assert!(!std::ptr::eq(&seed[1], &program[1]));
        assert!(std::ptr::eq(&seed[0], &program[0]));
        assert!(std::ptr::eq(&seed[2], &program[2]));

        program.replace(0, placeholder("entry"));
        program.push(placeholder("d"));
        assert_eq!(seed.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(
            program.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["entry", "b", "c", "d"]
        );
        assert_eq!(program.first().map(|f| f.name.as_str()), Some("entry"));
        assert_eq!(program.last().map(|f| f.name.as_str()), Some("d"));
        assert_eq!(program.get(4).map(|f| f.name.as_str()), None);
    }

    #[test]
    fn writing_through_every_prototype_leaves_the_other_table_as_it_was() {
        let seed = table(&["a", "b"]);
        let mut program = seed.clone();
        for f in &mut program {
            f.name.push('!');
        }
        assert_eq!(seed.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        let owned: Vec<FuncProto> = program.into_iter().collect();
        assert_eq!(owned.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a!", "b!"]);
        // Taking a shared table apart copies; the other still has its own.
        let copied: Vec<FuncProto> = seed.clone().into_iter().collect();
        assert_eq!(copied.len(), 2);
        assert_eq!(seed.len(), 2);
        assert_eq!(seed[1].name, "b");
    }

    #[test]
    fn a_table_prints_as_the_list_of_its_prototypes() {
        let names = ["a", "b"];
        let plain: Vec<FuncProto> = names.iter().map(|name| placeholder(name)).collect();
        assert_eq!(format!("{:?}", table(&names)), format!("{plain:?}"));
        assert_eq!(format!("{:#?}", table(&names)), format!("{plain:#?}"));
    }
}

