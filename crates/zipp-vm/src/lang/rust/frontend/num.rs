//! Arithmetic on numbers whose type is known at compile time.
//!
//! Integers up to 32 bits are always Numbers. Wider ones are Numbers up to
//! 2^53 - 1 in magnitude and BigInts above, so that every value has a single
//! form. Overflow panics, as it does under `cargo run`. Value ranges decide
//! which checks an operation needs. A failed check leaves the fast path for
//! `R.iop`, which computes the exact result or panics with rustc's message.

use super::emitter::{RsEmitter, R};
use super::types::{IntTy, Ty, MAX_SAFE};
use crate::bytecode::{typeof_code, BitwiseOp, Instr, MathFn, Reg, NO_REG};
use zipp_rsparse::ast::BinOp;

const M31: i128 = i32::MAX as i128;

/// An integer operand and the values it can have. A known constant has no
/// register until one is needed. The largest `i128` as the upper bound means
/// that nothing is known, since a `u128` can be larger.
#[derive(Clone, Copy, Debug)]
pub(super) struct Num {
    pub reg: Reg,
    pub lo: i128,
    pub hi: i128,
}

impl Num {
    pub fn konst(v: i128) -> Self {
        Self {
            reg: NO_REG,
            lo: v,
            hi: v,
        }
    }

    pub fn value(self) -> Option<i128> {
        (self.lo == self.hi && (self.hi != i128::MAX || self.reg == NO_REG)).then_some(self.lo)
    }

    fn within(self, lo: i128, hi: i128) -> bool {
        self.lo >= lo && self.hi <= hi
    }

    /// Always held as a Number.
    pub fn safe(self) -> bool {
        self.within(-MAX_SAFE, MAX_SAFE)
    }

    fn imm(self) -> Option<i32> {
        self.value().and_then(|v| i32::try_from(v).ok())
    }
}

fn magnitude(a: Num) -> i128 {
    a.lo.saturating_abs().max(a.hi.saturating_abs())
}

/// Range of an operation before any overflow check.
pub(super) fn span(op: BinOp, a: Num, b: Num) -> (i128, i128) {
    let corners = |f: &dyn Fn(i128, i128) -> i128| {
        let c = [f(a.lo, b.lo), f(a.lo, b.hi), f(a.hi, b.lo), f(a.hi, b.hi)];
        (*c.iter().min().unwrap(), *c.iter().max().unwrap())
    };
    let positive = a.lo >= 0 && b.lo >= 0;
    let top = if a.hi == i128::MAX { u128::MAX } else { a.hi.max(0) as u128 };
    let clip = |v: u128| i128::try_from(v).unwrap_or(i128::MAX);
    match op {
        BinOp::Sub if a.hi == i128::MAX => (a.lo.saturating_sub(b.hi), a.hi),
        BinOp::Add => (a.lo.saturating_add(b.lo), a.hi.saturating_add(b.hi)),
        BinOp::Sub => (a.lo.saturating_sub(b.hi), a.hi.saturating_sub(b.lo)),
        BinOp::Mul => corners(&|x, y| x.saturating_mul(y)),
        BinOp::Div if positive => (a.lo / b.hi.max(1), clip(top / b.lo.max(1) as u128)),
        BinOp::Div => {
            let m = magnitude(a);
            (-m, m)
        }
        BinOp::Rem => {
            let m = magnitude(b).saturating_sub(1).max(0).min(magnitude(a));
            (if a.lo >= 0 { 0 } else { -m }, if a.hi <= 0 { 0 } else { m })
        }
        BinOp::BitAnd if a.lo >= 0 || b.lo >= 0 => {
            let hi = match (a.lo >= 0, b.lo >= 0) {
                (true, true) => a.hi.min(b.hi),
                (true, false) => a.hi,
                _ => b.hi,
            };
            (0, hi)
        }
        BinOp::BitOr | BinOp::BitXor if positive => {
            let top = a.hi.max(b.hi) as u128;
            let bits = 128 - top.leading_zeros();
            (0, if bits >= 127 { i128::MAX } else { (1i128 << bits) - 1 })
        }
        BinOp::Shr if positive => (
            a.lo >> b.hi.min(127) as u32,
            clip(top >> b.lo.min(127) as u32),
        ),
        BinOp::Shl if positive && b.hi < 64 && a.hi < 1 << 62 => (a.lo << b.lo as u32, a.hi << b.hi as u32),
        _ => (i128::MIN, i128::MAX),
    }
}

