//! Serde code that a program writes itself: `impl Deserialize`, `impl
//! Serialize`, visitors, and the functions that attributes name.
//!
//! The runtime reads and writes JSON by the descriptors of types
//! (`runtime/serde.js`). It hands these functions the one deserializer and the
//! one serializer it has, so a type parameter that stands for one, or for
//! serde's error, is known without looking at any call. A function of a
//! generic type is compiled for each type that JSON is read or written as.

use super::emitter::{RsEmitter, Unit, R};
use super::infer::{Infer, Sig};
use super::scope::{serde_settings, SerdeOn};
use super::types::*;
use crate::bytecode::Reg;
use std::collections::HashSet;
use std::rc::Rc;
use zipp_rsparse::ast::*;

const ERROR: &str = "serde_json::Error";
/// What a serializer gives when it is done.
const DONE: &str = "Serialized";
/// `S::SerializeStruct` and the other types that take one item at a time.
const ITEMS: &str = "SerializeItems";
/// Constructors of `serde::de::Error`, and how many arguments they take.
const ERRORS: [(&str, usize); 8] = [
    ("custom", 1),
    ("invalid_type", 2),
    ("invalid_value", 2),
    ("invalid_length", 2),
    ("unknown_variant", 2),
    ("unknown_field", 2),
    ("missing_field", 1),
    ("duplicate_field", 1),
];
/// Most types that functions are compiled for.
const MAX_TYPES: usize = 4000;

fn std(name: &str) -> Ty {
    Ty::std(name, vec![])
}

fn result(t: Ty) -> Ty {
    Ty::std("Result", vec![t, std(ERROR)])
}

fn is_std(t: &Ty, name: &str) -> bool {
    t.peel().std_name() == Some(name)
}

/// The traits whose functions the runtime calls.
fn is_called(trait_name: &str) -> bool {
    matches!(trait_name, "Deserialize" | "Serialize" | "Visitor")
}

/// The parameters of a function that bounds of serde settle.
pub(super) fn fixed_types(def: &FnDef, table: &TypeTable) -> Vec<(Rc<str>, Ty)> {
    let mut fixed: Vec<(Rc<str>, Ty)> = Vec::new();
    for b in &def.bounds {
        let Ty::Param(p) = &b.subject else { continue };
        let t = match &*b.trait_name {
            n @ ("Deserializer" | "Serializer" | "SeqAccess" | "MapAccess") if !table.traits.contains_key(n) => n,
            "de::Error" => ERROR,
            _ => continue,
        };
        fixed.push((p.clone(), std(t)));
    }
    // `fn visit_bool<E>(..) -> Result<Self::Value, E>`
    let visits = |i: usize| table.impls[i].trait_ref.as_ref().is_some_and(|(n, _)| &**n == "Visitor" && !table.traits.contains_key(n));
    if let (true, Ty::Param(e)) = (def.impl_id.is_some_and(visits), def.ret.arg(1)) {
        if def.generics[def.outer_generics..].contains(&e) && !fixed.iter().any(|(n, _)| *n == e) {
            fixed.push((e, std(ERROR)));
        }
    }
    fixed
}

/// `D::Error`, `S::Ok` and `S::SerializeStruct`.
pub(super) fn assoc_type(t: &Ty, name: &str) -> Option<Ty> {
    match (t.std_name()?, name) {
        ("Deserializer" | "Serializer" | "SeqAccess" | "MapAccess" | ITEMS, "Error") => Some(std(ERROR)),
        ("Serializer" | ITEMS, "Ok") => Some(std(DONE)),
        ("Serializer", n) if n.starts_with("Serialize") => Some(std(ITEMS)),
        _ => None,
    }
}

/// Types of serde by the last two segments of their path.
pub(super) fn known_type(parent: &str, name: &str) -> Option<Ty> {
    match (parent, name) {
        ("de" | "ser", "Error") => Some(std(ERROR)),
        ("serde_json", "Deserializer") | (_, "SeqAccessDeserializer" | "MapAccessDeserializer") => Some(std("Deserializer")),
        _ => None,
    }
}

