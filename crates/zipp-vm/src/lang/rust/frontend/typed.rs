//! Emission that relies on static types: reading and converting values,
//! reaching the object behind pointers, constants, and calls of functions
//! that are known at compile time.
//!
//! How a typed value is held in a register:
//! - `T`: the value itself, never a cell.
//! - `&T`: the value itself as well.
//! - `&mut T`: the object, for types that are places (`TypeTable::is_place`).
//!   For any other type a cell, read with `R.rget` and written with `R.rset`.
//! - unknown types: whatever the runtime produced. Its helpers look through
//!   cells and pointers on their own.

use super::emitter::{LocalVar, RsEmitter, R};
use super::infer::Target;
use super::num::{is_single, whole, ColdArg, Num};
use super::types::*;
use crate::bytecode::{Instr, Reg};
use std::rc::Rc;
use zipp_rsparse::ast::*;
use zipp_rsparse::token::IntSuffix;

/// Value of an integer literal, negated or not.
pub(super) fn literal_int(e: &Expr) -> Option<i128> {
    match &e.kind {
        ExprKind::Literal(Literal::Int(v, _)) => i128::try_from(*v).ok(),
        ExprKind::Literal(Literal::Byte(b)) => Some(*b as i128),
        ExprKind::Unary {
            op: UnOp::Neg,
            expr,
        } => literal_int(expr).map(|v| -v),
        _ => None,
    }
}

/// Whether the expression names a value that stays where it is.
pub(super) fn is_place_expr(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Path(_)
            | ExprKind::Field { .. }
            | ExprKind::TupleIndex { .. }
            | ExprKind::Index { .. }
            | ExprKind::Unary { op: UnOp::Deref, .. }
    )
}

/// Largest number of elements a collection can have.
pub(super) const MAX_LEN: i128 = u32::MAX as i128;

impl<'a> RsEmitter<'a> {
    // ---- Types ----

    pub(super) fn ty(&self, e: &Expr) -> Ty {
        self.types.expr(e).cloned().unwrap_or(Ty::Unknown)
    }

    pub(super) fn pat_ty(&self, p: &Pat) -> Ty {
        self.types.pat(p).cloned().unwrap_or(Ty::Unknown)
    }

    /// Lower a type written in this body.
    pub(super) fn written(&self, t: &Type) -> Ty {
        let t = self.u.table.lower(t, &self.scope, self.syms).subst(&self.env);
        t.map(&mut |t| match &t {
            Ty::Proj(base, name) => self.u.table.project((**base).clone(), name, &self.scope).subst(&self.env),
            _ => t,
        })
    }

    pub(super) fn desc(&self, t: &Ty) -> String {
        self.u.table.desc(t)
    }

    pub(super) fn is_place(&self, t: &Ty) -> bool {
        self.u.table.is_place(t) == Some(true)
    }

    pub(super) fn needs_copy(&self, t: &Ty) -> bool {
        self.u.mutated.needs_copy(self.u.table, t)
    }

    // ---- Constants ----

    /// Value of a constant integer expression of type `t`.
    pub(super) fn const_int(&self, e: &Expr, t: Option<IntTy>) -> Option<i128> {
        let v = self.eval(e, &self.scope.module, t, 0)?;
        match t {
            Some(t) if v < t.min() || v > t.max() => None,
            _ => Some(v),
        }
    }

