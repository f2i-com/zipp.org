//! `Option`s that are looked at right where they are made.
//!
//! `if let Some(x) = map.get(&k)` and `stack.pop().unwrap()` need no `Option`
//! object: the test jumps, and the payload stays in a register.

use super::chains::{is_scalar, list_elem, map_types, Item, Scope};
use super::emitter::{RsEmitter, R};
use super::infer::seq_elem;
use super::num::ColdArg;
use super::ops::BufferOp;
use super::types::{IntTy, Ty};
use crate::bytecode::{Instr, Reg};
use zipp_rsparse::ast::*;

/// A pattern that only names parts of what it gets.
fn is_plain(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Wildcard => true,
        PatKind::Ident {
            name,
            is_ref: false,
            subpat: None,
            ..
        } => !name.starts_with(char::is_uppercase),
        PatKind::Ref { inner, .. } => is_plain(inner),
        PatKind::Tuple(ps) => ps.iter().all(is_plain),
        _ => false,
    }
}

/// The pattern inside `Some(..)`.
fn some_of(p: &Pat) -> Option<&Pat> {
    match &p.kind {
        PatKind::TupleStruct { path, elems } if path.segments.len() == 1 && path.last_ident() == "Some" => match &elems[..] {
            [p] if !matches!(p.kind, PatKind::Rest) => Some(p),
            _ => None,
        },
        _ => None,
    }
}

fn is_none(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Wildcard => true,
        PatKind::Ident { name, subpat: None, .. } => name == "None",
        PatKind::Path(path) => path.segments.len() == 1 && path.last_ident() == "None",
        _ => false,
    }
}

/// Whether evaluating `e` later, or not at all, makes no difference.
fn is_pure(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) => true,
        ExprKind::Ref { is_mut: false, expr } => is_pure(expr),
        ExprKind::Unary { op: UnOp::Neg, expr } => matches!(expr.kind, ExprKind::Literal(_)),
        _ => false,
    }
}

