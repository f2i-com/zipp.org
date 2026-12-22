//! Guarded collection operations and object literals. Fast paths read their
//! operands from already evaluated registers. Fallbacks reuse the same values.
use super::emitter::{RsEmitter, R};
use super::num::ColdArg;
use super::types::Ty;
use crate::bytecode::{typeof_code, BitwiseOp, Instr, Reg, StaticKeyPlan, FINALIZE_STAGE_SLOTS};

/// Object literals of a program that are made in one step. The VM keeps the
/// key lists for as long as the program is loaded.
const MAX_PLANS: usize = 16_384;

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

    /// Object literal with fixed keys, made in one step.
    pub(super) fn js_object(&mut self, keys: &[&str], vals: &[Reg]) -> R<Reg> {
        let base = self.argument_base(vals)?;
        let dst = self.alloc()?;
        let count = keys.len() as u16;
        let fits = keys.len() <= FINALIZE_STAGE_SLOTS && !keys.contains(&"__proto__");
        if fits && self.u.plans.get() < MAX_PLANS {
            let plans = &mut self.proto.static_key_plans;
            let known = plans
                .iter()
                .position(|p| p.len() == keys.len() && p.keys().iter().zip(keys).all(|(a, b)| a == b));
            let at = known.unwrap_or(plans.len());
            if let Ok(plan) = u16::try_from(at) {
                if known.is_none() {
                    self.u.plans.set(self.u.plans.get() + 1);
                    plans.push(StaticKeyPlan::new(keys.iter().map(|k| (*k).to_owned()).collect()));
                }
                self.emit(Instr::FinalizeObject {
                    dst,
                    plan,
                    val_base: base,
                    count,
                })?;
                return Ok(dst);
            }
        }
        self.emit(Instr::NewObject { dst, hint: count })?;
        for (i, k) in keys.iter().enumerate() {
            self.set_prop(dst, k, base + i as Reg)?;
        }
        Ok(dst)
    }

    /// Storage of the `Vec`, array or slice `obj`, once `key` is known to be
    /// within it. Slices that share another array take the rare path.
    pub(super) fn check_bounds(&mut self, obj: Reg, key: Reg) -> R<Reg> {
        let items = self.prop(obj, "items")?;
        let mark = self.mark();
        let len = self.alloc()?;
        self.emit(Instr::LenOf { dst: len, obj: items })?;
        let miss = self.emit(Instr::JumpIfNotLt {
            a: key,
            b: len,
            target: 0,
        })?;
        self.cold(vec![miss], "itemsAt", vec![ColdArg::Reg(obj), ColdArg::Reg(key)], items);
        self.release(mark);
        Ok(items)
    }

    /// Element of a `Vec`, array or slice.
    pub(super) fn emit_element(&mut self, obj: Reg, key: Reg, _elem: &Ty) -> R<Reg> {
        let dst = self.alloc()?;
        let mark = self.mark();
        let items = self.check_bounds(obj, key)?;
        self.emit(Instr::GetIndex { dst, obj: items, key })?;
        self.release(mark);
        Ok(dst)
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
            // A slice of another array has no length of its own for `LenOf`.
            let items = self.prop(recv, "items")?;
            let name = self.string_index("length");
            self.emit(Instr::GetProp { dst, obj: items, name })?;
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
