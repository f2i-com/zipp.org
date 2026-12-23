//! Pattern compilation (irrefutable bindings for `let`/params/`for` and refutable
//! matching for `match`, `if let`, `while let`, and `let ... else`).

use super::drops::Taken;
use super::emitter::{RsEmitter, R};
use super::infer::seq_elem;
use super::num::ColdArg;
use super::types::Ty;
use crate::bytecode::{Instr, Reg};
use std::collections::HashMap;
use std::rc::Rc;
use zipp_rsparse::ast::*;

/// Where a matched part is stored: an object and the key in it.
#[derive(Clone, Copy)]
struct Slot {
    obj: Reg,
    key: Reg,
}

/// A value being matched.
#[derive(Clone)]
struct Part {
    val: Reg,
    ty: Ty,
    /// Default binding mode: names borrow, mutably or not, once the match has
    /// gone through a reference.
    by: Option<bool>,
    slot: Option<Slot>,
}

/// What a path in a pattern stands for.
enum PatHead {
    /// Variant of an enum, by the names the runtime knows.
    Variant(String, String),
    Struct(String),
    Const,
    Name,
    /// `Cow::Borrowed` or `Cow::Owned`.
    Cow,
}

impl<'a> RsEmitter<'a> {
    /// Irrefutable pattern binding (`let`, function params, closure params, `for`).
    /// The value belongs to the pattern.
    pub(super) fn emit_pat_bind(&mut self, pat: &Pat, val: Reg, ty: &Ty) -> R<()> {
        let part = Part {
            val,
            ty: ty.clone(),
            by: None,
            slot: None,
        };
        self.pat(pat, part, None)
    }

    /// Refutable pattern match & bind: emits tests that jump to any entry appended to `fails`
    /// if the pattern does NOT match; falls through with all pattern variables bound if it matches!
    pub(super) fn emit_pat_match(&mut self, pat: &Pat, val: Reg, ty: &Ty, fails: &mut Vec<usize>) -> R<()> {
        let mut part = Part {
            val,
            ty: ty.clone(),
            by: None,
            slot: None,
        };
        if matches!(&pat.kind, PatKind::Ident { is_ref: false, .. }) && self.needs_copy(ty) {
            part.val = self.copy_value(val)?;
        }
        self.pat(pat, part, Some(fails))
    }

    /// Prepare a value for several patterns: what each of them would read is
    /// read once.
    pub(super) fn match_value(&mut self, val: Reg, mark: usize, ty: &Ty, arms: &[MatchArm]) -> R<Reg> {
        // Arms can assign to the matched variable.
        let val = if (val as usize) < mark {
            let own = self.alloc()?;
            self.emit(Instr::Move { dst: own, src: val })?;
            own
        } else {
            val
        };
        if matches!(ty, Ty::Ref(true, _)) || arms.len() < 2 && !matches!(arms, [a] if is_or(&a.pat)) {
            return Ok(val);
        }
        let t = ty.peel();
        if self.is_enum(t) {
            let tag = self.enum_tag(val)?;
            self.tags.insert(val, tag);
        } else if *t == Ty::Char && arms.iter().any(|a| !matches!(a.pat.kind, PatKind::Ident { .. } | PatKind::Wildcard)) {
            let code = self.char_code(val)?;
            self.tags.insert(val, (val, code));
        }
        Ok(val)
    }

    fn is_enum(&self, t: &Ty) -> bool {
        match t {
            Ty::User(id, _) => self.u.table.user(*id).is_enum,
            Ty::Std(n, _) => matches!(&**n, "Option" | "Result" | "Ordering"),
            _ => false,
        }
    }

    /// The enum object behind `val`, and its variant name.
    pub(super) fn enum_tag(&mut self, val: Reg) -> R<(Reg, Reg)> {
        if let Some(&t) = self.tags.get(&val) {
            return Ok(t);
        }
        let obj = self.alloc()?;
        self.emit(Instr::Move { dst: obj, src: val })?;
        let again = self.here();
        let var = self.prop(obj, "__var")?;
        let miss = self.jump_if_false(var)?;
        self.cold_to(vec![miss], "enumOf", vec![ColdArg::Reg(obj)], obj, again);
        Ok((obj, var))
    }