impl RsEmitter<'_> {
    /// Compute the `Option` that `e` returns. `None` jumps to `fails`, and the
    /// result is the payload of `Some`. Emits nothing if `e` is not one of the
    /// calls known here.
    fn emit_opt(&mut self, e: &Expr, fails: &mut Vec<usize>) -> R<Option<Item>> {
        let ExprKind::MethodCall { receiver, method, args, .. } = &e.kind else {
            return Ok(None);
        };
        if self.tracks() || self.target(e).is_some() {
            return Ok(None);
        }
        let payload = match self.ty(e) {
            Ty::Std(n, a) if &*n == "Option" && a.len() == 1 && !a[0].is_open() => a[0].clone(),
            _ => return Ok(None),
        };
        let ty = self.ty(receiver);
        if let ("copied" | "cloned", []) = (method.as_str(), &args[..]) {
            if !is_scalar(&payload) && payload != Ty::Str {
                return Ok(None);
            }
            return Ok(match self.emit_opt(receiver, fails)? {
                Some(Item::One { reg, range, bare, .. }) => Some(Item::One {
                    reg,
                    ty: payload,
                    range,
                    bare,
                }),
                Some(Item::Elem { items, key, .. }) => {
                    let reg = self.alloc()?;
                    self.emit(Instr::GetIndex { dst: reg, obj: items, key })?;
                    Some(Item::One {
                        reg,
                        bare: is_scalar(&payload),
                        ty: payload,
                        range: None,
                    })
                }
                item => item,
            });
        }
        if let ("next", [], Ty::Iter(t)) = (method.as_str(), &args[..], ty.peel()) {
            let r = self.emit_read(receiver)?;
            let r = if matches!(ty, Ty::Ref(..)) { self.helper("deref", &[r])? } else { r };
            let reg = self.helper("iterNext", &[r])?;
            let mark = self.mark();
            let done = self.prop(self.r_rt, "ITER_DONE")?;
            let end = self.alloc()?;
            self.emit(Instr::Eq { dst: end, a: reg, b: done })?;
            fails.push(self.jump_if_true(end)?);
            self.release(mark);
            let reg = self.plain(reg, t)?;
            return Ok(Some(Item::one(reg, (**t).clone())));
        }
        // Look at the type before anything is evaluated.
        let mut t = ty.clone();
        while list_elem(&t).is_none() && map_types(&t).is_none() {
            match self.deref_ty(&t) {
                Some(n) => t = n,
                None => return Ok(None),
            }
        }
        let by = Some(method.ends_with("_mut"));
        let (is_seq, is_map) = (seq_elem(&t).is_some(), map_types(&t).is_some());
        let is_deque = t.std_name() == Some("VecDeque");
        let elem = map_types(&t).map(|(_, v)| v).or_else(|| list_elem(&t)).unwrap_or(Ty::Unknown);
        let known = by != Some(true) || is_scalar(&elem) || self.u.table.is_place(&elem).is_some();
        let fits = match (method.as_str(), &args[..]) {
            ("get" | "get_mut", [k]) if is_seq => known && matches!(self.ty(k), Ty::Int(IntTy::Usize)),
            ("get" | "get_mut", [_]) => known && is_map,
            ("last" | "first" | "last_mut" | "first_mut", []) => known && is_seq,
            ("pop", []) => is_seq,
            ("pop_front", []) => is_deque,
            _ => false,
        };
        if !fits {
            return Ok(None);
        }
        let mark = self.mark();
        let r = match by {
            Some(true) => self.emit_receiver(receiver, method)?,
            _ => self.emit_read(receiver)?,
        };
        let here = |_: &Self, t: &Ty| list_elem(t).is_some() || map_types(t).is_some();
        let (v, _) = self.autoderef_by(r, &ty, by == Some(true), &here)?.ok_or("Rust: expected a collection")?;
        let v = match args.first() {
            Some(k) => self.stable(v, mark, k)?,
            None => v,
        };
        if is_map {
            let k = self.emit_read(&args[0])?;
            let entry = self.helper("mapFind", &[v, k])?;
            fails.push(self.jump_if_false(entry)?);
            let one = self.small_int(1)?;
            return self.element(entry, one, by, &elem).map(Some);
        }
        if is_deque {
            let len = self.prop(v, "len")?;
            fails.push(self.jump_if_false(len)?);
            let reg = self.emit_buffer_op(v, BufferOp::PopFrontUnwrap)?;
            return Ok(Some(Item::one(reg, elem)));
        }
        let items = self.prop(v, "items")?;
        let len = self.prop(items, "length")?;
        let key = match &args[..] {
            [k] => {
                let n = self.emit_num(k, IntTy::Usize)?;
                let src = self.reg(n)?;
                let key = self.alloc()?;
                self.emit(Instr::Move { dst: key, src })?;
                fails.push(self.emit(Instr::JumpIfNotLt { a: key, b: len, target: 0 })?);
                key
            }
            _ => {
                fails.push(self.jump_if_false(len)?);
                match method.as_str() {
                    "pop" => {
                        let reg = self.helper("popItem", &[items])?;
                        return Ok(Some(Item::One {
                            reg,
                            range: None,
                            bare: is_scalar(&elem),
                            ty: elem,
                        }));
                    }
                    "first" | "first_mut" => self.small_int(0)?,
                    _ => {
                        let key = self.alloc()?;
                        self.emit(Instr::AddInt { dst: key, a: len, imm: -1, upd: false })?;
                        key
                    }
                }
            }
        };
        self.element(items, key, by, &elem).map(Some)
    }

    /// `Some(p) = e` in a condition: bind `p`, or jump to `fails`. Only `scope`
    /// uses the variables, if it is known. Emits nothing and returns false if
    /// the general way is needed.
    pub(super) fn emit_let_some(&mut self, pat: &Pat, e: &Expr, scope: Option<Scope>, fails: &mut Vec<usize>) -> R<bool> {
        let Some(p) = some_of(pat) else { return Ok(false) };
        let Some(item) = self.emit_opt(e, fails)? else { return Ok(false) };
        if is_plain(p) {
            let (item, scope) = match scope {
                Some(s) => (item, s),
                None => (self.settled(item)?, Scope::Expr(e)),
            };
            self.bind_item(p, item, scope)?;
        } else {
            let (reg, ty) = self.whole(item)?;
            self.emit_pat_match(p, reg, &ty, fails)?;
        }
        Ok(true)
    }

    /// A `match` with one arm for `Some` and one for `None`.
    pub(super) fn emit_match_opt(&mut self, e: &Expr, arms: &[MatchArm], hint: Option<&str>) -> R<Option<Reg>> {
        let [a, b] = arms else { return Ok(None) };
        if a.guard.is_some() || b.guard.is_some() {
            return Ok(None);
        }
        let (some, p, none) = match (some_of(&a.pat), some_of(&b.pat)) {
            (Some(p), None) if is_none(&b.pat) => (a, p, b),
            (None, Some(p)) if is_none(&a.pat) && !matches!(a.pat.kind, PatKind::Wildcard) => (b, p, a),
            _ => return Ok(None),
        };
        if !is_plain(p) {
            return Ok(None);
        }
        let start = self.mark();
        let dst = self.alloc()?;
        let mark = self.mark();
        let mut fails = Vec::new();
        let Some(item) = self.emit_opt(e, &mut fails)? else {
            self.release(start);
            return Ok(None);
        };
        self.push_scope();
        self.bind_item(p, item, Scope::Expr(&some.body))?;
        let src = self.emit_expr_with_hint(&some.body, hint)?;
        self.emit(Instr::Move { dst, src })?;
        self.pop_scope()?;
        let done = self.jump()?;
        for j in fails {
            self.patch(j, self.here())?;
        }
        self.release(mark);
        let src = self.emit_expr_with_hint(&none.body, hint)?;
        self.emit(Instr::Move { dst, src })?;
        self.patch(done, self.here())?;
        self.release(mark);
        Ok(Some(dst))
    }

    /// The payload of the `Option<item>` that `method` uses up.
    fn payload(&mut self, e: &Expr, method: &str, item: &Ty, fails: &mut Vec<usize>) -> R<Item> {
        if let Some(item) = self.emit_opt(e, fails)? {
            return self.settled(item);
        }
        let r = self.emit_receiver(e, method)?;
        let (reg, ty) = self.unwrap_some(r, &Ty::option(item.clone()), fails)?;
        Ok(Item::One {
            reg,
            range: None,
            bare: is_scalar(&ty),
            ty,
        })
    }

    /// `map`, `unwrap_or` and the like of an `Option<item>`, with closures
    /// compiled in place.
    pub(super) fn option_apply(
        &mut self,
        receiver: &Expr,
        recv_ty: &Ty,
        item: &Ty,
        ty: &Ty,
        method: &str,
        args: &[Expr],
    ) -> R<Option<Reg>> {
        if self.tracks() || matches!(recv_ty, Ty::Ref(..)) || item.is_open() || ty.is_open() {
            return Ok(None);
        }
        if matches!(method, "copied" | "cloned") {
            // A shared reference to one of these is the value itself.
            return match item {
                Ty::Ref(false, t) if is_scalar(t) || **t == Ty::Str => self.emit_read(receiver).map(Some),
                _ => Ok(None),
            };
        }
        let closure = args.last().filter(|_| method != "unwrap_or");
        let arity = if method == "unwrap_or_else" { 0 } else { 1 };
        if closure.is_some_and(|f| !self.inlines(f, arity)) {
            return Ok(None);
        }
        let default = matches!(method, "unwrap_or" | "map_or").then(|| &args[0]);
        let dst = self.alloc()?;
        let mark = self.mark();
        let mut fails = Vec::new();
        // The default is evaluated after the receiver, even if it is not used.
        let early = match default {
            Some(d) if !is_pure(d) => {
                let r = self.emit_receiver(receiver, method)?;
                let r = self.stable(r, mark, d)?;
                Some((r, self.emit_as(d, ty)?))
            }
            _ => None,
        };
        let x = match early {
            Some((r, _)) => {
                let (reg, ty) = self.unwrap_some(r, &Ty::option(item.clone()), &mut fails)?;
                Item::one(reg, ty)
            }
            None => self.payload(receiver, method, item, &mut fails)?,
        };
        let out = match (method, closure) {
            ("map" | "and_then" | "is_some_and" | "map_or", Some(f)) => {
                let v = self.in_place(f, vec![x])?;
                let v = self.whole(v)?.0;
                if method == "map" {
                    self.enum_tuple("Option", "Some", &[v])?
                } else {
                    v
                }
            }
            ("filter", Some(f)) => {
                self.test(f, x.clone().shared(), &mut fails)?;
                let v = self.whole(x)?.0;
                self.enum_tuple("Option", "Some", &[v])?
            }
            _ => self.whole(x)?.0,
        };
        self.emit(Instr::Move { dst, src: out })?;
        let done = self.jump()?;
        for j in fails {
            self.patch(j, self.here())?;
        }
        let src = match (method, default, early) {
            (_, _, Some((_, d))) => d,
            (_, Some(d), _) => self.emit_as(d, ty)?,
            ("unwrap_or_else", ..) => {
                let v = self.in_place(&args[0], Vec::new())?;
                self.whole(v)?.0
            }
            ("is_some_and", ..) => self.boolean(false)?,
            _ => self.prop(self.r_rt, "None")?,
        };
        self.emit(Instr::Move { dst, src })?;
        self.patch(done, self.here())?;
        self.release(mark);
        Ok(Some(dst))
    }

    /// `unwrap()` or `expect("text")` of an `Option` that is made right here.
    pub(super) fn unwrap_opt(&mut self, receiver: &Expr, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        let text = match (method, args) {
            ("unwrap", []) => None,
            ("expect", [Expr { kind: ExprKind::Literal(Literal::Str(s)), .. }]) => Some(s.to_string()),
            _ => return Ok(None),
        };
        let start = self.mark();
        let dst = self.alloc()?;
        let mark = self.mark();
        let mut fails = Vec::new();
        let Some(item) = self.emit_opt(receiver, &mut fails)? else {
            self.release(start);
            return Ok(None);
        };
        let (src, _) = self.whole(item)?;
        self.emit(Instr::Move { dst, src })?;
        let args = text.map(ColdArg::Str).into_iter().collect();
        self.cold(fails, "unwrapNone", args, dst);
        self.release(mark);
        Ok(Some(dst))
    }

    /// `is_some`, `unwrap` and the like of an `Option` or `Result`.
    pub(super) fn option_method(&mut self, receiver: &Expr, recv_ty: &Ty, method: &str) -> R<Option<Reg>> {
        // Behind `&mut` it can be in a cell.
        let mut t = recv_ty;
        while let Ty::Ref(m, inner) = t {
            if *m {
                return Ok(None);
            }
            t = inner;
        }
        let r = match method {
            "unwrap" if self.tracks() => return Ok(None),
            "unwrap" => self.emit_receiver(receiver, method)?,
            _ => self.emit_read(receiver)?,
        };
        let dst = self.alloc()?;
        let mark = self.mark();
        let (obj, var) = self.enum_tag(r)?;
        let good = if t.std_name() == Some("Option") { "Some" } else { "Ok" };
        let good = self.string(good)?;
        self.emit(Instr::Eq { dst, a: var, b: good })?;
        match method {
            "unwrap" => {
                let bad = self.jump_if_false(dst)?;
                let data = self.prop(obj, "__data")?;
                let key = self.small_int(0)?;
                self.emit(Instr::GetIndex { dst, obj: data, key })?;
                self.cold(vec![bad], "unwrap", vec![ColdArg::Reg(obj)], dst);
            }
            "is_none" | "is_err" => {
                self.emit(Instr::Not { dst, a: dst })?;
            }
            _ => {}
        }
        self.release(mark);
        Ok(Some(dst))
    }
}