/// The result on two constants, unless it is out of reach here.
fn exact(op: BinOp, a: i128, b: i128) -> Option<i128> {
    match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div => a.checked_div(b),
        BinOp::Rem => a.checked_rem(b),
        BinOp::BitAnd => Some(a & b),
        BinOp::BitOr => Some(a | b),
        BinOp::BitXor => Some(a ^ b),
        BinOp::Shr => Some(a >> b.clamp(0, 127)),
        // 2^127 does not fit.
        BinOp::Shl if a == 0 => Some(0),
        BinOp::Shl => (0..127).contains(&b).then(|| a.checked_mul(1 << b))?,
        _ => None,
    }
}

fn op_name(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::Div => "div",
        BinOp::Rem => "rem",
        BinOp::BitAnd => "and",
        BinOp::BitOr => "or",
        BinOp::BitXor => "xor",
        BinOp::Shl => "shl",
        _ => "shr",
    }
}

/// Code for a rare case, placed after the body of the function.
pub(super) struct Cold {
    jumps: Vec<usize>,
    helper: &'static str,
    args: Vec<ColdArg>,
    dst: Reg,
    back: u32,
}

#[derive(Clone)]
pub(super) enum ColdArg {
    Reg(Reg),
    Str(String),
    Int(i128),
}