    /// Code point of a `char`.
    pub(super) fn char_code(&mut self, val: Reg) -> R<Reg> {
        if let Some(&(_, code)) = self.tags.get(&val) {
            return Ok(code);
        }
        let code = self.prop(val, "cp")?;
        let mark = self.mark();
        let miss = self.unless_number(code)?;
        self.cold(vec![miss], "codePoint", vec![ColdArg::Reg(val)], code);
        self.release(mark);
        Ok(code)
    }

    /// Go through references to the value that a destructuring pattern looks at.
    fn settle(&mut self, mut p: Part, pat: &Pat) -> R<Part> {
        while let Ty::Ref(m, inner) = p.ty.clone() {
            if m && inner.is_number() {
                p.val = self.number(p.val, &p.ty)?;
            } else if m && !self.is_place(&inner) {
                p.val = self.helper("rget", &[p.val])?;
            }
            p.by = Some(p.by.unwrap_or(true) && m);
            p.ty = (*inner).clone();
        }
        if matches!(p.ty, Ty::Unknown | Ty::Param(_) | Ty::Proj(..)) {
            p.val = self.helper("deref", &[p.val])?;
            p.ty = self.pat_ty(pat).peel().clone();
        }
        Ok(p)
    }

    fn part(&mut self, whole: &Part, obj: Reg, key: Reg, ty: Ty) -> R<Part> {
        let val = self.alloc()?;
        self.emit(Instr::GetIndex { dst: val, obj, key })?;
        Ok(Part {
            val,
            ty,
            by: whole.by,
            slot: Some(Slot { obj, key }),
        })
    }

    fn index_part(&mut self, whole: &Part, obj: Reg, i: usize, ty: Ty) -> R<Part> {
        let key = self.small_int(i as i32)?;
        self.part(whole, obj, key, ty)
    }

    fn item_part(&mut self, whole: &Part, obj: Reg, at: At, ty: Ty) -> R<Part> {
        match at {
            At::Start(i) => self.index_part(whole, obj, i, ty),
            At::End(n) => {
                let n = self.small_int(n as i32)?;
                let key = self.helper("fromEnd", &[obj, n])?;
                self.part(whole, obj, key, ty)
            }
        }
    }

    fn named_part(&mut self, whole: &Part, obj: Reg, name: &str, ty: Ty, pat: &Pat) -> R<Part> {
        let val = self.prop(obj, name)?;
        // Only a mutable borrow or a move needs the place itself.
        let needed = whole.by == Some(true) || has_ref_mut(pat) || self.moves(&ty);
        let key = if needed { self.string(name)? } else { val };
        Ok(Part {
            val,
            ty,
            by: whole.by,
            slot: Some(Slot { obj, key }),
        })
    }

    fn pat(&mut self, pat: &Pat, p: Part, mut fails: Option<&mut Vec<usize>>) -> R<()> {
        match &pat.kind {
            PatKind::Wildcard | PatKind::Rest => Ok(()),
            PatKind::Ident {
                name,
                is_ref,
                is_mut,
                subpat,
            } => {
                if let Some(sub) = subpat {
                    self.pat(sub, p.clone(), fails.as_deref_mut())?;
                }
                self.bind_part(pat, name, p, is_ref.then_some(*is_mut), *is_mut && !*is_ref)
            }
            PatKind::Ref { inner, .. } => {
                let (val, ty) = match &p.ty {
                    Ty::Ref(m, t) => {
                        let val = match (m, t) {
                            (true, t) if t.is_number() => self.number(p.val, &p.ty)?,
                            (true, t) if !self.is_place(t) => self.helper("rget", &[p.val])?,
                            _ => p.val,
                        };
                        (val, (**t).clone())
                    }
                    t if t.is_number() || matches!(t, Ty::Bool | Ty::Char) => (p.val, t.clone()),
                    _ => (self.helper("deref", &[p.val])?, self.pat_ty(inner)),
                };
                // The pointee stays where it is.
                let slot = p.slot.or(Some(Slot { obj: val, key: val }));
                self.pat(
                    inner,
                    Part {
                        val,
                        ty,
                        by: None,
                        slot,
                    },
                    fails,
                )
            }
            PatKind::Or(alts) => self.pat_or(alts, p, fails),
            PatKind::Path(path) => {
                if let PatHead::Name = self.pat_head(path, &p.ty) {
                    // A name that is neither a constant nor a variant is a variable.
                    return self.bind_part(pat, path.last_ident(), p, None, false);
                }
                let p = self.settle(p, pat)?;
                self.pat_path(path, p, fails)
            }
            _ => {
                let p = self.settle(p, pat)?;
                self.pat_inner(pat, p, fails)
            }
        }
    }

