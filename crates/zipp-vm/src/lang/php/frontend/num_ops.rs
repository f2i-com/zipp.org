//! Inline arithmetic and comparison on numbers. Apache-2.0.
//!
//! A PHP int is a `BigInt` and a PHP float a `Number`, so with two ints or two floats the VM's own
//! instruction gives PHP's result, and a type test in front of it is all an operator needs. Mixed
//! operands, other types and int results that may leave PHP's range go to the runtime's function.

use super::emitter::{PhpEmitter, R};
use super::exprs::{SAFE_SMALL_INT, TY_BIGINT, TY_NUMBER, TY_STRING};
use crate::bytecode::{BitwiseOp, Instr, Reg};
use zipp_phpparse::ast::{BinOp, CastKind, Expr, ExprKind, UnaryOp};

/// What an operand's expression says about its type.
#[derive(Clone, Copy, PartialEq)]
enum NumTy {
    Any,
    Int,
    Float,
}

/// An operand: its register, its type, and the value of an integer literal.
#[derive(Clone, Copy)]
pub(super) struct NumOperand {
    pub reg: Reg,
    ty: NumTy,
    literal: Option<i64>,
}

impl NumOperand {
    pub fn new(reg: Reg, expr: &Expr) -> Self {
        let (ty, literal) = num_ty(expr);
        Self { reg, ty, literal }
    }

    /// An operand whose expression is not known.
    pub fn any(reg: Reg) -> Self {
        Self { reg, ty: NumTy::Any, literal: None }
    }

    /// Whether a float beside this operand makes a pair of floats: an integer literal counts, as
    /// the float of the same value.
    fn may_be_float(&self) -> bool {
        self.ty != NumTy::Int || self.literal.is_some()
    }
}

/// The value of an integer literal, with its sign.
pub(super) fn int_literal(expr: &Expr) -> Option<i64> {
    match &expr.kind {
        ExprKind::Int(v) => Some(*v),
        ExprKind::Unary { op: UnaryOp::Neg, expr } => match expr.kind {
            ExprKind::Int(v) => v.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

/// The type every value of `expr` has. A float beside anything that arithmetic accepts gives a
/// float; two ints may overflow into one, so they say nothing.
fn num_ty(expr: &Expr) -> (NumTy, Option<i64>) {
    if let Some(v) = int_literal(expr) {
        return (NumTy::Int, Some(v));
    }
    let ty = match &expr.kind {
        ExprKind::Float(_) => NumTy::Float,
        ExprKind::Cast { kind: CastKind::Float, .. } => NumTy::Float,
        ExprKind::Cast { kind: CastKind::Int, .. } => NumTy::Int,
        ExprKind::Unary { op: UnaryOp::Neg, expr } if num_ty(expr).0 == NumTy::Float => NumTy::Float,
        ExprKind::Binary { op: BinOp::Mod, .. } => NumTy::Int,
        ExprKind::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div, left, right }
            if num_ty(left).0 == NumTy::Float || num_ty(right).0 == NumTy::Float =>
        {
            NumTy::Float
        }
        _ => NumTy::Any,
    };
    (ty, None)
}

/// A string literal that no string can equal as a number, so `==` with a string compares bytes.
fn is_word_literal(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::String(s) => !s.starts_with(|c: char| c.is_ascii_digit() || c.is_ascii_whitespace() || matches!(c, '+' | '-' | '.' | '\x0b')),
        _ => false,
    }
}

fn is_never_number(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Null | ExprKind::Bool(_) | ExprKind::String(_) | ExprKind::InterpString(_) | ExprKind::Array(_)
    ) || super::exprs::is_known_bool(expr)
}