    fn eval(&self, e: &Expr, module: &str, t: Option<IntTy>, depth: usize) -> Option<i128> {
        if depth > 24 {
            return None;
        }
        match &e.kind {
            ExprKind::Literal(_) => literal_int(e),
            ExprKind::Unary { op, expr } => {
                let v = self.eval(expr, module, t, depth + 1)?;
                match op {
                    UnOp::Neg => v.checked_neg(),
                    UnOp::Not => {
                        let t = t.filter(|t| t.bits() < 128)?;
                        Some(if t.signed() { !v } else { t.max() - v })
                    }
                    UnOp::Deref => None,
                }
            }
            ExprKind::Binary { op, left, right } => {
                let shift = matches!(op, BinOp::Shl | BinOp::Shr);
                let a = self.eval(left, module, t, depth + 1)?;
                let b = self.eval(right, module, if shift { None } else { t }, depth + 1)?;
                let v = match op {
                    BinOp::Add => a.checked_add(b)?,
                    BinOp::Sub => a.checked_sub(b)?,
                    BinOp::Mul => a.checked_mul(b)?,
                    BinOp::Div => a.checked_div(b)?,
                    BinOp::Rem => a.checked_rem(b)?,
                    BinOp::BitAnd => a & b,
                    BinOp::BitOr => a | b,
                    BinOp::BitXor => a ^ b,
                    BinOp::Shl if (0..100).contains(&b) && a.unsigned_abs() < 1 << 27 => a << b,
                    BinOp::Shr if (0..127).contains(&b) => a >> b,
                    _ => return None,
                };
                if shift && t.is_none_or(|t| b >= t.bits() as i128) {
                    return None;
                }
                match t {
                    Some(t) if v < t.min() || v > t.max() => None,
                    _ => Some(v),
                }
            }
            ExprKind::Cast { expr, ty } => {
                let to = match self.u.table.lower(ty, &self.scope, self.syms) {
                    Ty::Int(t) => t,
                    _ => return None,
                };
                let from = match self.ty(expr) {
                    Ty::Int(t) => Some(t),
                    // Without a type there is no telling whether it overflows.
                    _ if matches!(expr.kind, ExprKind::Binary { .. }) => return None,
                    _ => None,
                };
                let v = self.eval(expr, module, from, depth + 1)?;
                (v >= to.min() && v <= to.max()).then_some(v)
            }
            ExprKind::Path(p) => {
                if p.segments.len() == 1 && depth == 0 && self.lookup_local(&p.segments[0].ident).is_some() {
                    return None;
                }
                let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                if let Some((q, _)) = self.syms.lookup_static_global(module, &raw) {
                    let (ty, value) = self.u.table.consts.get(&q)?;
                    let Ty::Int(t) = ty else { return None };
                    let module = q.rsplit_once("::").map_or("", |(m, _)| m);
                    let v = self.eval((*value)?, module, Some(*t), depth + 1)?;
                    return (v >= t.min() && v <= t.max()).then_some(v);
                }
                let [.., ty, name] = &raw[..] else { return None };
                let t = IntTy::parse(ty)?;
                match name.as_str() {
                    "MAX" if t != IntTy::U128 => Some(t.max()),
                    "MIN" => Some(t.min()),
                    "BITS" => Some(t.bits() as i128),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn const_float(&self, e: &Expr) -> Option<f64> {
        match &e.kind {
            ExprKind::Literal(Literal::Float(v, _)) => Some(*v),
            ExprKind::Literal(Literal::Int(v, IntSuffix::None)) => Some(*v as f64),
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => self.const_float(expr).map(|v| -v),
            ExprKind::Path(p) => {
                let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                if p.segments.len() == 1 && self.lookup_local(&raw[0]).is_some() {
                    return None;
                }
                let (q, _) = self.syms.lookup_static_global(&self.scope.module, &raw)?;
                match self.u.table.consts.get(&q)? {
                    (Ty::F64 | Ty::F32, Some(v)) if !matches!(v.kind, ExprKind::Path(_)) => self.const_float(v),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    // ---- Reading typed values ----

    /// Whether evaluating `e` can assign to a variable of this function.
    fn assigns(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Literal(_) | ExprKind::Path(_) => false,
            ExprKind::Unary { expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::Field { receiver: expr, .. }
            | ExprKind::TupleIndex { receiver: expr, .. } => self.assigns(expr),
            ExprKind::Binary { left, right, .. }
            | ExprKind::Index {
                receiver: left,
                index: right,
            } => self.assigns(left) || self.assigns(right),
            _ => {
                let mut found = false;
                super::visit::walk_expr(e, self.u.macros, &mut |e| {
                    found |= matches!(e.kind, ExprKind::Assign { .. });
                });
                found
            }
        }
    }

    /// Copy `r` when it is the register of a variable that `later` can change.
    pub(super) fn stable(&mut self, r: Reg, mark: usize, later: &Expr) -> R<Reg> {
        if (r as usize) < mark && self.assigns(later) {
            let dst = self.alloc()?;
            self.emit(Instr::Move { dst, src: r })?;
            return Ok(dst);
        }
        Ok(r)
    }

    /// The integer `e` evaluates to, looking through references. The register
    /// can be that of a variable.
    pub(super) fn emit_num(&mut self, e: &Expr, t: IntTy) -> R<Num> {
        if let Some(v) = self.const_int(e, Some(t)) {
            return Ok(Num::konst(v));
        }
        let own = matches!(self.ty(e), Ty::Int(_));
        match &e.kind {
            ExprKind::Path(_) if own => {
                if let Some(lv) = super::facts::var_name(e).and_then(|x| self.lookup_local(x)) {
                    if !lv.boxed && lv.fid.is_none() {
                        let (lo, hi) = lv.range.unwrap_or((t.min(), t.max()));
                        return Ok(Num { reg: lv.reg, lo, hi });
                    }
                }
            }
            ExprKind::Binary { op, left, right }
                if own && !op_is_logic(*op) && self.types.call(e).is_none() =>
            {
                return self.int_binary(*op, t, left, right);
            }
            ExprKind::Unary { op, expr } if own && *op != UnOp::Deref && self.types.call(e).is_none() => {
                let a = self.emit_num(expr, t)?;
                return match op {
                    UnOp::Neg => self.emit_int_neg(t, a),
                    _ => self.emit_int_not(t, a),
                };
            }
            ExprKind::Cast { expr, .. } if own => {
                if let Ty::Int(from) = self.ty(expr) {
                    let a = self.emit_num(expr, from)?;
                    return self.cast_int(from, a, t);
                }
            }
            ExprKind::MethodCall { method, args, .. } if own && args.is_empty() && method == "len" => {
                let reg = self.emit_read(e)?;
                return Ok(Num {
                    reg,
                    lo: 0,
                    hi: MAX_LEN,
                });
            }
            _ => {}
        }
        let ty = self.ty(e);
        let r = self.emit_read(e)?;
        let r = self.number(r, &ty)?;
        Ok(whole(t, r))
    }

    pub(super) fn int_binary(&mut self, op: BinOp, t: IntTy, left: &Expr, right: &Expr) -> R<Num> {
        let mark = self.mark();
        let mut a = self.emit_num(left, t)?;
        if a.value().is_none() {
            a.reg = self.stable(a.reg, mark, right)?;
        }
        let bt = match op {
            BinOp::Shl | BinOp::Shr => self.ty(right).int().unwrap_or(t),
            _ => t,
        };
        let b = self.emit_num(right, bt)?;
        self.emit_int(op, t, a, b)
    }

    /// The float `e` evaluates to, looking through references.
    pub(super) fn emit_f64(&mut self, e: &Expr) -> R<Reg> {
        if let Some(v) = self.const_float(e) {
            let single = is_single(&self.ty(e));
            return self.float(if single { v as f32 as f64 } else { v });
        }
        let ty = self.ty(e);
        if matches!(ty, Ty::F32 | Ty::F64) {
            if let Some(lv) = super::facts::var_name(e).and_then(|x| self.lookup_local(x)) {
                if !lv.boxed && lv.fid.is_none() {
                    return Ok(lv.reg);
                }
            }
            if let ExprKind::Binary { op, left, right } = &e.kind {
                if self.types.call(e).is_none() && !op_is_logic(*op) {
                    let mark = self.mark();
                    let a = self.emit_f64(left)?;
                    let a = self.stable(a, mark, right)?;
                    let b = self.emit_f64(right)?;
                    return self.emit_float(*op, ty == Ty::F32, a, b);
                }
            }
        }
        let r = self.emit_read(e)?;
        self.number(r, &ty)
    }

    /// A number held as `ty`, which can be a reference to it.
    pub(super) fn number(&mut self, r: Reg, ty: &Ty) -> R<Reg> {
        let Ty::Ref(is_mut, inner) = ty else {
            return Ok(r);
        };
        let dst = self.alloc()?;
        let mark = self.mark();
        if *is_mut && inner.is_number() {
            let name = self.string_index("v");
            self.emit(Instr::GetProp { dst, obj: r, name })?;
        } else {
            self.emit(Instr::Move { dst, src: r })?;
        }
        let miss = self.unless_number(dst)?;
        self.cold(vec![miss], "deref", vec![ColdArg::Reg(r)], dst);
        self.release(mark);
        Ok(dst)
    }

    /// Make a result of the runtime fit its static type: numbers and booleans
    /// can arrive in a cell.
    pub(super) fn plain(&mut self, r: Reg, ty: &Ty) -> R<Reg> {
        let name = match ty {
            Ty::Int(_) | Ty::F32 | Ty::F64 => "number",
            Ty::Bool => "boolean",
            _ => return Ok(r),
        };
        let mark = self.mark();
        let miss = self.unless_type(r, name)?;
        self.cold(vec![miss], "deref", vec![ColdArg::Reg(r)], r);
        self.release(mark);
        Ok(r)
    }

    pub(super) fn copy_value(&mut self, r: Reg) -> R<Reg> {
        self.helper("copyVal", &[r])
    }

    // ---- Pointers ----

    /// One automatic dereference of a value held as `ty`.
    pub(super) fn deref_step(&mut self, r: Reg, ty: &Ty) -> R<Option<(Reg, Ty)>> {
        self.deref_step_by(r, ty, false)
    }

    /// `writes` when the target is about to change, which takes the
    /// `deref_mut` of a type that has one and gives a `&mut` to the target.
    fn deref_step_by(&mut self, r: Reg, ty: &Ty, writes: bool) -> R<Option<(Reg, Ty)>> {
        if writes && self.u.table.deref_mut && matches!(ty, Ty::User(..)) {
            if let Some((fid, env, target)) = self.deref_impl(ty, "DerefMut", "deref_mut") {
                let f = self.load_fn(fid, env)?;
                return Ok(Some((self.call_raw(f, &[r])?, Ty::reference(true, target))));
            }
        }
        let inner = |i: usize| match ty {
            Ty::Std(_, a) => a.get(i).cloned().unwrap_or(Ty::Unknown),
            _ => Ty::Unknown,
        };
        Ok(Some(match ty {
            Ty::Ref(true, t) if t.is_number() => (self.number(r, ty)?, (**t).clone()),
            Ty::Ref(true, t) if !self.is_place(t) => (self.helper("rget", &[r])?, (**t).clone()),
            Ty::Ref(_, t) => (r, (**t).clone()),
            Ty::Std(n, _) => match &**n {
                "Box" | "Rc" | "Arc" => (self.prop(r, "v")?, inner(0)),
                "Ref" | "RefMut" | "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard" | "PeekMut" | "LazyLock"
                | "LazyCell" => (self.helper("derefOne", &[r])?, inner(0)),
                "Cow" => (r, inner(0)),
                "Vec" => (r, Ty::Slice(Rc::new(inner(0)))),
                "String" => (r, Ty::Str),
                n if is_extractor(n) => {
                    let dst = self.alloc()?;
                    let key = self.small_int(0)?;
                    self.emit(Instr::GetIndex { dst, obj: r, key })?;
                    (dst, inner(0))
                }
                _ => return Ok(None),
            },
            Ty::Array(t, _) => (r, Ty::Slice(t.clone())),
            Ty::User(..) => {
                let Some((fid, env, target)) = self.deref_impl(ty, "Deref", "deref") else {
                    return Ok(None);
                };
                let f = self.load_fn(fid, env)?;
                (self.call_raw(f, &[r])?, target)
            }
            _ => return Ok(None),
        }))
    }

    /// The function that a user type dereferences with, and its target type.
    fn deref_impl(&self, ty: &Ty, tr: &str, name: &str) -> Option<(usize, Rc<[Ty]>, Ty)> {
        let table = self.u.table;
        for &id in table.impls_of.get(&head(ty))? {
            let i = &table.impls[id];
            if !matches!(&i.trait_ref, Some((n, _)) if &**n == tr) {
                continue;
            }
            let mut env = Vec::new();
            if !match_ty(&i.self_ty, ty, &mut env) {
                continue;
            }
            let fid = *i.fns.get(name)?;
            let args = table.fns[fid]
                .generics
                .iter()
                .map(|g| env.iter().find(|(n, _)| n == g).map_or(Ty::Unknown, |(_, t)| t.clone()))
                .collect();
            let target = table.fns[fid].ret.subst(&env).peel().clone();
            let target = match target {
                Ty::Proj(..) => {
                    let list = table.impls_of.get(&head(ty))?;
                    let a = list.iter().find_map(|&i| table.impls[i].assoc.get("Target"));
                    a?.subst(&env)
                }
                t => t,
            };
            return Some((fid, args, target));
        }
        None
    }

    /// Follow automatic dereferences until `stop` accepts the type. `None`
    /// when no such type is known, which leaves the original value.
    pub(super) fn autoderef(&mut self, r: Reg, ty: &Ty, stop: &dyn Fn(&Self, &Ty) -> bool) -> R<Option<(Reg, Ty)>> {
        self.autoderef_by(r, ty, false, stop)
    }

    pub(super) fn autoderef_by(
        &mut self,
        r: Reg,
        ty: &Ty,
        writes: bool,
        stop: &dyn Fn(&Self, &Ty) -> bool,
    ) -> R<Option<(Reg, Ty)>> {
        // Look before emitting anything.
        let mut t = ty.clone();
        let mut found = false;
        for _ in 0..12 {
            if stop(self, &t) {
                found = true;
                break;
            }
            match self.deref_ty(&t) {
                Some(n) => t = n,
                None => break,
            }
        }
        if !found {
            return Ok(None);
        }
        let (mut r, mut t) = (r, ty.clone());
        while !stop(self, &t) {
            match self.deref_step_by(r, &t, writes)? {
                Some(n) => (r, t) = n,
                None => return Ok(None),
            }
        }
        Ok(Some((r, t)))
    }

    /// Dereference the types of the program on the way to one that `stop`
    /// accepts. The result is what the last of them gives, `None` when there
    /// are none.
    pub(super) fn deref_users(
        &mut self,
        r: Reg,
        ty: &Ty,
        writes: bool,
        stop: &dyn Fn(&Ty) -> bool,
    ) -> R<Option<(Reg, Ty)>> {
        let (mut t, mut users) = (ty.clone(), 0);
        for _ in 0..12 {
            let next = if stop(&t) { None } else { self.deref_ty(&t) };
            let Some(next) = next else { break };
            users += usize::from(matches!(t, Ty::User(..)));
            t = next;
        }
        if users == 0 {
            return Ok(None);
        }
        let (mut r, mut t) = (r, ty.clone());
        while users > 0 {
            users -= usize::from(matches!(t, Ty::User(..)));
            match self.deref_step_by(r, &t, writes)? {
                Some(n) => (r, t) = n,
                None => return Ok(None),
            }
        }
        Ok(Some((r, t)))
    }

    /// The place inside the pointers of `ty` that `stop` accepts, as a `&mut`.
    pub(super) fn inner_place(&mut self, r: Reg, ty: &Ty, stop: &dyn Fn(&Ty) -> bool) -> R<Reg> {
        match self.deref_users(r, ty, true, stop)? {
            Some((r, Ty::Ref(true, t))) if stop(&t) => Ok(r),
            found => self.helper("innerRef", &[found.map_or(r, |(r, _)| r)]),
        }
    }

    pub(super) fn deref_ty(&self, ty: &Ty) -> Option<Ty> {
        Some(match ty {
            Ty::Ref(_, t) => (**t).clone(),
            Ty::Std(n, a) => match &**n {
                "Box" | "Rc" | "Arc" | "Cow" | "Ref" | "RefMut" | "MutexGuard" | "RwLockReadGuard"
                | "RwLockWriteGuard" | "PeekMut" | "LazyLock" | "LazyCell" => a.first()?.clone(),
                "Vec" => Ty::Slice(Rc::new(a.first()?.clone())),
                "String" => Ty::Str,
                n if is_extractor(n) => a.first()?.clone(),
                _ => return None,
            },
            Ty::Array(t, _) => Ty::Slice(t.clone()),
            Ty::User(..) => self.deref_impl(ty, "Deref", "deref")?.2,
            _ => return None,
        })
    }

    /// Convert a value of type `from` where `to` is expected, as rustc's
    /// coercions do.
    pub(super) fn coerce(&mut self, r: Reg, from: &Ty, to: &Ty) -> R<Reg> {
        let (Ty::Ref(m, f), Ty::Ref(n, t)) = (from, to) else {
            // An unknown reference can still be a cell or a guard.
            return match (from, to) {
                (Ty::Unknown | Ty::Param(_) | Ty::Proj(..), Ty::Ref(_, t)) if self.is_place(t) => {
                    self.helper("deref", &[r])
                }
                (Ty::Unknown | Ty::Param(_) | Ty::Proj(..), t) => self.plain(r, t),
                _ => Ok(r),
            };
        };
        let same = |a: &Ty, b: &Ty| match (a, b) {
            (Ty::User(i, _), Ty::User(j, _)) => i == j,
            (Ty::Std(i, _), Ty::Std(j, _)) => i == j,
            (Ty::Array(..) | Ty::Slice(_), Ty::Array(..) | Ty::Slice(_)) => true,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        };
        if matches!(**t, Ty::Dyn(..) | Ty::Unknown | Ty::Param(_) | Ty::Proj(..)) {
            // A shared reference to a trait object is the value itself.
            return if *m && !*n && !self.is_place(f) && !matches!(**f, Ty::Unknown | Ty::Param(_)) {
                self.helper("rget", &[r])
            } else {
                Ok(r)
            };
        }
        if same(f, t) {
            return if *m && !*n && !self.is_place(f) {
                if f.is_number() {
                    self.number(r, from)
                } else {
                    self.helper("rget", &[r])
                }
            } else {
                Ok(r)
            };
        }
        let stop = |_: &Self, x: &Ty| same(x, t);
        if *n && !self.is_place(t) {
            // `&mut Box<i32>` as `&mut i32`: the place inside the pointer.
            let mut at = from.clone();
            while !same(&at, t) {
                match self.deref_ty(&at) {
                    Some(next) => at = next,
                    None => return Ok(r),
                }
            }
            return self.inner_place(r, from, &|x| same(x, t));
        }
        Ok(self.autoderef_by(r, from, *n, &stop)?.map_or(r, |(v, _)| v))
    }

    /// Bind a value that belongs to the pattern, in `val`.
    pub(super) fn bind_owned(&mut self, pat: &Pat, val: Reg, ty: &Ty) -> R<()> {
        let named = matches!(&pat.kind, PatKind::Ident { is_ref: false, subpat: None, .. });
        if !named {
            // What no name takes over goes with the scope.
            self.own_var(val, false, ty);
        }
        self.emit_pat_bind(pat, val, ty)?;
        self.settle_moves(None)
    }

    /// Evaluate `e` as a value of type `to`.
    pub(super) fn emit_as(&mut self, e: &Expr, to: &Ty) -> R<Reg> {
        let r = self.emit_expr(e)?;
        let from = self.ty(e);
        self.coerce(r, &from, to)
    }

    // ---- Statically known functions ----

    pub(super) fn load_fn(&mut self, fid: usize, env: Rc<[Ty]>) -> R<Reg> {
        let slot = self.u.slot(fid, env)?;
        let dst = self.alloc()?;
        self.emit(Instr::LoadGlobal { dst, idx: slot })?;
        Ok(dst)
    }

    /// The function called at `e`, when it is known.
    pub(super) fn target(&self, e: &Expr) -> Option<Target> {
        self.types.call(e).cloned()
    }

    /// The function `name` of the program's `impl tr<arg> for ty`, when the
    /// types are known.
    pub(super) fn impl_for(&self, tr: &str, arg: &Ty, ty: &Ty, name: &str) -> Option<Target> {
        if arg.is_open() || ty.is_open() {
            return None;
        }
        let table = self.u.table;
        let by_ref = |t: &Ty| matches!(t, Ty::Ref(..));
        table.impls_of.get(&head(ty))?.iter().find_map(|&id| {
            let i = &table.impls[id];
            let (n, args) = i.trait_ref.as_ref()?;
            let want = args.first().unwrap_or(&i.self_ty);
            let mut env = Vec::new();
            if &**n != tr
                || by_ref(want) != by_ref(arg)
                || by_ref(&i.self_ty) != by_ref(ty)
                || !match_ty(&i.self_ty, ty, &mut env)
                || !match_ty(want, arg, &mut env)
            {
                return None;
            }
            let fid = *i.fns.get(name)?;
            let args = table.fns[fid].generics.iter().map(|g| env.iter().find(|(n, _)| n == g).map(|(_, t)| t.clone()));
            Some(Target {
                fid,
                env: args.collect::<Option<_>>()?,
            })
        })
    }

    /// Parameter types of a target, for coercing its arguments.
    pub(super) fn target_params(&self, t: &Target) -> Vec<Ty> {
        let def = &self.u.table.fns[t.fid];
        let env: Vec<_> = def.generics.iter().cloned().zip(t.env.iter().cloned()).collect();
        def.params.iter().map(|p| p.subst(&env)).collect()
    }

    /// Call a known function. The receiver of a method is already evaluated.
    pub(super) fn call_target(&mut self, t: &Target, recv: Option<Reg>, args: &[&Expr]) -> R<Reg> {
        let params = self.target_params(t);
        let skip = usize::from(recv.is_some());
        let mut regs = Vec::with_capacity(args.len() + skip);
        if let Some(r) = recv {
            // Keep the arguments in consecutive registers.
            let own = self.alloc()?;
            self.emit(Instr::Move { dst: own, src: r })?;
            regs.push(own);
        }
        for (i, a) in args.iter().enumerate() {
            let to = params.get(i + skip).cloned().unwrap_or(Ty::Unknown);
            regs.push(self.emit_as(a, &to)?);
        }
        // Function items never change. Loading one right before the call lets
        // the JIT recognize direct recursion.
        let f = self.load_fn(t.fid, t.env.clone())?;
        self.call_raw(f, &regs)
    }

    /// Declare a variable of a known type.
    pub(super) fn declare(&mut self, name: &str, lv: LocalVar) {
        self.scopes.last_mut().unwrap().insert(name.to_owned(), lv);
    }

    /// Fields of a struct type or an enum variant, with type arguments applied.
    pub(super) fn variant_fields(&self, ty: &Ty, variant: Option<&str>) -> Option<Vec<(String, Ty)>> {
        match ty {
            Ty::User(id, args) => {
                let u = self.u.table.user(*id);
                let v = match variant {
                    Some(name) if u.is_enum => u.variants.iter().find(|v| v.name == name)?,
                    _ => u.variants.first()?,
                };
                Some(
                    v.fields
                        .iter()
                        .map(|(n, t)| (n.clone(), self.u.table.apply(u, args, t)))
                        .collect(),
                )
            }
            Ty::Std(n, a) => match (&**n, variant) {
                ("Option", Some("Some")) | ("Result", Some("Ok")) | ("Reverse" | "Wrapping", _) => {
                    Some(vec![("0".to_owned(), a.first().cloned().unwrap_or(Ty::Unknown))])
                }
                ("Result", Some("Err")) => Some(vec![("0".to_owned(), a.get(1).cloned().unwrap_or(Ty::Unknown))]),
                ("Option", _) => Some(Vec::new()),
                (n, None) if is_extractor(n) && a.len() == 1 => Some(vec![("0".to_owned(), a[0].clone())]),
                ("Entry", Some(v)) => Some(vec![("0".to_owned(), Ty::std(&format!("{v}Entry"), a.to_vec()))]),
                _ => None,
            },
            Ty::Tuple(a) => Some(a.iter().enumerate().map(|(i, t)| (i.to_string(), t.clone())).collect()),
            _ => None,
        }
    }
}

pub(super) fn op_is_logic(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::And | BinOp::Or | BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
}