    fn bind_part(&mut self, pat: &Pat, name: &str, p: Part, by: Option<bool>, is_mut: bool) -> R<()> {
        let (val, ty) = match by.or(p.by) {
            None if p.slot.is_some() && self.needs_copy(&p.ty) => (self.copy_value(p.val)?, p.ty),
            None if self.moves(&p.ty) => {
                self.drops.taken.push(Taken {
                    name: name.to_owned(),
                    slot: p.slot.map(|s| (s.obj, s.key)),
                });
                (p.val, p.ty)
            }
            None => (p.val, p.ty),
            Some(false) => (p.val, Ty::reference(false, p.ty)),
            Some(true) if self.is_place(&p.ty) => (p.val, Ty::reference(true, p.ty)),
            Some(true) => {
                let r = match p.slot {
                    Some(s) => self.helper("mkPropRef", &[s.obj, s.key])?,
                    None => self.helper("refOf", &[p.val])?,
                };
                (r, Ty::reference(true, p.ty))
            }
        };
        let known = self.pat_ty(pat);
        let ty = if ty.is_open() && !matches!(known, Ty::Unknown) { known } else { ty };
        self.bind_local(name, val, ty, is_mut, None)?;
        Ok(())
    }

    fn pat_head(&self, path: &Path, ty: &Ty) -> PatHead {
        let raw: Vec<String> = path.segments.iter().map(|s| s.ident.clone()).collect();
        let resolved = self.resolve_segments(&raw);
        let last = path.last_ident();
        let is_prelude = |owner: &str| match resolved.len() {
            1 => true,
            n => resolved[n - 2] == owner,
        };
        match last {
            "Some" | "None" if is_prelude("Option") => return PatHead::Variant("Option".into(), last.into()),
            "Ok" | "Err" if is_prelude("Result") => return PatHead::Variant("Result".into(), last.into()),
            _ => {}
        }
        if let Some((en, vn, _)) = self.syms.lookup_enum_variant(&self.scope.module, &resolved) {
            return PatHead::Variant(en, vn);
        }
        if self.syms.lookup_static_global(&self.scope.module, &raw).is_some() {
            return PatHead::Const;
        }
        if let Ty::User(id, _) = ty.peel() {
            let u = self.u.table.user(*id);
            if !u.is_enum && resolved.last().is_some_and(|n| u.qname.rsplit("::").next() == Some(n) || n == "Self") {
                return PatHead::Struct(u.name.clone());
            }
        }
        let q = resolved.join("::");
        if self.syms.structs.contains_key(&q) || self.syms.structs.contains_key(&super::scope::qualify(&self.scope.module, &q)) {
            return PatHead::Struct(q);
        }
        if matches!(last, "Reverse" | "Wrapping") {
            return PatHead::Struct(last.into());
        }
        if resolved.len() >= 2 {
            let owner = resolved[resolved.len() - 2].clone();
            let is_const = super::types::IntTy::parse(&owner).is_some()
                || matches!(owner.as_str(), "f32" | "f64" | "char")
                || self.u.table.consts.contains_key(&format!("{owner}::{last}"));
            if is_const {
                return PatHead::Const;
            }
            if owner == "Cow" {
                return PatHead::Cow;
            }
            // `axum::extract::Query`: a struct of a module.
            if owner.starts_with(char::is_lowercase) {
                return PatHead::Struct(last.to_owned());
            }
            return PatHead::Variant(owner, last.to_owned());
        }
        PatHead::Name
    }

