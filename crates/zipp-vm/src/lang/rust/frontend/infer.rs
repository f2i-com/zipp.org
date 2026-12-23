//! Local type inference for one function body.
//!
//! Follows rustc's order: statements in sequence, closure arguments after the
//! other arguments, unresolved integer and float literals defaulted at the end.
//! It never reports an error. Whatever it cannot work out is `Ty::Unknown`.

use super::scope::{item_cfg_enabled, record_use, CrateSymbols};
use super::types::*;
use super::visit::{Mac, MacroTable};
use std::collections::HashMap;
use std::rc::Rc;
use zipp_rsparse::ast::*;
use zipp_rsparse::token::{FloatSuffix, IntSuffix};

/// A statically resolved function with the types of its generic parameters.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub fid: usize,
    pub env: Rc<[Ty]>,
}

#[derive(Default)]
pub(super) struct BodyTypes {
    exprs: HashMap<*const Expr, Ty>,
    pats: HashMap<*const Pat, Ty>,
    /// By callee path, method call or operator expression.
    calls: HashMap<*const Expr, Target>,
    /// Calls that several impls fit, with the name of the trait.
    unclear: HashMap<*const Expr, Rc<str>>,
    /// Some pattern has a `ref mut`.
    pub ref_mut: bool,
}

impl BodyTypes {
    pub fn expr(&self, e: &Expr) -> Option<&Ty> {
        self.exprs.get(&(e as *const _))
    }

    pub fn pat(&self, p: &Pat) -> Option<&Ty> {
        self.pats.get(&(p as *const _))
    }

    pub fn call(&self, e: &Expr) -> Option<&Target> {
        self.calls.get(&(e as *const _))
    }

    pub fn unclear(&self, e: &Expr) -> Option<&Rc<str>> {
        self.unclear.get(&(e as *const _))
    }

    /// Every type found in the body.
    pub fn each(&self, f: &mut dyn FnMut(&Ty)) {
        self.exprs.values().chain(self.pats.values()).for_each(f);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Any,
    Int,
    Float,
}

enum Slot {
    Free(Kind),
    Bound(Ty),
}

enum Pending {
    Binary(*const Expr, BinOp, Ty, Ty, Ty),
    /// The type `1` collects an iterator over `0`.
    Collect(Ty, Ty),
    /// `sum()` or `product()` over `0` with result `1`.
    Sum(Ty, Ty),
    /// `1` is the item type of the `IntoIterator` `0`.
    Items(Ty, Ty),
    Overload(Overload),
}

/// A function of a trait whose impl the types of the call decide.
struct Overload {
    e: *const Expr,
    /// The type that implements the trait.
    ty: Ty,
    trait_name: Option<Rc<str>>,
    name: Rc<str>,
    /// How the call holds that type.
    by: Option<bool>,
    params: Vec<Ty>,
    ret: Ty,
}

pub(super) type Env = Vec<(Rc<str>, Ty)>;

/// Parameter types and result of a call.
pub(super) type Sig = (Vec<Ty>, Ty);

pub(super) struct Ctor {
    pub ty: Ty,
    pub shape: Shape,
    pub fields: Vec<(String, Ty)>,
}

#[derive(Clone)]
struct Local {
    ty: Ty,
    fid: Option<usize>,
}

pub(super) struct Cx<'e, 'a> {
    pub table: &'e TypeTable<'a>,
    pub syms: &'e CrateSymbols,
    pub macros: &'e MacroTable,
    pub source: &'e str,
    pub is_test: bool,
}

impl Clone for Cx<'_, '_> {
    fn clone(&self) -> Self {
        *self
    }
}
impl Copy for Cx<'_, '_> {}

pub(super) struct Infer<'e, 'a> {
    pub cx: Cx<'e, 'a>,
    scope: TyScope,
    env: Env,
    pub(super) bounds: Vec<Bound>,
    vars: Vec<Slot>,
    scopes: Vec<HashMap<String, Local>>,
    ret: Ty,
    loops: Vec<(Option<String>, Ty)>,
    pending: Vec<Pending>,
    out: BodyTypes,
}

/// Infer a function. `env` holds the types of its generic parameters, and is
/// empty for the version that dynamic calls use.
pub(super) fn infer_fn(cx: Cx<'_, '_>, fid: usize, args: &[Ty]) -> (BodyTypes, Vec<Ty>, Ty) {
    let def = &cx.table.fns[fid];
    let env: Env = match args {
        [] => def.fixed.clone(),
        _ => def.generics.iter().cloned().zip(args.iter().cloned()).collect(),
    };
    let scope = TyScope {
        module: def.module.clone(),
        generics: def.generics.clone(),
        self_ty: def.self_ty.clone(),
        assoc: def.impl_id.map_or_else(HashMap::new, |i| cx.table.impls[i].assoc.clone()),
        uses: Rc::default(),
    };
    let mut inf = Infer::new(cx, scope, env);
    inf.bounds = def
        .bounds
        .iter()
        .filter(|b| !matches!(&b.subject, Ty::Param(n) if inf.env.iter().any(|(k, _)| k == n)))
        .cloned()
        .collect();
    inf.declare_items(&def.around);
    inf.item_values(&def.around);
    let params: Vec<Ty> = def.params.iter().map(|t| inf.inst(t)).collect();
    let ret = inf.inst(&def.ret);
    inf.ret = match &ret {
        Ty::Std(n, a) if def.item.is_async && &**n == "Future" => a[0].clone(),
        t => t.clone(),
    };
    for (p, t) in def.item.params.iter().zip(&params) {
        inf.pattern(&p.pat, t, None);
    }
    if let Some(body) = &def.item.body {
        let want = inf.ret.clone();
        let got = inf.block(body, &want);
        inf.coerce(&got, &want);
    }
    (inf.finish(), params, ret)
}

/// Infer an expression on its own, such as the value of a constant.
pub(super) fn infer_value(cx: Cx<'_, '_>, scope: TyScope, e: &Expr, want: &Ty) -> BodyTypes {
    let mut inf = Infer::new(cx, scope, Vec::new());
    inf.check(e, want);
    inf.finish()
}

impl<'e, 'a> Infer<'e, 'a> {
    fn new(cx: Cx<'e, 'a>, scope: TyScope, env: Env) -> Self {
        Self {
            cx,
            scope,
            env,
            bounds: Vec::new(),
            vars: Vec::new(),
            scopes: vec![HashMap::new()],
            ret: Ty::Unknown,
            loops: Vec::new(),
            pending: Vec::new(),
            out: BodyTypes::default(),
        }
    }

    // ---- Type variables ----

    fn free(&mut self, kind: Kind) -> Ty {
        self.vars.push(Slot::Free(kind));
        Ty::Var(self.vars.len() as u32 - 1)
    }

    pub fn var(&mut self) -> Ty {
        self.free(Kind::Any)
    }

    /// Follow variables at the top of the type.
    pub fn get(&self, t: &Ty) -> Ty {
        let mut t = t;
        while let Ty::Var(i) = t {
            match &self.vars[*i as usize] {
                Slot::Bound(b) => t = b,
                Slot::Free(_) => break,
            }
        }
        t.clone()
    }

    fn kind(&self, t: &Ty) -> Option<Kind> {
        match t {
            Ty::Var(i) => match &self.vars[*i as usize] {
                Slot::Free(k) => Some(*k),
                Slot::Bound(_) => None,
            },
            _ => None,
        }
    }

    fn is_any(&self, t: &Ty) -> bool {
        self.kind(t) == Some(Kind::Any)
    }

    /// `get`, without the outer references.
    pub fn peel(&self, t: &Ty) -> Ty {
        let mut t = self.get(t);
        while let Ty::Ref(_, inner) = &t {
            t = self.get(inner);
        }
        t
    }

    fn resolve(&self, t: &Ty) -> Ty {
        self.resolve_in(t, 0)
    }

    fn resolve_in(&self, t: &Ty, depth: usize) -> Ty {
        if depth > 24 {
            return Ty::Unknown;
        }
        let t = self.get(t);
        let one = |t: &Rc<Ty>| Rc::new(self.resolve_in(t, depth + 1));
        let all = |a: &Rc<[Ty]>| -> Rc<[Ty]> { a.iter().map(|t| self.resolve_in(t, depth + 1)).collect() };
        match &t {
            Ty::Tuple(a) => Ty::Tuple(all(a)),
            Ty::User(i, a) => Ty::User(*i, all(a)),
            Ty::Std(n, a) => Ty::Std(n.clone(), all(a)),
            Ty::Dyn(n, a) => Ty::Dyn(n.clone(), all(a)),
            Ty::Array(t, n) => Ty::Array(one(t), *n),
            Ty::Slice(t) => Ty::Slice(one(t)),
            Ty::Ref(m, t) => Ty::Ref(*m, one(t)),
            Ty::Iter(t) => Ty::Iter(one(t)),
            Ty::Fn(a, r) => Ty::Fn(all(a), one(r)),
            Ty::Proj(t, n) => Ty::Proj(one(t), n.clone()),
            _ => t,
        }
    }

    fn close(&self, t: &Ty) -> Ty {
        self.resolve(t).map(&mut |t| match t {
            Ty::Var(_) => Ty::Unknown,
            t => t,
        })
    }

    fn mentions(&self, t: &Ty, v: u32) -> bool {
        let mut found = false;
        self.resolve(t).map(&mut |t| {
            found |= t == Ty::Var(v);
            t
        });
        found
    }

    fn unify_all(&mut self, a: &[Ty], b: &[Ty]) -> bool {
        a.iter().zip(b).fold(true, |ok, (a, b)| self.unify(a, b) && ok)
    }

