//! Expression and statement bytecode compilation for the Rust frontend.

use super::chains::Scope;
use super::drops::{consumes, Fails};
use super::emitter::{LocalVar, LoopCtx, RsEmitter, R};
use super::facts::{changes_option, var_name, Free};
use super::num::{is_single, Num};
use super::ops::BufferOp;
use super::scope::{collect_pat_names, item_cfg_enabled, type_base_name, VariantKind};
use super::typed::{is_place_expr, op_is_logic};
use super::types::{IntTy, SelfKind, Ty, MAX_SAFE};
use crate::bytecode::{Instr, Reg};
use std::rc::Rc;
use zipp_rsparse::ast::*;
use zipp_rsparse::token::Span;

/// Where an assignment stores its value.
pub(super) enum Place {
    Local(LocalVar),
    Static(u32),
    /// Through a reference or a pointer.
    Deref(Reg),
    /// Property of an object known to have it.
    Prop(Reg, String),
    /// Element of a script array, with the key already checked.
    Slot(Reg, Reg),
    Field(Reg, Reg),
    TupleIdx(Reg, Reg),
    Index(Reg, Reg),
}

impl<'a> RsEmitter<'a> {
    // ---- Blocks & statements ----

    pub(super) fn emit_block(&mut self, block: &Block) -> R<Reg> {
        self.emit_block_with_hint(block, None)
    }

    pub(super) fn emit_block_with_hint(&mut self, block: &Block, hint: Option<&str>) -> R<Reg> {
        match self.emit_block_value(block, hint)? {
            Some(reg) => Ok(reg),
            None => self.undefined(),
        }
    }