    fn pat_path(&mut self, path: &Path, p: Part, fails: Option<&mut Vec<usize>>) -> R<()> {
        match self.pat_head(path, &p.ty) {
            PatHead::Variant(en, vn) => self.test_variant(&p, &en, &vn, fails).map(|_| ()),
            PatHead::Struct(name) => self.test_struct(&p, &name, fails),
            PatHead::Const => {
                let Some(fails) = fails else { return Ok(()) };
                let e = Expr {
                    kind: ExprKind::Path(path.clone()),
                    span: path.span,
                };
                if let Some(v) = p.ty.int().and_then(|t| self.const_int(&e, Some(t))) {
                    let b = self.int(v)?;
                    return self.fail_unless_same(p.val, b, fails);
                }
                let v = self.emit_path(&e, path)?;
                let ok = self.helper("eq", &[p.val, v])?;
                fails.push(self.jump_if_false(ok)?);
                Ok(())
            }
            PatHead::Name | PatHead::Cow => unreachable!("bound by the caller"),
        }
    }

    fn fail_unless_same(&mut self, a: Reg, b: Reg, fails: &mut Vec<usize>) -> R<()> {
        let ok = self.alloc()?;
        self.emit(Instr::Eq { dst: ok, a, b })?;
        fails.push(self.jump_if_false(ok)?);
        Ok(())
    }

    /// Test that `p` is the variant `en::vn`. The result is the enum object.
    fn test_variant(&mut self, p: &Part, en: &str, vn: &str, fails: Option<&mut Vec<usize>>) -> R<Reg> {
        if self.is_enum(&p.ty) {
            let (obj, var) = self.enum_tag(p.val)?;
            if let Some(fails) = fails {
                let name = self.string(vn)?;
                self.fail_unless_same(var, name, fails)?;
            }
            return Ok(obj);
        }
        if let Some(fails) = fails {
            let (en, vn) = (self.string(en)?, self.string(vn)?);
            let ok = self.helper("patEnumMatch", &[p.val, en, vn])?;
            fails.push(self.jump_if_false(ok)?);
        }
        Ok(p.val)
    }

    /// The value in a `Some`. `None` jumps to `fails`.
    pub(super) fn unwrap_some(&mut self, val: Reg, ty: &Ty, fails: &mut Vec<usize>) -> R<(Reg, Ty)> {
        let part = Part {
            val,
            ty: ty.clone(),
            by: None,
            slot: None,
        };
        let obj = self.test_variant(&part, "Option", "Some", Some(fails))?;
        let data = self.prop(obj, "__data")?;
        let (dst, key) = (self.alloc()?, self.small_int(0)?);
        self.emit(Instr::GetIndex { dst, obj: data, key })?;
        Ok((dst, ty.arg(0)))
    }

    /// Test that a value of unknown type is the struct `name`.
    fn test_struct(&mut self, p: &Part, name: &str, fails: Option<&mut Vec<usize>>) -> R<()> {
        if let (Some(fails), true) = (fails, matches!(p.ty, Ty::Unknown)) {
            let sn = self.string(name)?;
            let ok = self.helper("patStructMatch", &[p.val, sn])?;
            fails.push(self.jump_if_false(ok)?);
        }
        Ok(())
    }

    /// Type of field `name` of the matched struct or variant.
    fn part_ty(&self, ty: &Ty, variant: Option<&str>, name: &str, pat: &Pat) -> Ty {
        let fields = self.variant_fields(ty, variant).unwrap_or_default();
        match fields.into_iter().find(|(n, _)| n == name) {
            Some((_, t)) if !matches!(t, Ty::Unknown) => t,
            _ => match (&pat.kind, self.pat_ty(pat)) {
                // The type of a name includes how it borrows.
                (PatKind::Ident { .. }, _) => Ty::Unknown,
                (_, t) => t,
            },
        }
    }