/// Types that JSON is read or written as.
#[derive(Default)]
pub(super) struct JsonTypes {
    queue: Vec<Ty>,
    seen: HashSet<Ty>,
    /// Functions compiled for one of them: trait, name, type and global slot.
    pub fns: Vec<(Rc<str>, String, String, u32)>,
}

impl Infer<'_, '_> {
    /// Signature of a method of serde's traits.
    pub(super) fn serde_method(&mut self, t: &Ty, name: &str, args: &[Expr], targs: &[Ty]) -> Option<Sig> {
        let any = |ret: Ty| Some((args.iter().map(|_| Ty::Unknown).collect(), ret));
        match (name, args) {
            ("serialize", [s]) => {
                let s = self.infer(s, &Ty::Unknown);
                return is_std(&self.get(&s), "Serializer").then(|| (vec![Ty::Unknown], result(std(DONE))));
            }
            ("into_deserializer", []) => return any(std("Deserializer")),
            _ => {}
        }
        let Ty::Std(n, _) = t else { return None };
        let targ = |this: &mut Self, i: usize| targs.get(i).cloned().unwrap_or_else(|| this.var());
        match (&**n, name) {
            ("Deserializer" | "Serializer", "is_human_readable") => any(Ty::Bool),
            ("Deserializer", "end") => any(result(Ty::unit())),
            ("Deserializer", _) if name.starts_with("deserialize_") => {
                let visitor = self.infer(args.last()?, &Ty::Unknown);
                let v = self.get(&visitor).peel().clone();
                let value = self.norm(&Ty::Proj(Rc::new(v), "Value".into()));
                // The caller looks at the arguments again: this is the type.
                let mut params = vec![Ty::Unknown; args.len() - 1];
                params.push(visitor);
                Some((params, result(value)))
            }
            ("SeqAccess" | "MapAccess", "size_hint") => any(Ty::option(Ty::Int(IntTy::Usize))),
            ("SeqAccess", "next_element") | ("MapAccess", "next_key") => {
                let t = targ(self, 0);
                any(result(Ty::option(t)))
            }
            ("MapAccess", "next_value") => {
                let t = targ(self, 0);
                any(result(t))
            }
            ("MapAccess", "next_entry") => {
                let pair = vec![targ(self, 0), targ(self, 1)];
                any(result(Ty::option(Ty::tuple(pair))))
            }
            ("Serializer", _) if name.starts_with("serialize_") || name.starts_with("collect_") => any(result(std(match name {
                "serialize_seq" | "serialize_tuple" | "serialize_tuple_struct" | "serialize_tuple_variant" | "serialize_map"
                | "serialize_struct" | "serialize_struct_variant" => ITEMS,
                _ => DONE,
            }))),
            (ITEMS, "end") => any(result(std(DONE))),
            (ITEMS, _) => any(result(Ty::unit())),
            _ => None,
        }
    }

    /// Type of an associated function of serde's traits.
    pub(super) fn serde_assoc(&mut self, t: &Ty, name: &str) -> Option<Ty> {
        let f = |n: usize, r: Ty| Some(Ty::Fn(vec![Ty::Unknown; n].into(), Rc::new(r)));
        match name {
            "deserialize" => f(1, result(t.clone())),
            "serialize" => f(2, result(std(DONE))),
            _ if is_std(t, ERROR) => f(ERRORS.iter().find(|(n, _)| *n == name)?.1, t.clone()),
            "new" | "from_str" | "from_slice" if is_std(t, "Deserializer") => f(1, t.clone()),
            _ => None,
        }
    }
}

/// A function that a path means by a trait of serde, or `FromStr`, when only
/// the result tells which type it is about.
enum SerdeFn<'e> {
    /// `FromStr::from_str`
    Parse(Ty),
    /// `T::deserialize`, with the type `T`.
    Read(Ty),
    Write,
    Error(&'e str),
}

