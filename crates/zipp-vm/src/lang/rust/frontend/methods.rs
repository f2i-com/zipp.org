//! Methods of numbers and vectors that need no call. Everything else goes
//! through `R.callMethod`.

use super::chains::is_scalar;
use super::emitter::{RsEmitter, R};
use super::infer::{seq_elem, Target};
use super::num::{ColdArg, Num};
use super::types::{IntTy, SelfKind, Ty, MAX_SAFE};
use crate::bytecode::{Instr, MathFn, Reg};
use zipp_rsparse::ast::{BinOp, Expr};

/// Implementations of a trait method that a call compares the receiver with.
const MAX_ARMS: usize = 8;

pub(super) fn is_text(t: &Ty) -> bool {
    *t == Ty::Str || matches!(t, Ty::Std(n, _) if &**n == "String")
}

impl RsEmitter<'_> {
    /// `x.try_into()` and `<[T; N]>::try_from(x)` for an array. `ty` is the
    /// type of the result.
    pub(super) fn emit_to_array(&mut self, x: &Expr, ty: &Ty) -> R<Option<Reg>> {
        let (Some("Result"), to, from) = (ty.std_name(), ty.arg(0), self.ty(x)) else {
            return Ok(None);
        };
        let (Ty::Array(_, n), Some(_)) = (to.peel(), seq_elem(from.peel())) else {
            return Ok(None);
        };
        let n = n.0.ok_or("Rust: the length of this array is not known")?;
        let how = match (&to, &from) {
            (Ty::Ref(..), _) => 2,
            (_, Ty::Std(..)) => 1,
            _ => 0,
        };
        let v = match how {
            1 => self.emit_expr(x)?,
            _ if self.is_range_index(x) => self.emit_mut_ref(x)?,
            _ => self.emit_read(x)?,
        };
        let args = [v, self.int(n as i128)?, self.small_int(how)?];
        self.helper("toArray", &args).map(Some)
    }

    /// `x.into()` and `To::from(x)` for a list or a text that becomes a `Vec`,
    /// or the content of a `Box`, `Rc` or `Arc`.
    pub(super) fn emit_owned(&mut self, x: &Expr, to: &Ty) -> R<Option<Reg>> {
        let from = self.ty(x);
        let (wrap, inner) = match to {
            Ty::Std(n, a) if matches!(&**n, "Box" | "Rc" | "Arc") && a.len() == 1 => (Some(n.to_lowercase()), &a[0]),
            t => (None, t),
        };
        let list = matches!(inner, Ty::Slice(_) | Ty::Array(..)) && wrap.is_some() || inner.std_name() == Some("Vec");
        let v = if *inner == Ty::Str && wrap.is_some() && is_text(from.peel()) {
            self.emit_text(x, &from)?
        } else if !list || seq_elem(from.peel()).is_none() {
            return Ok(None);
        } else if matches!(from, Ty::Ref(..) | Ty::Slice(_)) {
            let v = self.emit_read(x)?;
            self.helper("listCopy", &[v])?
        } else {
            self.emit_expr(x)?
        };
        match wrap.as_deref() {
            None => Ok(Some(v)),
            Some("box") => {
                let vals = [self.int(14)?, self.string("box")?, v];
                self.js_object(&["__rs", "kind", "v"], &vals).map(Some)
            }
            Some(kind) => {
                let kind = self.string(kind)?;
                self.helper("mkSmart", &[kind, v]).map(Some)
            }
        }
    }

    /// `std::array::from_fn(f)`
    pub(super) fn emit_array_from(&mut self, f: &Expr, ty: &Ty) -> R<Option<Reg>> {
        let Ty::Array(_, n) = ty else { return Ok(None) };
        let n = n.0.ok_or("Rust: the length of this array is not known")?;
        let f = self.emit_expr(f)?;
        let n = self.int(n as i128)?;
        self.helper("arrayFrom", &[f, n]).map(Some)
    }

    /// `Default::default()` of an array.
    pub(super) fn emit_array_default(&mut self, ty: &Ty) -> R<Option<Reg>> {
        let Ty::Array(..) = ty else { return Ok(None) };
        let (mut lens, mut t) = (Vec::new(), ty.clone());
        while let Ty::Array(elem, n) = &t {
            let n = n.0.ok_or("Rust: the length of this array is not known")?;
            lens.push(self.int(n as i128)?);
            t = (**elem).clone();
        }
        let args = [self.string(&self.desc(ty))?, self.js_array(&lens)?];
        self.helper("arrayDefault", &args).map(Some)
    }

    /// Call a method of a trait object. The types that implement the trait are
    /// known, so compare the tag of the value with theirs and call the function
    /// directly. Other values take the general path.
    pub(super) fn emit_dyn_call(&mut self, receiver: &Expr, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        let recv_ty = self.ty(receiver);
        let is_dyn = |_: &Self, t: &Ty| matches!(t, Ty::Dyn(..));
        let mut t = recv_ty.clone();
        let tr = loop {
            match &t {
                Ty::Dyn(n, _) => break n.clone(),
                _ => match self.deref_ty(&t) {
                    Some(n) => t = n,
                    None => return Ok(None),
                },
            }
        };
        let table = self.u.table;
        let Some((tr, decl)) = table.declares(&tr, method) else {
            return Ok(None);
        };
        let def = &table.fns[decl];
        let kind = def.self_kind;
        let plain = def.generics.len() == 1 && matches!(kind, SelfKind::Ref | SelfKind::Mut);
        if !plain || def.item.is_async || def.params.len() != args.len() + 1 {
            return Ok(None);
        }
        let mut arms = Vec::new();
        for i in table.impls.iter().filter(|i| matches!(&i.trait_ref, Some((n, _)) if n == tr)) {
            if kind == SelfKind::Mut && !self.is_place(&i.self_ty) {
                // The method can replace the whole value, so it needs the place.
                return Ok(None);
            }
            let Ty::User(id, _) = &i.self_ty else { continue };
            if !i.generics.is_empty() {
                continue;
            }
            let target = match i.fns.get(method) {
                Some(&fid) => Target { fid, env: [].into() },
                None => Target {
                    fid: decl,
                    env: [i.self_ty.clone()].into(),
                },
            };
            let user = table.user(*id);
            arms.push((user.is_enum, user.name.clone(), target));
        }
        arms.truncate(MAX_ARMS);
        arms.sort_by_key(|a| a.0);
        if arms.is_empty() {
            return Ok(None);
        }
        let mark = self.mark();
        let r = self.emit_read(receiver)?;
        let Some((v, _)) = self.autoderef(r, &recv_ty, &is_dyn)? else {
            return Ok(None);
        };
        let v = match args.first() {
            Some(a) => self.stable(v, mark, a)?,
            None => v,
        };
        let mut regs = vec![v];
        for (a, to) in args.iter().zip(&def.params[1..]) {
            let r = self.emit_as(a, to)?;
            regs.push(r);
        }
        let dst = self.alloc()?;
        let inner = self.mark();
        let mut ends = Vec::new();
        let mut tag = None;
        for (is_enum, name, target) in arms {
            let have = match tag {
                Some((e, t)) if e == is_enum => t,
                _ => self.prop(v, if is_enum { "__enum" } else { "__type" })?,
            };
            tag = Some((is_enum, have));
            let arm = self.mark();
            let want = self.string(&name)?;
            let same = self.alloc()?;
            self.emit(Instr::Eq {
                dst: same,
                a: have,
                b: want,
            })?;
            let miss = self.jump_if_false(same)?;
            let mut own = Vec::with_capacity(regs.len());
            for r in &regs {
                let c = self.alloc()?;
                self.emit(Instr::Move { dst: c, src: *r })?;
                own.push(c);
            }
            let f = self.load_fn(target.fid, target.env)?;
            let src = self.call_raw(f, &own)?;
            self.emit(Instr::Move { dst, src })?;
            ends.push(self.jump()?);
            self.patch(miss, self.here())?;
            self.release(arm);
        }
        let name = self.string(method)?;
        let rest = self.js_array(&regs[1..])?;
        let src = self.helper("callMethod", &[v, name, rest])?;
        self.emit(Instr::Move { dst, src })?;
        for j in ends {
            self.patch(j, self.here())?;
        }
        self.release(inner);
        Ok(Some(dst))
    }

    /// `Vec::new()`, `RefCell::new(x)` and the like: the object they make.
    /// Functions of user types have been ruled out.
    pub(super) fn emit_std_new(
        &mut self,
        path: &[String],
        args: &[Expr],
        params: Option<&[Ty]>,
        ty: &Ty,
    ) -> R<Option<Reg>> {
        let ([.., owner, name], Ty::Std(made, _)) = (path, ty) else {
            return Ok(None);
        };
        if **made != **owner {
            return Ok(None);
        }
        let empty = matches!((name.as_str(), args), ("new", []) | ("with_capacity", [_]));
        let value = |this: &mut Self| match params {
            Some([t]) => this.emit_as(&args[0], t),
            _ => this.emit_expr(&args[0]),
        };
        let kind = match (owner.as_str(), name.as_str(), args) {
            ("Vec" | "String" | "HashMap" | "HashSet" | "BTreeMap" | "BTreeSet" | "VecDeque" | "BinaryHeap", _, _)
                if empty =>
            {
                if let [n] = args {
                    self.emit_expr(n)?;
                }
                return match owner.as_str() {
                    "Vec" => {
                        let vals = [self.int(7)?, self.js_array(&[])?];
                        self.js_object(&["__rs", "items"], &vals)
                    }
                    "String" => {
                        let vals = [self.int(4)?, self.string("")?];
                        self.js_object(&["__rs", "s"], &vals)
                    }
                    _ => {
                        let name = self.string(owner)?;
                        self.helper("mkEmpty", &[name])
                    }
                }
                .map(Some);
            }
            ("Rc" | "Arc", "new", [_]) => {
                let v = value(self)?;
                let kind = self.string(&owner.to_lowercase())?;
                return self.helper("mkSmart", &[kind, v]).map(Some);
            }
            ("Rc" | "Arc", "clone", [p]) => {
                let p = self.emit_read(p)?;
                return self.helper("rcClone", &[p]).map(Some);
            }
            ("String", "from", [a]) => {
                let t = self.ty(a);
                return match t.peel() {
                    Ty::Str => self.emit_string_of(a, &t).map(Some),
                    Ty::Std(n, _) if &**n == "String" => self.emit_string_of(a, &t).map(Some),
                    _ => Ok(None),
                };
            }
            ("Box", "new", [_]) => "box",
            ("Cell", "new", [_]) => "cell",
            ("RefCell", "new", [_]) => "refcell",
            ("Mutex", "new", [_]) => "mutex",
            _ => return Ok(None),
        };
        let v = value(self)?;
        let vals = [self.int(14)?, self.string(kind)?, v];
        self.js_object(&["__rs", "kind", "v"], &vals).map(Some)
    }

    /// `s.push_str(text)` and `s.push(c)`.
    fn string_push(&mut self, receiver: &Expr, recv_ty: &Ty, method: &str, arg: &Expr) -> R<Option<Reg>> {
        let is_string = |_: &Self, t: &Ty| matches!(t, Ty::Std(n, _) if &**n == "String");
        let mut t = recv_ty.clone();
        while !is_string(self, &t) {
            match &t {
                Ty::Ref(true, n) => t = (**n).clone(),
                _ => return Ok(None),
            }
        }
        let mark = self.mark();
        let r = self.emit_base(receiver, true)?;
        let Some((s, _)) = self.autoderef(r, recv_ty, &is_string)? else {
            return Ok(None);
        };
        let s = self.stable(s, mark, arg)?;
        let val = self.emit_read(arg)?;
        let text = match method {
            "push" => self.prop(val, "ch")?,
            _ => val,
        };
        let dst = self.alloc()?;
        let mark = self.mark();
        let is_text = self.unless_type(text, "string")?;
        let old = self.prop(s, "s")?;
        let new = self.alloc()?;
        self.emit(Instr::Add { dst: new, a: old, b: text })?;
        self.set_prop(s, "s", new)?;
        self.emit(Instr::LoadUndefined { dst })?;
        self.release(mark);
        let args = vec![ColdArg::Reg(s), ColdArg::Reg(val)];
        self.cold(vec![is_text], "strPush", args, dst);
        Ok(Some(dst))
    }

    pub(super) fn emit_std_method(
        &mut self,
        receiver: &Expr,
        recv_ty: &Ty,
        method: &str,
        args: &[Expr],
        ty: &Ty,
    ) -> R<Option<Reg>> {
        match recv_ty.peel() {
            Ty::Int(t) => self.int_method(receiver, *t, method, args),
            Ty::F32 | Ty::F64 => self.float_method(receiver, recv_ty, method, args),
            Ty::Bool if method == "clone" => self.emit_expr(receiver).map(Some),
            Ty::Std(n, _) if &**n == "String" && matches!(method, "push_str" | "push") && args.len() == 1 => {
                self.string_push(receiver, recv_ty, method, &args[0])
            }
            Ty::Std(n, _) if &**n == "String" && method == "as_str" => {
                let text = self.emit_text(receiver, recv_ty)?;
                Ok(Some(text))
            }
            t if matches!(method, "len" | "is_empty") && args.is_empty() && is_text(t) => {
                let text = self.emit_text(receiver, recv_ty)?;
                if method == "len" {
                    return self.helper("strLen", &[text]).map(Some);
                }
                let len = self.prop(text, "length")?;
                let dst = self.alloc()?;
                self.emit(Instr::Not { dst, a: len })?;
                Ok(Some(dst))
            }
            t if method == "as_bytes" && args.is_empty() && is_text(t) => {
                let text = self.emit_text(receiver, recv_ty)?;
                self.helper("strBytes", &[text]).map(Some)
            }
            Ty::Std(n, a) if &**n == "Cell" && a.first().is_some_and(is_scalar) => match (method, args) {
                ("get", []) => {
                    let c = self.emit_read(receiver)?;
                    let v = self.cell_of(c, recv_ty)?;
                    let v = self.prop(v, "v")?;
                    self.plain(v, &a[0]).map(Some)
                }
                ("set", [x]) => {
                    let mark = self.mark();
                    let c = self.emit_read(receiver)?;
                    let c = self.cell_of(c, recv_ty)?;
                    let c = self.stable(c, mark, x)?;
                    let x = self.emit_as(x, &a[0])?;
                    self.set_prop(c, "v", x)?;
                    self.undefined().map(Some)
                }
                _ => Ok(None),
            },
            Ty::Std(n, _)
                if matches!(
                    (&**n, method, args.len()),
                    ("HashMap" | "BTreeMap", "contains_key", 1) | ("HashSet" | "BTreeSet", "contains", 1)
                ) =>
            {
                let name = n.clone();
                let mark = self.mark();
                let r = self.emit_read(receiver)?;
                let found = |_: &Self, t: &Ty| t.std_name() == Some(&*name);
                let (v, _) = self.autoderef(r, recv_ty, &found)?.ok_or("Rust: expected a collection")?;
                let v = self.stable(v, mark, &args[0])?;
                let k = self.emit_read(&args[0])?;
                self.helper(if method == "contains" { "setHas" } else { "mapHas" }, &[v, k]).map(Some)
            }
            t if matches!(method, "starts_with" | "ends_with" | "contains") && is_text(t) => {
                let [x] = args else { return Ok(None) };
                let ty = self.ty(x);
                if !is_text(ty.peel()) {
                    return Ok(None);
                }
                let text = self.emit_text(receiver, recv_ty)?;
                let x = self.emit_text(x, &ty)?;
                let helper = match method {
                    "starts_with" => "strStarts",
                    "ends_with" => "strEnds",
                    _ => "strHas",
                };
                self.helper(helper, &[text, x]).map(Some)
            }
            Ty::Std(n, _) if &**n == "Option" && matches!(method, "unwrap" | "expect") => {
                match self.unwrap_opt(receiver, method, args)? {
                    None if method == "unwrap" => self.option_method(receiver, recv_ty, method),
                    r => Ok(r),
                }
            }
            Ty::Std(n, a)
                if &**n == "Option"
                    && a.len() == 1
                    && matches!(
                        (method, args.len()),
                        ("map" | "and_then" | "unwrap_or" | "unwrap_or_else" | "is_some_and" | "filter", 1)
                            | ("map_or", 2)
                            | ("copied" | "cloned", 0)
                    ) =>
            {
                self.option_apply(receiver, recv_ty, &a[0], ty, method, args)
            }
            Ty::Std(n, _)
                if args.is_empty()
                    && matches!(
                        (&**n, method),
                        ("Option", "is_some" | "is_none") | ("Result", "is_ok" | "is_err" | "unwrap")
                    ) =>
            {
                self.option_method(receiver, recv_ty, method)
            }
            Ty::Str | Ty::Std(..) if args.is_empty() && matches!(method, "to_string" | "to_owned" | "clone") => {
                match recv_ty.peel() {
                    Ty::Str if method == "clone" => Ok(None),
                    Ty::Std(n, _) if &**n != "String" => self.vec_method(receiver, recv_ty, method, args),
                    _ => self.emit_string_of(receiver, recv_ty).map(Some),
                }
            }
            _ => self.vec_method(receiver, recv_ty, method, args),
        }
    }

    fn cell_of(&mut self, r: Reg, ty: &Ty) -> R<Reg> {
        let is_cell = |_: &Self, t: &Ty| t.std_name() == Some("Cell");
        Ok(self.autoderef(r, ty, &is_cell)?.ok_or("Rust: expected a `Cell`")?.0)
    }

    /// A new `String` with the text of a `&str` or `String`.
    pub(super) fn emit_string_of(&mut self, e: &Expr, ty: &Ty) -> R<Reg> {
        let text = self.emit_text(e, ty)?;
        let vals = [self.int(4)?, text];
        self.js_object(&["__rs", "s"], &vals)
    }

    /// The characters of a `&str` or `String` as a JS string.
    pub(super) fn emit_text(&mut self, e: &Expr, ty: &Ty) -> R<Reg> {
        let r = self.emit_read(e)?;
        self.text_of(r, ty)
    }

    /// The same for a value already in a register.
    pub(super) fn text_of(&mut self, r: Reg, ty: &Ty) -> R<Reg> {
        let (v, t) = self.autoderef(r, ty, &|_: &Self, t: &Ty| is_text(t))?.ok_or("Rust: expected a string")?;
        let dst = self.alloc()?;
        let mark = self.mark();
        if t == Ty::Str {
            self.emit(Instr::Move { dst, src: v })?;
        } else {
            let name = self.string_index("s");
            self.emit(Instr::GetProp { dst, obj: v, name })?;
        }
        let miss = self.unless_type(dst, "string")?;
        self.cold(vec![miss], "strVal", vec![ColdArg::Reg(v)], dst);
        self.release(mark);
        Ok(dst)
    }

    fn vec_method(&mut self, receiver: &Expr, recv_ty: &Ty, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        let direct = match (method, args.len()) {
            ("len" | "is_empty" | "iter", 0) => "",
            ("pop", 0) => "vecPop",
            ("last", 0) => "vecLast",
            ("first", 0) => "vecFirst",
            ("clone" | "to_vec", 0) => "vecCopy",
            ("contains", 1) => "vecHas",
            ("swap", 2) => "vecSwap",
            ("sort" | "sort_unstable", 0) => "sortInts",
            _ => return Ok(None),
        };
        let is_seq = |_: &Self, t: &Ty| seq_elem(t).is_some();
        // Look at the type first: evaluating the receiver twice is not an option.
        let mut t = recv_ty.clone();
        while !is_seq(self, &t) {
            match self.deref_ty(&t) {
                Some(n) => t = n,
                None => return Ok(None),
            }
        }
        let plain = seq_elem(&t).is_some_and(|t| t.is_number() || t == Ty::Bool);
        // Cloning a pointer to a vector does not clone the vector.
        let through = method == "clone" && !is_seq(self, recv_ty.peel());
        let ints = seq_elem(&t).is_some_and(|t| matches!(t, Ty::Int(_)));
        // `v[1..].sort()` works on the elements in their place.
        let range = matches!(direct, "vecSwap" | "sortInts") && self.is_range_index(receiver);
        if matches!(direct, "vecCopy" | "vecHas") && !plain || direct == "sortInts" && !ints || through || range {
            return Ok(None);
        }
        let mark = self.mark();
        let writes = super::exprs::changes(method);
        let r = self.emit_base(receiver, writes)?;
        let Some((v, _)) = self.autoderef_by(r, recv_ty, writes, &is_seq)? else {
            return Ok(None);
        };
        if let [x] = args {
            let v = self.stable(v, mark, x)?;
            let ty = self.ty(x);
            let x = self.emit_read(x)?;
            let x = self.number(x, &ty)?;
            return self.helper(direct, &[v, x]).map(Some);
        }
        if let [a, b] = args {
            let v = self.stable(v, mark, a)?;
            let v = self.stable(v, mark, b)?;
            let mark = self.mark();
            let x = self.emit_num(a, IntTy::Usize)?;
            let x = self.reg(x)?;
            let x = self.stable(x, mark, b)?;
            let y = self.emit_num(b, IntTy::Usize)?;
            let y = self.reg(y)?;
            return self.helper(direct, &[v, x, y]).map(Some);
        }
        if !direct.is_empty() {
            return self.helper(direct, &[v]).map(Some);
        }
        if method == "iter" {
            return self.helper("intoIter", &[v]).map(Some);
        }
        let items = self.prop(v, "items")?;
        let len = self.prop(items, "length")?;
        if method == "len" {
            return Ok(Some(len));
        }
        let dst = self.alloc()?;
        self.emit(Instr::Not { dst, a: len })?;
        Ok(Some(dst))
    }

    fn int_operands(&mut self, t: IntTy, receiver: &Expr, arg: &Expr) -> R<(Num, Num)> {
        let mark = self.mark();
        let mut a = self.emit_num(receiver, t)?;
        a.reg = self.reg(a)?;
        a.reg = self.stable(a.reg, mark, arg)?;
        let mut b = self.emit_num(arg, t)?;
        b.reg = self.reg(b)?;
        Ok((a, b))
    }

    fn int_method(&mut self, receiver: &Expr, t: IntTy, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        match (method, args) {
            ("to_string", []) => {
                let a = self.emit_num(receiver, t)?;
                let (none, a) = (self.string("")?, self.reg(a)?);
                let s = self.alloc()?;
                self.emit(Instr::Add { dst: s, a: none, b: a })?;
                let vals = [self.int(4)?, s];
                self.js_object(&["__rs", "s"], &vals).map(Some)
            }
            ("clone", []) => {
                let a = self.emit_num(receiver, t)?;
                let r = self.reg(a)?;
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: r })?;
                Ok(Some(dst))
            }
            ("abs", []) if t.signed() => {
                let a = self.emit_num(receiver, t)?;
                let x = self.reg(a)?;
                let dst = self.alloc()?;
                let mark = self.mark();
                let mut misses = Vec::new();
                if !a.safe() {
                    misses.push(self.unless_number(x)?);
                }
                self.math(dst, MathFn::Abs, &[x])?;
                if t.small() && a.lo <= t.min() {
                    misses.push(self.above(dst, t.max())?);
                }
                let args = vec![
                    ColdArg::Str("abs".into()),
                    ColdArg::Reg(x),
                    ColdArg::Int(0),
                    ColdArg::Str(t.name().into()),
                ];
                self.cold(misses, "iop", args, dst);
                self.release(mark);
                Ok(Some(dst))
            }
            ("min" | "max", [arg]) => {
                let (a, b) = self.int_operands(t, receiver, arg)?;
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: a.reg })?;
                let (x, y) = if method == "min" { (b.reg, a.reg) } else { (a.reg, b.reg) };
                let keep = self.emit(Instr::JumpIfNotLt { a: x, b: y, target: 0 })?;
                self.emit(Instr::Move { dst, src: b.reg })?;
                self.patch(keep, self.here())?;
                Ok(Some(dst))
            }
            ("wrapping_add" | "wrapping_sub" | "wrapping_mul", [arg]) => {
                let op = match method {
                    "wrapping_add" => BinOp::Add,
                    "wrapping_sub" => BinOp::Sub,
                    _ => BinOp::Mul,
                };
                let (a, b) = self.int_operands(t, receiver, arg)?;
                self.wrapping(op, method, t, a, b).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn wrapping(&mut self, op: BinOp, method: &str, t: IntTy, a: Num, b: Num) -> R<Reg> {
        let dst = self.alloc()?;
        let mark = self.mark();
        let (x, y) = (a.reg, b.reg);
        let sum = match op {
            BinOp::Add => Instr::Add { dst, a: x, b: y },
            BinOp::Sub => Instr::Sub { dst, a: x, b: y },
            _ => Instr::Mul { dst, a: x, b: y },
        };
        if t.small() {
            if op == BinOp::Mul && t.bits() == 32 {
                self.math(dst, MathFn::Imul, &[x, y])?;
                if t.signed() {
                    self.release(mark);
                    return Ok(dst);
                }
            } else {
                self.emit(sum)?;
            }
            self.narrow(t, dst, dst)?;
            self.release(mark);
            return Ok(dst);
        }
        let mut misses = Vec::new();
        for (n, r) in [(a, x), (b, y)] {
            if !n.safe() {
                misses.push(self.unless_number(r)?);
            }
        }
        self.emit(sum)?;
        misses.push(self.above(dst, MAX_SAFE)?);
        misses.push(self.below(dst, t.min().max(-MAX_SAFE))?);
        if op == BinOp::Mul && t.signed() {
            self.emit(Instr::AddInt {
                dst,
                a: dst,
                imm: 0,
                upd: false,
            })?;
        }
        let done = self.jump()?;
        for j in misses {
            self.patch(j, self.here())?;
        }
        let name = self.string(&method["wrapping_".len()..])?;
        let ty = self.string(t.name())?;
        let r = self.helper("wrap", &[name, x, y, ty])?;
        self.emit(Instr::Move { dst, src: r })?;
        self.patch(done, self.here())?;
        self.release(mark);
        Ok(dst)
    }

    fn float_method(&mut self, receiver: &Expr, recv_ty: &Ty, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        let single = *recv_ty.peel() == Ty::F32;
        let f = match method {
            "sqrt" => MathFn::Sqrt,
            "abs" => MathFn::Abs,
            "floor" => MathFn::Floor,
            "ceil" => MathFn::Ceil,
            "trunc" => MathFn::Trunc,
            "sin" => MathFn::Sin,
            "cos" => MathFn::Cos,
            "tan" => MathFn::Tan,
            "exp" => MathFn::Exp,
            "ln" => MathFn::Log,
            "min" | "max" => {
                let [arg] = args else { return Ok(None) };
                let mark = self.mark();
                let a = self.emit_f64(receiver)?;
                let a = self.stable(a, mark, arg)?;
                let b = self.emit_f64(arg)?;
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: a })?;
                let (x, y) = if method == "min" { (b, a) } else { (a, b) };
                let keep = self.emit(Instr::JumpIfNotLt { a: x, b: y, target: 0 })?;
                self.emit(Instr::Move { dst, src: b })?;
                self.patch(keep, self.here())?;
                // The other operand wins over NaN.
                let c = self.alloc()?;
                self.emit(Instr::Eq { dst: c, a, b: a })?;
                let done = self.jump_if_true(c)?;
                self.emit(Instr::Move { dst, src: b })?;
                self.patch(done, self.here())?;
                return Ok(Some(dst));
            }
            "clone" => {
                let a = self.emit_f64(receiver)?;
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: a })?;
                return Ok(Some(dst));
            }
            _ => return Ok(None),
        };
        if !args.is_empty() {
            return Ok(None);
        }
        let a = self.emit_f64(receiver)?;
        let dst = self.alloc()?;
        self.math(dst, f, &[a])?;
        if single {
            self.math(dst, MathFn::Fround, &[dst])?;
        }
        Ok(Some(dst))
    }
}