    fn pat_inner(&mut self, pat: &Pat, p: Part, mut fails: Option<&mut Vec<usize>>) -> R<()> {
        match &pat.kind {
            PatKind::Literal(lit) => match fails {
                Some(f) => self.pat_literal(lit, false, p, f),
                None => Ok(()),
            },
            PatKind::NegLiteral(lit) => match fails {
                Some(f) => self.pat_literal(lit, true, p, f),
                None => Ok(()),
            },
            PatKind::Range { start, end, inclusive } => match fails {
                Some(f) => self.pat_range(start.as_deref(), end.as_deref(), *inclusive, p, f),
                None => Ok(()),
            },
            PatKind::Tuple(elems) => {
                let types = match &p.ty {
                    Ty::Tuple(a) => a.to_vec(),
                    _ => Vec::new(),
                };
                if let Some(regs) = self.split.get(&p.val).cloned() {
                    for (i, e) in elems.iter().enumerate() {
                        let part = Part {
                            val: regs[i],
                            ty: types.get(i).cloned().unwrap_or(Ty::Unknown),
                            by: None,
                            slot: None,
                        };
                        self.pat(e, part, fails.as_deref_mut())?;
                    }
                    return Ok(());
                }
                if elems.is_empty() {
                    return Ok(());
                }
                let items = self.prop(p.val, "__items")?;
                let miss = self.jump_if_false(items)?;
                self.cold(vec![miss], "tupleItems", vec![ColdArg::Reg(p.val)], items);
                let total = (!types.is_empty()).then_some(types.len());
                for (at, e) in spread(elems, total) {
                    let ty = match at {
                        At::Start(i) => types.get(i).cloned().unwrap_or(Ty::Unknown),
                        At::End(_) => self.pat_ty(e),
                    };
                    let part = self.item_part(&p, items, at, ty)?;
                    self.pat(e, part, fails.as_deref_mut())?;
                }
                Ok(())
            }
            PatKind::TupleStruct { path, elems } => {
                let (obj, variant) = match self.pat_head(path, &p.ty) {
                    PatHead::Variant(en, vn) => {
                        let e = self.test_variant(&p, &en, &vn, fails.as_deref_mut())?;
                        (self.prop(e, "__data")?, Some(vn))
                    }
                    PatHead::Struct(name) => {
                        self.test_struct(&p, &name, fails.as_deref_mut())?;
                        (p.val, None)
                    }
                    PatHead::Cow => {
                        return Err("Rust: ZIPP holds a `Cow` as its value and cannot tell whether it is borrowed".into())
                    }
                    // A tuple struct or a variant of a crate that came in with
                    // `use x::*`.
                    PatHead::Name if path.last_ident().starts_with(char::is_uppercase) => {
                        self.test_struct(&p, path.last_ident(), fails.as_deref_mut())?;
                        (self.helper("patFields", &[p.val])?, None)
                    }
                    _ => return Err(format!("Rust: `{}` is not a tuple struct or variant", path.last_ident())),
                };
                let total = self.variant_fields(&p.ty, variant.as_deref()).map(|f| f.len());
                for (at, e) in spread(elems, total) {
                    let ty = match at {
                        At::Start(i) => self.part_ty(&p.ty, variant.as_deref(), &i.to_string(), e),
                        At::End(_) => self.pat_ty(e),
                    };
                    let part = self.item_part(&p, obj, at, ty)?;
                    self.pat(e, part, fails.as_deref_mut())?;
                }
                Ok(())
            }
            PatKind::Struct { path, fields, .. } => {
                let (obj, variant) = match self.pat_head(path, &p.ty) {
                    PatHead::Variant(en, vn) => {
                        let e = self.test_variant(&p, &en, &vn, fails.as_deref_mut())?;
                        (self.prop(e, "__data")?, Some(vn))
                    }
                    PatHead::Struct(name) => {
                        self.test_struct(&p, &name, fails.as_deref_mut())?;
                        (p.val, None)
                    }
                    _ => (p.val, None),
                };
                for f in fields {
                    let ty = self.part_ty(&p.ty, variant.as_deref(), &f.name, &f.pat);
                    let part = self.named_part(&p, obj, &f.name, ty, &f.pat)?;
                    self.pat(&f.pat, part, fails.as_deref_mut())?;
                }
                Ok(())
            }
            PatKind::Slice(elems) => self.pat_slice(elems, p, fails),
            _ => unreachable!("handled by the caller"),
        }
    }

