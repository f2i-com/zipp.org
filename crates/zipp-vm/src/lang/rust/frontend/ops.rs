//! Guarded Rust arithmetic and collection operations. Fast paths read their
//! operands from already evaluated registers. Fallbacks reuse the same values.
use super::emitter::{RsEmitter, R};
use super::scope::{literal_num_kind, NumKind};
use crate::bytecode::{typeof_code, BitwiseOp, Instr, MathFn, Reg, BARE_MATH_BY_NAME, NO_REG};
use zipp_rsparse::ast::{BinOp, Expr, ExprKind, Literal};
use zipp_rsparse::token::IntSuffix;

#[derive(Clone, Copy)]
pub(super) enum BufferOp {
    Len,
    Push(Reg),
    PushBack(Reg),
    PopFrontUnwrap,
}

impl RsEmitter<'_> {
    fn guard_number(&mut self, dst: Reg, a: Reg) -> R<usize> {
        self.emit(Instr::TypeOfIs {
            dst,
            a,
            code: typeof_code("number").unwrap(),
            neg: false,
        })?;
        self.jump_if_false(dst)
    }

    fn finish_guarded(
        &mut self,
        dst: Reg,
        mark: usize,
        misses: &[usize],
        fallback: impl FnOnce(&mut Self) -> R<Reg>,
    ) -> R<Reg> {
        let done = self.jump()?;
        for &ip in misses {
            self.patch(ip, self.here())?;
        }
        self.release(mark);
        let src = fallback(self)?;
        self.emit(Instr::Move { dst, src })?;
        self.patch(done, self.here())?;
        self.release(mark);
        Ok(dst)
    }

    // Ordinary and compound assignments must agree on representation,
    // integer division, panic behavior and trait dispatch.
    pub(super) fn emit_binary_values(
        &mut self,
        op: BinOp,
        lk: NumKind,
        rk: NumKind,
        a: Reg,
        b: Reg,
        rhs: &Expr,
    ) -> R<Reg> {
        let wide = match (lk, rk) {
            (NumKind::Wide(w), _) => Some(w),
            (NumKind::Int, NumKind::Wide(w)) if !matches!(op, BinOp::Shl | BinOp::Shr) => Some(w),
            _ => None,
        };
        let both_num = lk.is_numeric() && rk.is_numeric();
        let is_float = lk == NumKind::Float || rk == NumKind::Float;
        let dst = self.alloc()?;
        let (helper, instruction) = match op {
            BinOp::Div if both_num && is_float => {
                self.emit(Instr::Div { dst, a, b })?;
                return Ok(dst);
            }
            BinOp::Div | BinOp::Rem if both_num && !is_float => {
                return self.emit_checked_int(op, dst, a, b, rhs);
            }
            BinOp::Div | BinOp::Rem => {
                let int_flag = self.boolean(!is_float)?;
                return self.helper(
                    if op == BinOp::Div { "div" } else { "rem" },
                    &[a, b, int_flag],
                );
            }
            BinOp::And | BinOp::Or => unreachable!("short-circuited before evaluating RHS"),
            BinOp::Add => ("add", Instr::Add { dst, a, b }),
            BinOp::Sub => ("sub", Instr::Sub { dst, a, b }),
            BinOp::Mul => ("mul", Instr::Mul { dst, a, b }),
            BinOp::Lt => ("lt", Instr::Lt { dst, a, b }),
            BinOp::Le => ("le", Instr::Le { dst, a, b }),
            BinOp::Gt => ("gt", Instr::Gt { dst, a, b }),
            BinOp::Ge => ("ge", Instr::Ge { dst, a, b }),
            BinOp::Eq => ("eq", Instr::Eq { dst, a, b }),
            BinOp::Ne => ("ne", Instr::Ne { dst, a, b }),
            bitwise => {
                if both_num && wide.is_none() && !is_float {
                    return self.emit_checked_int(bitwise, dst, a, b, rhs);
                }
                let (name, _) = bitwise_op(bitwise);
                if let Some(width) = wide {
                    return self.emit_wide_bits(width, name, &[a, b]);
                }
                return self.helper(name, &[a, b]);
            }
        };
        if both_num && wide.is_none() {
            self.emit(instruction)?;
            return Ok(dst);
        }
        if self.loops.is_empty() {
            return self.helper(helper, &[a, b]);
        }
        let mark = self.mark();
        let left = self.guard_number(dst, a)?;
        let right = self.guard_number(dst, b)?;
        self.emit(instruction)?;
        self.finish_guarded(dst, mark, &[left, right], |this| {
            this.helper(helper, &[a, b])
        })
    }

    // Integer hints can cover references and BigInts, so skip the runtime
    // helper only for actual Numbers. Division by zero must still panic.
    fn emit_checked_int(&mut self, op: BinOp, dst: Reg, a: Reg, b: Reg, rhs: &Expr) -> R<Reg> {
        let mark = self.mark();
        let (helper, bitwise) = match op {
            BinOp::Div => ("div", None),
            BinOp::Rem => ("rem", None),
            _ => {
                let (name, op) = bitwise_op(op);
                (name, Some(op))
            }
        };
        let slow_a = self.guard_number(dst, a)?;
        // Explicit 128-bit and out-of-range literals are emitted as BigInts.
        let fixed = matches!(&rhs.kind, ExprKind::Literal(lit @ Literal::Int(v, _))
            if *v != 0 && literal_num_kind(lit) == NumKind::Int);
        let slow_b = if fixed {
            None
        } else {
            Some(self.guard_number(dst, b)?)
        };
        let zero = if !fixed && bitwise.is_none() {
            Some(self.jump_if_false(b)?)
        } else {
            None
        };
        if let Some(op) = bitwise {
            self.emit(Instr::Bitwise { dst, op, a, b })?;
        } else {
            if op == BinOp::Rem {
                self.emit(Instr::Mod { dst, a, b })?;
            } else {
                let math = self
                    .program
                    .borrow()
                    .global_names
                    .iter()
                    .position(|name| name == "Math")
                    .and_then(|i| Reg::try_from(i).ok())
                    .filter(|&i| i < BARE_MATH_BY_NAME)
                    .unwrap_or(BARE_MATH_BY_NAME);
                let quotient = self.alloc()?;
                self.emit(Instr::Div {
                    dst: quotient,
                    a,
                    b,
                })?;
                self.emit(Instr::MathOp {
                    dst,
                    op: MathFn::Trunc,
                    callee: NO_REG,
                    this_v: math,
                    arg_base: quotient,
                    argc: 1,
                })?;
            }
            // Math.trunc and JS remainder preserve signed zero. Rust integers
            // have just one zero. Adding 0 avoids narrowing large quotients.
            self.emit(Instr::AddInt {
                dst,
                a: dst,
                imm: 0,
                upd: false,
            })?;
        }
        let done = self.jump()?;
        for branch in [Some(slow_a), slow_b, zero].into_iter().flatten() {
            self.patch(branch, self.here())?;
        }
        self.release(mark);
        let fallback = if bitwise.is_none() {
            let flag = self.boolean(true)?;
            self.helper(helper, &[a, b, flag])?
        } else {
            self.helper(helper, &[a, b])?
        };
        self.emit(Instr::Move { dst, src: fallback })?;
        self.patch(done, self.here())?;
        self.release(mark);
        Ok(dst)
    }

    pub(super) fn emit_wide_bits(
        &mut self,
        width: IntSuffix,
        method: &str,
        operands: &[Reg],
    ) -> R<Reg> {
        let cast = match width {
            IntSuffix::I64 => "i64",
            IntSuffix::U64 => "u64",
            IntSuffix::I128 => "i128",
            IntSuffix::U128 => "u128",
            _ => unreachable!(),
        };
        let ty = self.string(cast)?;
        let method = self.string(method)?;
        match operands {
            [a] => self.helper("wideBits", &[ty, method, *a]),
            [a, b] => self.helper("wideBits", &[ty, method, *a, *b]),
            _ => unreachable!(),
        }
    }

    // Keep direct Vec access inside the loop's JIT region. The same syntax
    // can address a map, a slice range or a ref, so check the runtime tag
    // and bounds first. The helper supplies auto-deref and Rust panic text.
    pub(super) fn emit_index(&mut self, obj: Reg, key: Reg, value: Option<Reg>) -> R<Reg> {
        let generic = |this: &mut Self| match value {
            Some(val) => this.helper("setIndex", &[obj, key, val]),
            None => this.helper("index", &[obj, key]),
        };
        if self.loops.is_empty() {
            return generic(self);
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let other_key = self.guard_number(dst, key)?;
        let empty = self.jump_if_false(obj)?;
        let tag = self.prop(obj, "__rs")?;
        let vec_tag = self.small_int(7)?;
        self.emit(Instr::Eq {
            dst,
            a: tag,
            b: vec_tag,
        })?;
        let other_obj = self.jump_if_false(dst)?;
        let zero = self.small_int(0)?;
        let negative = self.emit(Instr::JumpIfNotLe {
            a: zero,
            b: key,
            target: 0,
        })?;
        let items = self.prop(obj, "items")?;
        let length = self.alloc()?;
        self.emit(Instr::LenOf {
            dst: length,
            obj: items,
        })?;
        let past_end = self.emit(Instr::JumpIfNotLt {
            a: key,
            b: length,
            target: 0,
        })?;
        if let Some(val) = value {
            self.emit(Instr::SetIndex {
                obj: items,
                key,
                val,
            })?;
            self.emit(Instr::LoadUndefined { dst })?;
        } else {
            self.emit(Instr::GetIndex {
                dst,
                obj: items,
                key,
            })?;
        }
        self.finish_guarded(
            dst,
            mark,
            &[other_key, empty, other_obj, negative, past_end],
            generic,
        )
    }

    // Keep common Vec and VecDeque operations in the caller's compiled loop.
    // An indirect receiver, user method, capacity change or empty pop must
    // still use the runtime. All guards precede the first mutation.
    pub(super) fn emit_buffer_op(&mut self, recv: Reg, op: BufferOp) -> R<Reg> {
        let fallback = |this: &mut Self| match op {
            BufferOp::Len => this.helper("len", &[recv]),
            BufferOp::Push(val) => this.helper("push", &[recv, val]),
            BufferOp::PushBack(val) => this.helper("push_back", &[recv, val]),
            BufferOp::PopFrontUnwrap => {
                let unwrap = this.boolean(true)?;
                this.helper("pop_front", &[recv, unwrap])
            }
        };
        if self.loops.is_empty() {
            return fallback(self);
        }
        let dst = self.alloc()?;
        let mark = self.mark();
        let empty = self.jump_if_false(recv)?;
        let tag = self.prop(recv, "__rs")?;
        let mut vec_done = None;
        if matches!(op, BufferOp::Len) {
            let vec_tag = self.small_int(7)?;
            self.emit(Instr::Eq {
                dst,
                a: tag,
                b: vec_tag,
            })?;
            let other = self.jump_if_false(dst)?;
            let items = self.prop(recv, "items")?;
            self.emit(Instr::LenOf { dst, obj: items })?;
            vec_done = Some(self.jump()?);
            self.patch(other, self.here())?;
        }
        let expected = self.small_int(if matches!(op, BufferOp::Push(_)) {
            7
        } else {
            12
        })?;
        self.emit(Instr::Eq {
            dst,
            a: tag,
            b: expected,
        })?;
        let other = self.jump_if_false(dst)?;
        let mut exceptional = None;
        match op {
            BufferOp::Len => {
                let name = self.string_index("len");
                self.emit(Instr::GetProp {
                    dst,
                    obj: recv,
                    name,
                })?;
            }
            BufferOp::Push(val) => {
                let arr = self.prop(recv, "items")?;
                self.emit(Instr::ArrayAppend {
                    arr,
                    val,
                    spread: false,
                })?;
                self.emit(Instr::LoadUndefined { dst })?;
            }
            BufferOp::PushBack(_) | BufferOp::PopFrontUnwrap => {
                // mkDeque and dequeGrow maintain power-of-two capacities.
                let len = self.prop(recv, "len")?;
                let head = self.prop(recv, "head")?;
                let buf = self.prop(recv, "buf")?;
                let capacity = self.alloc()?;
                self.emit(Instr::LenOf {
                    dst: capacity,
                    obj: buf,
                })?;
                let mask = self.alloc()?;
                self.emit(Instr::AddInt {
                    dst: mask,
                    a: capacity,
                    imm: -1,
                    upd: false,
                })?;
                let index = self.alloc()?;
                let next = self.alloc()?;
                let delta = if let BufferOp::PushBack(val) = op {
                    exceptional = Some(self.emit(Instr::JumpIfNotLt {
                        a: len,
                        b: capacity,
                        target: 0,
                    })?);
                    self.emit(Instr::Add {
                        dst: next,
                        a: head,
                        b: len,
                    })?;
                    self.emit(Instr::Bitwise {
                        dst: index,
                        op: BitwiseOp::And,
                        a: next,
                        b: mask,
                    })?;
                    self.emit(Instr::SetIndex {
                        obj: buf,
                        key: index,
                        val,
                    })?;
                    self.emit(Instr::LoadUndefined { dst })?;
                    1
                } else {
                    exceptional = Some(self.jump_if_false(len)?);
                    self.emit(Instr::GetIndex {
                        dst,
                        obj: buf,
                        key: head,
                    })?;
                    let cleared = self.undefined()?;
                    self.emit(Instr::SetIndex {
                        obj: buf,
                        key: head,
                        val: cleared,
                    })?;
                    self.emit(Instr::AddInt {
                        dst: next,
                        a: head,
                        imm: 1,
                        upd: false,
                    })?;
                    self.emit(Instr::Bitwise {
                        dst: index,
                        op: BitwiseOp::And,
                        a: next,
                        b: mask,
                    })?;
                    self.set_prop(recv, "head", index)?;
                    -1
                };
                let size = self.alloc()?;
                self.emit(Instr::AddInt {
                    dst: size,
                    a: len,
                    imm: delta,
                    upd: false,
                })?;
                self.set_prop(recv, "len", size)?;
            }
        }
        let done = self.jump()?;
        for j in [Some(empty), Some(other), exceptional]
            .into_iter()
            .flatten()
        {
            self.patch(j, self.here())?;
        }
        self.release(mark);
        let src = fallback(self)?;
        self.emit(Instr::Move { dst, src })?;
        self.patch(done, self.here())?;
        if let Some(j) = vec_done {
            self.patch(j, self.here())?;
        }
        self.release(mark);
        Ok(dst)
    }
}

fn bitwise_op(op: BinOp) -> (&'static str, BitwiseOp) {
    match op {
        BinOp::BitAnd => ("bitAnd", BitwiseOp::And),
        BinOp::BitOr => ("bitOr", BitwiseOp::Or),
        BinOp::BitXor => ("bitXor", BitwiseOp::Xor),
        BinOp::Shl => ("shl", BitwiseOp::Shl),
        BinOp::Shr => ("shr", BitwiseOp::Shr),
        _ => unreachable!(),
    }
}