    /// The expression whose value a block has.
    fn block_tail<'b>(&self, block: &'b Block) -> Option<&'b Expr> {
        if let Some(t) = &block.tail {
            return Some(t);
        }
        let last = block
            .stmts
            .iter()
            .rev()
            .find(|s| item_cfg_enabled(&s.attrs, self.file.is_test_mode))?;
        match &last.kind {
            StmtKind::Expr {
                expr,
                has_semi: false,
            } => Some(expr),
            _ => None,
        }
    }

    pub(super) fn block_ty(&self, block: &Block) -> Ty {
        self.block_tail(block).map_or(Ty::unit(), |e| self.ty(e))
    }

    // A loop body still evaluates its tail for effects, but doesn't need a
    // unit value. Keep LoadUndefined out of otherwise numeric loop regions.
    fn emit_block_value(&mut self, block: &Block, hint: Option<&str>) -> R<Option<Reg>> {
        self.push_scope();
        let saved_uses = self.scope.uses.clone();
        self.declare_items(block.stmts.iter().filter_map(|s| match &s.kind {
            StmtKind::Item(it) => Some(&**it),
            _ => None,
        }));
        let tail = self.block_tail(block);
        let mut tail_reg: Option<Reg> = None;
        for stmt in &block.stmts {
            if !item_cfg_enabled(&stmt.attrs, self.file.is_test_mode) {
                continue;
            }
            match &stmt.kind {
                StmtKind::Expr { expr, .. } if tail.is_some_and(|t| std::ptr::eq(t, expr)) => {
                    tail_reg = Some(self.emit_scoped(expr, hint)?);
                }
                _ => self.emit_stmt(stmt)?,
            }
        }
        if let Some(tail) = &block.tail {
            tail_reg = Some(self.emit_scoped(tail, hint)?);
        }
        self.scope.uses = saved_uses;
        self.pop_scope()?;
        Ok(tail_reg)
    }

    /// Evaluate an expression that drops its temporaries at its end.
    fn emit_scoped(&mut self, e: &Expr, hint: Option<&str>) -> R<Reg> {
        self.push_frame(true);
        let r = self.emit_expr_with_hint(e, hint)?;
        self.pop_frame()?;
        Ok(r)
    }

    pub(super) fn emit_stmt(&mut self, stmt: &Stmt) -> R<()> {
        let mark = self.mark();
        match &stmt.kind {
            StmtKind::Empty => {}
            StmtKind::Item(item) => {
                // Functions and types have item scope and exist already.
                // Registers of constants stay in use.
                if item_cfg_enabled(&item.attrs, self.file.is_test_mode) {
                    self.emit_block_const(item)?;
                }
                return Ok(());
            }
            StmtKind::Let {
                pat,
                ty,
                init,
                else_block,
            } => {
                if init.is_none() && !matches!(pat.kind, PatKind::Ident { .. }) {
                    return self.declare_unset(pat);
                }
                let hint = ty
                    .as_ref()
                    .map(|t| self.syms.type_desc_resolved(&self.scope.module, t));
                let mut range = None;
                let mut from = Ty::Unknown;
                self.push_frame(true);
                let named = matches!(&pat.kind, PatKind::Ident { is_ref: false, subpat: None, .. });
                // A pattern takes parts out of the value where it is.
                let in_place = !named
                    && init
                        .as_ref()
                        .is_some_and(|e| self.moves(&self.ty(e)) || super::pat::has_ref(pat));
                if let Some(e) = init {
                    self.extend_temps(e);
                    if in_place && super::pat::has_ref(pat) {
                        self.extend_value(e);
                    }
                }
                let mut val = match init {
                    Some(e) if in_place => {
                        from = self.ty(e);
                        self.emit_read(e)?
                    }
                    Some(e) => match self.ty(e) {
                        Ty::Int(t) => {
                            let n = self.emit_num(e, t)?;
                            range = Some((n.lo, n.hi));
                            from = Ty::Int(t);
                            self.reg(n)?
                        }
                        t => {
                            from = t;
                            self.emit_expr_with_hint(e, hint.as_deref())?
                        }
                    },
                    None => self.undefined()?,
                };
                let mut to = match ty {
                    Some(t) => self.written(t),
                    None => Ty::Unknown,
                };
                // The inferred type fills in what `Vec<_>` leaves out.
                if to.is_open() && !matches!(from, Ty::Unknown | Ty::Never) {
                    to = from.clone();
                }
                if init.is_some() {
                    val = self.coerce(val, &from, &to)?;
                }
                if let PatKind::Ident { .. } = &pat.kind {
                    let t = self.pat_ty(pat);
                    if to.is_open() && !matches!(t, Ty::Unknown) {
                        to = t;
                    }
                }
                if let Some(eb) = else_block {
                    let temps = self.owned_now();
                    let mut jumps = Vec::new();
                    self.emit_pat_match(pat, val, &to, &mut jumps)?;
                    self.settle_moves(init.as_ref().map(|e| (e, val)))?;
                    self.pop_frame()?;
                    let j_done = self.jump()?;
                    let mut fails = Fails::default();
                    self.add_fails(&mut fails, jumps, temps);
                    self.land(fails, false)?;
                    let _ = self.emit_block(eb)?;
                    self.patch(j_done, self.here())?;
                } else if in_place {
                    self.emit_pat_bind(pat, val, &to)?;
                    self.settle_moves(init.as_ref().map(|e| (e, val)))?;
                    self.pop_frame()?;
                } else if let PatKind::Ident {
                    name,
                    subpat: None,
                    is_ref: false,
                    is_mut,
                } = &pat.kind
                {
                    // The initializer temporaries die here. A single unboxed
                    // binding can reuse their first slot.
                    self.pop_frame()?;
                    if !self.facts.boxed.contains(name) {
                        self.release(mark);
                    }
                    self.bind_local(name, val, to, *is_mut, range)?;
                } else {
                    self.pop_frame()?;
                    self.emit_pat_bind(pat, val, &to)?;
                }
                // Do NOT release registers allocated for new local bindings!
                return Ok(());
            }
            StmtKind::Expr { expr, .. } => {
                self.push_frame(true);
                if let ExprKind::Assign { op, left, right } = &expr.kind {
                    self.emit_assign(expr, *op, left, right)?;
                } else {
                    self.emit_read(expr)?;
                }
                self.pop_frame()?;
            }
        }
        self.release(mark);
        Ok(())
    }

    /// `let (a, b);`: variables that are assigned later.
    fn declare_unset(&mut self, pat: &Pat) -> R<()> {
        match &pat.kind {
            PatKind::Ident { name, is_mut, .. } => {
                let val = self.undefined()?;
                let ty = self.pat_ty(pat);
                self.bind_local(name, val, ty, *is_mut, None)?;
                Ok(())
            }
            PatKind::Tuple(ps) | PatKind::Slice(ps) => ps.iter().try_for_each(|p| self.declare_unset(p)),
            _ => Ok(()),
        }
    }

    // ---- Expressions ----

    /// Evaluate an expression as a value of its own, in a new register.
    pub(super) fn emit_expr(&mut self, e: &Expr) -> R<Reg> {
        let mark = self.mark();
        if self.tracks() && is_place_expr(e) && !matches!(e.kind, ExprKind::Path(_)) {
            let t = self.ty(e);
            if self.moves(&t) {
                return self.move_out(e, &t);
            }
        }
        let r = self.emit_value(e)?;
        self.own(e, r, mark)
    }

    /// Copy a value out of the place it was read from.
    fn own(&mut self, e: &Expr, r: Reg, mark: usize) -> R<Reg> {
        if is_place_expr(e) {
            let t = self.ty(e);
            if self.needs_copy(&t) {
                return self.copy_value(r);
            }
            // Each use of a constant is a new value.
            if self.is_place(&t) && self.is_const(e) {
                return self.helper("clone", &[r]);
            }
        }
        if (r as usize) < mark {
            let dst = self.alloc()?;
            self.emit(Instr::Move { dst, src: r })?;
            if self.tracks() {
                let t = self.ty(e);
                self.moved(e, &t)?;
            }
            return Ok(dst);
        }
        if self.tracks() {
            let t = self.ty(e);
            self.moved(e, &t)?;
        }
        Ok(r)
    }

    fn is_const(&self, e: &Expr) -> bool {
        let ExprKind::Path(p) = &e.kind else { return false };
        let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
        if raw.len() == 1 && self.lookup_local(&raw[0]).is_some() {
            return false;
        }
        let q = self.syms.lookup_static_global(&self.scope.module, &raw).map(|(q, _)| q);
        q.is_some_and(|q| matches!(self.u.table.consts.get(&q), Some((_, Some(_)))))
    }

    pub(super) fn emit_literal(&mut self, lit: &Literal, ty: &Ty) -> R<Reg> {
        match lit {
            Literal::Int(v, _) => match i128::try_from(*v) {
                Ok(v) => self.int(v),
                Err(_) => {
                    // Only a `u128` is this large. Build it from two halves.
                    let (hi, lo) = (self.bigint((*v >> 64) as i128)?, self.bigint(*v as u64 as i128)?);
                    self.helper("wideLiteral", &[hi, lo])
                }
            },
            Literal::Float(v, _) => self.float(if is_single(ty) { *v as f32 as f64 } else { *v }),
            Literal::Bool(b) => self.boolean(*b),
            Literal::Char(c) => {
                let cp = self.small_int(*c as i32)?;
                self.helper("mkChar", &[cp])
            }
            Literal::Byte(b) => self.small_int(*b as i32),
            Literal::Str(s) => self.string(s),
            Literal::ByteStr(bs) => {
                let mut regs = Vec::with_capacity(bs.len());
                for &b in bs {
                    regs.push(self.small_int(b as i32)?);
                }
                let arr = self.js_array(&regs)?;
                self.helper("mkVec", &[arr])
            }
        }
    }

    /// Emit an expression with an optional target type descriptor (from
    /// `let x: Target = ...;` or the function's result type), which reaches
    /// library calls whose result type inference knows nothing about, such as
    /// `sqlx::query_as().fetch_*()`, through `?`, `.await`, `.unwrap*()`,
    /// `match` and blocks.
    pub(super) fn emit_expr_with_hint(&mut self, expr: &Expr, hint: Option<&str>) -> R<Reg> {
        let Some(target) = hint.filter(|t| !t.is_empty()) else {
            return self.emit_expr(expr);
        };
        match &expr.kind {
            ExprKind::Try(inner) => self.emit_try(inner, Some(target)),
            ExprKind::Await(inner) => {
                let fut = self.emit_expr_with_hint(inner, Some(target))?;
                self.emit_await(fut)
            }
            ExprKind::Block(b) | ExprKind::UnsafeBlock(b) => self.emit_block_with_hint(b, Some(target)),
            ExprKind::Match { scrutinee, arms } => self.emit_match(scrutinee, arms, Some(target)),
            ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => {
                let r = self.emit_method_call(expr, receiver, method, type_args, args, Some(target))?;
                self.plain(r, &self.ty(expr))
            }
            ExprKind::Call { callee, args } => self.emit_call(callee, args, &self.ty(expr), Some(target)),
            _ => self.emit_expr(expr),
        }
    }

    pub(super) fn emit_await(&mut self, fut: Reg) -> R<Reg> {
        if !self.proto.is_async {
            return Ok(fut);
        }
        let dst = self.alloc()?;
        self.emit(Instr::Await { dst, val: fut })?;
        Ok(dst)
    }

    fn emit_try(&mut self, inner: &Expr, hint: Option<&str>) -> R<Reg> {
        let v = match hint {
            Some(_) => self.emit_expr_with_hint(inner, hint)?,
            None if self.tracks() => self.emit_expr(inner)?,
            None => self.emit_read(inner)?,
        };
        let ok = self.helper("tryOk", &[v])?;
        let j_ok = self.jump_if_true(ok)?;
        let err_val = match self.ret_err_type.clone() {
            Some(et) => {
                let et_r = self.string(&et)?;
                match self.ty(inner) {
                    Ty::Std(n, a) if &*n == "Result" && !a[1].is_open() => {
                        let from = self.string(&self.u.type_name(&a[1]))?;
                        self.helper("tryErr", &[v, et_r, from])?
                    }
                    _ => self.helper("tryErr", &[v, et_r])?,
                }
            }
            None => self.helper("tryErr", &[v])?,
        };
        self.leave(0)?;
        self.emit(Instr::Return { src: err_val })?;
        self.patch(j_ok, self.here())?;
        self.helper("tryUnwrap", &[v])
    }

    /// Evaluate an expression without taking its value out of the place it is
    /// in. The register can be that of a variable.
    pub(super) fn emit_read(&mut self, expr: &Expr) -> R<Reg> {
        let r = self.emit_value(expr)?;
        self.own_temp(expr, r);
        Ok(r)
    }

    fn emit_value(&mut self, expr: &Expr) -> R<Reg> {
        match &expr.kind {
            ExprKind::Literal(lit) => self.emit_literal(lit, &self.ty(expr)),
            ExprKind::Path(path) => {
                if let Some(v) = self.ty(expr).int().and_then(|t| self.const_int(expr, Some(t))) {
                    return self.int(v);
                }
                self.emit_path(expr, path)
            }
            ExprKind::QualifiedPath { ty, item, .. } => {
                if let Some(r) = self.emit_serde_value(expr)? {
                    return Ok(r);
                }
                if let Some(t) = self.target(expr) {
                    return self.load_fn(t.fid, t.env);
                }
                let base = self.owner_name(ty);
                self.emit_path(expr, &pair_path(base, item, expr))
            }
            ExprKind::Tuple(elems) => {
                if elems.is_empty() {
                    return self.undefined();
                }
                let arr = self.emit_list(elems)?;
                self.helper("mkTuple", &[arr])
            }
            ExprKind::Array(elems) => {
                let arr = self.emit_list(elems)?;
                self.helper("mkVec", &[arr])
            }
            ExprKind::Repeat { elem, count } => self.emit_repeat(elem, count),
            ExprKind::Struct { path, fields, rest } => self.emit_struct(expr, path, fields, rest.as_deref()),
            ExprKind::Block(b) | ExprKind::UnsafeBlock(b) => self.emit_block(b),
            ExprKind::AsyncBlock { is_move, block } => self.emit_async_block(*is_move, block),
            ExprKind::Unary { op, expr: inner } => self.emit_unary(expr, *op, inner),
            ExprKind::Ref {
                is_mut: true,
                expr: inner,
            } => self.emit_mut_ref(inner),
            ExprKind::Ref { expr: inner, .. } => self.emit_read(inner),
            ExprKind::Binary { op, left, right } => self.emit_binary(expr, *op, left, right),
            ExprKind::Assign { op, left, right } => {
                self.emit_assign(expr, *op, left, right)?;
                self.undefined()
            }
            ExprKind::Cast { expr: inner, ty } => self.emit_cast(expr, inner, ty),
            ExprKind::Try(inner) => {
                let r = self.emit_try(inner, None)?;
                self.plain(r, &self.ty(expr))
            }
            ExprKind::Await(inner) => {
                let fut = self.emit_expr(inner)?;
                let r = self.emit_await(fut)?;
                self.plain(r, &self.ty(expr))
            }
            ExprKind::Call { callee, args } => self.emit_call(callee, args, &self.ty(expr), None),
            ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => {
                let r = self.emit_method_call(expr, receiver, method, type_args, args, None)?;
                self.plain(r, &self.ty(expr))
            }
            ExprKind::Field { receiver, field } => self.emit_field(expr, receiver, field),
            ExprKind::TupleIndex { receiver, index } => self.emit_tuple_index(expr, receiver, *index),
            ExprKind::Index { receiver, index } => self.emit_index_expr(expr, receiver, index),
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let mut ends = [0; 2];
                for (r, e) in ends.iter_mut().zip([start, end]) {
                    *r = match e {
                        Some(e) => self.emit_expr(e)?,
                        None => self.undefined()?,
                    };
                }
                let inc = self.boolean(*inclusive)?;
                self.helper("mkRange", &[ends[0], ends[1], inc])
            }
            ExprKind::If {
                cond,
                then_block,
                else_branch,
            } => self.emit_if(cond, then_block, else_branch.as_deref()),
            ExprKind::Match { scrutinee, arms } => self.emit_match(scrutinee, arms, None),
            ExprKind::Loop { label, body } => self.emit_loop(label.clone(), body),
            ExprKind::While { label, cond, body } => self.emit_while(label.clone(), cond, body),
            ExprKind::For {
                label,
                pat,
                iter,
                body,
            } => self.emit_for(label.clone(), pat, iter, body),
            ExprKind::Break { label, value } => self.emit_break(label.as_deref(), value.as_deref()),
            ExprKind::Continue { label } => self.emit_continue(label.as_deref()),
            ExprKind::Return(val) => {
                let r = match val {
                    Some(e) => {
                        let to = self.ret.clone();
                        self.emit_as(e, &to)?
                    }
                    None => self.undefined()?,
                };
                self.leave(0)?;
                self.emit(Instr::Return { src: r })?;
                self.undefined()
            }
            ExprKind::Closure {
                is_async,
                is_move,
                params,
                ret_type,
                body,
            } => self.emit_closure(expr, *is_async, *is_move, params, ret_type.as_ref(), body),
            ExprKind::MacroCall(mc) => self.emit_macro_call(mc),
        }
    }

    /// Script array of the values of `elems`.
    pub(super) fn emit_list(&mut self, elems: &[Expr]) -> R<Reg> {
        let mut regs = Vec::with_capacity(elems.len());
        for e in elems {
            regs.push(self.emit_expr(e)?);
        }
        self.js_array(&regs)
    }

    pub(super) fn emit_repeat(&mut self, elem: &Expr, count: &Expr) -> R<Reg> {
        let er = self.emit_expr(elem)?;
        let cr = self.emit_read(count)?;
        self.helper("mkRepeat", &[er, cr])
    }

    fn emit_struct(&mut self, e: &Expr, path: &Path, fields: &[FieldInit], rest: Option<&Expr>) -> R<Reg> {
        let ty = self.ty(e);
        let raw: Vec<String> = path.segments.iter().map(|s| s.ident.clone()).collect();
        let resolved = self.resolve_segments(&raw);
        let variant = match self.syms.lookup_enum_variant(&self.scope.module, &resolved) {
            Some((en, vn, VariantKind::Struct)) => Some((en, vn)),
            _ => None,
        };
        let declared = self.variant_fields(&ty, variant.as_ref().map(|(_, v)| v.as_str()));
        // Values are computed in the order written, but stored in the order
        // the fields are declared in.
        let mut regs: Vec<(&str, Reg)> = Vec::with_capacity(fields.len());
        for f in fields {
            let to = declared.as_ref().and_then(|d| d.iter().find(|(n, _)| *n == f.name));
            let r = match to {
                Some((_, t)) => {
                    let t = t.clone();
                    let hint = self.desc(&t);
                    let r = self.emit_expr_with_hint(&f.value, Some(&hint))?;
                    let from = self.ty(&f.value);
                    self.coerce(r, &from, &t)?
                }
                None => self.emit_expr(&f.value)?,
            };
            regs.push((&f.name, r));
        }
        if let Some(d) = &declared {
            regs.sort_by_key(|(n, _)| d.iter().position(|(x, _)| x == n));
        }
        if let Some((en, vn)) = variant {
            let obj = self.new_js_obj()?;
            for (n, r) in regs {
                self.set_prop(obj, n, r)?;
            }
            let (en, vn) = (self.string(&en)?, self.string(&vn)?);
            return self.helper("mkEnumStruct", &[en, vn, obj]);
        }
        let name = match &ty {
            Ty::User(id, _) => self.u.table.user(*id).name.clone(),
            _ => resolved.last().cloned().unwrap_or_default(),
        };
        // Maps remember their value type for `or_default`, see `mkStruct`.
        let maps = declared.iter().flatten().any(|(_, t)| self.desc(t).contains("Map<"));
        if rest.is_none() && !maps && matches!(ty, Ty::User(..)) {
            let mut keys = vec!["__rs", "__type", "__tuple"];
            keys.extend(regs.iter().map(|(n, _)| *n));
            let mut vals = vec![self.small_int(1)?, self.string(&name)?, self.boolean(false)?];
            vals.extend(regs.iter().map(|(_, r)| *r));
            return self.js_object(&keys, &vals);
        }
        let obj = self.new_js_obj()?;
        for (n, r) in regs {
            self.set_prop(obj, n, r)?;
        }
        let sname = self.string(&name)?;
        if let Some(ExprKind::Range { start: None, end: None, .. }) = rest.map(|r| &r.kind) {
            return Err("Rust: a base expression is required after `..`".into());
        }
        match rest {
            Some(re) => {
                let rr = self.emit_read(re)?;
                let rt = self.ty(re);
                let rr = self.object(rr, &rt)?;
                // The other fields are read out of the base value.
                let copies = declared.iter().flatten().any(|(n, t)| {
                    !fields.iter().any(|f| f.name == *n) && self.needs_copy(t)
                });
                let rr = if copies && is_place_expr(re) { self.copy_value(rr)? } else { rr };
                let made = self.helper("mkStruct", &[sname, obj, rr])?;
                if self.tracks() {
                    let given = |n: &str| fields.iter().any(|f| f.name == n);
                    let none = self.undefined()?;
                    for (n, t) in declared.iter().flatten() {
                        if !given(n) && self.moves(t) {
                            self.set_prop(rr, n, none)?;
                        }
                    }
                }
                Ok(made)
            }
            None => self.helper("mkStruct", &[sname, obj]),
        }
    }

    /// The object behind any pointers of a value held as `ty`.
    pub(super) fn object(&mut self, r: Reg, ty: &Ty) -> R<Reg> {
        match ty {
            t if self.is_place(t) => Ok(r),
            Ty::Ref(_, t) if self.is_place(t) => Ok(r),
            _ => self.helper("deref", &[r]),
        }
    }

    /// Name the runtime knows the type before `::` by.
    fn owner_name(&self, ty: &Type) -> String {
        match self.written(ty) {
            Ty::Unknown | Ty::Param(_) | Ty::Proj(..) => type_base_name(ty),
            t => self.u.type_name(&t),
        }
    }

    /// Path segments with aliases, `Self` and type parameters replaced.
    fn known_segments(&self, raw: &[String]) -> Vec<String> {
        // `Self::Item::new`, `T::Item::new`: an associated type.
        if raw.len() >= 3 && (raw[0] == "Self" || self.env.iter().any(|(n, _)| **n == *raw[0])) {
            let mut prefix = Path::simple(raw[0].clone(), Span::default());
            for s in &raw[1..raw.len() - 1] {
                prefix.segments.extend(Path::simple(s.clone(), Span::default()).segments);
            }
            let t = self.written(&Type::path(prefix));
            if !t.is_open() {
                return vec![self.u.type_name(&t), raw[raw.len() - 1].clone()];
            }
        }
        if raw.len() >= 2 {
            let known = self.env.iter().find(|(n, t)| **n == *raw[0] && !t.is_open());
            if let Some((_, t)) = known {
                let mut out = vec![self.u.type_name(t)];
                out.extend_from_slice(&raw[1..]);
                return out;
            }
        }
        self.resolve_segments(raw)
    }

    pub(super) fn emit_path(&mut self, e: &Expr, path: &Path) -> R<Reg> {
        let raw: Vec<String> = path.segments.iter().map(|s| s.ident.clone()).collect();
        // 1. Local variable in lexical scope
        if raw.len() == 1 && !path.leading_colon {
            if let Some(lv) = self.lookup_local(&raw[0]) {
                if let Some(fid) = lv.fid {
                    let env = self.target(e).map_or_else(|| Rc::from([]), |t| t.env);
                    return self.load_fn(fid, env);
                }
                return if lv.boxed { self.load_local(&lv) } else { Ok(lv.reg) };
            }
            if matches!(raw[0].as_str(), "None" | "Some" | "Ok" | "Err") {
                return self.prop(self.r_rt, &raw[0]);
            }
        }
        // 2. Function
        if let Some(r) = self.emit_serde_value(e)? {
            return Ok(r);
        }
        if let Some(t) = self.target(e) {
            return self.load_fn(t.fid, t.env);
        }
        self.check_clear(e, path.last_ident())?;
        if let (Ty::Fn(from, to), true) = (self.ty(e), raw.len() > 1 && matches!(path.last_ident(), "from" | "into")) {
            if let Some(t) = from.first().and_then(|from| self.impl_for("From", from, &to, "from")) {
                return self.load_fn(t.fid, t.env);
            }
            let of_trait = matches!(&raw[raw.len() - 2..], [tr, _] if tr == "From" || tr == "Into");
            if let (true, Some(from), false) = (of_trait, from.first(), to.is_open()) {
                let (to, from) = (self.string(&self.desc(&to))?, self.string(&self.desc(from))?);
                return self.helper("intoFn", &[to, from]);
            }
        }
        if let Some((_, slot)) = self.syms.lookup_fn_global(&self.scope.module, &raw) {
            let dst = self.alloc()?;
            self.emit(Instr::LoadGlobal { dst, idx: slot })?;
            return Ok(dst);
        }
        // 3. Static or const global
        if let Some((_, slot)) = self.syms.lookup_static_global(&self.scope.module, &raw) {
            let dst = self.alloc()?;
            self.emit(Instr::LoadGlobal { dst, idx: slot })?;
            return Ok(dst);
        }
        let resolved = self.known_segments(&raw);
        let last = resolved.last().map(|s| s.as_str()).unwrap_or("");
        // 4. Unit struct as a value, or a tuple struct as a function
        if let Some(info) = self.struct_info(&resolved) {
            let sn = self.string(&info.name)?;
            if info.is_unit {
                let obj = self.new_js_obj()?;
                return self.helper("mkStruct", &[sn, obj]);
            }
            if info.is_tuple {
                return self.helper("tupleCtor", &[sn]);
            }
        }
        // 5. Enum variant
        match self.syms.lookup_enum_variant(&self.scope.module, &resolved) {
            Some((en, vn, VariantKind::Unit)) => return self.shared(format!("{en}::{vn}")),
            Some((en, vn, VariantKind::Tuple)) => {
                let (en, vn) = (self.string(&en)?, self.string(&vn)?);
                return self.helper("variantCtor", &[en, vn]);
            }
            _ => {}
        }
        if last == "None" && resolved.len() == 2 {
            return self.prop(self.r_rt, "None");
        }
        // 6. Associated constant, stdlib constant (`Ordering::Less`, `i32::MAX`, `std::f64::consts::PI`, `SystemTime::UNIX_EPOCH`)
        let mut resolved = resolved;
        if let [.., _, name] = &path.segments[..] {
            let owner = Path {
                segments: path.segments[..path.segments.len() - 1].to_vec(),
                ..path.clone()
            };
            if let t @ Ty::User(..) = self.written(&Type::path(owner)) {
                resolved = vec![self.u.type_name(&t), name.ident.clone()];
            }
        }
        if let ([name], 1) = (&resolved[..], raw.len()) {
            if name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
                return Err(format!(
                    "Rust: cannot find the value `{name}` (const generic parameters are not supported)"
                ));
            }
        }
        let arr = self.segment_list(&resolved)?;
        self.helper("resolveConstPath", &[arr])
    }

    fn segment_list(&mut self, segments: &[String]) -> R<Reg> {
        let mut regs = Vec::with_capacity(segments.len());
        for seg in segments {
            regs.push(self.string(seg)?);
        }
        self.js_array(&regs)
    }

    fn struct_info(&self, resolved: &[String]) -> Option<super::scope::StructInfo> {
        let q = resolved.join("::");
        self.syms
            .structs
            .get(&super::scope::qualify(&self.scope.module, &q))
            .or_else(|| self.syms.structs.get(&q))
            .cloned()
    }

    fn emit_unary(&mut self, e: &Expr, op: UnOp, inner: &Expr) -> R<Reg> {
        if op == UnOp::Deref {
            if let Some((obj, key)) = self.element_of(inner) {
                let dst = self.alloc()?;
                self.emit(Instr::GetIndex { dst, obj, key })?;
                return Ok(dst);
            }
            let r = self.emit_read(inner)?;
            let t = self.ty(inner);
            return match self.deref_step(r, &t)? {
                Some((r, _)) => Ok(r),
                None => self.helper("derefOne", &[r]),
            };
        }
        if let Some(t) = self.target(e) {
            return self.call_target(&t, None, &[inner]);
        }
        let ty = self.ty(e);
        match (op, ty.peel()) {
            (_, Ty::Int(t)) => {
                let a = self.emit_num(inner, *t)?;
                let n = match op {
                    UnOp::Neg => self.emit_int_neg(*t, a)?,
                    _ => self.emit_int_not(*t, a)?,
                };
                self.reg(n)
            }
            (UnOp::Neg, Ty::F32 | Ty::F64) => {
                let a = self.emit_f64(inner)?;
                let dst = self.alloc()?;
                self.emit(Instr::Neg { dst, a })?;
                Ok(dst)
            }
            (UnOp::Not, Ty::Bool) => {
                let a = self.emit_bool(inner)?;
                let dst = self.alloc()?;
                self.emit(Instr::Not { dst, a })?;
                Ok(dst)
            }
            _ => {
                let r = self.emit_read(inner)?;
                self.helper(if op == UnOp::Neg { "neg" } else { "not" }, &[r])
            }
        }
    }

    /// The array and position that the variable `e` refers to.
    fn element_of(&self, e: &Expr) -> Option<(Reg, Reg)> {
        var_name(e).and_then(|x| self.lookup_local(x)?.elem)
    }

    /// A boolean, looking through references.
    fn emit_bool(&mut self, e: &Expr) -> R<Reg> {
        let r = self.emit_read(e)?;
        match self.ty(e) {
            Ty::Ref(..) => self.helper("deref", &[r]),
            _ => Ok(r),
        }
    }

    // ---- References ----

    /// `&mut inner`.
    pub(super) fn emit_mut_ref(&mut self, inner: &Expr) -> R<Reg> {
        let ty = self.ty(inner);
        if self.is_place(&ty) && !self.is_range_index(inner) {
            return self.emit_base(inner, true);
        }
        match &inner.kind {
            ExprKind::Path(p) => {
                if let Some(lv) = var_name(inner).and_then(|x| self.lookup_local(x)) {
                    if lv.boxed {
                        // A type that is not known here can turn out to be a
                        // place, which `refOf` returns as it is.
                        return match ty {
                            Ty::Unknown | Ty::Param(_) | Ty::Proj(..) => self.helper("cellRef", &[lv.reg]),
                            _ => Ok(lv.reg),
                        };
                    }
                } else {
                    let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                    let q = self.syms.lookup_static_global(&self.scope.module, &raw);
                    if q.is_some_and(|(q, _)| matches!(self.u.table.consts.get(&q), Some((_, None)))) {
                        return Err(format!("Rust: `&mut {}` of a static scalar is not supported", raw.join("::")));
                    }
                }
            }
            ExprKind::Field { receiver, field } => {
                let (r, known) = self.field_owner(receiver, field, true)?;
                let obj = match known {
                    Some(_) => r,
                    None => self.object(r, &self.ty(receiver))?,
                };
                let fname = self.string(field)?;
                return self.helper("mkPropRef", &[obj, fname]);
            }
            ExprKind::TupleIndex { receiver, index } => {
                let (r, known) = self.field_owner(receiver, &index.to_string(), true)?;
                let obj = match known {
                    Some(_) => r,
                    None => self.object(r, &self.ty(receiver))?,
                };
                let idx = self.small_int(*index as i32)?;
                return self.helper("mkTupleIdxRef", &[obj, idx]);
            }
            ExprKind::Index { receiver, index } => {
                let mark = self.mark();
                let (obj, _) = self.sequence(receiver, index, true)?;
                let obj = self.stable(obj, mark, index)?;
                let idx = self.emit_expr(index)?;
                return self.helper("mkIdxRef", &[obj, idx]);
            }
            ExprKind::Unary {
                op: UnOp::Deref,
                expr: ptr,
            } => {
                let r = self.emit_base(ptr, true)?;
                return match self.ty(ptr) {
                    Ty::Ref(..) => Ok(r),
                    t @ Ty::User(..) => self.inner_place(r, &t, &|x| *x != t),
                    _ => self.helper("innerRef", &[r]),
                };
            }
            _ => {}
        }
        let v = self.emit_expr(inner)?;
        self.own_temp(inner, v);
        self.helper("refOf", &[v])
    }

    // ---- Fields and elements ----

    /// Evaluate `e`, the value that a field, element or method belongs to.
    /// `writes` when that is about to change.
    pub(super) fn emit_base(&mut self, e: &Expr, writes: bool) -> R<Reg> {
        // Only a `deref_mut` of the program can tell the difference.
        let part = match &e.kind {
            ExprKind::Field { .. } | ExprKind::TupleIndex { .. } => true,
            ExprKind::Index { .. } => !self.is_range_index(e) && self.target(e).is_none(),
            ExprKind::Unary { op, .. } => *op == UnOp::Deref,
            _ => false,
        };
        if !writes || !part || !self.u.table.deref_mut {
            return self.emit_read(e);
        }
        let place = self.emit_place(e)?;
        self.load_place(&place, &self.ty(e))
    }

    /// Evaluate `receiver` down to the struct or tuple that has `field`.
    fn field_owner(&mut self, receiver: &Expr, field: &str, writes: bool) -> R<(Reg, Option<(Ty, Ty)>)> {
        let r = self.emit_base(receiver, writes)?;
        let ty = self.ty(receiver);
        let has = |this: &Self, t: &Ty| {
            let is_enum = matches!(t, Ty::User(id, _) if this.u.table.user(*id).is_enum);
            !is_enum
                && this
                    .variant_fields(t, None)
                    .is_some_and(|fs| fs.iter().any(|(n, _)| n == field))
        };
        let Some((r, t)) = self.autoderef_by(r, &ty, writes, &has)? else {
            return Ok((r, None));
        };
        let ft = self.variant_fields(&t, None).into_iter().flatten().find(|(n, _)| n == field);
        let ft = ft.map_or(Ty::Unknown, |(_, t)| t);
        Ok((r, Some((t, ft))))
    }

    fn emit_field(&mut self, e: &Expr, receiver: &Expr, field: &str) -> R<Reg> {
        let (obj, known) = self.field_owner(receiver, field, false)?;
        let name = self.string_index(field);
        if let Some((_, ft)) = known {
            let dst = self.alloc()?;
            self.emit(Instr::GetProp { dst, obj, name })?;
            return self.checked_read(dst, &ft, "getField", obj, field);
        }
        let fname = self.string(field)?;
        let r = self.helper("getField", &[obj, fname])?;
        self.plain(r, &self.ty(e))
    }

    /// Verify that a number read directly is one. If not, let the runtime
    /// find the field.
    fn checked_read(&mut self, dst: Reg, ty: &Ty, helper: &'static str, obj: Reg, key: &str) -> R<Reg> {
        if matches!(ty, Ty::F32 | Ty::F64) || matches!(ty, Ty::Int(t) if t.small()) {
            let mark = self.mark();
            let miss = self.unless_number(dst)?;
            let args = vec![
                super::num::ColdArg::Reg(obj),
                match key.parse::<i128>() {
                    Ok(i) => super::num::ColdArg::Int(i),
                    Err(_) => super::num::ColdArg::Str(key.to_owned()),
                },
            ];
            self.cold(vec![miss], helper, args, dst);
            self.release(mark);
        }
        Ok(dst)
    }

    fn emit_tuple_index(&mut self, e: &Expr, receiver: &Expr, index: usize) -> R<Reg> {
        let key = index.to_string();
        let (obj, known) = self.field_owner(receiver, &key, false)?;
        let idx = self.small_int(index as i32)?;
        if let Some((owner, ft)) = known {
            let from = match owner {
                Ty::Tuple(_) => self.prop(obj, "__items")?,
                _ => obj,
            };
            let dst = self.alloc()?;
            self.emit(Instr::GetIndex {
                dst,
                obj: from,
                key: idx,
            })?;
            return self.checked_read(dst, &ft, "getTupleIdx", obj, &key);
        }
        let r = self.helper("getTupleIdx", &[obj, idx])?;
        self.plain(r, &self.ty(e))
    }

    /// Evaluate an indexed expression down to a `Vec`, array or slice.
    fn sequence(&mut self, receiver: &Expr, index: &Expr, writes: bool) -> R<(Reg, Option<Ty>)> {
        let r = self.emit_base(receiver, writes)?;
        if !matches!(self.ty(index).peel(), Ty::Int(_)) {
            return Ok((r, None));
        }
        let ty = self.ty(receiver);
        let is_seq = |_: &Self, t: &Ty| super::infer::seq_elem(t).is_some();
        Ok(match self.autoderef_by(r, &ty, writes, &is_seq)? {
            Some((r, t)) => (r, super::infer::seq_elem(&t)),
            None => (r, None),
        })
    }

    fn emit_index_expr(&mut self, e: &Expr, receiver: &Expr, index: &Expr) -> R<Reg> {
        if let Some(t) = self.target(e) {
            let r = self.emit_read(receiver)?;
            let ty = self.ty(receiver);
            let user = |_: &Self, t: &Ty| matches!(t, Ty::User(..));
            if let Some((r, _)) = self.autoderef(r, &ty, &user)? {
                return self.call_target(&t, Some(r), &[index]);
            }
        }
        let mark = self.mark();
        let (obj, elem) = self.sequence(receiver, index, false)?;
        let obj = self.stable(obj, mark, index)?;
        if let Some(elem) = elem {
            let key = self.emit_num(index, IntTy::Usize)?;
            let key = self.reg(key)?;
            return self.emit_element(obj, key, &elem);
        }
        let idx = self.emit_read(index)?;
        let r = self.emit_index(obj, idx, None)?;
        self.plain(r, &self.ty(e))
    }

    // ---- Operators ----

    /// Two operands of a comparison or a helper call.
    fn operands(&mut self, left: &Expr, right: &Expr) -> R<(Reg, Reg)> {
        let mark = self.mark();
        let a = self.emit_read(left)?;
        let a = self.stable(a, mark, right)?;
        let b = self.emit_read(right)?;
        Ok((a, b))
    }

    fn emit_binary(&mut self, e: &Expr, op: BinOp, left: &Expr, right: &Expr) -> R<Reg> {
        if matches!(op, BinOp::And | BinOp::Or) {
            let dst = self.alloc()?;
            let l = self.emit_bool(left)?;
            self.emit(Instr::Move { dst, src: l })?;
            let skip = if op == BinOp::And {
                self.jump_if_false(l)?
            } else {
                self.jump_if_true(l)?
            };
            self.push_frame(true);
            let r = self.emit_bool(right)?;
            self.emit(Instr::Move { dst, src: r })?;
            self.pop_frame()?;
            self.patch(skip, self.here())?;
            return Ok(dst);
        }
        if op_is_logic(op) {
            return self.emit_comparison(op, left, right);
        }
        if let Some(t) = self.target(e) {
            return self.call_target(&t, None, &[left, right]);
        }
        let ty = self.ty(e);
        match &ty {
            Ty::Int(t) => {
                let n = self.int_binary(op, *t, left, right)?;
                return self.reg(n);
            }
            Ty::F32 | Ty::F64 => {
                let mark = self.mark();
                let a = self.emit_f64(left)?;
                let a = self.stable(a, mark, right)?;
                let b = self.emit_f64(right)?;
                return self.emit_float(op, ty == Ty::F32, a, b);
            }
            Ty::Bool => {
                let a = self.emit_bool(left)?;
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: a })?;
                let b = self.emit_bool(right)?;
                return self.bool_op(op, dst, b);
            }
            _ => {}
        }
        let (a, b) = self.operands(left, right)?;
        let r = self.helper(op_helper(op), &[a, b])?;
        self.plain(r, &ty)
    }

    /// `&`, `|` and `^` on booleans that are both evaluated. The first is in
    /// `dst`, which takes the result.
    fn bool_op(&mut self, op: BinOp, dst: Reg, b: Reg) -> R<Reg> {
        if op == BinOp::BitXor {
            self.emit(Instr::Ne { dst, a: dst, b })?;
            return Ok(dst);
        }
        let keep = if op == BinOp::BitAnd {
            self.jump_if_false(dst)?
        } else {
            self.jump_if_true(dst)?
        };
        self.emit(Instr::Move { dst, src: b })?;
        self.patch(keep, self.here())?;
        Ok(dst)
    }

    /// Operands whose order the VM's own comparisons give.
    fn scalars(&mut self, op: BinOp, left: &Expr, right: &Expr) -> R<Option<(Reg, Reg)>> {
        let (lt, rt) = (self.ty(left), self.ty(right));
        let (l, r) = (lt.peel().clone(), rt.peel().clone());
        let mark = self.mark();
        Ok(Some(match (&l, &r) {
            (Ty::Int(t), Ty::Int(_)) => {
                let mut a = self.emit_num(left, *t)?;
                if a.value().is_none() {
                    a.reg = self.stable(a.reg, mark, right)?;
                }
                let b = self.emit_num(right, *t)?;
                (self.reg(a)?, self.reg(b)?)
            }
            (Ty::F32 | Ty::F64, Ty::F32 | Ty::F64) => {
                let a = self.emit_f64(left)?;
                let a = self.stable(a, mark, right)?;
                (a, self.emit_f64(right)?)
            }
            (Ty::Bool, Ty::Bool) => {
                let a = self.emit_bool(left)?;
                let a = self.stable(a, mark, right)?;
                (a, self.emit_bool(right)?)
            }
            (Ty::Char, Ty::Char) => (self.code_point(left)?, self.code_point(right)?),
            (Ty::User(i, _), Ty::User(j, _)) if i == j && matches!(op, BinOp::Eq | BinOp::Ne) => {
                let u = self.u.table.user(*i);
                let plain = u.is_enum
                    && u.variants.iter().all(|v| v.fields.is_empty())
                    && u.derives.iter().any(|d| d == "PartialEq");
                if !plain {
                    return Ok(None);
                }
                let (a, b) = self.operands(left, right)?;
                (self.variant_name(a, &lt)?, self.variant_name(b, &rt)?)
            }
            _ => return Ok(None),
        }))
    }

    /// Variant name of an enum held as `ty`.
    fn variant_name(&mut self, r: Reg, ty: &Ty) -> R<Reg> {
        let r = match ty {
            Ty::Ref(true, _) => self.helper("rget", &[r])?,
            _ => r,
        };
        Ok(self.enum_tag(r)?.1)
    }

    /// Code point of a `char`, looking through references.
    fn code_point(&mut self, e: &Expr) -> R<Reg> {
        if let ExprKind::Literal(Literal::Char(c)) = &e.kind {
            return self.small_int(*c as i32);
        }
        let r = self.emit_read(e)?;
        self.char_code(r)
    }

    fn emit_comparison(&mut self, op: BinOp, left: &Expr, right: &Expr) -> R<Reg> {
        if let Some((a, b)) = self.scalars(op, left, right)? {
            let dst = self.alloc()?;
            self.emit(match op {
                BinOp::Eq => Instr::Eq { dst, a, b },
                BinOp::Ne => Instr::Ne { dst, a, b },
                BinOp::Lt => Instr::Lt { dst, a, b },
                BinOp::Le => Instr::Le { dst, a, b },
                BinOp::Gt => Instr::Gt { dst, a, b },
                _ => Instr::Ge { dst, a, b },
            })?;
            return Ok(dst);
        }
        let (a, b) = self.operands(left, right)?;
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let (lt, rt) = (self.ty(left), self.ty(right));
            if let Some(t) = self.impl_for("PartialEq", rt.peel(), lt.peel(), "eq") {
                let a = self.coerce(a, &lt, &Ty::reference(false, lt.peel().clone()))?;
                let b = self.coerce(b, &rt, &Ty::reference(false, rt.peel().clone()))?;
                let f = self.load_fn(t.fid, t.env)?;
                let r = self.call_raw(f, &[a, b])?;
                if op == BinOp::Ne {
                    self.emit(Instr::Not { dst: r, a: r })?;
                }
                return Ok(r);
            }
        }
        self.helper(op_helper(op), &[a, b])
    }

    fn emit_cast(&mut self, e: &Expr, inner: &Expr, to: &Type) -> R<Reg> {
        let from = self.ty(inner);
        let to = match self.ty(e) {
            Ty::Unknown => self.written(to),
            t => t,
        };
        match (&from, &to) {
            (Ty::Int(_), Ty::Int(t)) => {
                let n = self.emit_num(e, *t)?;
                return self.reg(n);
            }
            (Ty::Int(f), Ty::F64 | Ty::F32) => {
                let n = self.emit_num(inner, *f)?;
                return self.int_to_float(n, to == Ty::F32);
            }
            (Ty::F32 | Ty::F64, Ty::Int(t)) => {
                let r = self.emit_f64(inner)?;
                return self.cast_float(r, *t);
            }
            (Ty::F64, Ty::F32) => {
                let r = self.emit_f64(inner)?;
                let dst = self.alloc()?;
                self.math(dst, crate::bytecode::MathFn::Fround, &[r])?;
                return Ok(dst);
            }
            (Ty::F32 | Ty::F64, Ty::F64 | Ty::F32) => return self.emit_f64(inner),
            (Ty::Char, Ty::Int(t)) => {
                let cp = self.code_point(inner)?;
                let n = Num {
                    reg: cp,
                    lo: 0,
                    hi: 0x10FFFF,
                };
                let n = self.cast_int(IntTy::U32, n, *t)?;
                return self.reg(n);
            }
            (Ty::Bool, Ty::Int(_)) => {
                let r = self.emit_bool(inner)?;
                let dst = self.alloc()?;
                self.emit(Instr::ToNum { dst, a: r })?;
                return Ok(dst);
            }
            // Only numbers change their form. `Box::new(x) as Box<dyn T>` and
            // casts of functions and references keep the value.
            (_, Ty::Ref(..) | Ty::Fn(..) | Ty::Dyn(..) | Ty::Std(..) | Ty::User(..) | Ty::Tuple(_)) => {
                return self.emit_expr(inner);
            }
            _ => {}
        }
        let v = self.emit_read(inner)?;
        let tname = self.string(&self.desc(&to))?;
        let r = match from.peel() {
            Ty::Int(_) => {
                let f = self.string("i")?;
                self.helper("cast", &[v, tname, f])?
            }
            Ty::F32 | Ty::F64 => {
                let f = self.string("f")?;
                self.helper("cast", &[v, tname, f])?
            }
            _ => self.helper("cast", &[v, tname])?,
        };
        Ok(r)
    }

    // ---- Assignment ----

    /// Find the place that `left` names. Its parts are evaluated once.
    pub(super) fn emit_place(&mut self, left: &Expr) -> R<Place> {
        match &left.kind {
            ExprKind::Path(p) => {
                if let Some(lv) = var_name(left).and_then(|x| self.lookup_local(x)) {
                    return Ok(Place::Local(lv));
                }
                let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                match self.syms.lookup_static_global(&self.scope.module, &raw) {
                    Some((_, slot)) => Ok(Place::Static(slot)),
                    None => Err(format!("Rust: assignment to undeclared variable `{}`", raw.join("::"))),
                }
            }
            ExprKind::Unary {
                op: UnOp::Deref,
                expr: ptr,
            } => {
                if let Some((items, key)) = self.element_of(ptr) {
                    return Ok(Place::Slot(items, key));
                }
                let r = self.emit_base(ptr, true)?;
                Ok(match self.ty(ptr) {
                    Ty::Std(n, _) if &*n == "Box" => Place::Prop(r, "v".into()),
                    t @ Ty::User(..) => Place::Deref(self.deref_users(r, &t, true, &|x| *x != t)?.map_or(r, |(r, _)| r)),
                    _ => Place::Deref(r),
                })
            }
            ExprKind::Field { receiver, field } => {
                let (obj, known) = self.field_owner(receiver, field, true)?;
                Ok(match known {
                    Some(_) => Place::Prop(obj, field.clone()),
                    None => Place::Field(obj, self.string(field)?),
                })
            }
            ExprKind::TupleIndex { receiver, index } => {
                let (obj, known) = self.field_owner(receiver, &index.to_string(), true)?;
                let idx = self.small_int(*index as i32)?;
                Ok(match known {
                    Some((Ty::Tuple(_), _)) => Place::Slot(self.prop(obj, "__items")?, idx),
                    Some(_) => Place::Slot(obj, idx),
                    None => Place::TupleIdx(obj, idx),
                })
            }
            ExprKind::Index { receiver, index } => {
                let mark = self.mark();
                let (obj, elem) = self.sequence(receiver, index, true)?;
                let obj = self.stable(obj, mark, index)?;
                if elem.is_some() {
                    let key = self.emit_num(index, IntTy::Usize)?;
                    let key = self.reg(key)?;
                    let items = self.check_bounds(obj, key)?;
                    return Ok(Place::Slot(items, key));
                }
                Ok(Place::Index(obj, self.emit_expr(index)?))
            }
            _ => Err(format!("Rust: invalid assignment target: {:?}", left.kind)),
        }
    }

    pub(super) fn load_place(&mut self, p: &Place, ty: &Ty) -> R<Reg> {
        let r = match p {
            Place::Local(lv) if !lv.boxed => return Ok(lv.reg),
            Place::Local(lv) => return self.load_local(lv),
            Place::Static(slot) => {
                let dst = self.alloc()?;
                self.emit(Instr::LoadGlobal { dst, idx: *slot })?;
                return Ok(dst);
            }
            Place::Deref(r) => {
                if ty.is_number() {
                    return self.number(*r, &Ty::reference(true, ty.clone()));
                }
                self.helper("rget", &[*r])?
            }
            Place::Prop(obj, name) => return self.prop(*obj, name),
            Place::Slot(obj, key) => {
                let dst = self.alloc()?;
                self.emit(Instr::GetIndex {
                    dst,
                    obj: *obj,
                    key: *key,
                })?;
                return Ok(dst);
            }
            Place::Field(obj, name) => self.helper("getField", &[*obj, *name])?,
            Place::TupleIdx(obj, idx) => self.helper("getTupleIdx", &[*obj, *idx])?,
            Place::Index(obj, idx) => self.emit_index(*obj, *idx, None)?,
        };
        self.plain(r, ty)
    }

    pub(super) fn store_place(&mut self, p: &Place, val: Reg) -> R<()> {
        match p {
            Place::Local(lv) => self.store_local(lv, val)?,
            Place::Static(slot) => {
                self.emit(Instr::StoreGlobal { idx: *slot, src: val })?;
            }
            Place::Deref(r) => {
                self.helper("rset", &[*r, val])?;
            }
            Place::Prop(obj, name) => self.set_prop(*obj, name, val)?,
            Place::Slot(obj, key) => {
                self.emit(Instr::SetIndex {
                    obj: *obj,
                    key: *key,
                    val,
                })?;
            }
            Place::Field(obj, name) => {
                self.helper("setField", &[*obj, *name, val])?;
            }
            Place::TupleIdx(obj, idx) => {
                self.helper("setTupleIdx", &[*obj, *idx, val])?;
            }
            Place::Index(obj, idx) => {
                self.emit_index(*obj, *idx, Some(val))?;
            }
        }
        Ok(())
    }

    fn emit_assign(&mut self, e: &Expr, op: Option<BinOp>, left: &Expr, right: &Expr) -> R<()> {
        let ty = self.ty(left);
        let Some(op) = op else {
            if let ExprKind::Path(p) = &left.kind {
                if p.last_ident() == "_" && var_name(left).is_some() {
                    self.emit_read(right)?;
                    return Ok(());
                }
            }
            let val = self.emit_as(right, &ty)?;
            if let (ExprKind::Index { .. }, Some(t)) = (&left.kind, self.index_mut_target(left)) {
                let r = self.emit_user_index(left, &t)?;
                self.helper("rset", &[r, val])?;
                return Ok(());
            }
            let place = self.emit_place(left)?;
            if self.moves(&ty) {
                let old = self.load_place(&place, &ty)?;
                self.drop_now(old, &ty)?;
            }
            return self.store_place(&place, val);
        };
        if let Some(t) = self.target(e) {
            if self.u.table.fns[t.fid].item.name.ends_with("_assign") {
                let r = self.emit_mut_ref(left)?;
                self.call_target(&t, Some(r), &[right])?;
                return Ok(());
            }
        }
        if op == BinOp::Add && self.emit_entry_add(left, right, &ty)? {
            return Ok(());
        }
        // The right side of an assignment on numbers is evaluated first.
        let kind = ty.clone();
        match &kind {
            Ty::Int(t) => {
                let rt = match op {
                    BinOp::Shl | BinOp::Shr => self.ty(right).int().unwrap_or(*t),
                    _ => *t,
                };
                let mark = self.mark();
                let mut b = self.emit_num(right, rt)?;
                if b.value().is_none() {
                    b.reg = self.stable(b.reg, mark, left)?;
                }
                let place = self.emit_place(left)?;
                let cur = self.load_place(&place, &ty)?;
                let (lo, hi) = match &place {
                    Place::Local(lv) => lv.range.unwrap_or((t.min(), t.max())),
                    _ => (t.min(), t.max()),
                };
                let n = self.emit_int(op, *t, Num { reg: cur, lo, hi }, b)?;
                let val = self.reg(n)?;
                self.store_place(&place, val)
            }
            Ty::F32 | Ty::F64 => {
                let mark = self.mark();
                let b = self.emit_f64(right)?;
                let b = self.stable(b, mark, left)?;
                let place = self.emit_place(left)?;
                let cur = self.load_place(&place, &ty)?;
                let val = self.emit_float(op, ty == Ty::F32, cur, b)?;
                self.store_place(&place, val)
            }
            Ty::Bool => {
                let b = self.emit_bool(right)?;
                let place = self.emit_place(left)?;
                let cur = self.load_place(&place, &ty)?;
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: cur })?;
                let val = self.bool_op(op, dst, b)?;
                self.store_place(&place, val)
            }
            _ => {
                let place = self.emit_place(left)?;
                let rhs = self.emit_expr(right)?;
                let cur = self.load_place(&place, &ty)?;
                let val = self.helper(op_helper(op), &[cur, rhs])?;
                self.store_place(&place, val)
            }
        }
    }

    /// `(a, b) = (b, a)`
    /// The user's `index_mut` for `left`, when its receiver has one.
    fn index_mut_target(&self, left: &Expr) -> Option<super::infer::Target> {
        let t = self.target(left)?;
        let table = self.u.table;
        let i = &table.impls[table.fns[t.fid].impl_id?];
        let ids = table.impls_of.get(&super::types::head(&i.self_ty))?;
        let by = i.trait_ref.as_ref().map(|(_, a)| a);
        let fid = ids.iter().find_map(|&id| {
            let m = &table.impls[id];
            matches!(&m.trait_ref, Some((n, a)) if &**n == "IndexMut" && Some(a) == by).then(|| m.fns.get("index_mut").copied())?
        })?;
        Some(super::infer::Target { fid, env: t.env })
    }

    fn emit_user_index(&mut self, left: &Expr, t: &super::infer::Target) -> R<Reg> {
        let ExprKind::Index { receiver, index } = &left.kind else {
            unreachable!()
        };
        let r = self.emit_base(receiver, true)?;
        let r = self.object(r, &self.ty(receiver))?;
        self.call_target(t, Some(r), &[index])
    }

    // ---- Calls ----

    // A computed default must still run after entry(), and a computed
    // increment after or_insert(). Restrict fusion to literal operands so
    // even user-defined methods retain their argument evaluation order.
    fn emit_entry_operands(&mut self, receiver: &Expr, method: &str, types: &[Type], args: &[Expr]) -> R<Option<[Reg; 3]>> {
        let (ExprKind::MethodCall { receiver: map, args: key, .. }, [], true) =
            (&receiver.kind, types, is_entry_or(receiver, method, args))
        else {
            return Ok(None);
        };
        Ok(Some([
            self.emit_receiver(map, "entry")?,
            self.emit_expr(&key[0])?,
            self.emit_expr(&args[0])?,
        ]))
    }

    /// `*map.entry(key).or_insert(0) += 1`
    fn emit_entry_add(&mut self, left: &Expr, right: &Expr, ty: &Ty) -> R<bool> {
        let ExprKind::Unary {
            op: UnOp::Deref,
            expr: ptr,
        } = &left.kind
        else {
            return Ok(false);
        };
        let ExprKind::MethodCall {
            receiver,
            method,
            type_args,
            args,
        } = &ptr.kind
        else {
            return Ok(false);
        };
        if !ty.is_number() || self.ty(right) != *ty || !is_entry_or(receiver, method, args) {
            return Ok(false);
        }
        // The right side of an assignment to a number is evaluated first.
        let mark = self.mark();
        let rhs = self.emit_expr(right)?;
        let rhs = self.stable(rhs, mark, left)?;
        let Some([map, key, value]) = self.emit_entry_operands(receiver, method, type_args, args)? else {
            return Err("Rust: expected a map entry".into());
        };
        let max = match ty {
            Ty::Int(t) => self.int(t.max().min(MAX_SAFE))?,
            _ => self.float(f64::INFINITY)?,
        };
        let name = self.string(&self.desc(ty))?;
        self.helper("addEntryOrInsert", &[map, key, value, rhs, max, name])?;
        Ok(true)
    }

    /// Evaluate arguments, converted to the parameter types when these are known.
    fn emit_args(&mut self, args: &[Expr], params: Option<&[Ty]>) -> R<Vec<Reg>> {
        let mut regs = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            regs.push(match params.and_then(|p| p.get(i)) {
                Some(t) => self.emit_as(a, t)?,
                None => self.emit_expr(a)?,
            });
        }
        Ok(regs)
    }

    pub(super) fn enum_tuple(&mut self, owner: &str, variant: &str, items: &[Reg]) -> R<Reg> {
        let data = self.js_array(items)?;
        let vals = [self.int(2)?, self.string(owner)?, self.string(variant)?, self.int(1)?, data];
        self.js_object(&["__rs", "__enum", "__var", "__kind", "__data"], &vals)
    }

    /// A call that several impls of a trait fit is an error.
    fn check_clear(&self, e: &Expr, name: &str) -> R<()> {
        match self.types.unclear(e) {
            Some(tr) => Err(format!(
                "Rust: ZIPP cannot tell which `impl {tr}<..>` a call of `{name}` means; add a type annotation"
            )),
            None => Ok(()),
        }
    }

    fn emit_call(&mut self, callee: &Expr, args: &[Expr], ty: &Ty, hint: Option<&str>) -> R<Reg> {
        let refs: Vec<&Expr> = args.iter().collect();
        if let Some(r) = self.emit_serde_call(callee, args)? {
            return Ok(r);
        }
        if let Some(t) = self.target(callee) {
            return self.call_target(&t, None, &refs);
        }
        if let (ExprKind::Path(p), true) = (&callee.kind, self.tracks()) {
            self.note_once(p.last_ident(), args);
        }
        if let ExprKind::Path(_) | ExprKind::QualifiedPath { .. } = &callee.kind {
            self.check_clear(callee, "this function")?;
        }
        let callee_ty = self.ty(callee);
        let path = match &callee.kind {
            ExprKind::Path(p) => p.clone(),
            ExprKind::QualifiedPath { ty, item, .. } => pair_path(self.owner_name(ty), item, callee),
            // `(get_fn())(args)` or `(obj.cb)(args)`
            _ => return self.call_value(callee, &callee_ty, args, ty),
        };
        let raw: Vec<String> = path.segments.iter().map(|s| s.ident.clone()).collect();
        // Local variable holding a closure or fn pointer
        if raw.len() == 1 && !path.leading_colon {
            if let Some(lv) = self.lookup_local(&raw[0]) {
                if let Some(fid) = lv.fid {
                    let t = super::infer::Target {
                        fid,
                        env: Rc::from([]),
                    };
                    return self.call_target(&t, None, &refs);
                }
                return self.call_value(callee, &callee_ty, args, ty);
            }
        }
        if let Some((q, _)) = self.syms.lookup_fn_global(&self.scope.module, &raw) {
            let t = super::infer::Target {
                fid: self.u.table.fn_by_name[&q],
                env: Rc::from([]),
            };
            return self.call_target(&t, None, &refs);
        }
        if self.syms.lookup_static_global(&self.scope.module, &raw).is_some() {
            return self.call_value(callee, &callee_ty, args, ty);
        }
        // Constructors: `Some(x)`, `Pair(1, 2)`, `MyEnum::Variant(a, b)`
        let resolved = self.known_segments(&raw);
        let last = resolved.last().map(|s| s.as_str()).unwrap_or("");
        let params: Option<Vec<Ty>> = match &callee_ty {
            Ty::Fn(p, _) => Some(p.to_vec()),
            _ => None,
        };
        if resolved.len() == 1 && matches!(last, "Some" | "Ok" | "Err") {
            let arg = match args.first() {
                Some(a) => self.emit_expr_with_hint(a, None)?,
                None => self.undefined()?,
            };
            let owner = if last == "Some" { "Option" } else { "Result" };
            return self.enum_tuple(owner, last, &[arg]);
        }
        if let Some(info) = self.struct_info(&resolved).filter(|i| i.is_tuple) {
            let sname = self.string(&info.name)?;
            let regs = self.emit_args(args, params.as_deref())?;
            let arr = self.js_array(&regs)?;
            return self.helper("mkTupleStruct", &[sname, arr]);
        }
        if let Some((en, vn, VariantKind::Tuple)) = self.syms.lookup_enum_variant(&self.scope.module, &resolved) {
            let regs = self.emit_args(args, params.as_deref())?;
            return self.enum_tuple(&en, &vn, &regs);
        }
        if let ([arg], "drop" | "forget") = (args, last) {
            if resolved.len() == 1 && last == "drop" || resolved.len() > 1 && resolved[resolved.len() - 2] == "mem" {
                let v = self.emit_expr(arg)?;
                if last == "drop" {
                    let t = self.ty(arg);
                    self.drop_now(v, &t)?;
                }
                return self.undefined();
            }
        }
        if let Some(r) = self.emit_std_new(&resolved, args, params.as_deref(), ty)? {
            return Ok(r);
        }
        if let ("from", [x]) = (last, args) {
            if let Some(t) = self.impl_for("From", &self.ty(x), ty, "from") {
                return self.call_target(&t, None, &refs);
            }
            if matches!(&resolved[..], [tr, _] if tr == "From") && !ty.is_open() {
                if let Some(r) = self.emit_owned(x, ty)? {
                    return Ok(r);
                }
                let (to, from) = (self.string(&self.desc(ty))?, self.string(&self.desc(&self.ty(x)))?);
                let f = self.helper("intoFn", &[to, from])?;
                let x = self.emit_expr(x)?;
                let list = self.js_array(&[x])?;
                return self.helper("callFn", &[f, list]);
            }
        }
        let made = match (last, args) {
            ("try_from", [x]) => self.emit_to_array(x, ty)?,
            ("from", [x]) => self.emit_owned(x, ty)?,
            ("from_fn", [f]) => self.emit_array_from(f, ty)?,
            ("default", []) => self.emit_array_default(ty)?,
            _ => None,
        };
        if let Some(r) = made {
            return Ok(r);
        }
        // Associated function / stdlib module call (`String::from`, `Vec::new`, `Point::new`, `fs::read_to_string`, `Router::new`, ...)
        let type_args = match self.json_type_args(&resolved, args, ty) {
            Some(list) => list,
            None => self.assoc_type_args(&path, last, args, ty, hint),
        };
        let p_arr = self.segment_list(&resolved)?;
        let regs = self.emit_args(args, None)?;
        let a_arr = self.js_array(&regs)?;
        let r = if type_args.is_empty() {
            self.helper("callAssoc", &[p_arr, a_arr])?
        } else {
            let t_arr = self.segment_list(&type_args)?;
            self.helper("callAssoc", &[p_arr, a_arr, t_arr])?
        };
        self.plain(r, ty)
    }

    /// Call a function value.
    fn call_value(&mut self, callee: &Expr, callee_ty: &Ty, args: &[Expr], ret: &Ty) -> R<Reg> {
        let mark = self.mark();
        let f = self.emit_read(callee)?;
        let is_fn = |_: &Self, t: &Ty| matches!(t, Ty::Fn(..));
        if let Some((f, Ty::Fn(params, _))) = self.autoderef(f, callee_ty, &is_fn)? {
            let own = self.alloc()?;
            self.emit(Instr::Move { dst: own, src: f })?;
            let regs = self.emit_args(args, Some(&params))?;
            let miss = self.unless_type(own, "function")?;
            self.cold(vec![miss], "deref", vec![super::num::ColdArg::Reg(own)], own);
            let r = self.call_raw(own, &regs)?;
            return self.plain(r, ret);
        }
        let f = self.own(callee, f, mark)?;
        let arr = self.emit_list(args)?;
        let r = self.helper("callFn", &[f, arr])?;
        self.plain(r, ret)
    }

    /// The type that a function of `serde_json`, or a constructor of a JSON
    /// response, reads or writes.
    fn json_type_args(&self, resolved: &[String], args: &[Expr], ty: &Ty) -> Option<Vec<String>> {
        let last = resolved.last()?.as_str();
        let owner = resolved.len().checked_sub(2).map_or("", |i| resolved[i].as_str());
        let written = |i: usize| args.get(i).map(|a| self.json_type(&self.ty(a)));
        let t = match (owner, last) {
            ("serde_json", "from_str" | "from_slice" | "from_reader" | "from_value") => match ty {
                Ty::Std(n, a) if &**n == "Result" => a.first().map(|t| self.json_type(t)),
                _ => None,
            },
            ("serde_json", "to_writer" | "to_writer_pretty") => written(1),
            ("serde_json", _) | ("Response" | "Value", _) | (_, "Json") => written(0),
            _ => None,
        };
        t.filter(|t| !t.is_empty()).map(|t| vec![t])
    }

    /// Type arguments for a runtime function, `[0]` being the type its result
    /// depends on.
    fn assoc_type_args(&self, path: &Path, last: &str, args: &[Expr], ty: &Ty, hint: Option<&str>) -> Vec<String> {
        let written = path.segments.iter().rev().find(|s| !s.type_args.is_empty());
        let written: Vec<String> = match written {
            Some(s) => s
                .type_args
                .iter()
                .map(|t| match self.written(t) {
                    Ty::Unknown => self.syms.type_desc_resolved(&self.scope.module, t),
                    t => self.desc(&t),
                })
                .collect(),
            None => Vec::new(),
        };
        let parent = path.segments.len().checked_sub(2).map_or("", |i| path.segments[i].ident.as_str());
        let own = |t: &Ty| {
            let d = self.desc(t);
            (!d.is_empty() && !matches!(t, Ty::Unknown)).then_some(d)
        };
        match (parent, last) {
            (_, "default" | "take") => own(ty).or_else(|| hint.map(str::to_owned)).into_iter().collect(),
            // `f64::max(a, b)`: a method with its receiver as an argument.
            _ if !args.is_empty() && written.is_empty() && self.method_result(last, ty, None).is_some() => {
                self.method_result(last, ty, None).into_iter().collect()
            }
            (_, "from_str" | "from_value" | "from_slice" | "decode" | "query_as" | "query_scalar") if written.is_empty() => {
                hint.map(str::to_owned).into_iter().collect()
            }
            _ => written,
        }
    }

    /// Descriptor of the type that decides what a method does, given the type
    /// of the whole call.
    fn method_result(&self, method: &str, ty: &Ty, hint: Option<&str>) -> Option<String> {
        let part = match method {
            "parse" | "try_into" | "json" => match ty {
                Ty::Std(n, a) if matches!(&**n, "Result" | "Option") => a.first().cloned(),
                _ => None,
            },
            "or_default" | "get_or_insert_default" => match ty {
                Ty::Ref(_, t) => Some((**t).clone()),
                _ => None,
            },
            "collect" | "sum" | "product" | "into" | "unwrap_or_default" | "take" | "join" | "concat" | "unzip"
            | "partition" | "max" | "min" | "try_fold" | "replace_with" => Some(ty.clone()),
            _ => return None,
        };
        if let ("json", Some(t)) = (method, &part) {
            self.u.note_json(t);
        }
        let known = part.filter(|t| !matches!(t, Ty::Unknown)).map(|t| self.desc(&t)).filter(|d| !d.is_empty());
        known.or_else(|| hint.map(str::to_owned))
    }

    /// Evaluate the receiver of a method the runtime looks up. A method that
    /// replaces its receiver gets a reference to the place.
    pub(super) fn emit_receiver(&mut self, receiver: &Expr, method: &str) -> R<Reg> {
        let ty = self.ty(receiver);
        if changes_slice(method) && self.is_range_index(receiver) {
            return self.emit_mut_ref(receiver);
        }
        if self.moves(&ty) && consumes(&ty, method) {
            return self.emit_expr(receiver);
        }
        if (is_place_expr(receiver) || matches!(ty, Ty::Ref(..)))
            && self.needs_copy(ty.peel())
            && consumes(ty.peel(), method)
        {
            // The method uses up a copy.
            let mut r = self.emit_read(receiver)?;
            if matches!(ty, Ty::Ref(..)) {
                r = self.helper("deref", &[r])?;
            }
            return self.copy_value(r);
        }
        let known = match &ty {
            Ty::Std(n, _) => &**n == "Option" && changes_option(method),
            Ty::Unknown | Ty::Param(_) | Ty::Proj(..) => {
                matches!(method, "take" | "replace" | "get_or_insert" | "get_or_insert_with")
                    || self.syms.mut_self_methods.contains(method)
            }
            Ty::User(..) => self.syms.mut_self_methods.contains(method) && !self.is_place(&ty),
            _ => false,
        };
        if known && is_place_expr(receiver) {
            let is_var = var_name(receiver).and_then(|x| self.lookup_local(x));
            if is_var.map_or(true, |lv| lv.boxed) {
                return self.emit_mut_ref(receiver);
            }
        }
        self.emit_base(receiver, changes(method))
    }

    /// `v[a..b]`, which reads as a copy of the elements.
    pub(super) fn is_range_index(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Index { index, .. } => {
                matches!(index.kind, ExprKind::Range { .. })
                    || self.ty(index).peel().std_name().is_some_and(|n| n.starts_with("Range"))
            }
            _ => false,
        }
    }

    /// Evaluate the receiver of a known method down to its `self`.
    fn emit_self(&mut self, receiver: &Expr, kind: SelfKind, self_ty: &Ty) -> R<Option<Reg>> {
        let want = self_ty.peel().clone();
        let ty = self.ty(receiver);
        let same = |_: &Self, t: &Ty| same_kind(t, &want);
        if kind == SelfKind::Mut && !self.is_place(&want) {
            // The method can replace the whole value.
            if same(self, &ty) {
                return self.emit_mut_ref(receiver).map(Some);
            }
            let r = self.emit_base(receiver, true)?;
            return Ok(match &ty {
                Ty::Ref(true, t) if same(self, t) => Some(r),
                _ => Some(self.inner_place(r, &ty, &|t| same_kind(t, &want))?),
            });
        }
        if kind == SelfKind::Mut && self.is_range_index(receiver) {
            return self.emit_mut_ref(receiver).map(Some);
        }
        let r = if kind == SelfKind::Value && self.moves(&ty) {
            self.emit_expr(receiver)?
        } else {
            self.emit_base(receiver, kind == SelfKind::Mut)?
        };
        let Some((r, t)) = self.autoderef_by(r, &ty, kind == SelfKind::Mut, &same)? else {
            return Ok(None);
        };
        if kind == SelfKind::Value {
            let place = is_place_expr(receiver) || !same(self, &ty);
            if place && self.needs_copy(&t) {
                return self.copy_value(r).map(Some);
            }
        }
        Ok(Some(r))
    }

    fn emit_method_call(
        &mut self,
        e: &Expr,
        receiver: &Expr,
        method: &str,
        type_args: &[Type],
        args: &[Expr],
        hint: Option<&str>,
    ) -> R<Reg> {
        if let Some(r) = self.emit_serde_method(receiver, method, args)? {
            return Ok(r);
        }
        if let Some(t) = self.target(e) {
            let def = &self.u.table.fns[t.fid];
            let self_ty = self.target_params(&t).first().cloned();
            if let Some(self_ty) = self_ty.filter(|_| def.self_kind != SelfKind::None) {
                let known = !matches!(self_ty.peel(), Ty::Param(_) | Ty::Unknown | Ty::Proj(..));
                if known {
                    if let Some(r) = self.emit_self(receiver, def.self_kind, &self_ty)? {
                        let refs: Vec<&Expr> = args.iter().collect();
                        return self.call_target(&t, Some(r), &refs);
                    }
                }
            }
        }
        self.check_clear(e, method)?;
        if let ("into", []) = (method, args) {
            if let Some(t) = self.impl_for("From", &self.ty(receiver), &self.ty(e), "from") {
                return self.call_target(&t, None, &[receiver]);
            }
        }
        if let Some(r) = self.emit_dyn_call(receiver, method, args)? {
            return Ok(r);
        }
        if let Some(r) = self.emit_consumer(e, receiver, method, args)? {
            return Ok(r);
        }
        if let Some(operands) = self.emit_entry_operands(receiver, method, type_args, args)? {
            return self.helper("entryOrInsert", &operands);
        }
        self.note_once(method, args);
        if let (Some(to), Ty::Char | Ty::Int(IntTy::U8)) = (method.strip_prefix("make_"), self.ty(receiver).peel()) {
            return self.emit_ascii_case(receiver, to);
        }
        if let ExprKind::MethodCall {
            receiver: base,
            method: inner,
            args: inner_args,
            type_args: inner_types,
        } = &receiver.kind
        {
            if inner == "pop_front" && method == "unwrap"
                && inner_args.is_empty() && args.is_empty()
                && type_args.is_empty() && inner_types.is_empty()
            {
                let recv = self.emit_receiver(base, inner)?;
                return self.emit_buffer_op(recv, BufferOp::PopFrontUnwrap);
            }
        }
        let recv_ty = self.ty(receiver);
        if method == "into" && args.is_empty() && *recv_ty.peel() == Ty::Str && self.ty(e) == Ty::string() {
            return self.emit_string_of(receiver, &recv_ty);
        }
        let made = match (method, args) {
            ("try_into", []) => self.emit_to_array(receiver, &self.ty(e))?,
            ("into" | "into_boxed_slice" | "into_boxed_str", []) => self.emit_owned(receiver, &self.ty(e))?,
            _ => None,
        };
        if let Some(r) = made {
            return Ok(r);
        }
        if let Some(r) = self.emit_std_method(receiver, &recv_ty, method, args, &self.ty(e))? {
            return Ok(r);
        }
        let mark = self.mark();
        // What the context wants decides what the receiver holds.
        let through = matches!(
            method,
            "unwrap" | "expect" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default" | "ok" | "map_err" | "or_else"
                | "context" | "with_context" | "await"
        );
        let target = self.emit_deref_target(receiver, &recv_ty, method)?;
        let (recv, recv_ty) = match (target, hint) {
            (Some(found), _) => found,
            (_, Some(_)) if through && matches!(recv_ty.peel(), Ty::Unknown) => {
                (self.emit_expr_with_hint(receiver, hint)?, recv_ty)
            }
            _ => (self.emit_receiver(receiver, method)?, recv_ty),
        };
        let recv = match args.first() {
            Some(a) => self.stable(recv, mark, a)?,
            None => recv,
        };
        // Pass scalar arguments straight to the common collection helpers.
        // Each helper checks the receiver tag, then falls back to callMethod
        // with the original receiver (including any mutable place).
        if type_args.is_empty() {
            match (method, args) {
                ("len", []) => return self.emit_buffer_op(recv, BufferOp::Len),
                ("pop_front" | "unwrap", []) => return self.helper(method, &[recv]),
                ("push" | "push_back", [arg]) => {
                    let val = self.emit_expr(arg)?;
                    let op = if method == "push" { BufferOp::Push(val) } else { BufferOp::PushBack(val) };
                    return self.emit_buffer_op(recv, op);
                }
                ("entry" | "or_insert" | "get", [arg]) => {
                    let value = self.emit_expr(arg)?;
                    return self.helper(method, &[recv, value]);
                }
                ("insert", [key, value]) => {
                    let key = self.emit_expr(key)?;
                    let value = self.emit_expr(value)?;
                    return self.helper(method, &[recv, key, value]);
                }
                _ => {}
            }
        }
        let mname = self.string(method)?;
        let a_arr = self.emit_list(args)?;
        if matches!(method, "clear" | "truncate" | "retain" | "retain_mut") && self.moves(recv_ty.peel()) {
            // The elements that go away are not returned to anyone.
            let desc = self.string(&self.u.table.owned_desc(recv_ty.peel()))?;
            return self.helper("dropGone", &[recv, mname, a_arr, desc]);
        }
        let mut call = vec![recv, mname, a_arr];
        let ty = self.ty(e);
        let types = self.method_type_args(method, type_args, args, &recv_ty, &ty, hint);
        let number = match recv_ty.peel() {
            t if t.is_number() => Some(self.desc(t)),
            _ => None,
        };
        if !types.is_empty() || number.is_some() {
            call.push(if types.is_empty() {
                self.undefined()?
            } else {
                self.segment_list(&types)?
            });
        }
        if let Some(n) = number {
            call.push(self.string(&n)?);
        }
        self.helper("callMethod", &call)
    }

    /// The value that a type of the program dereferences to, for a method that
    /// the type itself does not have.
    fn emit_deref_target(&mut self, receiver: &Expr, ty: &Ty, method: &str) -> R<Option<(Reg, Ty)>> {
        // Methods that a type can have without an `impl` that names them.
        let derived = matches!(
            method,
            "clone" | "clone_from" | "to_owned" | "into" | "try_into" | "eq" | "ne" | "cmp" | "partial_cmp" | "lt" | "le"
                | "gt" | "ge" | "max" | "min" | "clamp" | "hash" | "fmt" | "borrow" | "borrow_mut" | "type_id"
        );
        let mut t = ty.clone();
        while !matches!(t, Ty::User(..)) {
            match self.deref_ty(&t) {
                Some(n) => t = n,
                None => return Ok(None),
            }
        }
        let table = self.u.table;
        let own = table.impls_of.get(&super::types::head(&t)).into_iter().flatten().any(|&i| {
            matches!(&table.impls[i].trait_ref, Some((n, _)) if &**n == "Iterator" || &**n == "Display" && method == "to_string")
        });
        if derived || own || self.deref_ty(&t).is_none() {
            return Ok(None);
        }
        let writes = changes(method);
        let r = self.emit_base(receiver, writes)?;
        self.deref_users(r, ty, writes, &|_| false)
    }

    /// `c.make_ascii_uppercase()` as `c = c.to_ascii_uppercase()`.
    fn emit_ascii_case(&mut self, receiver: &Expr, to: &str) -> R<Reg> {
        let ty = self.ty(receiver);
        let place = match &ty {
            Ty::Ref(..) => Place::Deref(self.emit_read(receiver)?),
            _ => self.emit_place(receiver)?,
        };
        let cur = self.load_place(&place, ty.peel())?;
        let name = self.string(&format!("to_{to}"))?;
        let none = self.js_array(&[])?;
        let types = self.undefined()?;
        let number = self.string(&self.desc(&ty))?;
        let made = self.helper("callMethod", &[cur, name, none, types, number])?;
        self.store_place(&place, made)?;
        self.undefined()
    }

    fn method_type_args(
        &self,
        method: &str,
        written: &[Type],
        args: &[Expr],
        recv: &Ty,
        ty: &Ty,
        hint: Option<&str>,
    ) -> Vec<String> {
        if let Some(types) = self.serde_types(method, args, recv, ty) {
            return types;
        }
        // Builders of `Debug` output format their arguments by type.
        if matches!(method, "field" | "entry" | "entries" | "key" | "value")
            && !matches!(recv.peel(), Ty::User(..))
            && !recv.peel().std_name().is_some_and(|n| n.ends_with("Map"))
        {
            return args.iter().map(|a| self.desc(&self.ty(a))).collect();
        }
        if let Some(t) = self.method_result(method, ty, hint.filter(|_| written.is_empty())) {
            return vec![t];
        }
        if let ("json", [body]) = (method, args) {
            return vec![self.json_type(&self.ty(body))];
        }
        if written.is_empty() {
            return match method {
                "fetch_one" | "fetch_optional" | "fetch_all" | "json" | "get" | "try_get" | "deserialize" | "gen"
                | "random" => hint.map(str::to_owned).into_iter().collect(),
                _ => Vec::new(),
            };
        }
        written
            .iter()
            .map(|t| match self.written(t) {
                Ty::Unknown => self.syms.type_desc_resolved(&self.scope.module, t),
                t => self.desc(&t),
            })
            .collect()
    }

    // ---- Control flow ----

    pub(super) fn emit_condition(&mut self, expr: &Expr, fails: &mut Vec<usize>) -> R<()> {
        // In branch position && and || need no intermediate bool.
        if let ExprKind::Binary { op, left, right } = &expr.kind {
            match op {
                BinOp::And => {
                    self.emit_condition(left, fails)?;
                    return self.emit_condition(right, fails);
                }
                BinOp::Or => {
                    let mut no = Vec::new();
                    self.emit_condition(left, &mut no)?;
                    let yes = self.jump()?;
                    for j in no {
                        self.patch(j, self.here())?;
                    }
                    self.emit_condition(right, fails)?;
                    return self.patch(yes, self.here());
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    self.push_frame(true);
                    let pair = self.scalars(*op, left, right)?;
                    self.pop_frame()?;
                    if let Some((a, b)) = pair {
                        let target = 0;
                        fails.push(self.emit(match op {
                            BinOp::Lt => Instr::JumpIfNotLt { a, b, target },
                            BinOp::Le => Instr::JumpIfNotLe { a, b, target },
                            BinOp::Gt => Instr::JumpIfNotLt { a: b, b: a, target },
                            _ => Instr::JumpIfNotLe { a: b, b: a, target },
                        })?);
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        self.push_frame(true);
        let c = self.emit_bool(expr)?;
        self.pop_frame()?;
        fails.push(self.jump_if_false(c)?);
        Ok(())
    }

    /// `scope` is the only code that uses the variables of the condition.
    fn emit_if_cond(&mut self, cond: &IfCond, scope: Option<Scope>, fails: &mut Fails) -> R<()> {
        let mut jumps = Vec::new();
        match cond {
            IfCond::Expr(e) => {
                let mark = self.mark();
                self.emit_condition(e, &mut jumps)?;
                self.release(mark);
                let owned = self.owned_now();
                self.add_fails(fails, jumps, owned);
                Ok(())
            }
            IfCond::Let { pat, expr } => {
                if self.emit_let_some(pat, expr, scope, &mut jumps)? {
                    let owned = self.owned_now();
                    self.add_fails(fails, jumps, owned);
                    return Ok(());
                }
                let v = self.emit_read(expr)?;
                let ty = self.ty(expr);
                let owned = self.owned_now();
                self.emit_pat_match(pat, v, &ty, &mut jumps)?;
                self.add_fails(fails, jumps, owned);
                self.settle_moves(Some((expr, v)))
            }
            IfCond::Chain(cs) => {
                for c in cs {
                    self.emit_if_cond(c, None, fails)?;
                }
                Ok(())
            }
        }
    }

    fn emit_if(&mut self, cond: &IfCond, then_block: &Block, else_branch: Option<&Expr>) -> R<Reg> {
        let dst = if else_branch.is_some() {
            self.alloc()?
        } else {
            self.undefined()?
        };
        let mark = self.mark();
        self.push_scope();
        let mut fails = Fails::default();
        self.emit_if_cond(cond, Some(Scope::Block(then_block)), &mut fails)?;
        let then_val = self.emit_block_value(then_block, None)?;
        if else_branch.is_some() {
            let src = match then_val {
                Some(r) => r,
                None => self.undefined()?,
            };
            self.emit(Instr::Move { dst, src })?;
        }
        self.pop_scope()?;
        self.release(mark);
        let Some(eb) = else_branch else {
            self.land(fails, true)?;
            return Ok(dst);
        };
        let j_end = self.jump()?;
        self.land(fails, false)?;
        let ev = self.emit_expr(eb)?;
        self.emit(Instr::Move { dst, src: ev })?;
        self.release(mark);
        self.patch(j_end, self.here())?;
        Ok(dst)
    }

    pub(super) fn emit_match(&mut self, scrutinee: &Expr, arms: &[MatchArm], hint: Option<&str>) -> R<Reg> {
        if let Some(r) = self.emit_match_opt(scrutinee, arms, hint)? {
            return Ok(r);
        }
        let dst = self.undefined()?;
        let mark = self.mark();
        // A match that unwraps `Ok(v)` or `Some(v)` passes the hint on, as in
        // `let rows: Vec<Row> = match query.fetch_all(..).await { Ok(r) => r, .. }`.
        let unwraps = arms.iter().any(|a| {
            matches!(&a.pat.kind, PatKind::TupleStruct { path, .. } if matches!(path.last_ident(), "Ok" | "Some"))
        });
        let ty = self.ty(scrutinee);
        self.push_frame(true);
        let val = match (&scrutinee.kind, hint) {
            (ExprKind::Tuple(elems), _) if !elems.is_empty() && !self.moves(&ty) && arms.iter().all(|a| takes_tuple(&a.pat, elems.len())) => {
                // The tuple itself is never seen.
                let mut regs = Vec::with_capacity(elems.len());
                for e in elems {
                    regs.push(self.emit_expr(e)?);
                }
                let val = self.undefined()?;
                self.split.insert(val, regs);
                val
            }
            (_, Some(h)) if unwraps && matches!(ty, Ty::Unknown) => self.emit_expr_with_hint(scrutinee, Some(h))?,
            _ => self.emit_read(scrutinee)?,
        };
        let val = if self.split.contains_key(&val) { val } else { self.match_value(val, mark, &ty, arms)? };
        let mut end_jumps = Vec::with_capacity(arms.len());
        let arm_mark = self.mark();
        for arm in arms {
            self.push_scope();
            let mut fails = Vec::new();
            self.emit_pat_match(&arm.pat, val, &ty, &mut fails)?;
            if let Some(guard) = &arm.guard {
                self.emit_condition(guard, &mut fails)?;
            }
            self.settle_moves(Some((scrutinee, val)))?;
            let body_val = self.emit_expr_with_hint(&arm.body, hint)?;
            self.emit(Instr::Move { dst, src: body_val })?;
            self.pop_scope()?;
            self.release(arm_mark);
            end_jumps.push(self.jump()?);
            let next_pc = self.here();
            for fj in fails {
                self.patch(fj, next_pc)?;
            }
        }
        let end_pc = self.here();
        for ej in end_jumps {
            self.patch(ej, end_pc)?;
        }
        self.pop_frame()?;
        self.tags.remove(&val);
        self.split.remove(&val);
        self.release(mark);
        Ok(dst)
    }

    pub(super) fn enter_loop(&mut self, label: Option<String>, result_reg: Option<Reg>) {
        self.loops.push(LoopCtx {
            label,
            result_reg,
            breaks: Vec::new(),
            continues: Vec::new(),
            depth: self.frame_depth(),
        });
    }

    pub(super) fn leave_loop(&mut self, end_pc: u32, next_pc: u32) -> R<()> {
        let ctx = self.loops.pop().unwrap();
        for b in ctx.breaks {
            self.patch(b, end_pc)?;
        }
        for c in ctx.continues {
            self.patch(c, next_pc)?;
        }
        Ok(())
    }

    fn emit_loop(&mut self, label: Option<String>, body: &Block) -> R<Reg> {
        let result_reg = self.undefined()?;
        let mark = self.mark();
        let head_pc = self.here();
        self.enter_loop(label, Some(result_reg));
        self.emit_block_value(body, None)?;
        self.emit(Instr::Jump { target: head_pc })?;
        self.leave_loop(self.here(), head_pc)?;
        self.release(mark);
        Ok(result_reg)
    }

    fn emit_while(&mut self, label: Option<String>, cond: &IfCond, body: &Block) -> R<Reg> {
        let mark = self.mark();
        let head_pc = self.here();
        self.enter_loop(label, None);
        self.push_scope();
        let mut fails = Fails::default();
        self.emit_if_cond(cond, Some(Scope::Block(body)), &mut fails)?;
        self.emit_block_value(body, None)?;
        self.pop_scope()?;
        self.emit(Instr::Jump { target: head_pc })?;
        self.land(fails, false)?;
        self.leave_loop(self.here(), head_pc)?;
        self.release(mark);
        self.undefined()
    }

    fn emit_for(&mut self, label: Option<String>, pat: &Pat, iter: &Expr, body: &Block) -> R<Reg> {
        let mark = self.mark();
        let chain = self.chain_of(iter, pat);
        self.emit_chain(&chain, label, &mut |this, item| {
            this.push_scope();
            this.bind_item(pat, item, Scope::Block(body))?;
            this.emit_block_value(body, None)?;
            this.pop_scope()
        })?;
        self.release(mark);
        self.undefined()
    }

    /// Type of the values a `for` loop binds.
    pub(super) fn item_ty(&self, iter: &Ty, pat: &Pat) -> Ty {
        let by = |m: Option<bool>, t: &Ty| match m {
            Some(m) => Ty::reference(m, t.clone()),
            None => t.clone(),
        };
        let (m, t) = match iter {
            Ty::Ref(m, t) => (Some(*m), (**t).clone()),
            t => (None, t.clone()),
        };
        match &t {
            Ty::Iter(t) => (**t).clone(),
            Ty::Array(t, _) | Ty::Slice(t) => by(m, t),
            Ty::Std(n, a) => match (&**n, &a[..]) {
                ("Range" | "RangeInclusive" | "RangeFrom", [t]) => t.clone(),
                ("Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "BinaryHeap" | "Option", [t]) => by(m, t),
                ("HashMap" | "BTreeMap", [k, v]) => Ty::tuple(vec![by(m.map(|_| false), k), by(m, v)]),
                _ => self.pat_whole(pat),
            },
            _ => self.pat_whole(pat),
        }
    }

    /// Type of the matched value when the pattern alone tells.
    fn pat_whole(&self, pat: &Pat) -> Ty {
        match &pat.kind {
            PatKind::Ident { is_ref: false, .. } => self.pat_ty(pat),
            _ => Ty::Unknown,
        }
    }

    fn emit_break(&mut self, label: Option<&str>, value: Option<&Expr>) -> R<Reg> {
        let val_reg = match value {
            Some(e) => Some(self.emit_expr(e)?),
            None => None,
        };
        let idx = self
            .find_loop(label)
            .ok_or_else(|| "Rust: `break` outside of loop".to_owned())?;
        if let (Some(vr), Some(res_reg)) = (val_reg, self.loops[idx].result_reg) {
            self.emit(Instr::Move {
                dst: res_reg,
                src: vr,
            })?;
        }
        self.leave(self.loops[idx].depth)?;
        let j = self.jump()?;
        self.loops[idx].breaks.push(j);
        self.undefined()
    }

    fn emit_continue(&mut self, label: Option<&str>) -> R<Reg> {
        let idx = self
            .find_loop(label)
            .ok_or_else(|| "Rust: `continue` outside of loop".to_owned())?;
        self.leave(self.loops[idx].depth)?;
        let j = self.jump()?;
        self.loops[idx].continues.push(j);
        self.undefined()
    }

    fn find_loop(&self, label: Option<&str>) -> Option<usize> {
        match label {
            None => self.loops.len().checked_sub(1),
            Some(lbl) => self
                .loops
                .iter()
                .rposition(|l| l.label.as_deref() == Some(lbl)),
        }
    }

    // ---- Closures & Async Blocks ----

    fn emit_closure(
        &mut self,
        e: &Expr,
        is_async: bool,
        is_move: bool,
        params: &[(Pat, Option<Type>)],
        ret_type: Option<&Type>,
        body: &Expr,
    ) -> R<Reg> {
        let mut free = Free::new(self.u.macros);
        for (p, _) in params {
            collect_pat_names(p, &mut free.bound);
        }
        free.expr(body);
        let param_count =
            u16::try_from(params.len()).map_err(|_| "Rust: too many closure parameters")?;
        let (param_tys, ret) = match self.ty(e) {
            Ty::Fn(p, r) => (p.to_vec(), (*r).clone()),
            _ => (Vec::new(), Ty::Unknown),
        };
        let mut sub = self.nested("__rs_closure", param_count, is_async)?;
        sub.ret_err_type = self.u.error_name(&ret, ret_type);
        sub.ret = ret;
        let once = self.runs_once(e);
        let (env, given) = self.capture(&mut sub, free.names, is_move, once)?;
        for (i, (pat, ty)) in params.iter().enumerate() {
            let ty = match (param_tys.get(i), ty) {
                (Some(t), _) if !matches!(t, Ty::Unknown) => t.clone(),
                (_, Some(t)) => self.written(t),
                _ => Ty::Unknown,
            };
            // Callers in the runtime can pass a number in a cell.
            let preg = sub.plain((1 + i) as Reg, &ty)?;
            sub.bind_param(pat, preg, &ty)?;
        }
        let ret = sub.emit_expr(body)?;
        let from = sub.ty(body);
        let to = sub.ret.clone();
        let ret = sub.coerce(ret, &from, &to)?;
        sub.leave(0)?;
        sub.emit(Instr::Return { src: ret })?;
        let consumed = std::mem::take(&mut sub.drops.consumed);
        let proto = sub.finish()?;
        let f = self.make_closure(proto, env)?;
        if let (Some(env), false) = (env, once) {
            self.own_captures(f, env, &given, &consumed)?;
        }
        self.give_up(consumed, is_move)?;
        Ok(f)
    }

    /// Pass the variables `names` on to a nested function, which finds them in
    /// an array in its register 0.
    /// Also returns the variables that a `move` closure takes over, with their
    /// position in the array.
    fn capture(
        &mut self,
        sub: &mut Self,
        names: Vec<String>,
        is_move: bool,
        once: bool,
    ) -> R<(Option<Reg>, Vec<(usize, LocalVar)>)> {
        let mut regs = Vec::new();
        let mut given = Vec::new();
        for name in names {
            let Some(lv) = self.lookup_local(&name).filter(|lv| lv.fid.is_none()) else {
                continue;
            };
            let mut r = lv.reg;
            if is_move {
                // The closure owns a copy, in a cell of its own if need be.
                if lv.boxed {
                    r = self.prop(r, "v")?;
                }
                if self.needs_copy(&lv.ty) {
                    r = self.copy_value(r)?;
                }
                if lv.boxed {
                    r = self.helper("mkRef", &[r])?;
                }
            }
            let idx = sub.small_int(regs.len() as i32)?;
            let reg = sub.alloc()?;
            sub.emit(Instr::GetIndex {
                dst: reg,
                obj: 0,
                key: idx,
            })?;
            if is_move && self.moves(&lv.ty) {
                given.push((regs.len(), lv.clone()));
            }
            let lv = LocalVar { reg, ..lv };
            sub.note_capture(&name, &lv, is_move && once);
            sub.declare(&name, lv);
            regs.push(r);
        }
        if regs.is_empty() {
            return Ok((None, given));
        }
        let env = self.js_array(&regs)?;
        for (_, lv) in &given {
            self.clear_var(lv)?;
        }
        Ok((Some(env), given))
    }

    /// The closure just made takes over the variables its body moves.
    fn give_up(&mut self, consumed: Vec<String>, is_move: bool) -> R<()> {
        for name in consumed.iter().filter(|_| !is_move) {
            if let Some(lv) = self.lookup_local(name) {
                self.clear_var(&lv)?;
            }
        }
        Ok(())
    }

    fn make_closure(&mut self, mut proto: crate::bytecode::FuncProto, env: Option<Reg>) -> R<Reg> {
        proto.lexical_this = env.is_some();
        let func_id = self.push_func(proto)?;
        let dst = self.alloc()?;
        self.emit(match env {
            Some(this_reg) => Instr::MakeArrow {
                dst,
                func_id,
                this_reg,
            },
            None => Instr::MakeFunc { dst, func_id },
        })?;
        Ok(dst)
    }

    fn emit_async_block(&mut self, is_move: bool, block: &Block) -> R<Reg> {
        let mut free = Free::new(self.u.macros);
        free.block(block);
        let mut sub = self.nested("__rs_async_block", 0, true)?;
        let (env, _) = self.capture(&mut sub, free.names, is_move, true)?;
        let ret = sub.emit_block(block)?;
        sub.leave(0)?;
        sub.emit(Instr::Return { src: ret })?;
        let consumed = std::mem::take(&mut sub.drops.consumed);
        let proto = sub.finish()?;
        let callable = self.make_closure(proto, env)?;
        self.give_up(consumed, is_move)?;
        // Calling an async function immediately returns its Promise (Future)!
        self.call_raw(callable, &[])
    }
}

/// Slice methods that change elements or lend them out for that.
/// Whether a method of the standard library changes its receiver.
pub(super) fn changes(method: &str) -> bool {
    matches!(
        method,
        "push" | "push_str" | "push_back" | "push_front" | "pop" | "pop_back" | "pop_front" | "pop_first" | "pop_last"
            | "insert_str" | "remove" | "remove_entry" | "swap_remove" | "clear" | "truncate" | "retain" | "extend"
            | "extend_from_slice" | "extend_from_within" | "append" | "drain" | "dedup" | "dedup_by" | "dedup_by_key"
            | "entry" | "resize" | "resize_with" | "split_off" | "splice" | "reserve" | "shrink_to_fit" | "next"
            | "next_back" | "nth" | "make_contiguous" | "make_ascii_uppercase" | "make_ascii_lowercase"
    ) || method.ends_with("_mut")
        || changes_option(method)
        || changes_slice(method)
}

/// Whether two types are the same but for their arguments.
fn same_kind(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::User(i, _), Ty::User(j, _)) => i == j,
        (Ty::Std(i, _), Ty::Std(j, _)) => i == j,
        (Ty::Array(..) | Ty::Slice(_), Ty::Array(..) | Ty::Slice(_)) => true,
        (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

fn changes_slice(method: &str) -> bool {
    matches!(
        method,
        "swap" | "reverse" | "fill" | "fill_with" | "copy_from_slice" | "clone_from_slice" | "copy_within"
            | "swap_with_slice" | "iter_mut" | "chunks_mut" | "chunks_exact_mut" | "split_at_mut" | "split_first_mut"
            | "split_last_mut" | "first_mut" | "last_mut" | "get_mut" | "select_nth_unstable"
    ) || method.starts_with("sort")
        || method.starts_with("rotate_")
}

/// `receiver.method(args)` is `map.entry(key).or_insert(number)`.
fn is_entry_or(receiver: &Expr, method: &str, args: &[Expr]) -> bool {
    let number = |e: &Expr| matches!(e.kind, ExprKind::Literal(Literal::Int(..) | Literal::Float(..)));
    let entry = match &receiver.kind {
        ExprKind::MethodCall {
            method,
            type_args,
            args,
            ..
        } => method == "entry" && type_args.is_empty() && args.len() == 1,
        _ => false,
    };
    method == "or_insert" && entry && matches!(args, [x] if number(x))
}

/// `Owner::item` as a path.
fn pair_path(owner: String, item: &str, e: &Expr) -> Path {
    let mut p = Path::simple(owner, e.span);
    p.segments.extend(Path::simple(item.to_owned(), e.span).segments);
    p
}

/// Runtime function for an operator on operands of unknown type.
fn op_helper(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::Div => "div",
        BinOp::Rem => "rem",
        BinOp::BitAnd => "bitAnd",
        BinOp::BitOr => "bitOr",
        BinOp::BitXor => "bitXor",
        BinOp::Shl => "shl",
        BinOp::Shr => "shr",
        BinOp::Eq => "eq",
        BinOp::Ne => "ne",
        BinOp::Lt => "lt",
        BinOp::Le => "le",
        BinOp::Gt => "gt",
        _ => "ge",
    }
}

/// Whether a pattern looks at the elements of a tuple only one by one.
fn takes_tuple(p: &Pat, len: usize) -> bool {
    match &p.kind {
        PatKind::Wildcard => true,
        PatKind::Tuple(ps) => ps.len() == len && !ps.iter().any(|p| matches!(p.kind, PatKind::Rest)),
        PatKind::Or(ps) => ps.iter().all(|p| takes_tuple(p, len)),
        _ => false,
    }
}