    fn pat_literal(&mut self, lit: &Literal, neg: bool, p: Part, fails: &mut Vec<usize>) -> R<()> {
        match (&p.ty, lit) {
            (Ty::Int(_), Literal::Int(..) | Literal::Byte(_)) => {
                let v = match lit {
                    Literal::Byte(b) => *b as i128,
                    Literal::Int(v, _) => i128::try_from(*v).map_err(|_| "Rust: this integer pattern is out of range")?,
                    _ => unreachable!(),
                };
                let b = self.int(if neg { -v } else { v })?;
                self.fail_unless_same(p.val, b, fails)
            }
            (Ty::Char, Literal::Char(c)) => {
                let a = self.char_code(p.val)?;
                let b = self.small_int(*c as i32)?;
                self.fail_unless_same(a, b, fails)
            }
            (Ty::Bool, Literal::Bool(b)) => {
                fails.push(if *b { self.jump_if_false(p.val)? } else { self.jump_if_true(p.val)? });
                Ok(())
            }
            (Ty::F32 | Ty::F64, Literal::Float(v, _)) => {
                let v = if p.ty == Ty::F32 { *v as f32 as f64 } else { *v };
                let b = self.float(if neg { -v } else { v })?;
                self.fail_unless_same(p.val, b, fails)
            }
            (Ty::Str, Literal::Str(s)) => {
                let a = self.alloc()?;
                self.emit(Instr::Move { dst: a, src: p.val })?;
                let miss = self.unless_type(a, "string")?;
                self.cold(vec![miss], "strVal", vec![ColdArg::Reg(p.val)], a);
                let b = self.string(s)?;
                self.fail_unless_same(a, b, fails)
            }
            _ => {
                let mut b = self.emit_literal(lit, &p.ty)?;
                if neg {
                    b = self.helper("neg", &[b])?;
                }
                let ok = self.helper("eq", &[p.val, b])?;
                fails.push(self.jump_if_false(ok)?);
                Ok(())
            }
        }
    }

    fn pat_range(
        &mut self,
        start: Option<&Expr>,
        end: Option<&Expr>,
        inclusive: bool,
        p: Part,
        fails: &mut Vec<usize>,
    ) -> R<()> {
        let mut ends = [None, None];
        for (out, e) in ends.iter_mut().zip([start, end]) {
            *out = match (e, &p.ty) {
                (None, _) => None,
                (Some(e), Ty::Int(t)) => match self.const_int(e, Some(*t)) {
                    Some(v) => Some(self.int(v)?),
                    None => Some(self.emit_expr(e)?),
                },
                (Some(e), Ty::Char) => {
                    let c = match &e.kind {
                        ExprKind::Literal(Literal::Char(c)) => self.small_int(*c as i32)?,
                        _ => {
                            let c = self.emit_expr(e)?;
                            self.char_code(c)?
                        }
                    };
                    Some(c)
                }
                (Some(e), _) => Some(self.emit_expr(e)?),
            };
        }
        let val = match p.ty {
            Ty::Int(_) | Ty::F32 | Ty::F64 => p.val,
            Ty::Char => self.char_code(p.val)?,
            _ => {
                let none = self.undefined()?;
                let inc = self.boolean(inclusive)?;
                let ok = self.helper("patRangeMatch", &[p.val, ends[0].unwrap_or(none), ends[1].unwrap_or(none), inc])?;
                fails.push(self.jump_if_false(ok)?);
                return Ok(());
            }
        };
        if let Some(a) = ends[0] {
            fails.push(self.emit(Instr::JumpIfNotLe { a, b: val, target: 0 })?);
        }
        if let Some(b) = ends[1] {
            fails.push(self.emit(if inclusive {
                Instr::JumpIfNotLe { a: val, b, target: 0 }
            } else {
                Instr::JumpIfNotLt { a: val, b, target: 0 }
            })?);
        }
        Ok(())
    }