    pub fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.get(a), self.get(b));
        match (&a, &b) {
            (Ty::Var(i), Ty::Var(j)) if i == j => true,
            (Ty::Unknown | Ty::Never, _) | (_, Ty::Unknown | Ty::Never) => true,
            (Ty::Var(i), Ty::Var(j)) => {
                match (self.kind(&a).unwrap(), self.kind(&b).unwrap()) {
                    (Kind::Any, _) => self.vars[*i as usize] = Slot::Bound(b),
                    (x, y) if y == Kind::Any || x == y => self.vars[*j as usize] = Slot::Bound(a),
                    _ => return false,
                }
                true
            }
            (Ty::Var(i), t) | (t, Ty::Var(i)) => {
                let fits = match self.kind(&Ty::Var(*i)).unwrap() {
                    Kind::Any => !self.mentions(t, *i),
                    Kind::Int => matches!(t, Ty::Int(_)),
                    Kind::Float => matches!(t, Ty::F32 | Ty::F64),
                };
                if fits {
                    self.vars[*i as usize] = Slot::Bound(t.clone());
                }
                fits
            }
            (Ty::Tuple(x), Ty::Tuple(y)) => x.len() == y.len() && self.unify_all(x, y),
            (Ty::User(i, x), Ty::User(j, y)) => i == j && self.unify_all(x, y),
            (Ty::Std(n, x), Ty::Std(m, y)) if n == m => self.unify_all(x, y),
            (Ty::Dyn(n, x), Ty::Dyn(m, y)) => n == m && self.unify_all(x, y),
            (Ty::Fn(x, r), Ty::Fn(y, s)) => {
                x.len() == y.len() && self.unify_all(x, y) && self.unify(r, s)
            }
            (Ty::Ref(_, x), Ty::Ref(_, y)) | (Ty::Iter(x), Ty::Iter(y)) => self.unify(x, y),
            _ => match (seq_elem(&a), seq_elem(&b)) {
                (Some(x), Some(y)) => self.unify(&x, &y),
                _ => a == b,
            },
        }
    }

    /// Unify where rustc would coerce `from` to `to`.
    pub fn coerce(&mut self, from: &Ty, to: &Ty) {
        let (f, t) = (self.get(from), self.get(to));
        let (Ty::Ref(_, fi), Ty::Ref(_, ti)) = (&f, &t) else {
            if let (Ty::Std(n, x), Ty::Std(m, y)) = (&f, &t) {
                if n == m && matches!(&**n, "Box" | "Rc" | "Arc") {
                    if let (Some(x), Some(y)) = (x.first(), y.first()) {
                        if matches!(self.get(y), Ty::Dyn(..)) {
                            return;
                        }
                        self.coerce(&x.clone(), &y.clone());
                        return;
                    }
                }
            }
            self.unify(&f, &t);
            return;
        };
        let want = self.get(ti);
        let mut have = self.get(fi);
        if matches!(want, Ty::Var(_)) || self.is_any(&have) {
            self.unify(&have, &want);
            return;
        }
        for _ in 0..8 {
            let same = match (&have, &want) {
                (_, Ty::Dyn(..)) => return,
                (Ty::User(i, _), Ty::User(j, _)) => i == j,
                (Ty::Std(n, _), Ty::Std(m, _)) => n == m,
                (Ty::Array(..) | Ty::Slice(_), Ty::Array(..) | Ty::Slice(_)) => true,
                (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
            };
            if same || matches!(have, Ty::Var(_)) {
                self.unify(&have, &want);
                return;
            }
            match self.deref_once(&have) {
                Some(n) => have = n,
                None => return,
            }
        }
    }

    /// Use the type a result is expected to have, when it plainly fits.
    fn expect(&mut self, ret: &Ty, want: &Ty) {
        let (r, w) = (self.get(ret), self.get(want));
        let fits = match (&r, &w) {
            (_, Ty::Unknown | Ty::Var(_)) => false,
            (Ty::Var(_), _) => true,
            (Ty::User(i, _), Ty::User(j, _)) => i == j,
            (Ty::Std(n, _), Ty::Std(m, _)) => n == m,
            (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len(),
            (Ty::Ref(..), Ty::Ref(..)) => false,
            _ => false,
        };
        if fits {
            self.coerce(&r, &w);
        }
    }

    /// Replace the parameters this body is specialised for.
    pub fn inst(&mut self, t: &Ty) -> Ty {
        let t = if self.env.is_empty() {
            t.clone()
        } else {
            t.subst(&self.env)
        };
        self.norm(&t)
    }

    /// Resolve associated types whose base is known.
    pub(super) fn norm(&mut self, t: &Ty) -> Ty {
        fn has_proj(t: &Ty) -> bool {
            let mut found = false;
            t.map(&mut |t| {
                found |= matches!(t, Ty::Proj(..));
                t
            });
            found
        }
        if !has_proj(t) {
            return t.clone();
        }
        let this = &*self;
        t.map(&mut |t| match &t {
            Ty::Proj(base, name) => {
                let b = this.resolve(base);
                for x in &this.bounds {
                    if x.subject == b {
                        if let Some((_, t)) = x.binds.iter().find(|(n, _)| n == name) {
                            return t.subst(&this.env);
                        }
                    }
                }
                if &**name == "Item" {
                    if let Some(i) = this.items_of(&b) {
                        return i;
                    }
                }
                match this.cx.table.project(b, name, &this.scope) {
                    Ty::Proj(..) => t,
                    r => r.subst(&this.env),
                }
            }
            _ => t,
        })
    }

    /// A variable for every part that was left out.
    pub fn fresh(&mut self, t: &Ty) -> Ty {
        let t = t.map(&mut |t| match t {
            Ty::Unknown => self.var(),
            Ty::Std(n, a) => match std_arity(&n) {
                want if want == 0 || want == a.len() => Ty::Std(n, a),
                want => {
                    let mut a = a.to_vec();
                    a.truncate(want);
                    a.resize_with(want, || self.var());
                    Ty::Std(n, a.into())
                }
            },
            t => t,
        });
        t
    }

    /// Type written in the body.
    fn written(&mut self, t: &Type) -> Ty {
        let t = self.cx.table.lower(t, &self.scope, self.cx.syms);
        let t = self.inst(&t);
        self.fresh(&t)
    }

    /// One step of auto-dereferencing.
    pub fn deref_once(&self, t: &Ty) -> Option<Ty> {
        Some(match t {
            Ty::Ref(_, t) => self.get(t),
            Ty::Std(n, a) => match &**n {
                "Box" | "Rc" | "Arc" | "Cow" | "LazyLock" | "LazyCell" | "Ref" | "RefMut" | "MutexGuard"
                | "RwLockReadGuard" | "RwLockWriteGuard" | "PeekMut" => self.get(a.first()?),
                "Vec" => Ty::Slice(Rc::new(a.first()?.clone())),
                "String" => Ty::Str,
                n if is_extractor(n) => self.get(a.first()?),
                _ => return None,
            },
            Ty::Array(t, _) => Ty::Slice(t.clone()),
            Ty::User(..) => {
                let mut env = Vec::new();
                let id = self.impls(t).find(|&id| {
                    let i = &self.cx.table.impls[id];
                    env.clear();
                    matches!(&i.trait_ref, Some((n, _)) if &**n == "Deref") && match_ty(&i.self_ty, t, &mut env)
                })?;
                self.get(&self.cx.table.impls[id].assoc.get("Target")?.subst(&env))
            }
            _ => return None,
        })
    }

    fn impls<'s>(&'s self, t: &Ty) -> impl Iterator<Item = usize> + 's {
        let of = &self.cx.table.impls_of;
        let callable = self.may_be_fn(t);
        let fits = move |id: &usize| callable || !self.cx.table.impls[*id].of_fns;
        of.get(&head(t)).into_iter().chain(of.get("")).flatten().copied().filter(fits)
    }

    /// Whether a value of type `t` can be a closure or a function.
    fn may_be_fn(&self, t: &Ty) -> bool {
        match self.get(t) {
            Ty::Fn(..) | Ty::Var(_) | Ty::Unknown | Ty::Param(_) | Ty::Proj(..) => true,
            Ty::Ref(_, t) => self.may_be_fn(&t),
            Ty::Std(n, a) => &*n == "Box" && a.first().is_some_and(|t| self.may_be_fn(t)),
            _ => false,
        }
    }

    /// Item type when `t` is used as an `IntoIterator`.
    pub fn items_of(&self, t: &Ty) -> Option<Ty> {
        let t = self.get(t);
        let (by, inner) = match &t {
            Ty::Ref(m, t) => (Some(*m), self.get(t)),
            _ => (None, t.clone()),
        };
        let wrap = |t: &Ty| match by {
            Some(m) => Ty::reference(m, t.clone()),
            None => t.clone(),
        };
        Some(match &inner {
            Ty::Iter(i) => (**i).clone(),
            Ty::Array(t, _) | Ty::Slice(t) => wrap(t),
            Ty::Std(n, a) => match &**n {
                "Range" | "RangeInclusive" | "RangeFrom" | "Receiver" => a.first()?.clone(),
                "Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "BinaryHeap" | "Option" | "Result" | "LinkedList" => {
                    wrap(a.first()?)
                }
                "HashMap" | "BTreeMap" => {
                    let key = match by {
                        Some(_) => Ty::reference(false, a.first()?.clone()),
                        None => a.first()?.clone(),
                    };
                    Ty::tuple(vec![key, wrap(a.get(1)?)])
                }
                "Box" => return self.items_of(a.first()?),
                _ => return None,
            },
            Ty::Param(_) => {
                for b in &self.bounds {
                    if b.subject == inner && matches!(&*b.trait_name, "Iterator" | "IntoIterator" | "DoubleEndedIterator" | "ExactSizeIterator") {
                        return b.binds.iter().find(|(n, _)| &**n == "Item").map(|(_, t)| t.subst(&self.env));
                    }
                }
                return None;
            }
            Ty::User(..) => {
                for id in self.impls(&inner) {
                    let i = &self.cx.table.impls[id];
                    let Some((tr, _)) = &i.trait_ref else { continue };
                    if matches!(&**tr, "Iterator" | "IntoIterator") {
                        let mut env = Vec::new();
                        let refs = matches!(i.self_ty, Ty::Ref(..));
                        if (refs == by.is_some() || &**tr == "Iterator") && match_ty(i.self_ty.peel(), &inner, &mut env) {
                            return i.assoc.get("Item").map(|t| t.subst(&env));
                        }
                    }
                }
                return None;
            }
            _ => return None,
        })
    }

    // ---- Obligations ----

    pub fn later_items(&mut self, of: Ty) -> Ty {
        let v = self.var();
        self.pending.push(Pending::Items(of, v.clone()));
        v
    }

    pub fn later_collect(&mut self, item: Ty) -> Ty {
        let v = self.var();
        self.pending.push(Pending::Collect(item, v.clone()));
        v
    }

    pub fn later_sum(&mut self, item: Ty) -> Ty {
        let v = self.var();
        self.pending.push(Pending::Sum(item, v.clone()));
        v
    }

    fn settle(&mut self) {
        while !self.pending.is_empty() {
            let work = std::mem::take(&mut self.pending);
            let before = work.len();
            for p in work {
                if let Some(p) = self.settle_one(p) {
                    self.pending.push(p);
                }
            }
            if self.pending.len() >= before {
                break;
            }
        }
    }

    fn settle_one(&mut self, p: Pending) -> Option<Pending> {
        match p {
            Pending::Binary(e, op, l, r, out) => {
                if self.is_any(&self.peel(&l)) && !self.is_numeric(&self.peel(&r)) {
                    return Some(Pending::Binary(e, op, l, r, out));
                }
                let t = self.arith(e, op, &l, &r);
                self.unify(&out, &t);
            }
            Pending::Collect(item, c) => match self.get(&c) {
                Ty::Var(_) => return Some(Pending::Collect(item, c)),
                t => self.collect_into(&item, &t),
            },
            Pending::Sum(item, s) => {
                if self.is_any(&self.get(&s)) {
                    return Some(Pending::Sum(item, s));
                }
                let (i, s) = (self.peel(&item), self.get(&s));
                if self.is_numeric(&s) && self.is_numeric(&i) {
                    self.unify(&i, &s);
                }
            }
            Pending::Items(of, v) => {
                if self.is_any(&self.get(&of)) {
                    return Some(Pending::Items(of, v));
                }
                if let Some(i) = self.items_of(&of) {
                    self.unify(&v, &i);
                }
            }
            Pending::Overload(o) => return self.settle_overload(o).map(Pending::Overload),
        }
        None
    }

    /// Bind the call to the only function that fits it. `None` when there is
    /// nothing left to find out.
    fn settle_overload(&mut self, o: Overload) -> Option<Overload> {
        let t = self.peel(&o.ty);
        if self.is_any(&t) {
            return Some(o);
        }
        let ids = self.impls_with(&t, o.by, o.trait_name.as_deref(), &o.name);
        let found = if ids.is_empty() {
            match self.find_method(&t, o.by, o.trait_name.as_deref(), &o.name) {
                Some((fid, env, true)) => (fid, env),
                _ => return None,
            }
        } else {
            let mut fit = ids.into_iter().filter(|&id| self.overload_fits(id, &o));
            let id = fit.next()?;
            if fit.next().is_some() {
                return Some(o);
            }
            (self.cx.table.impls[id].fns[&*o.name], self.impl_env(id, &t))
        };
        let (params, ret) = self.signature(o.e, found.0, found.1, &[]);
        for (a, b) in o.params.iter().zip(&params) {
            self.unify(a, b);
        }
        self.unify(&o.ret, &ret);
        None
    }

    fn overload_fits(&self, id: usize, o: &Overload) -> bool {
        let table = self.cx.table;
        let def = &table.fns[table.impls[id].fns[&*o.name]];
        // The receiver is the same for all of them.
        let skip = usize::from(def.self_kind != super::types::SelfKind::None);
        def.params.iter().zip(&o.params).skip(skip).all(|(p, t)| self.fits(p, t)) && self.fits(&def.ret, &o.ret)
    }

    /// Whether `t` can turn out to be the declared type `pat`.
    fn fits(&self, pat: &Ty, t: &Ty) -> bool {
        let t = self.get(t);
        let all = |a: &[Ty], b: &[Ty]| a.len() == b.len() && a.iter().zip(b).all(|(p, t)| self.fits(p, t));
        match (pat, &t) {
            (Ty::Param(_) | Ty::Proj(..) | Ty::Unknown, _) => true,
            (_, Ty::Var(_)) => match self.kind(&t) {
                Some(Kind::Int) => matches!(pat, Ty::Int(_)),
                Some(Kind::Float) => matches!(pat, Ty::F32 | Ty::F64),
                _ => true,
            },
            (_, Ty::Unknown | Ty::Param(_) | Ty::Proj(..) | Ty::Never) => true,
            (Ty::Tuple(a), Ty::Tuple(b)) => all(a, b),
            (Ty::User(i, a), Ty::User(j, b)) => i == j && all(a, b),
            (Ty::Std(n, a), Ty::Std(m, b)) => n == m && (a.len() != b.len() || all(a, b)),
            (Ty::Dyn(n, a), Ty::Dyn(m, b)) => n == m && all(a, b),
            (Ty::Array(a, _), Ty::Array(b, _)) => self.fits(a, b),
            (Ty::Slice(a), Ty::Slice(b)) | (Ty::Ref(_, a), Ty::Ref(_, b)) | (Ty::Iter(a), Ty::Iter(b)) => self.fits(a, b),
            (Ty::Fn(a, r), Ty::Fn(b, s)) => all(a, b) && self.fits(r, s),
            _ => *pat == t,
        }
    }

    /// Impls of traits for `t` that have a function `name` of their own. `by`
    /// says which reference to a `t` the call has, `None` for the value.
    fn impls_with(&self, t: &Ty, by: Option<bool>, trait_name: Option<&str>, name: &str) -> Vec<usize> {
        if matches!(t, Ty::Var(_) | Ty::Unknown | Ty::Never | Ty::Ref(..) | Ty::Param(_) | Ty::Dyn(..)) {
            return Vec::new();
        }
        let table = self.cx.table;
        let shown = self.resolve(t);
        let fits = |id: &usize| {
            let i = &table.impls[*id];
            i.fns.contains_key(name) && match_ty(i.self_ty.peel(), &shown, &mut Vec::new())
        };
        let ids: Vec<usize> = self.impls(t).filter(fits).collect();
        // A method of the type itself hides those of traits.
        if trait_name.is_none() && ids.iter().any(|&id| table.impls[id].trait_ref.is_none()) {
            return Vec::new();
        }
        let of_trait = |id: &usize| match (&table.impls[*id].trait_ref, trait_name) {
            (Some((n, _)), Some(want)) => **n == *want,
            (tr, _) => tr.is_some(),
        };
        let ids: Vec<usize> = ids.into_iter().filter(of_trait).collect();
        // `impl Tr for X` and `impl Tr for &X`
        let refs = |id: &usize| match table.impls[*id].self_ty {
            Ty::Ref(m, _) => Some(m),
            _ => None,
        };
        let same = |by: Option<bool>| ids.iter().copied().filter(|id| refs(id) == by).collect::<Vec<_>>();
        match (same(by), same(None)) {
            (own, _) if !own.is_empty() => own,
            (_, own) if !own.is_empty() => own,
            _ => ids,
        }
    }

    /// The types of a call that several impls provide a function for. Which
    /// one it is follows from the types of the arguments and the result.
    fn overload(
        &mut self,
        e: *const Expr,
        t: &Ty,
        by: Option<bool>,
        trait_name: Option<&str>,
        name: &str,
    ) -> Option<Sig> {
        let ids = self.impls_with(t, by, trait_name, name);
        if ids.len() < 2 {
            return None;
        }
        let table = self.cx.table;
        let defs: Vec<_> = ids.iter().map(|&id| &table.fns[table.impls[id].fns[name]]).collect();
        let first = defs[0];
        if defs.iter().any(|d| d.params.len() != first.params.len()) {
            return None;
        }
        let params: Vec<Ty> = first.params.iter().map(|_| self.var()).collect();
        let ret = self.var();
        // What all of them agree on is known now.
        for (i, p) in params.iter().enumerate() {
            if !first.params[i].is_open() && defs.iter().all(|d| d.params[i] == first.params[i]) {
                self.unify(p, &first.params[i]);
            }
        }
        if !first.ret.is_open() && defs.iter().all(|d| d.ret == first.ret) {
            self.unify(&ret, &first.ret);
        }
        self.pending.push(Pending::Overload(Overload {
            e,
            ty: t.clone(),
            trait_name: trait_name.map(Rc::from),
            name: name.into(),
            by,
            params: params.clone(),
            ret: ret.clone(),
        }));
        Some((params, ret))
    }

    /// Whether the type derives the comparison `name` and also implements it
    /// for another operand. The runtime tells those apart by the operand.
    fn derives_too(&self, t: &Ty, name: &str) -> bool {
        let tr = match name {
            "eq" | "ne" => "PartialEq",
            "partial_cmp" | "lt" | "le" | "gt" | "ge" => "PartialOrd",
            _ => return false,
        };
        matches!(t, Ty::User(id, _) if self.cx.table.user(*id).derives.iter().any(|d| d == tr))
    }

    fn collect_into(&mut self, item: &Ty, c: &Ty) {
        let Ty::Std(n, a) = c else { return };
        match (&**n, &a[..]) {
            ("Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "BinaryHeap" | "LinkedList", [t]) => {
                self.unify(t, item);
            }
            ("Box" | "Rc" | "Arc", [t]) => {
                if let Ty::Slice(t) = self.get(t) {
                    self.unify(&t, item);
                }
            }
            ("HashMap" | "BTreeMap", [k, v]) => {
                self.unify(item, &Ty::tuple(vec![k.clone(), v.clone()]));
            }
            ("Result" | "Option", [t, rest @ ..]) => {
                if let Ty::Std(m, b) = self.get(item) {
                    if m == *n {
                        if let (Some(e), Some(f)) = (rest.first(), b.get(1)) {
                            self.unify(e, f);
                        }
                        self.pending.push(Pending::Collect(b[0].clone(), t.clone()));
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> BodyTypes {
        self.settle();
        for i in 0..self.vars.len() {
            match self.vars[i] {
                Slot::Free(Kind::Int) => self.vars[i] = Slot::Bound(Ty::Int(IntTy::I32)),
                Slot::Free(Kind::Float) => self.vars[i] = Slot::Bound(Ty::F64),
                _ => {}
            }
        }
        self.settle();
        for p in std::mem::take(&mut self.pending) {
            match p {
                Pending::Sum(item, s) => {
                    let i = self.peel(&item);
                    self.unify(&s, &i);
                }
                Pending::Overload(o) => {
                    // The runtime can still decide by an argument.
                    let table = self.cx.table;
                    let ids = self.impls_with(&self.peel(&o.ty), o.by, o.trait_name.as_deref(), &o.name);
                    let mut rets = ids.iter().map(|&id| &table.fns[table.impls[id].fns[&*o.name]].ret);
                    let first = rets.next();
                    if rets.any(|r| Some(r) != first) {
                        let tr = table.impls[ids[0]].trait_ref.as_ref().map_or_else(|| o.name.clone(), |(n, _)| n.clone());
                        self.out.unclear.insert(o.e, tr);
                    }
                }
                _ => {}
            }
        }
        self.settle();
        let mut out = std::mem::take(&mut self.out);
        for t in out.exprs.values_mut().chain(out.pats.values_mut()) {
            *t = self.close(t);
        }
        for c in out.calls.values_mut() {
            c.env = c.env.iter().map(|t| self.close(t)).collect();
        }
        out
    }

    pub fn is_numeric(&self, t: &Ty) -> bool {
        t.is_number() || matches!(self.kind(t), Some(Kind::Int | Kind::Float))
    }

    // ---- Names ----

    fn declare(&mut self, name: &str, ty: Ty) {
        self.scopes
            .last_mut()
            .unwrap()
            .insert(name.to_owned(), Local { ty, fid: None });
    }

    fn local(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    pub fn segments(&self, p: &Path) -> Vec<String> {
        let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
        match raw.first().and_then(|f| self.scope.uses.get(f)) {
            Some(t) => t.iter().chain(&raw[1..]).cloned().collect(),
            None => raw,
        }
    }

    /// Type named by the leading segments of a path such as `Vec::<u8>::new`.
    fn prefix_ty(&mut self, p: &Path) -> Ty {
        let n = p.segments.len() - 1;
        let prefix = Path {
            segments: p.segments[..n].to_vec(),
            ..p.clone()
        };
        let t = self.cx.table.lower(&Type::path(prefix), &self.scope, self.cx.syms);
        let t = self.inst(&t);
        self.fresh(&t)
    }

    /// The struct or enum variant that a path constructs or matches.
    pub fn ctor(&mut self, p: &Path) -> Option<Ctor> {
        let raw = self.segments(p);
        let last = p.segments.last()?;
        let build = |this: &mut Self, ty: Ty, variant: Option<&str>| -> Option<Ctor> {
            let Ty::User(id, args) = &ty else { return None };
            let u = this.cx.table.user(*id);
            let v = match variant {
                Some(n) if u.is_enum => u.variants.iter().find(|v| v.name == n)?,
                None if !u.is_enum => u.variants.first()?,
                _ => return None,
            };
            let fields = v
                .fields
                .iter()
                .map(|(n, t)| (n.clone(), this.cx.table.apply(u, args, t)))
                .collect::<Vec<_>>();
            let shape = v.shape;
            if !u.bounds.is_empty() {
                let env: Env = u.generics.iter().cloned().zip(args.iter().cloned()).collect();
                this.apply_bounds(&u.bounds, &env);
            }
            let fields = fields.into_iter().map(|(n, t)| (n, this.norm(&t))).collect();
            Some(Ctor { ty, shape, fields })
        };
        if let [one] = &raw[..] {
            if one == "Self" {
                let t = self.scope.self_ty.clone()?;
                let t = self.inst(&t);
                return build(self, t, None);
            }
            let std = match one.as_str() {
                "Some" => (Ty::option(self.var()), 0),
                "Ok" => (Ty::std("Result", vec![self.var(), self.var()]), 0),
                "Err" => (Ty::std("Result", vec![self.var(), self.var()]), 1),
                _ => (Ty::Unknown, 0),
            };
            if std.0 != Ty::Unknown {
                let f = std.0.arg(std.1);
                return Some(Ctor {
                    ty: std.0,
                    shape: Shape::Tuple,
                    fields: vec![("0".into(), f)],
                });
            }
        }
        // `Enum::Variant`, also through `use Enum::*` and `Self::Variant`.
        if raw.len() >= 2 {
            let t = self.prefix_ty(&Path {
                segments: raw
                    .iter()
                    .enumerate()
                    .map(|(i, s)| PathSegment {
                        ident: s.clone(),
                        type_args: match i + 1 == raw.len() {
                            true => Vec::new(),
                            false => self.segment_args(p, s),
                        },
                        bindings: Vec::new(),
                    })
                    .collect(),
                ..p.clone()
            });
            if let Some(c) = build(self, t, raw.last().map(String::as_str)) {
                return Some(c);
            }
        } else {
            let resolved = self.cx.syms.resolve_path(&self.scope.module, &raw);
            if let [prefix @ .., var] = &resolved[..] {
                if !prefix.is_empty() {
                    if let Some(Some(id)) = self.cx.table.user_named("", prefix, self.cx.syms) {
                        let n = self.cx.table.user(id).generics.len();
                        let t = Ty::User(id, (0..n).map(|_| self.var()).collect());
                        if let Some(c) = build(self, t, Some(var)) {
                            return Some(c);
                        }
                    }
                }
            }
        }
        let full = self.cx.syms.resolve_path(&self.scope.module, &raw);
        if let [.., owner, variant] = &full[..] {
            // `match map.entry(k) { Entry::Occupied(e) => .., Entry::Vacant(e) => .. }`
            if owner == "Entry" && matches!(variant.as_str(), "Occupied" | "Vacant") {
                let kv = vec![self.var(), self.var()];
                return Some(Ctor {
                    fields: vec![("0".into(), Ty::std(&format!("{variant}Entry"), kv.clone()))],
                    ty: Ty::std("Entry", kv),
                    shape: Shape::Tuple,
                });
            }
        }
        let name = raw.last().map_or("", String::as_str);
        let ty = Type::path(Path {
            segments: raw
                .iter()
                .map(|s| PathSegment {
                    ident: s.clone(),
                    type_args: self.segment_args(p, s),
                    bindings: Vec::new(),
                })
                .collect(),
            ..p.clone()
        });
        let t = self.written(&ty);
        let t = match t {
            Ty::Std(n, a) if a.is_empty() && is_extractor(&n) => Ty::Std(n, vec![self.var()].into()),
            t => t,
        };
        if let Ty::Std(n, a) = &t {
            if (matches!(&**n, "Reverse" | "Wrapping" | "Saturating") || is_extractor(n)) && a.len() == 1 {
                return Some(Ctor {
                    fields: vec![("0".into(), a[0].clone())],
                    ty: t,
                    shape: Shape::Tuple,
                });
            }
        }
        let _ = (last, name);
        build(self, t, None)
    }

    fn segment_args(&self, p: &Path, name: &str) -> Vec<Type> {
        p.segments
            .iter()
            .find(|s| s.ident == name)
            .map_or_else(Vec::new, |s| s.type_args.clone())
    }

    // ---- Patterns ----

    /// Bind the names of a pattern. `by` is the default binding mode: whether
    /// the value was reached through a shared (`false`) or mutable reference.
    fn pattern(&mut self, p: &Pat, ty: &Ty, by: Option<bool>) {
        let ty = self.get(ty);
        let bind = |this: &mut Self, name: &str, t: Ty| {
            this.out.pats.insert(p, t.clone());
            this.declare(name, t);
        };
        match &p.kind {
            PatKind::Wildcard | PatKind::Rest => {
                self.out.pats.insert(p, ty);
                return;
            }
            PatKind::Ident {
                name,
                is_ref,
                is_mut,
                subpat,
            } => {
                self.out.ref_mut |= *is_ref && *is_mut;
                let t = match (is_ref, by) {
                    (true, _) => Ty::reference(*is_mut, ty.clone()),
                    (_, Some(m)) => Ty::reference(m, ty.clone()),
                    _ => ty.clone(),
                };
                bind(self, name, t);
                if let Some(s) = subpat {
                    self.pattern(s, &ty, by);
                }
                return;
            }
            PatKind::Ref { inner, .. } => {
                let t = match &ty {
                    Ty::Ref(_, t) => self.get(t),
                    Ty::Var(_) => {
                        let v = self.var();
                        self.unify(&ty, &Ty::reference(false, v.clone()));
                        v
                    }
                    t => t.clone(),
                };
                self.pattern(inner, &t, None);
                return;
            }
            PatKind::Or(alts) => {
                for (i, a) in alts.iter().enumerate() {
                    if i == 0 {
                        self.pattern(a, &ty, by);
                        continue;
                    }
                    self.scopes.push(HashMap::new());
                    self.pattern(a, &ty, by);
                    for (n, l) in self.scopes.pop().unwrap() {
                        if let Some(first) = self.local(&n).cloned() {
                            self.unify(&first.ty, &l.ty);
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        let (mut t, mut by) = (ty, by);
        while let Ty::Ref(m, inner) = &t {
            by = Some(by.unwrap_or(true) && *m);
            t = self.get(inner);
        }
        self.out.pats.insert(p, t.clone());
        match &p.kind {
            PatKind::Tuple(ps) => {
                let rest = ps.iter().position(|p| matches!(p.kind, PatKind::Rest));
                if rest.is_none() && self.is_any(&t) {
                    let vs = ps.iter().map(|_| self.var()).collect();
                    let tup = Ty::tuple(vs);
                    self.unify(&t, &tup);
                    t = tup;
                }
                let items: Vec<Ty> = match &t {
                    Ty::Tuple(a) => a.to_vec(),
                    _ => Vec::new(),
                };
                self.sub_patterns(ps, rest, &items, by);
            }
            PatKind::TupleStruct { path, elems } => {
                let items = match self.ctor(path) {
                    Some(c) => {
                        self.unify(&c.ty, &t);
                        c.fields.into_iter().map(|(_, t)| t).collect()
                    }
                    None => Vec::new(),
                };
                let rest = elems.iter().position(|p| matches!(p.kind, PatKind::Rest));
                self.sub_patterns(elems, rest, &items, by);
            }
            PatKind::Struct { path, fields, .. } => {
                let c = self.ctor(path);
                if let Some(c) = &c {
                    self.unify(&c.ty, &t);
                }
                for f in fields {
                    let ft = c
                        .as_ref()
                        .and_then(|c| c.fields.iter().find(|(n, _)| *n == f.name))
                        .map_or(Ty::Unknown, |(_, t)| t.clone());
                    self.pattern(&f.pat, &ft, by);
                }
            }
            PatKind::Slice(ps) => {
                let elem = seq_elem(&t).unwrap_or(Ty::Unknown);
                for p in ps {
                    match &p.kind {
                        PatKind::Ident {
                            subpat: Some(s), ..
                        } if matches!(s.kind, PatKind::Rest) => {
                            self.pattern(p, &Ty::Slice(Rc::new(elem.clone())), by);
                        }
                        _ => self.pattern(p, &elem, by),
                    }
                }
            }
            PatKind::Path(path) => {
                if let Some(c) = self.ctor(path) {
                    self.unify(&c.ty, &t);
                } else if path.segments.len() == 1 {
                    let raw = self.segments(path);
                    let known = raw[0] == "None"
                        || self.local(&raw[0]).is_some_and(|l| l.fid.is_some())
                        || self.constant(&raw).is_some()
                        || self.cx.syms.resolve_path(&self.scope.module, &raw).len() > 1;
                    if !known {
                        let t = match by {
                            Some(m) => Ty::reference(m, t),
                            None => t,
                        };
                        bind(self, &raw[0], t);
                    }
                }
            }
            PatKind::Literal(l) | PatKind::NegLiteral(l) => {
                let lt = self.literal(l);
                self.unify(&self.peel(&lt), &t);
            }
            PatKind::Range { start, end, .. } => {
                for e in [start, end].into_iter().flatten() {
                    self.check(e, &t);
                }
            }
            _ => {}
        }
    }

    fn sub_patterns(&mut self, ps: &[Pat], rest: Option<usize>, items: &[Ty], by: Option<bool>) {
        for (i, p) in ps.iter().enumerate() {
            let at = match rest {
                Some(r) if i == r => continue,
                Some(r) if i > r => (items.len() + i).checked_sub(ps.len()),
                _ => Some(i),
            };
            let t = at.and_then(|i| items.get(i)).cloned().unwrap_or(Ty::Unknown);
            self.pattern(p, &t, by);
        }
    }

    // ---- Statements ----

    /// Make the items of a block visible.
    fn declare_items(&mut self, items: &[&Item]) {
        for it in items {
            if !item_cfg_enabled(&it.attrs, self.cx.is_test) {
                continue;
            }
            match &it.kind {
                ItemKind::Fn(f) => {
                    if let Some(&fid) = self.cx.table.fn_by_ptr.get(&(f as *const _)) {
                        self.declare(&f.name, Ty::Unknown);
                        self.scopes.last_mut().unwrap().get_mut(&f.name).unwrap().fid = Some(fid);
                    }
                }
                ItemKind::Const(c) => {
                    let t = self.written(&c.ty);
                    self.declare(&c.name, t);
                }
                ItemKind::Static(s) => {
                    let t = self.written(&s.ty);
                    self.declare(&s.name, t);
                }
                ItemKind::Use(tree) => {
                    record_use(Rc::make_mut(&mut self.scope.uses), &[], tree, &self.scope.module, self.cx.syms);
                }
                _ => {}
            }
        }
    }

    fn item_values(&mut self, items: &[&Item]) {
        for it in items {
            if let ItemKind::Const(ConstItem { name, value: Some(v), .. }) | ItemKind::Static(StaticItem { name, value: v, .. }) =
                &it.kind
            {
                let t = self.local(name).map_or(Ty::Unknown, |l| l.ty.clone());
                self.check(v, &t);
            }
        }
    }

    fn block(&mut self, b: &Block, want: &Ty) -> Ty {
        self.scopes.push(HashMap::new());
        let uses = self.scope.uses.clone();
        // Items are visible in the whole block.
        let items: Vec<&Item> = b
            .stmts
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::Item(it) => Some(&**it),
                _ => None,
            })
            .collect();
        self.declare_items(&items);
        let mut diverges = false;
        let mut out = Ty::unit();
        for (i, s) in b.stmts.iter().enumerate() {
            if !item_cfg_enabled(&s.attrs, self.cx.is_test) {
                continue;
            }
            match &s.kind {
                StmtKind::Empty => {}
                StmtKind::Item(it) => self.item_values(&[it]),
                StmtKind::Let {
                    pat,
                    ty,
                    init,
                    else_block,
                } => {
                    let want = match ty {
                        Some(t) => self.written(t),
                        None => Ty::Unknown,
                    };
                    let got = init.as_ref().map(|e| self.infer(e, &want));
                    let t = match (&want, got) {
                        (Ty::Unknown, Some(t)) => match self.get(&t) {
                            Ty::Never => {
                                diverges = true;
                                self.var()
                            }
                            t => t,
                        },
                        (Ty::Unknown, None) => self.var(),
                        (w, Some(g)) => {
                            self.coerce(&g, w);
                            w.clone()
                        }
                        (w, None) => w.clone(),
                    };
                    if let Some(b) = else_block {
                        self.block(b, &Ty::Unknown);
                    }
                    self.pattern(pat, &t, None);
                }
                StmtKind::Expr { expr, has_semi } => {
                    let last = b.tail.is_none()
                        && !b.stmts[i + 1..]
                            .iter()
                            .any(|s| item_cfg_enabled(&s.attrs, self.cx.is_test) && !matches!(s.kind, StmtKind::Empty));
                    let is_value = last && !has_semi;
                    let t = self.infer(expr, if is_value { want } else { &Ty::Unknown });
                    diverges |= self.get(&t) == Ty::Never;
                    if is_value {
                        out = t;
                    }
                }
            }
            self.settle();
        }
        if let Some(t) = &b.tail {
            out = self.infer(t, want);
            diverges |= self.get(&out) == Ty::Never;
        }
        self.scope.uses = uses;
        self.scopes.pop();
        if diverges && (out.is_unit() || self.get(&out) == Ty::Never) {
            return Ty::Never;
        }
        out
    }

    // ---- Expressions ----

    /// Infer with an expected type, and coerce to it.
    pub fn check(&mut self, e: &Expr, want: &Ty) -> Ty {
        let t = self.infer(e, want);
        self.coerce(&t, want);
        t
    }

    pub(super) fn infer(&mut self, e: &Expr, want: &Ty) -> Ty {
        let mut t = self.infer_kind(e, want);
        // `let a: [u8; 4] = std::array::from_fn(..)`
        if let Ty::Array(_, n @ Len(None)) = &mut t {
            if let Ty::Array(_, known) = self.get(want) {
                *n = known;
            }
        }
        self.out.exprs.insert(e, t.clone());
        t
    }

    fn literal(&mut self, l: &Literal) -> Ty {
        match l {
            Literal::Int(_, s) => match IntTy::from_suffix(*s) {
                Some(i) => Ty::Int(i),
                None => self.free(Kind::Int),
            },
            Literal::Float(_, FloatSuffix::F32) => Ty::F32,
            Literal::Float(_, FloatSuffix::F64) => Ty::F64,
            Literal::Float(..) => self.free(Kind::Float),
            Literal::Bool(_) => Ty::Bool,
            Literal::Char(_) => Ty::Char,
            Literal::Byte(_) => Ty::Int(IntTy::U8),
            Literal::Str(_) => Ty::reference(false, Ty::Str),
            Literal::ByteStr(b) => Ty::reference(false, Ty::array(Ty::Int(IntTy::U8), u32::try_from(b.len()).ok())),
        }
    }

    /// The common type of two branches.
    fn join(&mut self, a: Ty, b: Ty) -> Ty {
        if self.get(&a) == Ty::Never {
            return b;
        }
        self.coerce(&b, &a);
        a
    }

    fn cond(&mut self, c: &IfCond) {
        match c {
            IfCond::Expr(e) => {
                self.check(e, &Ty::Bool);
            }
            IfCond::Let { pat, expr } => {
                let t = self.infer(expr, &Ty::Unknown);
                self.pattern(pat, &t, None);
            }
            IfCond::Chain(cs) => cs.iter().for_each(|c| self.cond(c)),
        }
    }

    fn infer_kind(&mut self, e: &Expr, want: &Ty) -> Ty {
        let none = &Ty::Unknown;
        match &e.kind {
            ExprKind::Literal(l) => self.literal(l),
            ExprKind::Path(p) => self.path_value(e, p),
            ExprKind::QualifiedPath { ty, as_trait, item } => {
                let t = self.written(ty);
                self.assoc_value(e, &t, as_trait.as_ref(), item)
            }
            ExprKind::Tuple(es) => {
                let w: Vec<Ty> = match self.get(want) {
                    Ty::Tuple(a) if a.len() == es.len() => a.to_vec(),
                    _ => vec![Ty::Unknown; es.len()],
                };
                let ts = es
                    .iter()
                    .zip(&w)
                    .map(|(e, w)| {
                        let t = self.infer(e, w);
                        self.coerced(t, w)
                    })
                    .collect();
                Ty::tuple(ts)
            }
            ExprKind::Array(es) => {
                let elem = self.elem_want(want);
                for e in es {
                    self.check(e, &elem);
                }
                Ty::array(elem, u32::try_from(es.len()).ok())
            }
            ExprKind::Repeat { elem, count } => {
                let t = self.elem_want(want);
                self.check(elem, &t);
                self.check(count, &Ty::Int(IntTy::Usize));
                let n = self.cx.table.length(count, &self.scope.module, self.cx.syms, 0);
                Ty::array(t, n.and_then(|n| u32::try_from(n).ok()))
            }
            ExprKind::Struct { path, fields, rest } => {
                let c = self.ctor(path);
                if let Some(c) = &c {
                    self.expect(&c.ty, want);
                }
                for f in fields {
                    let t = c
                        .as_ref()
                        .and_then(|c| c.fields.iter().find(|(n, _)| *n == f.name))
                        .map_or(Ty::Unknown, |(_, t)| t.clone());
                    self.check(&f.value, &t);
                }
                let t = c.map_or(Ty::Unknown, |c| c.ty);
                if let Some(r) = rest {
                    self.check(r, &t);
                }
                t
            }
            ExprKind::Block(b) | ExprKind::UnsafeBlock(b) => self.block(b, want),
            ExprKind::AsyncBlock { block, .. } => {
                let v = self.var();
                let ret = std::mem::replace(&mut self.ret, v.clone());
                let loops = std::mem::take(&mut self.loops);
                let t = self.block(block, none);
                self.coerce(&t, &v);
                self.loops = loops;
                self.ret = ret;
                Ty::std("Future", vec![v])
            }
            ExprKind::Unary { op, expr } => match op {
                UnOp::Deref => {
                    let w = Ty::Unknown;
                    let t = self.infer(expr, &w);
                    self.settle();
                    let t = self.get(&t);
                    self.deref_once(&t).unwrap_or(Ty::Unknown)
                }
                _ => {
                    let t = self.infer(expr, want);
                    let p = self.peel(&t);
                    let (tr, name) = if *op == UnOp::Neg { ("Neg", "neg") } else { ("Not", "not") };
                    match self.operator(e, tr, name, &p, None) {
                        Some(t) => t,
                        None => p,
                    }
                }
            },
            ExprKind::Ref { is_mut, expr } => {
                let w = match self.get(want) {
                    Ty::Ref(_, t) => match self.get(&t) {
                        // `&vec![..]` may still become a slice.
                        Ty::Slice(t) => Ty::Array(t, Len(None)),
                        Ty::Str | Ty::Dyn(..) => Ty::Unknown,
                        t => t,
                    },
                    _ => Ty::Unknown,
                };
                let t = self.infer(expr, &w);
                Ty::reference(*is_mut, t)
            }
            ExprKind::Binary { op, left, right } => self.binary(e, *op, left, right, want),
            ExprKind::Assign { op, left, right } => {
                let l = self.infer(left, none);
                match op {
                    None => {
                        self.check(right, &l);
                    }
                    Some(op) => {
                        let w = if matches!(op, BinOp::Shl | BinOp::Shr) {
                            Ty::Unknown
                        } else {
                            self.peel(&l)
                        };
                        let r = self.infer(right, if self.is_numeric(&w) { &w } else { none });
                        let lp = self.peel(&l);
                        let (tr, name) = assign_trait(*op);
                        let rp = self.get(&r);
                        if self.operator(e, tr, name, &lp, Some(&rp)).is_none() {
                            self.arith(e, *op, &l, &r);
                        }
                    }
                }
                Ty::unit()
            }
            ExprKind::Cast { expr, ty } => {
                let to = self.written(ty);
                let lit = match &expr.kind {
                    ExprKind::Unary {
                        op: UnOp::Neg,
                        expr,
                    } => expr,
                    _ => expr,
                };
                let t = self.infer(expr, none);
                if matches!(lit.kind, ExprKind::Literal(Literal::Int(_, IntSuffix::None))) {
                    match &to {
                        Ty::Int(_) => self.unify(&t, &to),
                        Ty::Char => self.unify(&t, &Ty::Int(IntTy::U8)),
                        _ => true,
                    };
                }
                to
            }
            ExprKind::Try(inner) => {
                let t = self.infer(inner, none);
                self.settle();
                match self.get(&t) {
                    Ty::Std(n, a) if matches!(&*n, "Option" | "Result") => a[0].clone(),
                    _ => Ty::Unknown,
                }
            }
            ExprKind::Await(inner) => {
                let t = self.infer(inner, none);
                match self.get(&t) {
                    Ty::Std(n, a) if &*n == "Future" => a[0].clone(),
                    _ => Ty::Unknown,
                }
            }
            ExprKind::Call { callee, args } => self.call(callee, args, want),
            ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => self.method_call(e, receiver, method, type_args, args, want),
            ExprKind::Field { receiver, field } => {
                let t = self.infer(receiver, none);
                self.settle();
                self.field_ty(&t, field)
            }
            ExprKind::TupleIndex { receiver, index } => {
                let t = self.infer(receiver, none);
                self.settle();
                self.field_ty(&t, &index.to_string())
            }
            ExprKind::Index { receiver, index } => {
                let r = self.infer(receiver, none);
                let i = self.infer(index, none);
                self.settle();
                self.index_ty(e, &r, &i)
            }
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let w = match self.get(want) {
                    Ty::Std(_, a) if a.len() == 1 => a[0].clone(),
                    _ => Ty::Unknown,
                };
                let v = self.var();
                for e in [start, end].into_iter().flatten() {
                    let t = self.infer(e, &w);
                    self.unify(&v, &t);
                }
                let name = match (start.is_some(), end.is_some(), inclusive) {
                    (true, true, false) => "Range",
                    (true, true, true) => "RangeInclusive",
                    (true, false, _) => "RangeFrom",
                    (false, true, _) => "RangeTo",
                    _ => "RangeFull",
                };
                Ty::std(name, vec![v])
            }
            ExprKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                self.scopes.push(HashMap::new());
                self.cond(cond);
                let a = self.block(then_block, if else_branch.is_some() { want } else { none });
                self.scopes.pop();
                match else_branch {
                    Some(e) => {
                        let b = self.infer(e, want);
                        self.join(a, b)
                    }
                    None => Ty::unit(),
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                let s = self.infer(scrutinee, none);
                self.settle();
                let mut out = Ty::Never;
                for a in arms {
                    self.scopes.push(HashMap::new());
                    self.pattern(&a.pat, &s, None);
                    if let Some(g) = &a.guard {
                        self.check(g, &Ty::Bool);
                    }
                    let t = self.infer(&a.body, want);
                    self.scopes.pop();
                    out = self.join(out, t);
                }
                out
            }
            ExprKind::Loop { label, body } => {
                self.loops.push((label.clone(), Ty::Never));
                self.block(body, none);
                self.loops.pop().unwrap().1
            }
            ExprKind::While { label, cond, body } => {
                self.scopes.push(HashMap::new());
                self.cond(cond);
                self.loops.push((label.clone(), Ty::Never));
                self.block(body, none);
                self.loops.pop();
                self.scopes.pop();
                Ty::unit()
            }
            ExprKind::For {
                label,
                pat,
                iter,
                body,
            } => {
                let t = self.infer(iter, none);
                self.settle();
                let item = self.iter_item(&t).unwrap_or(Ty::Unknown);
                self.scopes.push(HashMap::new());
                self.pattern(pat, &item, None);
                self.loops.push((label.clone(), Ty::Never));
                self.block(body, none);
                self.loops.pop();
                self.scopes.pop();
                Ty::unit()
            }
            ExprKind::Break { label, value } => {
                let t = match value {
                    Some(v) => self.infer(v, none),
                    None => Ty::unit(),
                };
                let at = match label {
                    None => self.loops.len().checked_sub(1),
                    Some(_) => self.loops.iter().rposition(|(l, _)| l == label),
                };
                if let Some(i) = at {
                    let old = self.loops[i].1.clone();
                    self.loops[i].1 = self.join(old, t);
                }
                Ty::Never
            }
            ExprKind::Continue { .. } => Ty::Never,
            ExprKind::Return(v) => {
                if let Some(v) = v {
                    let r = self.ret.clone();
                    self.check(v, &r);
                }
                Ty::Never
            }
            ExprKind::Closure {
                is_async,
                params,
                ret_type,
                body,
                ..
            } => {
                let (wp, wr) = match self.get(want) {
                    Ty::Fn(p, r) if p.len() == params.len() => (p.to_vec(), (*r).clone()),
                    _ => (vec![Ty::Unknown; params.len()], Ty::Unknown),
                };
                self.scopes.push(HashMap::new());
                let mut pts = Vec::with_capacity(params.len());
                for ((p, t), w) in params.iter().zip(&wp) {
                    let pt = match t {
                        Some(t) => {
                            let t = self.written(t);
                            self.unify(&t, w);
                            t
                        }
                        None => match w {
                            Ty::Unknown => self.var(),
                            w => w.clone(),
                        },
                    };
                    self.pattern(p, &pt, None);
                    pts.push(pt);
                }
                let r = match ret_type {
                    Some(t) => self.written(t),
                    None => match &wr {
                        Ty::Unknown => self.var(),
                        w => w.clone(),
                    },
                };
                let ret = std::mem::replace(&mut self.ret, r.clone());
                let loops = std::mem::take(&mut self.loops);
                let t = self.infer(body, &r);
                self.coerce(&t, &r);
                if self.get(&t) == Ty::Never && self.is_any(&self.get(&r)) {
                    self.unify(&r, &Ty::unit());
                }
                self.loops = loops;
                self.ret = ret;
                self.scopes.pop();
                let r = if *is_async { Ty::std("Future", vec![r]) } else { r };
                Ty::Fn(pts.into(), Rc::new(r))
            }
            ExprKind::MacroCall(mc) => self.macro_call(mc, want),
        }
    }

    fn coerced(&mut self, t: Ty, want: &Ty) -> Ty {
        self.coerce(&t, want);
        match self.get(want) {
            Ty::Unknown | Ty::Var(_) => t,
            w => w,
        }
    }

    fn elem_want(&mut self, want: &Ty) -> Ty {
        match seq_elem(&self.get(want)) {
            Some(t) => t,
            None => self.var(),
        }
    }

    fn macro_call(&mut self, mc: &MacroCall, want: &Ty) -> Ty {
        let none = Ty::Unknown;
        let name = mc.path.last_ident();
        let Ok(m) = self.cx.macros.get(mc, self.cx.syms, self.cx.source) else {
            return Ty::Unknown;
        };
        let string = Ty::string();
        match (&*m, name) {
            (Mac::Expr(e), _) => return self.infer(e, want),
            (Mac::Repeat(a, n), _) => {
                let t = self.elem_want(want);
                self.check(a, &t);
                self.check(n, &Ty::Int(IntTy::Usize));
                return Ty::std("Vec", vec![t]);
            }
            (Mac::Args(es), "vec") => {
                let t = self.elem_want(want);
                for e in es {
                    self.check(e, &t);
                }
                return Ty::std("Vec", vec![t]);
            }
            (Mac::Args(es), _) => {
                let ts: Vec<Ty> = es.iter().map(|e| self.infer(e, &none)).collect();
                return match (name, &ts[..]) {
                    ("dbg", [t]) => t.clone(),
                    ("dbg", _) => Ty::tuple(ts),
                    ("join", ts) => Ty::tuple(
                        ts.iter()
                            .map(|t| match self.get(t) {
                                Ty::Std(n, a) if &*n == "Future" => a[0].clone(),
                                _ => Ty::Unknown,
                            })
                            .collect(),
                    ),
                    ("select", ts) => ts.iter().find(|t| !matches!(t, Ty::Never)).cloned().unwrap_or(Ty::Never),
                    _ => Ty::Unknown,
                };
            }
            (Mac::Log(..) | Mac::Json(_), _) => {
                m.exprs().for_each(|e| {
                    self.infer(e, &none);
                });
                if matches!(*m, Mac::Json(_)) {
                    return Ty::std("Value", vec![]);
                }
            }
            (Mac::Format(args, fmt), _) => {
                match &args[..] {
                    [a, b] => {
                        let l = self.infer(a, &none);
                        let w = self.get(&l);
                        let r = self.infer(b, &w);
                        self.compare(&l, &r);
                    }
                    args => args.iter().for_each(|a| {
                        self.infer(a, &none);
                    }),
                }
                if let Some(f) = fmt {
                    self.infer(&f.template, &none);
                    for e in f.positional.iter().chain(f.named.iter().map(|(_, e)| e)) {
                        self.infer(e, &none);
                    }
                }
            }
            (Mac::Tokens, _) => {}
        }
        match name {
            "format" => string,
            "panic" | "todo" | "unimplemented" | "unreachable" | "bail" => Ty::Never,
            "write" | "writeln" => Ty::std("Result", vec![Ty::unit(), Ty::std("fmt::Error", vec![])]),
            "stringify" | "concat" | "file" | "module_path" | "include_str" | "env" => {
                Ty::reference(false, Ty::Str)
            }
            "line" | "column" => Ty::Int(IntTy::U32),
            "cfg" => Ty::Bool,
            "println" | "print" | "eprintln" | "eprint" | "assert" | "debug_assert" | "assert_eq" | "assert_ne"
            | "debug_assert_eq" | "debug_assert_ne" => Ty::unit(),
            _ => Ty::Unknown,
        }
    }

    // ---- Operators ----

    fn compare(&mut self, l: &Ty, r: &Ty) {
        let (l, r) = (self.peel(l), self.peel(r));
        if !(l.is_stringy() || r.is_stringy()) {
            self.unify(&l, &r);
        }
    }

    fn binary(&mut self, e: &Expr, op: BinOp, left: &Expr, right: &Expr, want: &Ty) -> Ty {
        let none = Ty::Unknown;
        match op {
            BinOp::And | BinOp::Or => {
                self.check(left, &Ty::Bool);
                self.check(right, &Ty::Bool);
                Ty::Bool
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let l = self.infer(left, &none);
                let w = self.get(&l);
                let r = self.infer(right, &w);
                self.compare(&l, &r);
                Ty::Bool
            }
            _ => {
                let w = self.get(want);
                let w = if self.is_numeric(&w) { w } else { Ty::Unknown };
                let l = self.infer(left, &w);
                let r = self.infer(right, &none);
                self.arith(e, op, &l, &r)
            }
        }
    }

    /// Resolve an operator to the method of a user impl of `tr`.
    fn operator(&mut self, e: *const Expr, tr: &str, name: &str, l: &Ty, r: Option<&Ty>) -> Option<Ty> {
        let lp = self.peel(l);
        if !matches!(lp, Ty::User(..)) && !matches!(r.map(|r| self.peel(r)), Some(Ty::User(..))) {
            return None;
        }
        let mut best: Option<(usize, usize, Env)> = None;
        let heads: Vec<Ty> = match self.kind(&lp) {
            Some(Kind::Float) => vec![Ty::F64, Ty::F32],
            Some(Kind::Int) => IntTy::ALL.iter().map(|i| Ty::Int(*i)).collect(),
            _ => vec![lp],
        };
        for h in &heads {
            for id in self.impls(h) {
                let i = &self.cx.table.impls[id];
                let Some((t, args)) = &i.trait_ref else { continue };
                let Some(&fid) = i.fns.get(name).filter(|_| &**t == tr) else { continue };
                let mut env = Vec::new();
                if !match_ty(i.self_ty.peel(), &self.resolve(h), &mut env) {
                    continue;
                }
                let mut score = usize::from(matches!(i.self_ty, Ty::Ref(..)) == matches!(l, Ty::Ref(..)));
                if let Some(r) = r {
                    let r = self.resolve(r);
                    let want = args.first().cloned().unwrap_or_else(|| i.self_ty.clone());
                    if !match_ty(want.peel(), r.peel(), &mut env) {
                        continue;
                    }
                    score += usize::from(matches!(want, Ty::Ref(..)) == matches!(r, Ty::Ref(..)));
                }
                if best.as_ref().map_or(true, |(s, ..)| score > *s) {
                    best = Some((score, fid, env));
                }
            }
        }
        let (_, fid, env) = best?;
        let def = &self.cx.table.fns[fid];
        let i = &self.cx.table.impls[def.impl_id?];
        let sub: Env = def
            .generics
            .iter()
            .map(|g| {
                let known = env.iter().find(|(n, _)| n == g).map(|(_, t)| t.clone());
                (g.clone(), known.unwrap_or_else(|| self.var()))
            })
            .collect();
        self.unify(l, i.self_ty.peel().subst(&sub).peel());
        if let (Some(r), Some(p)) = (r, def.params.get(1)) {
            let p = p.subst(&sub);
            let (r, p) = (self.peel(r), self.peel(&p));
            self.unify(&r, &p);
        }
        self.out.calls.insert(
            e,
            Target {
                fid,
                env: sub.iter().map(|(_, t)| t.clone()).collect(),
            },
        );
        let ret = def.ret.subst(&sub);
        Some(self.norm(&ret))
    }

    fn arith(&mut self, e: *const Expr, op: BinOp, l: &Ty, r: &Ty) -> Ty {
        let (tr, name) = op_trait(op);
        let (ls, rs) = (self.get(l), self.get(r));
        if let Some(t) = self.operator(e, tr, name, &ls, Some(&rs)) {
            return t;
        }
        let (a, b) = (self.peel(&ls), self.peel(&rs));
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        if self.is_numeric(&a) {
            if !shift && (self.is_numeric(&b) || matches!(b, Ty::Var(_))) {
                self.unify(&a, &b);
            }
            if matches!(&b, Ty::Std(n, _) if &**n == "Duration") {
                return b;
            }
            return a;
        }
        if self.is_any(&a) {
            if self.is_numeric(&b) && !shift {
                self.unify(&a, &b);
                return a;
            }
            let v = self.var();
            self.pending.push(Pending::Binary(e, op, a, b, v.clone()));
            return v;
        }
        match (&a, &b) {
            (Ty::Std(n, _), Ty::Std(m, _)) if &**n == "Instant" && &**m == "Instant" => Ty::std("Duration", vec![]),
            (Ty::Std(n, _), _) if matches!(&**n, "String" | "Duration" | "Instant" | "HashSet" | "BTreeSet" | "Wrapping") => a,
            (Ty::Bool, _) => a,
            (Ty::Param(_), _) => {
                for x in &self.bounds {
                    if x.subject == a && &*x.trait_name == tr {
                        if let Some((_, t)) = x.binds.first() {
                            return t.subst(&self.env);
                        }
                    }
                }
                Ty::Unknown
            }
            _ => Ty::Unknown,
        }
    }

    fn field_ty(&mut self, t: &Ty, name: &str) -> Ty {
        let mut t = self.get(t);
        for _ in 0..12 {
            match &t {
                Ty::User(..) => {
                    if let Some(f) = self.cx.table.field(&t, name) {
                        return self.norm(&f);
                    }
                }
                Ty::Tuple(a) => {
                    return name.parse::<usize>().ok().and_then(|i| a.get(i).cloned()).unwrap_or(Ty::Unknown);
                }
                Ty::Std(n, a) => match (&**n, name) {
                    ("Reverse" | "Wrapping", "0") => return a[0].clone(),
                    (n, "0") if is_extractor(n) && a.len() == 1 => return a[0].clone(),
                    ("Range", "start" | "end") => return a[0].clone(),
                    _ => {}
                },
                _ => {}
            }
            match self.deref_once(&t) {
                Some(n) => t = n,
                None => break,
            }
        }
        Ty::Unknown
    }

    fn index_ty(&mut self, e: &Expr, r: &Ty, i: &Ty) -> Ty {
        let i = self.peel(i);
        let range = matches!(&i, Ty::Std(n, _) if n.starts_with("Range"));
        let mut t = self.get(r);
        for _ in 0..12 {
            match &t {
                Ty::User(..) => {
                    if let Some(ret) = self.operator(e, "Index", "index", &t.clone(), Some(&i)) {
                        return match self.get(&ret) {
                            Ty::Ref(_, t) => (*t).clone(),
                            t => t,
                        };
                    }
                }
                Ty::Std(n, a) if matches!(&**n, "HashMap" | "BTreeMap") => return a[1].clone(),
                Ty::Std(n, _) if &**n == "Value" => return t.clone(),
                Ty::Std(n, a) if &**n == "VecDeque" => {
                    self.unify(&i, &Ty::Int(IntTy::Usize));
                    return a[0].clone();
                }
                Ty::Str => return Ty::Str,
                Ty::Slice(x) | Ty::Array(x, _) => {
                    if range {
                        self.unify(&i.arg(0), &Ty::Int(IntTy::Usize));
                        return Ty::Slice(x.clone());
                    }
                    self.unify(&i, &Ty::Int(IntTy::Usize));
                    return (**x).clone();
                }
                _ => {}
            }
            match self.deref_once(&t) {
                Some(n) => t = n,
                None => break,
            }
        }
        Ty::Unknown
    }

    /// Item type of the expression a `for` loop runs over.
    fn iter_item(&mut self, t: &Ty) -> Option<Ty> {
        let i = self.items_of(t)?;
        Some(self.norm(&i))
    }

    // ---- Calls ----

    /// Value of a constant or static: its type.
    fn constant(&self, raw: &[String]) -> Option<Ty> {
        let (q, _) = self.cx.syms.lookup_static_global(&self.scope.module, raw)?;
        self.cx.table.consts.get(&q).map(|(t, _)| t.clone())
    }

    fn fn_value(&mut self, e: &Expr, fid: usize, known: Env, targs: &[Type]) -> Ty {
        let (params, ret) = self.signature(e, fid, known, targs);
        Ty::Fn(params.into(), Rc::new(ret))
    }

    /// Instantiate a function at `e` and record it as the target there.
    fn signature(&mut self, e: *const Expr, fid: usize, known: Env, targs: &[Type]) -> Sig {
        let def = &self.cx.table.fns[fid];
        let mut explicit = targs.iter().map(|t| self.cx.table.lower(t, &self.scope, self.cx.syms)).collect::<Vec<_>>().into_iter();
        let mut env: Env = Vec::with_capacity(def.generics.len());
        for (i, g) in def.generics.iter().enumerate() {
            let fixed = def.fixed.iter().find(|(n, _)| n == g);
            if fixed.is_some() && i >= def.outer_generics && !g.starts_with("impl#") {
                explicit.next();
            }
            let t = match known.iter().find(|(n, _)| n == g).or(fixed) {
                Some((_, t)) => t.clone(),
                None if i >= def.outer_generics && !g.starts_with("impl#") => match explicit.next() {
                    Some(t) => {
                        let t = self.inst(&t);
                        self.fresh(&t)
                    }
                    None => self.var(),
                },
                None => self.var(),
            };
            env.push((g.clone(), t));
        }
        self.apply_bounds(&def.bounds, &env);
        self.out.calls.insert(
            e,
            Target {
                fid,
                env: env.iter().map(|(_, t)| t.clone()).collect(),
            },
        );
        let params = def.params.iter().map(|t| self.norm(&t.subst(&env))).collect();
        let ret = self.norm(&def.ret.subst(&env));
        (params, ret)
    }

    /// Closure parameters get their types from `F: Fn(A) -> B`, and items from
    /// `I: Iterator<Item = T>`.
    fn apply_bounds(&mut self, bounds: &[Bound], env: &Env) {
        for b in bounds {
            let s = b.subject.subst(env);
            let b = Bound {
                subject: s.clone(),
                trait_name: b.trait_name.clone(),
                args: b.args.iter().map(|t| t.subst(env)).collect(),
                binds: b.binds.iter().map(|(n, t)| (n.clone(), t.subst(env))).collect(),
            };
            if let Some(t @ Ty::Fn(..)) = bound_ty(&b) {
                if self.is_any(&self.get(&s)) {
                    self.unify(&s, &t);
                }
            } else if matches!(&*b.trait_name, "Iterator" | "IntoIterator" | "DoubleEndedIterator" | "ExactSizeIterator") {
                if let Some((_, t)) = b.binds.iter().find(|(n, _)| &**n == "Item") {
                    self.pending.push(Pending::Items(s, t.clone()));
                }
            }
        }
    }

    /// Check arguments against parameter types, closures last.
    fn arguments(&mut self, args: &[Expr], params: &[Ty]) {
        for closures in [false, true] {
            for (i, a) in args.iter().enumerate() {
                if matches!(a.kind, ExprKind::Closure { .. }) == closures {
                    let p = params.get(i).cloned().unwrap_or(Ty::Unknown);
                    let p = self.norm(&p);
                    self.check(a, &p);
                }
            }
            if !self.pending.is_empty() {
                self.settle();
            }
        }
    }

    fn finish_call(&mut self, sig: Sig, args: &[Expr], want: &Ty) -> Ty {
        self.expect(&sig.1, want);
        self.arguments(args, &sig.0);
        self.norm(&sig.1)
    }

    fn path_value(&mut self, e: &Expr, p: &Path) -> Ty {
        if let [one] = &p.segments[..] {
            if let Some(l) = self.local(&one.ident).cloned() {
                return match l.fid {
                    Some(fid) => self.fn_value(e, fid, Vec::new(), &one.type_args),
                    None => l.ty,
                };
            }
            if one.ident == "None" {
                return Ty::option(self.var());
            }
        }
        let raw = self.segments(p);
        let targs = &p.segments[p.segments.len() - 1].type_args;
        if let Some((q, _)) = self.cx.syms.lookup_fn_global(&self.scope.module, &raw) {
            if let Some(&fid) = self.cx.table.fn_by_name.get(&q) {
                return self.fn_value(e, fid, Vec::new(), targs);
            }
        }
        if let Some(t) = self.constant(&raw) {
            return t;
        }
        if let Some(c) = self.ctor(p) {
            return match c.shape {
                Shape::Tuple => Ty::Fn(c.fields.into_iter().map(|(_, t)| t).collect(), Rc::new(c.ty)),
                _ => c.ty,
            };
        }
        // A library function, also one that is imported by itself.
        let known = self.cx.syms.resolve_path(&self.scope.module, &raw);
        if let Some(t) = self.module_fn(&known) {
            // `serde_json::from_str::<T>` names what the result holds.
            if let ([one, ..], Ty::Fn(_, r)) = (targs.as_slice(), &t) {
                if let ("serde_json", Ty::Std(_, a)) = (known[0].as_str(), &**r) {
                    let want = self.written(one);
                    self.unify(&a[0], &want);
                }
            }
            return t;
        }
        if p.segments.len() < 2 {
            return Ty::Unknown;
        }
        let name = &p.segments[p.segments.len() - 1].ident;
        // A trait used as the type: `Default::default`, `Shape::area`.
        let parent = &p.segments[p.segments.len() - 2].ident;
        if let ("Into", "into") | ("From", "from") = (parent.as_str(), name.as_str()) {
            return Ty::Fn([self.var()].into(), Rc::new(self.var()));
        }
        if let ("FromStr", "from_str") = (parent.as_str(), name.as_str()) {
            let text = Ty::reference(false, Ty::Str);
            return Ty::Fn([text].into(), Rc::new(Ty::std("Result", vec![self.var(), self.var()])));
        }
        if matches!(parent.as_str(), "Deserialize" | "DeserializeOwned" | "Serialize") && !self.cx.table.traits.contains_key(parent.as_str()) {
            let t = self.var();
            return self.serde_assoc(&t, name).unwrap_or(Ty::Unknown);
        }
        if self.cx.table.traits.contains_key(parent.as_str())
            || matches!(parent.as_str(), "Default" | "From" | "Into" | "Iterator" | "FromStr" | "FromIterator")
        {
            let t = self.var();
            return self.assoc_value(e, &t, Some(&Path::simple(parent.clone(), p.span)), name);
        }
        let mut full = p.clone();
        for (s, r) in full.segments.iter_mut().zip(&raw) {
            if raw.len() == p.segments.len() {
                s.ident = r.clone();
            }
        }
        let t = self.prefix_ty(&full);
        self.assoc_value(e, &t, None, name)
    }

    /// `<ty as tr>::name` as a value.
    fn assoc_value(&mut self, e: &Expr, ty: &Ty, tr: Option<&Path>, name: &str) -> Ty {
        let targs: &[Type] = match &e.kind {
            ExprKind::Path(p) => &p.segments[p.segments.len() - 1].type_args,
            _ => &[],
        };
        let ty = self.get(ty);
        let trait_name = tr.map(Path::last_ident);
        if let Some((params, ret)) = self.overload(e, &ty, None, trait_name, name) {
            return Ty::Fn(params.into(), Rc::new(ret));
        }
        if let Some((fid, env, is_static)) = self.find_method(&ty, None, trait_name, name) {
            let t = self.fn_value(e, fid, env, targs);
            if !is_static {
                self.out.calls.remove(&(e as *const _));
            }
            return t;
        }
        if let (Some(tr), true) = (tr, self.is_any(&ty)) {
            let def = self.cx.table.traits.get(tr.last_ident());
            if let Some(&fid) = def.and_then(|d| d.fns.get(name)) {
                let t = self.fn_value(e, fid, vec![("Self".into(), ty.clone())], targs);
                self.out.calls.remove(&(e as *const _));
                if let (Ty::Fn(params, ret), true) = (&t, targs.is_empty()) {
                    self.pending.push(Pending::Overload(Overload {
                        e,
                        ty,
                        trait_name: Some(tr.last_ident().into()),
                        name: name.into(),
                        by: None,
                        params: params.to_vec(),
                        ret: (**ret).clone(),
                    }));
                }
                return t;
            }
        }
        if let Ty::User(id, _) = &ty {
            let q = format!("{}::{name}", self.cx.table.user(*id).qname);
            if let Some((t, _)) = self.cx.table.consts.get(&q) {
                return t.clone();
            }
        }
        let targs: Vec<Ty> = targs.iter().map(|t| self.written(t)).collect();
        match self.std_assoc(&ty, name, &targs) {
            Some(t) => t,
            None => {
                // `i32::max(a, b)`: a method called with its receiver first.
                match self.std_method(&ty, name, &[], &targs) {
                    Some((mut params, ret)) => {
                        params.insert(0, Ty::Unknown);
                        Ty::Fn(params.into(), Rc::new(ret))
                    }
                    None => Ty::Unknown,
                }
            }
        }
    }

    fn call(&mut self, callee: &Expr, args: &[Expr], want: &Ty) -> Ty {
        let f = self.infer(callee, &Ty::Unknown);
        let f = self.callable(&f);
        match f {
            Some((params, ret)) => self.finish_call((params, ret), args, want),
            None => {
                self.arguments(args, &[]);
                Ty::Unknown
            }
        }
    }

    pub fn callable(&self, t: &Ty) -> Option<Sig> {
        let mut t = self.get(t);
        for _ in 0..8 {
            if let Ty::Fn(p, r) = &t {
                return Some((p.to_vec(), (**r).clone()));
            }
            if let Ty::Param(_) = &t {
                let b = self.bounds.iter().find(|b| b.subject == t && b.trait_name.starts_with("Fn"))?;
                t = bound_ty(b)?.subst(&self.env);
                continue;
            }
            t = self.deref_once(&t)?;
        }
        None
    }

    fn method_call(
        &mut self,
        e: &Expr,
        receiver: &Expr,
        name: &str,
        targs: &[Type],
        args: &[Expr],
        want: &Ty,
    ) -> Ty {
        let r = self.infer(receiver, &Ty::Unknown);
        if self.is_any(&self.get(&r)) {
            self.settle();
        }
        let mut t = self.get(&r);
        let mut wtargs: Option<Vec<Ty>> = None;
        let mut by = None;
        for _ in 0..12 {
            let shared = self.derives_too(&t, name);
            if let Some((params, ret)) = self.overload(e, &t, by, None, name).filter(|_| !shared) {
                return self.finish_call((params.into_iter().skip(1).collect(), ret), args, want);
            }
            if let Some((fid, env, is_static)) = self.find_method(&t, by, None, name).filter(|_| !shared) {
                let (params, ret) = self.signature(e, fid, env, targs);
                if !is_static {
                    self.out.calls.remove(&(e as *const _));
                }
                if let Some(p) = params.first() {
                    let (p, t) = (self.peel(p), self.peel(&t));
                    self.unify(&p, &t);
                }
                return self.finish_call((params.into_iter().skip(1).collect(), ret), args, want);
            }
            if wtargs.is_none() {
                wtargs = Some(targs.iter().map(|t| self.written(t)).collect());
            }
            if let Some(sig) = self.std_method(&t, name, args, wtargs.as_deref().unwrap_or(&[])) {
                return self.finish_call(sig, args, want);
            }
            by = match &t {
                Ty::Ref(m, _) => Some(*m),
                _ => None,
            };
            match self.deref_once(&t) {
                Some(n) => t = n,
                None => break,
            }
        }
        if let Some(sig) = self.common_method(name, &r, args, wtargs.as_deref().unwrap_or(&[])) {
            return self.finish_call(sig, args, want);
        }
        self.arguments(args, &[]);
        Ty::Unknown
    }

    /// Signature of a method that gives the same type for every type of `std`
    /// that has it, for a receiver ZIPP knows no methods of.
    fn common_method(&mut self, name: &str, receiver: &Ty, args: &[Expr], targs: &[Ty]) -> Option<Sig> {
        let table = self.cx.table;
        if table.impls.iter().any(|i| i.fns.contains_key(name)) || table.traits.values().any(|t| t.fns.contains_key(name)) {
            return None;
        }
        let ret = match (name, args.len()) {
            ("parse", 0) => return self.std_method(&Ty::Str, name, args, targs),
            ("by_ref", 0) => receiver.clone(),
            // The body of a request or response.
            ("json", 0) => {
                let body = targs.first().cloned().unwrap_or_else(|| self.var());
                Ty::std("Result", vec![body, Ty::Unknown])
            }
            ("len" | "count" | "capacity", 0) => Ty::Int(IntTy::Usize),
            ("is_empty" | "is_some" | "is_none" | "is_ok" | "is_err", 0) => Ty::Bool,
            ("to_string", 0) => Ty::string(),
            ("read" | "read_to_end" | "read_to_string" | "read_line" | "write", 1) | ("read_until", 2) => {
                Ty::std("Result", vec![Ty::Int(IntTy::Usize), Ty::std("io::Error", vec![])])
            }
            _ => return None,
        };
        Some((args.iter().map(|_| Ty::Unknown).collect(), ret))
    }

    /// A method of a user impl or trait on exactly this type. The flag tells
    /// whether the function is known, rather than just its signature.
    /// The function that `name` means on exactly the type `t`, in the trait
    /// `trait_name` when that is written.
    fn find_method(
        &mut self,
        t: &Ty,
        by: Option<bool>,
        trait_name: Option<&str>,
        name: &str,
    ) -> Option<(usize, Env, bool)> {
        match t {
            Ty::Var(_) | Ty::Unknown | Ty::Never => return None,
            Ty::Ref(..) => return None,
            Ty::Param(_) => {
                let traits: Vec<Rc<str>> = self
                    .bounds
                    .iter()
                    .filter(|b| b.subject == *t)
                    .map(|b| b.trait_name.clone())
                    .collect();
                return traits.iter().find_map(|tr| self.trait_method(tr, name, t, &[]));
            }
            Ty::Dyn(tr, args) => return self.trait_method(tr, name, t, args),
            _ => {}
        }
        let table = self.cx.table;
        let ids: Vec<usize> = self.impls(t).collect();
        let shown = self.resolve(t);
        let of_trait = |i: &super::types::ImplDef| match (&i.trait_ref, trait_name) {
            (Some((n, _)), Some(want)) => **n == *want,
            (None, Some(_)) => false,
            _ => true,
        };
        let of = self.impls_with(t, by, trait_name, name);
        for inherent in [true, false] {
            for &id in if inherent || of.is_empty() { &ids } else { &of } {
                let i = &table.impls[id];
                if i.trait_ref.is_none() != inherent || !of_trait(i) {
                    continue;
                }
                let Some(&fid) = i.fns.get(name) else { continue };
                let mut m = Vec::new();
                if !match_ty(i.self_ty.peel(), &shown, &mut m) {
                    continue;
                }
                return Some((fid, self.impl_env(id, t), true));
            }
        }
        // A default method of a trait that the type implements.
        for &id in &ids {
            let i = &table.impls[id];
            let Some((tr, targs)) = &i.trait_ref else { continue };
            let Some(def) = table.traits.get(tr).filter(|_| of_trait(i)) else { continue };
            let Some(&fid) = def.fns.get(name) else { continue };
            let mut m = Vec::new();
            if table.fns[fid].item.body.is_none() || !match_ty(i.self_ty.peel(), &shown, &mut m) {
                continue;
            }
            let ienv: Env = i.generics.iter().map(|g| (g.clone(), self.var())).collect();
            let st = i.self_ty.peel().subst(&ienv);
            self.unify(&st, t);
            let mut env: Env = vec![("Self".into(), t.clone())];
            for (g, a) in def.generics.iter().skip(1).zip(targs) {
                env.push((g.clone(), a.subst(&ienv)));
            }
            return Some((fid, env, true));
        }
        None
    }

    /// Variables for the generics of an impl that applies to `t`.
    fn impl_env(&mut self, id: usize, t: &Ty) -> Env {
        let i = &self.cx.table.impls[id];
        let env: Env = i.generics.iter().map(|g| (g.clone(), self.var())).collect();
        let st = i.self_ty.peel().subst(&env);
        self.unify(&st, t);
        env
    }

    fn trait_method(&mut self, tr: &str, name: &str, t: &Ty, args: &[Ty]) -> Option<(usize, Env, bool)> {
        let table = self.cx.table;
        let def = table.traits.get(tr)?;
        if let Some(&fid) = def.fns.get(name) {
            let mut env: Env = vec![("Self".into(), t.clone())];
            env.extend(def.generics.iter().skip(1).cloned().zip(args.iter().cloned()));
            return Some((fid, env, false));
        }
        def.supers.iter().find_map(|s| self.trait_method(s, name, t, &[]))
    }
}

pub(super) fn seq_elem(t: &Ty) -> Option<Ty> {
    match t {
        Ty::Array(t, _) | Ty::Slice(t) => Some((**t).clone()),
        Ty::Std(n, a) if &**n == "Vec" => a.first().cloned(),
        _ => None,
    }
}

pub(super) fn op_trait(op: BinOp) -> (&'static str, &'static str) {
    match op {
        BinOp::Add => ("Add", "add"),
        BinOp::Sub => ("Sub", "sub"),
        BinOp::Mul => ("Mul", "mul"),
        BinOp::Div => ("Div", "div"),
        BinOp::Rem => ("Rem", "rem"),
        BinOp::BitAnd => ("BitAnd", "bitand"),
        BinOp::BitOr => ("BitOr", "bitor"),
        BinOp::BitXor => ("BitXor", "bitxor"),
        BinOp::Shl => ("Shl", "shl"),
        BinOp::Shr => ("Shr", "shr"),
        _ => ("", ""),
    }
}

pub(super) fn assign_trait(op: BinOp) -> (&'static str, &'static str) {
    match op {
        BinOp::Add => ("AddAssign", "add_assign"),
        BinOp::Sub => ("SubAssign", "sub_assign"),
        BinOp::Mul => ("MulAssign", "mul_assign"),
        BinOp::Div => ("DivAssign", "div_assign"),
        BinOp::Rem => ("RemAssign", "rem_assign"),
        BinOp::BitAnd => ("BitAndAssign", "bitand_assign"),
        BinOp::BitOr => ("BitOrAssign", "bitor_assign"),
        BinOp::BitXor => ("BitXorAssign", "bitxor_assign"),
        BinOp::Shl => ("ShlAssign", "shl_assign"),
        BinOp::Shr => ("ShrAssign", "shr_assign"),
        _ => ("", ""),
    }
}

/// Number of type arguments of a standard type whose arguments matter here.
fn std_arity(name: &str) -> usize {
    match name {
        "Vec" | "VecDeque" | "Option" | "Box" | "Rc" | "Arc" | "Weak" | "Cell" | "RefCell" | "HashSet"
        | "BTreeSet" | "BinaryHeap" | "Mutex" | "RwLock" | "Reverse" | "Wrapping" | "Range" | "RangeInclusive"
        | "RangeFrom" | "RangeTo" | "Cow" | "OnceCell" | "OnceLock" | "LazyLock" | "LazyCell" | "Sender"
        | "Receiver" | "SyncSender" | "JoinHandle" | "LinkedList" | "Future" | "Ref" | "RefMut" | "MutexGuard"
        | "RwLockReadGuard" | "RwLockWriteGuard" => 1,
        "HashMap" | "BTreeMap" | "Result" | "Entry" | "OccupiedEntry" | "VacantEntry" => 2,
        _ => 0,
    }
}