impl PhpEmitter<'_> {
    /// `l op r` for `+ - * /`, the order comparisons, `==` and `!=`.
    pub(super) fn emit_num_op(&mut self, op: BinOp, l: NumOperand, r: NumOperand) -> R<Reg> {
        let dst = self.alloc()?;
        let mut slow = Vec::new();
        let mut done = Vec::new();
        let mut not_int = Vec::new();
        let arith = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul);
        // The quotient of two ints may be an int or a float, so it is left to the runtime.
        let ints = op != BinOp::Div && l.ty != NumTy::Float && r.ty != NumTy::Float;
        if ints {
            for o in [l, r] {
                if o.ty == NumTy::Any {
                    let is = self.type_of_is(o.reg, TY_BIGINT, false)?;
                    not_int.push(self.jump_if_false(is)?);
                }
            }
            self.emit_num_instr(op, dst, l.reg, r.reg)?;
            if !arith && not_int.is_empty() {
                return Ok(dst);
            }
            if arith {
                // Within these bounds the result is an int; beyond them it may have to be a float.
                let hi = self.int64(SAFE_SMALL_INT)?;
                let ok = self.alloc()?;
                self.emit(Instr::Le { dst: ok, a: dst, b: hi })?;
                slow.push(self.jump_if_false(ok)?);
                let lo = self.int64(-SAFE_SMALL_INT)?;
                let ok = self.alloc()?;
                self.emit(Instr::Ge { dst: ok, a: dst, b: lo })?;
                slow.push(self.jump_if_false(ok)?);
            }
            done.push(self.jump()?);
        }
        for j in not_int {
            self.patch(j, self.here())?;
        }
        // Two literals are ints, and need no lane for floats.
        if (l.may_be_float() && r.may_be_float()) && (l.ty != NumTy::Int || r.ty != NumTy::Int) {
            let mut regs = [l.reg, r.reg];
            for (o, reg) in [l, r].iter().zip(regs.iter_mut()) {
                match (o.ty, o.literal) {
                    (_, Some(v)) => *reg = self.float(v as f64)?,
                    (NumTy::Any, _) => {
                        let is = self.type_of_is(o.reg, TY_NUMBER, false)?;
                        slow.push(self.jump_if_false(is)?);
                    }
                    _ => {}
                }
            }
            if op == BinOp::Div && !r.literal.is_some_and(|v| v != 0) {
                let zero = self.float(0.0)?;
                let is = self.alloc()?;
                self.emit(Instr::Eq { dst: is, a: regs[1], b: zero })?;
                slow.push(self.jump_if_true(is)?);
            }
            self.emit_num_instr(op, dst, regs[0], regs[1])?;
            if slow.is_empty() && done.is_empty() {
                return Ok(dst);
            }
            done.push(self.jump()?);
        }
        for j in slow {
            self.patch(j, self.here())?;
        }
        let h = match op {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            BinOp::Lt => "lt",
            BinOp::LtEq => "lte",
            BinOp::Gt => "gt",
            BinOp::GtEq => "gte",
            BinOp::Eq => "eq",
            BinOp::NotEq => "neq",
            _ => unreachable!(),
        };
        let v = self.helper(h, &[l.reg, r.reg])?;
        self.emit(Instr::Move { dst, src: v })?;
        for j in done {
            self.patch(j, self.here())?;
        }
        Ok(dst)
    }

    fn emit_num_instr(&mut self, op: BinOp, dst: Reg, a: Reg, b: Reg) -> R<()> {
        self.emit(match op {
            BinOp::Add => Instr::Add { dst, a, b },
            BinOp::Sub => Instr::Sub { dst, a, b },
            BinOp::Mul => Instr::Mul { dst, a, b },
            BinOp::Div => Instr::Div { dst, a, b },
            BinOp::Lt => Instr::Lt { dst, a, b },
            BinOp::LtEq => Instr::Le { dst, a, b },
            BinOp::Gt => Instr::Gt { dst, a, b },
            BinOp::GtEq => Instr::Ge { dst, a, b },
            BinOp::Eq => Instr::Eq { dst, a, b },
            BinOp::NotEq => Instr::Ne { dst, a, b },
            _ => unreachable!(),
        })?;
        Ok(())
    }

    /// `left == right` or `!=`.
    pub(super) fn emit_loose_eq(&mut self, op: BinOp, left: &Expr, lv: Reg, right: &Expr, rv: Reg) -> R<Reg> {
        let helper = if op == BinOp::Eq { "eq" } else { "neq" };
        let other = if is_word_literal(left) {
            rv
        } else if is_word_literal(right) {
            lv
        } else if is_never_number(left) || is_never_number(right) {
            return self.helper(helper, &[lv, rv]);
        } else {
            return self.emit_num_op(op, NumOperand::new(lv, left), NumOperand::new(rv, right));
        };
        let dst = self.alloc()?;
        let is = self.type_of_is(other, TY_STRING, false)?;
        let slow = self.jump_if_false(is)?;
        self.emit_num_instr(op, dst, lv, rv)?;
        let done = self.jump()?;
        self.patch(slow, self.here())?;
        let v = self.helper(helper, &[lv, rv])?;
        self.emit(Instr::Move { dst, src: v })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }

    /// `l + imm` for a small `imm` that is not zero. `helper` is called with `args` for the rest.
    fn emit_add_small(&mut self, l: NumOperand, imm: i32, helper: &'static str, args: impl FnOnce(&mut Self) -> R<Vec<Reg>>) -> R<Reg> {
        let dst = self.alloc()?;
        let mut done = Vec::new();
        let mut slow = Vec::new();
        let mut not_int = None;
        if l.ty != NumTy::Float {
            if l.ty == NumTy::Any {
                let is = self.type_of_is(l.reg, TY_BIGINT, false)?;
                not_int = Some(self.jump_if_false(is)?);
            }
            let bound = self.int64(if imm > 0 { SAFE_SMALL_INT } else { -SAFE_SMALL_INT })?;
            let ok = self.alloc()?;
            self.emit(if imm > 0 {
                Instr::Lt { dst: ok, a: l.reg, b: bound }
            } else {
                Instr::Gt { dst: ok, a: l.reg, b: bound }
            })?;
            slow.push(self.jump_if_false(ok)?);
            self.emit(Instr::AddInt { dst, a: l.reg, imm, upd: true })?;
            done.push(self.jump()?);
        }
        if let Some(j) = not_int {
            self.patch(j, self.here())?;
        }
        if l.ty != NumTy::Int {
            if l.ty == NumTy::Any {
                let is = self.type_of_is(l.reg, TY_NUMBER, false)?;
                slow.push(self.jump_if_false(is)?);
            }
            self.emit(Instr::AddInt { dst, a: l.reg, imm, upd: true })?;
            done.push(self.jump()?);
        }
        for j in slow {
            self.patch(j, self.here())?;
        }
        let args = args(self)?;
        let v = self.helper(helper, &args)?;
        self.emit(Instr::Move { dst, src: v })?;
        for j in done {
            self.patch(j, self.here())?;
        }
        Ok(dst)
    }

    /// `l + imm` for `imm` of at most a million on either side of zero, and not zero.
    pub(super) fn emit_add_imm(&mut self, l: NumOperand, imm: i32) -> R<Reg> {
        self.emit_add_small(l, imm, if imm > 0 { "add" } else { "sub" }, |e| {
            Ok(vec![l.reg, e.int64((imm as i64).abs())?])
        })
    }

    /// The value after `++` or `--`.
    pub(super) fn emit_inc_dec(&mut self, cur: Reg, is_inc: bool) -> R<Reg> {
        let (imm, helper) = if is_inc { (1, "inc") } else { (-1, "dec") };
        self.emit_add_small(NumOperand::any(cur), imm, helper, |_| Ok(vec![cur]))
    }

    /// `-$x`.
    pub(super) fn emit_neg(&mut self, x: NumOperand) -> R<Reg> {
        let dst = self.alloc()?;
        let mut done = Vec::new();
        if x.ty != NumTy::Int {
            let not_float = match x.ty {
                NumTy::Float => None,
                _ => {
                    let is = self.type_of_is(x.reg, TY_NUMBER, false)?;
                    Some(self.jump_if_false(is)?)
                }
            };
            self.emit(Instr::Neg { dst, a: x.reg })?;
            match not_float {
                None => return Ok(dst),
                Some(j) => {
                    done.push(self.jump()?);
                    self.patch(j, self.here())?;
                }
            }
        }
        let v = self.helper("uneg", &[x.reg])?;
        self.emit(Instr::Move { dst, src: v })?;
        for j in done {
            self.patch(j, self.here())?;
        }
        Ok(dst)
    }

    /// `%`, `&`, `|`, `^` and `>>` on two ints: the result always is an int in range.
    pub(super) fn emit_int_op(&mut self, op: BinOp, left: &Expr, lv: Reg, right: &Expr, rv: Reg) -> R<Reg> {
        let helper = match op {
            BinOp::Mod => "mod",
            BinOp::BitAnd => "band",
            BinOp::BitOr => "bor",
            BinOp::BitXor => "bxor",
            BinOp::Shr => "shr",
            _ => unreachable!(),
        };
        let (l, r) = (NumOperand::new(lv, left), NumOperand::new(rv, right));
        // A shift by 64 or more, or by a negative number, is not the VM's shift.
        let shift_ok = op != BinOp::Shr || r.literal.is_some_and(|v| (0..64).contains(&v));
        if l.ty == NumTy::Float || r.ty == NumTy::Float || !shift_ok {
            return self.helper(helper, &[lv, rv]);
        }
        let dst = self.alloc()?;
        let mut slow = Vec::new();
        for o in [l, r] {
            if o.ty == NumTy::Any {
                let is = self.type_of_is(o.reg, TY_BIGINT, false)?;
                slow.push(self.jump_if_false(is)?);
            }
        }
        if op == BinOp::Mod && !r.literal.is_some_and(|v| v != 0) {
            let zero = self.int64(0)?;
            let is = self.alloc()?;
            self.emit(Instr::Eq { dst: is, a: rv, b: zero })?;
            slow.push(self.jump_if_true(is)?);
        }
        let bitwise = |op| Instr::Bitwise { dst, a: lv, b: rv, op };
        self.emit(match op {
            BinOp::Mod => Instr::Mod { dst, a: lv, b: rv },
            BinOp::BitAnd => bitwise(BitwiseOp::And),
            BinOp::BitOr => bitwise(BitwiseOp::Or),
            BinOp::BitXor => bitwise(BitwiseOp::Xor),
            _ => bitwise(BitwiseOp::Shr),
        })?;
        if slow.is_empty() {
            return Ok(dst);
        }
        let done = self.jump()?;
        for j in slow {
            self.patch(j, self.here())?;
        }
        let v = self.helper(helper, &[lv, rv])?;
        self.emit(Instr::Move { dst, src: v })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }
}