    fn pat_slice(&mut self, elems: &[Pat], p: Part, mut fails: Option<&mut Vec<usize>>) -> R<()> {
        let elem = seq_elem(&p.ty).unwrap_or(Ty::Unknown);
        let items = self.prop(p.val, "items")?;
        let len = self.prop(items, "length")?;
        let rest = elems.iter().position(is_rest_pat);
        if let Some(fails) = fails.as_deref_mut() {
            match rest {
                None => {
                    let want = self.small_int(elems.len() as i32)?;
                    self.fail_unless_same(len, want, fails)?;
                }
                Some(_) if elems.len() > 1 => {
                    let least = self.small_int(elems.len() as i32 - 1)?;
                    fails.push(self.emit(Instr::JumpIfNotLe {
                        a: least,
                        b: len,
                        target: 0,
                    })?);
                }
                Some(_) => {}
            }
        }
        let before = rest.unwrap_or(elems.len());
        for (i, e) in elems[..before].iter().enumerate() {
            let part = self.index_part(&p, items, i, elem.clone())?;
            self.pat(e, part, fails.as_deref_mut())?;
        }
        let Some(at) = rest else { return Ok(()) };
        let after = &elems[at + 1..];
        if let PatKind::Ident {
            name, is_ref, is_mut, ..
        } = &elems[at].kind
        {
            let by = if *is_ref { Some(*is_mut) } else { p.by };
            let start = self.small_int(at as i32)?;
            let end = self.alloc()?;
            self.emit(Instr::AddInt {
                dst: end,
                a: len,
                imm: -(after.len() as i32),
                upd: false,
            })?;
            let sub = if by == Some(true) {
                let inc = self.boolean(false)?;
                let range = self.helper("mkRange", &[start, end, inc])?;
                self.helper("mkIdxRef", &[p.val, range])?
            } else {
                self.helper("patSliceSub", &[p.val, start, end])?
            };
            let ty = match by {
                Some(m) => Ty::reference(m, Ty::Slice(Rc::new(elem.clone()))),
                None => Ty::array(elem.clone(), None),
            };
            self.bind_local(name, sub, ty, *is_mut && !*is_ref, None)?;
        }
        for (i, e) in after.iter().enumerate() {
            let key = self.alloc()?;
            self.emit(Instr::AddInt {
                dst: key,
                a: len,
                imm: i as i32 - after.len() as i32,
                upd: false,
            })?;
            let part = self.part(&p, items, key, elem.clone())?;
            self.pat(e, part, fails.as_deref_mut())?;
        }
        Ok(())
    }