impl<'a> RsEmitter<'a> {
    fn serde_fn<'e>(&self, callee: &'e Expr) -> R<Option<SerdeFn<'e>>> {
        let (parent, name) = match &callee.kind {
            ExprKind::Path(p) if p.segments.len() > 1 => (p.segments[p.segments.len() - 2].ident.as_str(), p.last_ident()),
            ExprKind::QualifiedPath { item, .. } => ("", item.as_str()),
            _ => return Ok(None),
        };
        let Ty::Fn(_, ret) = self.ty(callee) else { return Ok(None) };
        if let Some(t) = self.target(callee) {
            // A function of the program: its `impl` has to be one of serde's.
            let table = self.u.table;
            let of = table.fns[t.fid].impl_id.and_then(|i| table.impls[i].trait_ref.as_ref());
            if !of.is_some_and(|(n, _)| is_called(n) && !table.traits.contains_key(n)) {
                return Ok(None);
            }
        }
        Ok(match (name, &*ret) {
            ("from_str", Ty::Std(r, a)) if parent == "FromStr" && &**r == "Result" => Some(SerdeFn::Parse(a[0].clone())),
            ("deserialize", Ty::Std(r, a)) if &**r == "Result" && a.get(1).is_some_and(|e| is_std(e, ERROR)) => {
                if matches!(a[0], Ty::Unknown | Ty::Var(_)) {
                    return Err("Rust: ZIPP cannot tell which type a call of `deserialize` reads; add a type annotation".into());
                }
                Some(SerdeFn::Read(a[0].clone()))
            }
            ("serialize", Ty::Std(r, a)) if &**r == "Result" && a.first().is_some_and(|t| is_std(t, DONE)) => Some(SerdeFn::Write),
            (n, t) if is_std(t, ERROR) && ERRORS.iter().any(|(e, _)| *e == n) => Some(SerdeFn::Error(n)),
            _ => None,
        })
    }

    /// A call that a path means a function of serde by.
    pub(super) fn emit_serde_call(&mut self, callee: &Expr, args: &[Expr]) -> R<Option<Reg>> {
        let Some(f) = self.serde_fn(callee)? else { return Ok(None) };
        let made = match (f, args) {
            (SerdeFn::Parse(t), [s]) => {
                let s = self.emit_expr(s)?;
                let t = self.desc(&t);
                let t = self.string(&t)?;
                self.helper("parseStr", &[s, t])?
            }
            (SerdeFn::Read(t), [d]) => {
                let d = self.emit_expr(d)?;
                let t = self.json_desc(&t)?;
                self.helper("deserialize", &[d, t])?
            }
            (SerdeFn::Write, [v, s]) => self.emit_serialize(v, s)?,
            (SerdeFn::Error(name), _) => {
                let mut regs = Vec::with_capacity(args.len());
                for a in args {
                    regs.push(self.emit_expr(a)?);
                }
                let list = self.js_array(&regs)?;
                let name = self.string(name)?;
                self.helper("serdeErr", &[name, list])?
            }
            _ => return Ok(None),
        };
        Ok(Some(made))
    }

    /// Such a function as a value.
    pub(super) fn emit_serde_value(&mut self, e: &Expr) -> R<Option<Reg>> {
        let made = match self.serde_fn(e)? {
            Some(SerdeFn::Parse(t)) => {
                let t = self.desc(&t);
                let t = self.string(&t)?;
                self.helper("parseStrFn", &[t])?
            }
            Some(SerdeFn::Read(t)) => {
                let t = self.json_desc(&t)?;
                self.helper("deserializeFn", &[t])?
            }
            Some(SerdeFn::Error(name)) => {
                let name = self.string(name)?;
                self.helper("serdeErrFn", &[name])?
            }
            _ => return Ok(None),
        };
        Ok(Some(made))
    }

    /// `v.serialize(s)` and `v.into_deserializer()`.
    pub(super) fn emit_serde_method(&mut self, receiver: &Expr, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        match (method, args) {
            ("serialize", [s]) if is_std(&self.ty(s), "Serializer") => self.emit_serialize(receiver, s).map(Some),
            ("into_deserializer", []) => {
                let v = self.emit_expr(receiver)?;
                let t = self.json_desc(&self.ty(receiver))?;
                self.helper("intoDeserializer", &[v, t]).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn emit_serialize(&mut self, v: &Expr, s: &Expr) -> R<Reg> {
        let t = self.json_desc(&self.ty(v))?;
        let v = self.emit_read(v)?;
        let s = self.emit_expr(s)?;
        self.helper("serialize", &[v, s, t])
    }

    fn json_desc(&mut self, t: &Ty) -> R<Reg> {
        let d = self.json_type(t);
        self.string(&d)
    }

    /// Descriptor of a type that JSON is read or written as.
    pub(super) fn json_type(&self, t: &Ty) -> String {
        self.u.note_json(t);
        self.desc(t)
    }

    /// The types that the runtime needs for a method of its serde objects:
    /// what the call gives, or its arguments.
    pub(super) fn serde_types(&self, method: &str, args: &[Expr], recv: &Ty, ty: &Ty) -> Option<Vec<String>> {
        let item = |t: &Ty| match t.peel() {
            Ty::Iter(t) | Ty::Array(t, _) | Ty::Slice(t) => (**t).clone(),
            Ty::Std(n, a) if n.ends_with("Map") => Ty::tuple(a.to_vec()),
            t => t.arg(0),
        };
        let ok = match ty {
            Ty::Std(n, a) if &**n == "Result" => a.first().cloned().unwrap_or(Ty::Unknown),
            _ => Ty::Unknown,
        };
        Some(match recv.peel().std_name()? {
            "Deserializer" => args.last().map(|v| self.json_type(&self.ty(v))).into_iter().collect(),
            "MapAccess" if method == "next_value" => vec![self.json_type(&ok)],
            "SeqAccess" | "MapAccess" => vec![self.json_type(&ok.arg(0))],
            "Serializer" if matches!(method, "collect_seq" | "collect_map") => {
                args.iter().map(|a| self.json_type(&item(&self.ty(a)))).collect()
            }
            "Serializer" | ITEMS => args.iter().map(|a| self.json_type(&self.ty(a))).collect(),
            _ => return None,
        })
    }

    /// Tell the runtime about a function of one of serde's traits: `ty` is the
    /// type that the `impl` is for, as written.
    pub(super) fn mark_serde_fn(&mut self, func: Reg, trait_name: &str, ty: Option<&Ty>) -> R<()> {
        if is_called(trait_name) && !self.u.table.traits.contains_key(trait_name) {
            let t = self.string(&ty.map_or(String::new(), |t| self.desc(t)))?;
            self.set_prop(func, "__rs_serde", t)?;
        }
        Ok(())
    }

    /// The functions that the settings of a type, or of one of its fields,
    /// name.
    pub(super) fn register_serde_fns(
        &mut self,
        qname: &str,
        variant: Option<&str>,
        field: Option<(&str, &Ty)>,
        attrs: &[Attribute],
        on: SerdeOn,
    ) -> R<()> {
        for (key, path) in serde_settings(attrs, on)? {
            let what = match key {
                "default" => "default_fn",
                "skip_serializing_if" => "skip_fn",
                "deserialize_with" => "de_fn",
                "serialize_with" => "ser_fn",
                _ => continue,
            };
            let Some(path) = path else { continue };
            let raw: Vec<String> = path.split("::").map(|s| s.trim().to_owned()).collect();
            let module = self.scope.module.clone();
            let Some((q, _)) = self.syms.lookup_fn_global(&module, &raw) else {
                // A method such as `Vec::is_empty`, which the runtime calls.
                if key == "skip_serializing_if" {
                    continue;
                }
                return Err(format!("Rust: ZIPP cannot find the function `{path}` of a serde attribute"));
            };
            let table = self.u.table;
            let fid = table.fn_by_name[&q];
            let def = &table.fns[fid];
            let mut env = Vec::new();
            if let Some((_, ty)) = field {
                match what {
                    "de_fn" => _ = match_ty(&def.ret.arg(0), ty, &mut env),
                    "default_fn" => _ = match_ty(&def.ret, ty, &mut env),
                    _ => _ = def.params.first().map(|p| match_ty(p.peel(), ty.peel(), &mut env)),
                }
            }
            let args = table.fn_args(def, &env).unwrap_or_else(|| Rc::from([]));
            let func = self.load_fn(fid, args)?;
            // The version for any type is told what its parameters are.
            env.retain(|(_, t)| t.is_open());
            let (names, types): (Vec<String>, Vec<String>) = env.iter().map(|(n, t)| (n.to_string(), self.desc(t))).unzip();
            let text = |this: &mut Self, s: Option<&str>| match s {
                Some(s) => this.string(s),
                None => this.null(),
            };
            let regs = [
                self.string(qname)?,
                text(self, variant)?,
                text(self, field.map(|f| f.0))?,
                self.string(what)?,
                func,
                self.string_list(&names)?,
                self.string_list(&types)?,
            ];
            self.helper("setSerdeFn", &regs)?;
        }
        Ok(())
    }

    /// Types that JSON can be read or written as from outside of the program:
    /// those of the parameters of a request handler.
    pub(super) fn note_params(&self, fid: usize) {
        for t in &self.u.table.fns[fid].params {
            self.u.note_json(t);
        }
    }
}

impl<'a> TypeTable<'a> {
    /// Type arguments of a function whose parameters are the ones in `env`, or
    /// ones that a bound of serde settles.
    pub(super) fn fn_args(&self, def: &FnDef, env: &[(Rc<str>, Ty)]) -> Option<Rc<[Ty]>> {
        let of = |g: &Rc<str>| env.iter().chain(&def.fixed).find(|(n, _)| n == g).map(|(_, t)| t.clone());
        def.generics.iter().map(of).collect()
    }
}

impl<'a> Unit<'a> {
    /// JSON is read or written as this type.
    pub(super) fn note_json(&self, t: &Ty) {
        if self.table.serde_generic && !self.json.borrow().seen.contains(t) {
            let mut json = self.json.borrow_mut();
            if json.seen.len() < MAX_TYPES {
                json.seen.insert(t.clone());
                json.queue.push(t.clone());
            }
        }
    }

    /// Ask for the functions of serde's traits that the types noted so far
    /// need. Compiling them can note more.
    pub(super) fn ask_serde_fns(&self) -> R<()> {
        let table = self.table;
        loop {
            let Some(t) = self.json.borrow_mut().queue.pop() else { return Ok(()) };
            match &t {
                Ty::User(id, args) => {
                    let u = table.user(*id);
                    let impls = table.impls_of.get(&head(&t)).filter(|_| !args.is_empty() && !t.is_open());
                    for &i in impls.into_iter().flatten() {
                        let i = &table.impls[i];
                        let mut env = Vec::new();
                        let Some((tr, _)) = i.trait_ref.as_ref().filter(|(n, _)| is_called(n)) else { continue };
                        if !match_ty(&i.self_ty, &t, &mut env) {
                            continue;
                        }
                        let mut fns: Vec<_> = i.fns.iter().collect();
                        fns.sort();
                        for (name, &fid) in fns {
                            if let Some(args) = table.fn_args(&table.fns[fid], &env) {
                                let slot = self.slot(fid, args)?;
                                self.json.borrow_mut().fns.push((tr.clone(), name.clone(), table.desc(&t), slot));
                            }
                        }
                    }
                    for (_, f) in u.variants.iter().flat_map(|v| &v.fields) {
                        self.note_json(&table.apply(u, args, f));
                    }
                }
                Ty::Tuple(a) | Ty::Std(_, a) => a.iter().for_each(|t| self.note_json(t)),
                Ty::Array(t, _) | Ty::Slice(t) | Ty::Ref(_, t) => self.note_json(t),
                _ => {}
            }
        }
    }
}

/// Whether some type with parameters has one of serde's traits by hand.
pub(super) fn any_generic(table: &TypeTable) -> bool {
    table.impls.iter().any(|i| {
        !i.generics.is_empty() && i.trait_ref.as_ref().is_some_and(|(n, _)| is_called(n) && !table.traits.contains_key(n))
    })
}

/// Whether the type that an attribute names, such as `from = ".."`, parses.
pub(super) fn named_type(text: &str) -> R<Type> {
    let source = format!("type T = {text};");
    let bad = || format!("Rust: `{text}` in a serde attribute is not a type");
    let mut items = zipp_rsparse::parse(&source, zipp_rsparse::Limits::DEFAULT).map_err(|_| bad())?.items;
    match items.pop().map(|i| i.kind) {
        Some(ItemKind::TypeAlias(TypeAliasItem { target: Some(t), .. })) => Ok(t),
        _ => Err(bad()),
    }
}