impl RsEmitter<'_> {
    // ---- Rare paths ----

    /// Call `R.helper(args)` when one of `jumps` is taken, store the result in
    /// `dst` and go on with the next instruction.
    pub(super) fn cold(&mut self, jumps: Vec<usize>, helper: &'static str, args: Vec<ColdArg>, dst: Reg) {
        let back = self.here();
        self.cold_to(jumps, helper, args, dst, back);
    }

    /// The same, going on at `back`.
    pub(super) fn cold_to(
        &mut self,
        jumps: Vec<usize>,
        helper: &'static str,
        args: Vec<ColdArg>,
        dst: Reg,
        back: u32,
    ) {
        if !jumps.is_empty() {
            self.cold.push(Cold {
                jumps,
                helper,
                args,
                dst,
                back,
            });
        }
    }

    /// Append the rare paths. They run on registers above all others, since
    /// the ones below may still hold live values.
    pub(super) fn emit_cold(&mut self) -> R<()> {
        let top = self.top();
        // A function that needs the runtime only here loads it here, so that
        // its other paths are plain integer code for the native compiler.
        let rt = self.r_rt;
        let shared = self.uses_runtime();
        for c in std::mem::take(&mut self.cold) {
            self.release(top);
            let at = self.here();
            for j in c.jumps {
                self.patch(j, at)?;
            }
            if !shared {
                self.r_rt = self.alloc()?;
                self.emit(Instr::LoadGlobal {
                    dst: self.r_rt,
                    idx: self.u.rt_slot,
                })?;
            }
            let mut args = Vec::with_capacity(c.args.len());
            for a in c.args {
                args.push(match a {
                    ColdArg::Reg(r) => r,
                    ColdArg::Str(s) => self.string(&s)?,
                    ColdArg::Int(v) => self.int(v)?,
                });
            }
            let src = self.helper(c.helper, &args)?;
            self.emit(Instr::Move { dst: c.dst, src })?;
            self.emit(Instr::Jump { target: c.back })?;
        }
        self.r_rt = rt;
        Ok(())
    }

    fn cold_num(&self, n: Num) -> ColdArg {
        match n.value() {
            Some(v) if n.reg == NO_REG => ColdArg::Int(v),
            _ => ColdArg::Reg(n.reg),
        }
    }

    fn cold_iop(&mut self, jumps: Vec<usize>, op: &str, t: IntTy, a: Num, b: Num, dst: Reg) {
        let args = vec![
            ColdArg::Str(op.to_owned()),
            self.cold_num(a),
            self.cold_num(b),
            ColdArg::Str(t.name().to_owned()),
        ];
        self.cold(jumps, "iop", args, dst);
    }

    // ---- Small building blocks ----

    /// Load an integer constant in its canonical form.
    pub(super) fn int(&mut self, v: i128) -> R<Reg> {
        if let Ok(v) = i32::try_from(v) {
            self.small_int(v)
        } else if (-MAX_SAFE..=MAX_SAFE).contains(&v) {
            self.float(v as f64)
        } else {
            self.bigint(v)
        }
    }

    pub(super) fn reg(&mut self, n: Num) -> R<Reg> {
        match n.value() {
            Some(v) if n.reg == NO_REG => self.int(v),
            _ => Ok(n.reg),
        }
    }

    /// Jump taken when `a` is not a Number.
    pub(super) fn unless_number(&mut self, a: Reg) -> R<usize> {
        self.unless_type(a, "number")
    }

    pub(super) fn unless_type(&mut self, a: Reg, name: &str) -> R<usize> {
        let c = self.alloc()?;
        self.emit(Instr::TypeOfIs {
            dst: c,
            a,
            code: typeof_code(name).unwrap(),
            neg: false,
        })?;
        self.jump_if_false(c)
    }

    /// Jump taken when `a <= bound` is false.
    pub(super) fn above(&mut self, a: Reg, bound: i128) -> R<usize> {
        let b = self.int(bound)?;
        self.emit(Instr::JumpIfNotLe { a, b, target: 0 })
    }

    /// Jump taken when `bound <= a` is false.
    pub(super) fn below(&mut self, a: Reg, bound: i128) -> R<usize> {
        let b = self.int(bound)?;
        self.emit(Instr::JumpIfNotLe {
            a: b,
            b: a,
            target: 0,
        })
    }

    fn unless_same(&mut self, a: Reg, b: Reg) -> R<usize> {
        let c = self.alloc()?;
        self.emit(Instr::Eq { dst: c, a, b })?;
        self.jump_if_false(c)
    }

    fn bits(&mut self, dst: Reg, op: BitwiseOp, a: Reg, k: i32) -> R<()> {
        let b = self.small_int(k)?;
        self.emit(Instr::Bitwise { dst, op, a, b })?;
        Ok(())
    }

    pub(super) fn math(&mut self, dst: Reg, op: MathFn, args: &[Reg]) -> R<()> {
        let argc = args.len() as u16;
        let arg_base = self.argument_base(args)?;
        self.emit(Instr::MathOp {
            dst,
            op,
            callee: NO_REG,
            this_v: self.u.math,
            arg_base,
            argc,
        })?;
        Ok(())
    }

    /// Replace `-0` with `0`.
    fn plus_zero(&mut self, dst: Reg, a: Reg) -> R<()> {
        self.emit(Instr::AddInt {
            dst,
            a,
            imm: 0,
            upd: false,
        })?;
        Ok(())
    }

    fn patch_all(&mut self, jumps: &[usize]) -> R<()> {
        for &j in jumps {
            self.patch(j, self.here())?;
        }
        Ok(())
    }

    /// Finish a fast path that left its result in `dst`: the `misses` call
    /// `R.iop` right here, inside the loop that the operation is part of.
    fn inline_iop(&mut self, misses: &[usize], op: &str, t: IntTy, a: Num, b: Num, dst: Reg) -> R<()> {
        if misses.is_empty() {
            return Ok(());
        }
        let done = self.jump()?;
        self.patch_all(misses)?;
        let name = self.string(op)?;
        let (a, b) = (self.reg(a)?, self.reg(b)?);
        let ty = self.string(t.name())?;
        let src = self.helper("iop", &[name, a, b, ty])?;
        self.emit(Instr::Move { dst, src })?;
        self.patch(done, self.here())
    }

    // ---- Integer operators ----

    pub(super) fn emit_int(&mut self, op: BinOp, t: IntTy, a: Num, b: Num) -> R<Num> {
        let (mut lo, mut hi) = span(op, a, b);
        let fits = lo >= t.min() && hi <= t.max();
        if op == BinOp::Shl && !fits {
            // Bits are lost without a panic, so any value can come out.
            (lo, hi) = (t.min(), t.max());
        }
        let defined = match op {
            BinOp::Div | BinOp::Rem => b.value() != Some(0),
            BinOp::Shl | BinOp::Shr => b.within(0, t.bits() as i128 - 1),
            _ => true,
        };
        if let (Some(x), Some(y), true) = (a.value(), b.value(), defined) {
            if let Some(v) = exact(op, x, y).filter(|v| (t.min()..=t.max()).contains(v)) {
                return Ok(Num::konst(v));
            }
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let out = Num {
            reg: dst,
            lo: lo.max(t.min()).min(t.max()),
            hi: hi.min(t.max()).max(t.min()),
        };
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                let direct = fits && a.safe() && b.safe() && lo >= -MAX_SAFE && hi <= MAX_SAFE;
                if direct || t.small() {
                    self.small_sum(op, t, a, b, dst, (lo, hi))?;
                } else {
                    self.wide_sum(op, t, a, b, dst, (lo, hi))?;
                }
            }
            BinOp::Div | BinOp::Rem => self.quotient(op, t, a, b, dst)?,
            BinOp::Shl | BinOp::Shr => self.shift(op, t, a, b, dst)?,
            _ => self.mask(op, t, a, b, dst)?,
        }
        self.release(mark);
        Ok(out)
    }

    /// The operation itself on two Numbers, or an addition that a BigInt on
    /// the left goes through unharmed.
    fn raw_sum(&mut self, op: BinOp, a: Num, b: Num, dst: Reg) -> R<()> {
        let imm = match op {
            BinOp::Add => b.imm(),
            BinOp::Sub => b.imm().and_then(i32::checked_neg),
            _ => None,
        };
        if let Some(imm) = imm {
            let a = Num { reg: self.reg(a)?, ..a };
            self.emit(Instr::AddInt {
                dst,
                a: a.reg,
                imm,
                upd: !a.safe(),
            })?;
            return Ok(());
        }
        if let (BinOp::Add, Some(imm)) = (op, a.imm()) {
            let b = Num { reg: self.reg(b)?, ..b };
            self.emit(Instr::AddInt {
                dst,
                a: b.reg,
                imm,
                upd: !b.safe(),
            })?;
            return Ok(());
        }
        let (a, b) = (self.reg(a)?, self.reg(b)?);
        self.emit(match op {
            BinOp::Add => Instr::Add { dst, a, b },
            BinOp::Sub => Instr::Sub { dst, a, b },
            _ => Instr::Mul { dst, a, b },
        })?;
        Ok(())
    }

    fn small_sum(&mut self, op: BinOp, t: IntTy, a: Num, b: Num, dst: Reg, (lo, hi): (i128, i128)) -> R<()> {
        // A product of zero and a negative number is -0.
        let neg_zero = op == BinOp::Mul && (a.lo < 0 || b.lo < 0);
        let (under, over) = (lo < t.min(), hi > t.max());
        if !under && !over {
            self.raw_sum(op, a, b, dst)?;
            return if neg_zero { self.plus_zero(dst, dst) } else { Ok(()) };
        }
        if t == IntTy::I32 && (neg_zero || (under && over)) {
            let r = self.alloc()?;
            self.raw_sum(op, a, b, r)?;
            self.bits(dst, BitwiseOp::Or, r, 0)?;
            let miss = self.unless_same(dst, r)?;
            self.cold_iop(vec![miss], op_name(op), t, a, b, dst);
            return Ok(());
        }
        // Keep the operands: the rare path computes the operation again.
        let r = if a.reg == dst || b.reg == dst { self.alloc()? } else { dst };
        self.raw_sum(op, a, b, r)?;
        let mut misses = Vec::new();
        if over {
            misses.push(self.above(r, t.max())?);
        }
        if under {
            misses.push(self.below(r, t.min())?);
        }
        if neg_zero {
            self.plus_zero(dst, r)?;
        } else if r != dst {
            self.emit(Instr::Move { dst, src: r })?;
        }
        self.cold_iop(misses, op_name(op), t, a, b, dst);
        Ok(())
    }

    fn wide_sum(&mut self, op: BinOp, t: IntTy, a: Num, b: Num, dst: Reg, (lo, hi): (i128, i128)) -> R<()> {
        // The check of a signed result below needs a Number.
        let imm = !t.signed()
            && match op {
                BinOp::Add => a.imm().or(b.imm()).is_some(),
                BinOp::Sub => b.imm().is_some_and(|v| v != i32::MIN),
                _ => false,
            };
        let mut misses = Vec::new();
        if !imm {
            for n in [a, b] {
                if !n.safe() {
                    let r = self.reg(n)?;
                    misses.push(self.unless_number(r)?);
                }
            }
        }
        // An immediate addition also takes a BigInt, whose result can be one
        // that has to become a Number again.
        let big = imm && !(a.safe() && b.safe());
        let limit = match a.imm().or(b.imm()) {
            Some(k) if big => MAX_SAFE - (k as i128).abs(),
            _ => MAX_SAFE,
        };
        let over = hi > MAX_SAFE || big;
        let under = lo < if t.signed() { -MAX_SAFE } else { 0 };
        self.raw_sum(op, a, b, dst)?;
        if t.signed() && under && over {
            let q = self.alloc()?;
            self.bits(q, BitwiseOp::Or, dst, 0)?;
            let large = self.unless_same(q, dst)?;
            if op == BinOp::Mul {
                self.emit(Instr::Move { dst, src: q })?;
            }
            let done = self.jump()?;
            self.patch(large, self.here())?;
            misses.push(self.above(dst, MAX_SAFE)?);
            misses.push(self.below(dst, -MAX_SAFE)?);
            self.inline_iop(&misses, op_name(op), t, a, b, dst)?;
            return self.patch(done, self.here());
        }
        let mut done = None;
        if over {
            // Most values are small, and comparing against a small constant
            // keeps the loop on integers.
            let large = self.above(dst, M31)?;
            if under {
                misses.push(self.below(dst, if t.signed() { -MAX_SAFE } else { 0 })?);
            }
            done = Some(self.jump()?);
            self.patch(large, self.here())?;
            misses.push(self.above(dst, limit)?);
        } else if under {
            misses.push(self.below(dst, if t.signed() { -MAX_SAFE } else { 0 })?);
        }
        if op == BinOp::Mul && (a.lo < 0 || b.lo < 0) {
            self.plus_zero(dst, dst)?;
        }
        self.inline_iop(&misses, op_name(op), t, a, b, dst)?;
        if let Some(j) = done {
            self.patch(j, self.here())?;
        }
        Ok(())
    }

    fn quotient(&mut self, op: BinOp, t: IntTy, a: Num, b: Num, dst: Reg) -> R<()> {
        let name = op_name(op);
        let both_small = a.within(-M31 - 1, M31) && b.within(-M31 - 1, M31);
        if let (true, Some(k)) = (a.within(0, M31), b.value()) {
            if k > 0 && k <= M31 && k & (k - 1) == 0 {
                let (op, k) = match op {
                    BinOp::Div => (BitwiseOp::Shr, k.trailing_zeros() as i32),
                    _ => (BitwiseOp::And, k as i32 - 1),
                };
                let x = self.reg(a)?;
                return self.bits(dst, op, x, k);
            }
        }
        let mut misses = Vec::new();
        let (x, y) = (self.reg(a)?, self.reg(b)?);
        for (n, r) in [(a, x), (b, y)] {
            if !n.safe() {
                misses.push(self.unless_number(r)?);
            }
        }
        if b.lo <= 0 && b.hi >= 0 {
            misses.push(self.jump_if_false(y)?);
        }
        // The one quotient that does not fit, with a remainder that panics too.
        let edge = t.signed() && a.lo <= t.min() && b.lo <= -1 && b.hi >= -1;
        if edge && t.small() {
            let c = self.alloc()?;
            let m = self.small_int(-1)?;
            self.emit(Instr::Eq { dst: c, a: y, b: m })?;
            misses.push(self.jump_if_true(c)?);
        }
        let r = self.alloc()?;
        if op == BinOp::Div {
            self.emit(Instr::Div { dst: r, a: x, b: y })?;
            if both_small {
                self.bits(dst, BitwiseOp::Or, r, 0)?;
            } else {
                self.math(dst, MathFn::Trunc, &[r])?;
            }
            if (a.lo < 0 || b.lo < 0) && !both_small {
                self.plus_zero(dst, dst)?;
            }
        } else if a.lo >= 0 {
            self.emit(Instr::Mod { dst, a: x, b: y })?;
        } else {
            self.emit(Instr::Mod { dst: r, a: x, b: y })?;
            if both_small {
                self.bits(dst, BitwiseOp::Or, r, 0)?;
            } else {
                self.plus_zero(dst, r)?;
            }
        }
        if t.small() || (a.safe() && b.safe()) {
            self.cold_iop(misses, name, t, a, b, dst);
            Ok(())
        } else {
            self.inline_iop(&misses, name, t, a, b, dst)
        }
    }

    /// `&`, `|` and `^`. The VM's operators work on 32 bits.
    fn mask(&mut self, op: BinOp, t: IntTy, a: Num, b: Num, dst: Reg) -> R<()> {
        let vm = match op {
            BinOp::BitAnd => BitwiseOp::And,
            BinOp::BitOr => BitwiseOp::Or,
            _ => BitwiseOp::Xor,
        };
        let (x, y) = (self.reg(a)?, self.reg(b)?);
        let word = Instr::Bitwise {
            dst,
            op: vm,
            a: x,
            b: y,
        };
        let nonneg = |n: Num| n.within(0, M31);
        if t.small() {
            self.emit(word)?;
            let high = !t.signed() && t.bits() == 32;
            let low = op == BinOp::BitAnd && (nonneg(a) || nonneg(b)) || nonneg(a) && nonneg(b);
            return if high && !low {
                self.bits(dst, BitwiseOp::Ushr, dst, 0)
            } else {
                Ok(())
            };
        }
        let mut misses = Vec::new();
        let word_mask = |n: Num| n.value() == Some(u32::MAX as i128);
        if op == BinOp::BitAnd && (word_mask(a) || word_mask(b)) {
            let (n, r) = if word_mask(a) { (b, y) } else { (a, x) };
            if !n.safe() {
                misses.push(self.unless_number(r)?);
            }
            self.bits(dst, BitwiseOp::Ushr, r, 0)?;
            return self.inline_iop(&misses, "and", t, a, b, dst);
        }
        if op == BinOp::BitAnd && (nonneg(a) || nonneg(b)) {
            // Only the low bits matter, and they are exact in any Number.
            for (n, r) in [(a, x), (b, y)] {
                if !n.safe() {
                    misses.push(self.unless_number(r)?);
                }
            }
        } else {
            let lo = if t.signed() { -M31 - 1 } else { 0 };
            for (n, r) in [(a, x), (b, y)] {
                if n.hi > M31 {
                    misses.push(self.above(r, M31)?);
                }
                if n.lo < lo {
                    misses.push(self.below(r, lo)?);
                }
            }
        }
        self.emit(word)?;
        self.inline_iop(&misses, op_name(op), t, a, b, dst)
    }

    fn shift(&mut self, op: BinOp, t: IntTy, a: Num, b: Num, dst: Reg) -> R<()> {
        let bits = t.bits() as i128;
        let left = op == BinOp::Shl;
        let name = op_name(op);
        if t.small() {
            let (x, y) = (self.reg(a)?, self.reg(b)?);
            let mut misses = Vec::new();
            if !b.within(0, bits - 1) {
                let c = self.alloc()?;
                // As an unsigned number, a negative amount is too large.
                if b.within(-M31 - 1, M31) {
                    self.bits(c, BitwiseOp::Ushr, y, 0)?;
                } else {
                    self.emit(Instr::Move { dst: c, src: y })?;
                    misses.push(self.below(c, 0)?);
                }
                misses.push(self.above(c, bits - 1)?);
            }
            let vm = match (left, t.signed() || t.bits() < 32) {
                (true, _) => BitwiseOp::Shl,
                (_, true) => BitwiseOp::Shr,
                _ => BitwiseOp::Ushr,
            };
            self.emit(Instr::Bitwise {
                dst,
                op: vm,
                a: x,
                b: y,
            })?;
            if left {
                self.narrow(t, dst, dst)?;
            }
            self.cold_iop(misses, name, t, a, b, dst);
            return Ok(());
        }
        let mut misses = Vec::new();
        match b.value() {
            Some(k) if (0..bits).contains(&k) => {
                let k = k as u32;
                let x = self.reg(a)?;
                if a.within(0, M31) && k < 32 && !left {
                    return self.bits(dst, BitwiseOp::Shr, x, k as i32);
                }
                if !a.safe() {
                    misses.push(self.unless_number(x)?);
                }
                if k > 1000 || (left && k > 52) {
                    misses.push(self.jump()?);
                } else {
                    // Scaling by a power of two is exact.
                    let p = self.float(2f64.powi(k as i32))?;
                    if left {
                        self.emit(Instr::Mul { dst, a: x, b: p })?;
                        if a.hi.saturating_mul(1 << k) > MAX_SAFE {
                            misses.push(self.above(dst, MAX_SAFE)?);
                        }
                        if a.lo.saturating_mul(1 << k) < -MAX_SAFE {
                            misses.push(self.below(dst, -MAX_SAFE)?);
                        }
                    } else {
                        let r = self.alloc()?;
                        self.emit(Instr::Div { dst: r, a: x, b: p })?;
                        self.math(dst, MathFn::Floor, &[r])?;
                    }
                }
            }
            _ => {
                let (x, y) = (self.reg(a)?, self.reg(b)?);
                // Bits that a value needs, so that 32-bit operators are exact.
                let room = 31 - (128 - (a.hi.max(0) as u128).leading_zeros()) as i128;
                if left && a.lo >= 0 && room > 0 && a.hi <= M31 {
                    if b.lo < 0 {
                        misses.push(self.below(y, 0)?);
                    }
                    if b.hi > room {
                        misses.push(self.above(y, room)?);
                    }
                    self.emit(Instr::Bitwise {
                        dst,
                        op: BitwiseOp::Shl,
                        a: x,
                        b: y,
                    })?;
                } else if !left {
                    if a.lo < 0 {
                        misses.push(self.below(x, -M31 - 1)?);
                    }
                    if a.hi > M31 {
                        misses.push(self.above(x, M31)?);
                    }
                    if b.lo < 0 {
                        misses.push(self.below(y, 0)?);
                    }
                    if b.hi > 31 {
                        misses.push(self.above(y, 31)?);
                    }
                    self.emit(Instr::Bitwise {
                        dst,
                        op: BitwiseOp::Shr,
                        a: x,
                        b: y,
                    })?;
                } else {
                    misses.push(self.jump()?);
                }
            }
        }
        self.inline_iop(&misses, name, t, a, b, dst)
    }

    /// Reduce a Number to a type of at most 32 bits by dropping high bits.
    pub(super) fn narrow(&mut self, t: IntTy, dst: Reg, a: Reg) -> R<()> {
        match (t.bits(), t.signed()) {
            (32, true) => self.bits(dst, BitwiseOp::Or, a, 0),
            (32, false) => self.bits(dst, BitwiseOp::Ushr, a, 0),
            (n, true) => {
                self.bits(dst, BitwiseOp::Shl, a, 32 - n as i32)?;
                self.bits(dst, BitwiseOp::Shr, dst, 32 - n as i32)
            }
            (n, false) => self.bits(dst, BitwiseOp::And, a, (1 << n) - 1),
        }
    }

    pub(super) fn emit_int_neg(&mut self, t: IntTy, a: Num) -> R<Num> {
        if let Some(v) = a.value().filter(|v| *v != t.min()) {
            return Ok(Num::konst(-v));
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let x = self.reg(a)?;
        let mut misses = Vec::new();
        if !a.safe() {
            misses.push(self.unless_number(x)?);
        }
        let zero = self.small_int(0)?;
        self.emit(Instr::Sub { dst, a: zero, b: x })?;
        if t.small() {
            if a.lo <= t.min() {
                misses.push(self.above(dst, t.max())?);
            }
            self.cold_iop(misses, "neg", t, a, Num::konst(0), dst);
        } else {
            self.inline_iop(&misses, "neg", t, a, Num::konst(0), dst)?;
        }
        self.release(mark);
        Ok(Num {
            reg: dst,
            lo: a.hi.saturating_neg().max(t.min()),
            hi: a.lo.saturating_neg().min(t.max()),
        })
    }

    pub(super) fn emit_int_not(&mut self, t: IntTy, a: Num) -> R<Num> {
        if let Some(v) = a.value().filter(|_| t != IntTy::U128) {
            return Ok(Num::konst(if t.signed() { !v } else { t.max() - v }));
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let a = Num { reg: self.reg(a)?, ..a };
        if t.signed() {
            // `!a` is `-1 - a`, which stays in range.
            let mut misses = Vec::new();
            if !a.safe() {
                misses.push(self.unless_number(a.reg)?);
            }
            let m = self.small_int(-1)?;
            self.emit(Instr::Sub { dst, a: m, b: a.reg })?;
            if !misses.is_empty() {
                let done = self.jump()?;
                self.patch_all(&misses)?;
                let ty = self.string(t.name())?;
                let src = self.helper("inot", &[a.reg, ty])?;
                self.emit(Instr::Move { dst, src })?;
                self.patch(done, self.here())?;
            }
        } else if t.small() {
            let m = self.int(t.max())?;
            self.emit(Instr::Sub { dst, a: m, b: a.reg })?;
        } else {
            let ty = self.string(t.name())?;
            let src = self.helper("inot", &[a.reg, ty])?;
            self.emit(Instr::Move { dst, src })?;
        }
        self.release(mark);
        Ok(Num {
            reg: dst,
            lo: t.min(),
            hi: t.max(),
        })
    }

    // ---- Floats ----

    pub(super) fn emit_float(&mut self, op: BinOp, single: bool, a: Reg, b: Reg) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(match op {
            BinOp::Add => Instr::Add { dst, a, b },
            BinOp::Sub => Instr::Sub { dst, a, b },
            BinOp::Mul => Instr::Mul { dst, a, b },
            BinOp::Div => Instr::Div { dst, a, b },
            _ => Instr::Mod { dst, a, b },
        })?;
        if single {
            // Rounding the exact or `f64` result once gives the `f32` result.
            self.math(dst, MathFn::Fround, &[dst])?;
        }
        Ok(dst)
    }

    // ---- Casts between number types ----

    pub(super) fn cast_int(&mut self, from: IntTy, a: Num, to: IntTy) -> R<Num> {
        let unknown = from == IntTy::U128 && a.hi == i128::MAX && a.value().is_none();
        if a.within(to.min(), to.max()) && !(unknown && to == IntTy::I128) {
            return Ok(a);
        }
        if let Some(v) = a.value() {
            if to.bits() < 128 {
                let m = 1i128 << to.bits();
                let v = v.rem_euclid(m);
                return Ok(Num::konst(if v > to.max() { v - m } else { v }));
            }
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let src = self.reg(a)?;
        let slow = |src: Reg| {
            vec![
                ColdArg::Reg(src),
                ColdArg::Str(to.name().to_owned()),
                ColdArg::Str("i".to_owned()),
            ]
        };
        if to.small() {
            let mut misses = Vec::new();
            if !a.safe() {
                misses.push(self.unless_number(src)?);
            }
            self.narrow(to, dst, src)?;
            if !misses.is_empty() {
                let done = self.jump()?;
                self.patch_all(&misses)?;
                self.cast_helper(dst, src, to, "i")?;
                self.patch(done, self.here())?;
            }
        } else if from.signed() && !to.signed() {
            // Only a negative number changes, or one of more bits.
            self.emit(Instr::Move { dst, src })?;
            let mut misses = vec![self.below(src, 0)?];
            if from.bits() > to.bits() && !a.safe() {
                misses.push(self.unless_number(src)?);
            }
            let done = self.jump()?;
            self.patch_all(&misses)?;
            self.cast_helper(dst, src, to, "i")?;
            self.patch(done, self.here())?;
        } else {
            // A Number is in range of every wide type of the same signedness.
            self.emit(Instr::Move { dst, src })?;
            let miss = self.unless_number(src)?;
            self.cold(vec![miss], "cast", slow(src), dst);
        }
        self.release(mark);
        Ok(Num {
            reg: dst,
            lo: to.min(),
            hi: to.max(),
        })
    }

    fn cast_helper(&mut self, dst: Reg, src: Reg, to: IntTy, from: &str) -> R<()> {
        let ty = self.string(to.name())?;
        let from = self.string(from)?;
        let r = self.helper("cast", &[src, ty, from])?;
        self.emit(Instr::Move { dst, src: r })?;
        Ok(())
    }

    /// Float to integer: rounds towards zero and saturates.
    pub(super) fn cast_float(&mut self, src: Reg, to: IntTy) -> R<Reg> {
        let dst = self.alloc()?;
        let mark = self.mark();
        let r = self.alloc()?;
        self.math(r, MathFn::Trunc, &[src])?;
        let mut misses = Vec::new();
        if to == IntTy::I32 {
            self.bits(dst, BitwiseOp::Or, r, 0)?;
            misses.push(self.unless_same(dst, r)?);
        } else {
            misses.push(self.above(r, to.max().min(MAX_SAFE))?);
            misses.push(self.below(r, to.min().max(-MAX_SAFE))?);
            self.plus_zero(dst, r)?;
        }
        self.cold(
            misses,
            "cast",
            vec![
                ColdArg::Reg(src),
                ColdArg::Str(to.name().to_owned()),
                ColdArg::Str("f".to_owned()),
            ],
            dst,
        );
        self.release(mark);
        Ok(dst)
    }

    pub(super) fn int_to_float(&mut self, a: Num, single: bool) -> R<Reg> {
        if let Some(v) = a.value() {
            return self.float(if single { v as f32 as f64 } else { v as f64 });
        }
        let small = a.within(-(1 << 24), 1 << 24);
        if a.safe() && (small || !single) {
            return Ok(a.reg);
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let miss = match a.safe() {
            true => vec![],
            false => vec![self.unless_number(a.reg)?],
        };
        if single {
            self.math(dst, MathFn::Fround, &[a.reg])?;
        } else {
            self.emit(Instr::Move { dst, src: a.reg })?;
        }
        let ty = if single { "f32" } else { "f64" };
        self.cold(
            miss,
            "cast",
            vec![
                ColdArg::Reg(a.reg),
                ColdArg::Str(ty.to_owned()),
                ColdArg::Str("i".to_owned()),
            ],
            dst,
        );
        self.release(mark);
        Ok(dst)
    }
}

/// Values a type can hold, for an operand nothing else is known about.
pub(super) fn whole(t: IntTy, reg: Reg) -> Num {
    Num {
        reg,
        lo: t.min(),
        hi: t.max(),
    }
}

pub(super) fn is_single(t: &Ty) -> bool {
    matches!(t.peel(), Ty::F32)
}