    fn pat_or(&mut self, alts: &[Pat], p: Part, fails: Option<&mut Vec<usize>>) -> R<()> {
        let Some(fails) = fails else {
            return match alts.first() {
                Some(first) => self.pat(first, p, None),
                None => Ok(()),
            };
        };
        // Every alternative binds the same names, in registers they share.
        let mut names = std::collections::HashSet::new();
        super::scope::collect_pat_names(&alts[0], &mut names);
        let mut shared = Vec::new();
        let mut done = Vec::new();
        let taken_before = self.drops.taken.len();
        for (i, alt) in alts.iter().enumerate() {
            self.scopes.push(HashMap::new());
            let mut miss = Vec::new();
            let taken = self.drops.taken.len();
            // Only the variables of the first alternative are dropped, since
            // the others end up in them.
            self.push_frame(false);
            self.pat(alt, p.clone(), Some(&mut miss))?;
            self.merge_frame(i == 0);
            let found = self.scopes.pop().unwrap();
            // The places that values come from differ as well.
            for t in self.drops.taken.split_off(taken) {
                let first = self.drops.taken[taken_before..].iter().find(|x| x.name == t.name).and_then(|x| x.slot);
                match (t.slot, first) {
                    (Some((obj, key)), None) if i == 0 => {
                        let to = (self.alloc()?, self.alloc()?);
                        self.emit(Instr::Move { dst: to.0, src: obj })?;
                        self.emit(Instr::Move { dst: to.1, src: key })?;
                        self.drops.taken.push(Taken { slot: Some(to), ..t });
                    }
                    (Some((obj, key)), Some(to)) => {
                        self.emit(Instr::Move { dst: to.0, src: obj })?;
                        self.emit(Instr::Move { dst: to.1, src: key })?;
                    }
                    _ if i == 0 => self.drops.taken.push(t),
                    _ => {}
                }
            }
            if i == 0 {
                shared = found.into_iter().filter(|(n, _)| names.contains(n)).collect();
            } else {
                for (name, to) in &shared {
                    if let Some(from) = found.get(name) {
                        self.emit(Instr::Move {
                            dst: to.reg,
                            src: from.reg,
                        })?;
                    }
                }
            }
            if i + 1 == alts.len() {
                fails.extend(miss);
                break;
            }
            done.push(self.jump()?);
            for j in miss {
                self.patch(j, self.here())?;
            }
        }
        for j in done {
            self.patch(j, self.here())?;
        }
        for (name, lv) in shared {
            self.declare(&name, lv);
        }
        Ok(())
    }
}

/// Whether the pattern has a `ref` name.
pub(super) fn has_ref(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Ident { is_ref, subpat, .. } => *is_ref || subpat.as_deref().is_some_and(has_ref),
        PatKind::Ref { inner, .. } => has_ref(inner),
        PatKind::Tuple(ps) | PatKind::Slice(ps) | PatKind::Or(ps) => ps.iter().any(has_ref),
        PatKind::TupleStruct { elems, .. } => elems.iter().any(has_ref),
        PatKind::Struct { fields, .. } => fields.iter().any(|f| has_ref(&f.pat)),
        _ => false,
    }
}

/// Position of an element of a tuple.
#[derive(Clone, Copy)]
enum At {
    Start(usize),
    /// This many from the end, when the size is not known here.
    End(usize),
}

/// Elements of a tuple pattern with their positions. Those after `..` count
/// from the end.
fn spread(elems: &[Pat], total: Option<usize>) -> Vec<(At, &Pat)> {
    let rest = elems.iter().position(|p| matches!(p.kind, PatKind::Rest));
    let mut out = Vec::with_capacity(elems.len());
    for (i, e) in elems.iter().enumerate() {
        match rest {
            Some(r) if i == r => {}
            Some(r) if i > r => {
                let back = elems.len() - i;
                out.push((total.map_or(At::End(back), |n| At::Start(n.saturating_sub(back))), e));
            }
            _ => out.push((At::Start(i), e)),
        }
    }
    out
}

fn is_or(p: &Pat) -> bool {
    matches!(p.kind, PatKind::Or(_))
}

/// Whether the pattern has a `ref mut` name.
pub(super) fn has_ref_mut(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Ident {
            is_ref, is_mut, subpat, ..
        } => *is_ref && *is_mut || subpat.as_deref().is_some_and(has_ref_mut),
        PatKind::Ref { inner, .. } => has_ref_mut(inner),
        PatKind::Tuple(ps) | PatKind::Slice(ps) | PatKind::Or(ps) => ps.iter().any(has_ref_mut),
        PatKind::TupleStruct { elems, .. } => elems.iter().any(has_ref_mut),
        PatKind::Struct { fields, .. } => fields.iter().any(|f| has_ref_mut(&f.pat)),
        _ => false,
    }
}

fn is_rest_pat(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Rest => true,
        PatKind::Ident {
            subpat: Some(sub), ..
        } => matches!(sub.kind, PatKind::Rest),
        _ => false,
    }
}
