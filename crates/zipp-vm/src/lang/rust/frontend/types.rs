//! Static Rust types: the type language of the local type pass, the table of
//! user types, functions, impls and traits, and lowering of written types.
//!
//! The compiler assumes that a program type-checks under rustc. Types select
//! integer widths, float operations, copies and call targets. A type that
//! cannot be worked out is `Ty::Unknown`, which the emitter treats dynamically.

use super::scope::{extract_derives, item_cfg_enabled, qualify, CrateSymbols};
use super::visit::{block_children, children, Child};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use zipp_rsparse::ast::*;
use zipp_rsparse::token::IntSuffix;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum IntTy {
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
}

/// Largest integer that every smaller one also has an exact `f64` for.
pub(super) const MAX_SAFE: i128 = 9_007_199_254_740_991;

impl IntTy {
    pub const ALL: [Self; 12] = [
        Self::I32,
        Self::I64,
        Self::U32,
        Self::U64,
        Self::Usize,
        Self::Isize,
        Self::U8,
        Self::I8,
        Self::U16,
        Self::I16,
        Self::I128,
        Self::U128,
    ];

    /// The type of the same width with the given signedness.
    pub fn flip(self, signed: bool) -> Self {
        let i = |s: Self, u: Self| if signed { s } else { u };
        match self {
            Self::I8 | Self::U8 => i(Self::I8, Self::U8),
            Self::I16 | Self::U16 => i(Self::I16, Self::U16),
            Self::I32 | Self::U32 => i(Self::I32, Self::U32),
            Self::I64 | Self::U64 => i(Self::I64, Self::U64),
            Self::I128 | Self::U128 => i(Self::I128, Self::U128),
            Self::Isize | Self::Usize => i(Self::Isize, Self::Usize),
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "i64" => Self::I64,
            "i128" => Self::I128,
            "isize" => Self::Isize,
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "u128" => Self::U128,
            "usize" => Self::Usize,
            _ => return None,
        })
    }

    pub fn from_suffix(s: IntSuffix) -> Option<Self> {
        Some(match s {
            IntSuffix::I8 => Self::I8,
            IntSuffix::I16 => Self::I16,
            IntSuffix::I32 => Self::I32,
            IntSuffix::I64 => Self::I64,
            IntSuffix::I128 => Self::I128,
            IntSuffix::Isize => Self::Isize,
            IntSuffix::U8 => Self::U8,
            IntSuffix::U16 => Self::U16,
            IntSuffix::U32 => Self::U32,
            IntSuffix::U64 => Self::U64,
            IntSuffix::U128 => Self::U128,
            IntSuffix::Usize => Self::Usize,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::I128 => "i128",
            Self::Isize => "isize",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::U128 => "u128",
            Self::Usize => "usize",
        }
    }

    pub fn signed(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::I128 | Self::Isize
        )
    }

    pub fn bits(self) -> u32 {
        match self {
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I32 | Self::U32 => 32,
            Self::I64 | Self::U64 | Self::Isize | Self::Usize => 64,
            Self::I128 | Self::U128 => 128,
        }
    }

    /// Every value has an exact `f64`, so the VM always holds a Number.
    /// Wider types use a Number up to 2^53 - 1 in magnitude, a BigInt above.
    pub fn small(self) -> bool {
        self.bits() <= 32
    }

    pub fn min(self) -> i128 {
        if !self.signed() {
            0
        } else if self.bits() == 128 {
            i128::MIN
        } else {
            -(1i128 << (self.bits() - 1))
        }
    }

    /// Saturates for `u128`, whose maximum has no `i128`.
    pub fn max(self) -> i128 {
        match (self.bits(), self.signed()) {
            (128, _) => i128::MAX,
            (b, true) => (1i128 << (b - 1)) - 1,
            (b, false) => (1i128 << b) - 1,
        }
    }
}

/// Length of an array type, where it is known. Types are equal whatever it
/// is: rustc has checked the lengths.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Len(pub Option<u32>);

impl PartialEq for Len {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Len {}

impl std::hash::Hash for Len {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(super) enum Ty {
    Int(IntTy),
    F32,
    F64,
    Bool,
    Char,
    Str,
    Never,
    Tuple(Rc<[Ty]>),
    Array(Rc<Ty>, Len),
    Slice(Rc<Ty>),
    /// `&T` or `&mut T`. Raw pointers are treated as references.
    Ref(bool, Rc<Ty>),
    /// A struct or enum of this crate, by its index in `TypeTable::users`.
    User(u32, Rc<[Ty]>),
    Std(Rc<str>, Rc<[Ty]>),
    /// Closures, function items, function pointers and `dyn Fn`.
    Fn(Rc<[Ty]>, Rc<Ty>),
    /// Any standard iterator, by its item type.
    Iter(Rc<Ty>),
    /// `dyn Trait` or an opaque `impl Trait` result.
    Dyn(Rc<str>, Rc<[Ty]>),
    Param(Rc<str>),
    /// An associated type that has not been resolved, such as `T::Item`.
    Proj(Rc<Ty>, Rc<str>),
    Var(u32),
    Unknown,
}

impl Ty {
    pub fn unit() -> Self {
        Self::Tuple(Rc::from([]))
    }

    /// An array of `len` elements, if that is known.
    pub fn array(elem: Ty, len: Option<u32>) -> Self {
        Self::Array(Rc::new(elem), Len(len))
    }

    pub fn tuple(items: Vec<Ty>) -> Self {
        Self::Tuple(items.into())
    }

    pub fn std(name: &str, args: Vec<Ty>) -> Self {
        Self::Std(name.into(), args.into())
    }

    pub fn reference(is_mut: bool, inner: Ty) -> Self {
        Self::Ref(is_mut, Rc::new(inner))
    }

    pub fn iter(item: Ty) -> Self {
        Self::Iter(Rc::new(item))
    }

    pub fn option(item: Ty) -> Self {
        Self::std("Option", vec![item])
    }

    pub fn string() -> Self {
        Self::std("String", Vec::new())
    }

    pub fn is_unit(&self) -> bool {
        matches!(self, Self::Tuple(v) if v.is_empty())
    }

    pub fn std_name(&self) -> Option<&str> {
        match self {
            Self::Std(n, _) => Some(n),
            _ => None,
        }
    }

    pub fn arg(&self, i: usize) -> Ty {
        match self {
            Self::Std(_, a) | Self::User(_, a) | Self::Tuple(a) => {
                a.get(i).cloned().unwrap_or(Ty::Unknown)
            }
            _ => Ty::Unknown,
        }
    }

    /// The type behind any number of `&` and `&mut`.
    pub fn peel(&self) -> &Ty {
        let mut t = self;
        while let Self::Ref(_, inner) = t {
            t = inner;
        }
        t
    }

    pub fn int(&self) -> Option<IntTy> {
        match self.peel() {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Self::Int(_) | Self::F32 | Self::F64)
    }

    pub fn is_stringy(&self) -> bool {
        match self.peel() {
            Self::Str => true,
            Self::Std(n, _) => &**n == "String",
            _ => false,
        }
    }

    /// Whether any part is unresolved.
    pub fn is_open(&self) -> bool {
        match self {
            Self::Param(_) | Self::Proj(..) | Self::Var(_) | Self::Unknown => true,
            Self::Tuple(a) | Self::User(_, a) | Self::Std(_, a) | Self::Dyn(_, a) => {
                a.iter().any(Ty::is_open)
            }
            Self::Array(t, _) | Self::Slice(t) | Self::Ref(_, t) | Self::Iter(t) => t.is_open(),
            Self::Fn(a, r) => a.iter().any(Ty::is_open) || r.is_open(),
            _ => false,
        }
    }

    /// Rebuild the type with every leaf and node passed through `f`, bottom up.
    pub fn map(&self, f: &mut dyn FnMut(Ty) -> Ty) -> Ty {
        let t = match self {
            Self::Tuple(a) => Self::Tuple(a.iter().map(|t| t.map(f)).collect()),
            Self::User(i, a) => Self::User(*i, a.iter().map(|t| t.map(f)).collect()),
            Self::Std(n, a) => Self::Std(n.clone(), a.iter().map(|t| t.map(f)).collect()),
            Self::Dyn(n, a) => Self::Dyn(n.clone(), a.iter().map(|t| t.map(f)).collect()),
            Self::Array(t, n) => Self::Array(Rc::new(t.map(f)), *n),
            Self::Slice(t) => Self::Slice(Rc::new(t.map(f))),
            Self::Ref(m, t) => Self::Ref(*m, Rc::new(t.map(f))),
            Self::Iter(t) => Self::Iter(Rc::new(t.map(f))),
            Self::Fn(a, r) => Self::Fn(a.iter().map(|t| t.map(f)).collect(), Rc::new(r.map(f))),
            Self::Proj(t, n) => Self::Proj(Rc::new(t.map(f)), n.clone()),
            other => other.clone(),
        };
        f(t)
    }

    pub fn subst(&self, env: &[(Rc<str>, Ty)]) -> Ty {
        if env.is_empty() {
            return self.clone();
        }
        self.map(&mut |t| match &t {
            Ty::Param(n) => env
                .iter()
                .find(|(k, _)| k == n)
                .map_or_else(|| t.clone(), |(_, v)| v.clone()),
            _ => t,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Bound {
    pub subject: Ty,
    pub trait_name: Rc<str>,
    pub args: Vec<Ty>,
    pub binds: Vec<(Rc<str>, Ty)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Shape {
    Unit,
    Tuple,
    Named,
}

pub(super) struct Variant {
    pub name: String,
    pub shape: Shape,
    pub fields: Vec<(String, Ty)>,
}

pub(super) struct UserTy {
    /// The unqualified name, which the runtime uses as the type tag.
    pub name: String,
    pub qname: String,
    pub is_enum: bool,
    pub generics: Vec<Rc<str>>,
    /// A struct has one variant that carries its fields.
    pub variants: Vec<Variant>,
    pub derives: Vec<String>,
    /// Bounds of the type parameters.
    pub bounds: Vec<Bound>,
    pub copy: bool,
    pub drop: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SelfKind {
    None,
    Value,
    Ref,
    Mut,
}

pub(super) struct FnDef<'a> {
    pub item: &'a FnItem,
    pub module: String,
    /// Generic parameters of the impl or trait, then those of the function.
    pub generics: Vec<Rc<str>>,
    pub outer_generics: usize,
    pub bounds: Vec<Bound>,
    /// Parameters that can only be one type, by a bound of serde.
    pub fixed: Vec<(Rc<str>, Ty)>,
    pub self_ty: Option<Ty>,
    pub self_kind: SelfKind,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub impl_id: Option<usize>,
    pub trait_id: Option<Rc<str>>,
    /// Items of the blocks that the function is declared in.
    pub around: Rc<Vec<&'a Item>>,
}

pub(super) struct ImplDef {
    pub generics: Vec<Rc<str>>,
    pub self_ty: Ty,
    pub trait_ref: Option<(Rc<str>, Vec<Ty>)>,
    pub fns: HashMap<String, usize>,
    pub assoc: HashMap<String, Ty>,
    /// `impl<F: Fn(..)> Tr for F`: only what can be called has this impl.
    pub of_fns: bool,
}

#[derive(Default)]
pub(super) struct TraitDef {
    pub generics: Vec<Rc<str>>,
    pub supers: Vec<Rc<str>>,
    pub fns: HashMap<String, usize>,
}

struct Alias<'a> {
    module: String,
    generics: Vec<Rc<str>>,
    defaults: Vec<Option<&'a Type>>,
    target: &'a Type,
}

/// Names a written type can refer to.
#[derive(Clone, Default)]
pub(super) struct TyScope {
    pub module: String,
    pub generics: Vec<Rc<str>>,
    pub self_ty: Option<Ty>,
    pub assoc: HashMap<String, Ty>,
    /// `use` declarations of the enclosing blocks.
    pub uses: Rc<HashMap<String, Vec<String>>>,
}

impl TyScope {
    fn with(&self, generics: &Generics) -> Self {
        Self {
            generics: names(generics),
            ..self.clone()
        }
    }
}

#[derive(Default)]
pub(super) struct TypeTable<'a> {
    pub users: Vec<UserTy>,
    /// `None` when two blocks of a module declare the same name.
    by_name: HashMap<String, Option<u32>>,
    aliases: HashMap<String, Alias<'a>>,
    pub fns: Vec<FnDef<'a>>,
    pub fn_by_name: HashMap<String, usize>,
    pub fn_by_ptr: HashMap<*const FnItem, usize>,
    pub impls: Vec<ImplDef>,
    /// Impl ids by the head of the self type. Blanket impls are under "".
    pub impls_of: HashMap<String, Vec<usize>>,
    pub traits: HashMap<Rc<str>, TraitDef>,
    pub consts: HashMap<String, (Ty, Option<&'a Expr>)>,
    /// Values of constants, for the lengths of arrays. `None` when two blocks
    /// of a module declare the same name.
    sizes: HashMap<String, Option<&'a Expr>>,
    /// Some type in the crate implements `Drop`, or the program observes
    /// reference counts, so values have to be dropped when they go out of scope.
    pub track_drops: bool,
    /// The program asks whether a `RefCell` or a lock is in use, so guards
    /// have to be released on time.
    pub track_guards: bool,
    /// Some type in the crate implements `DerefMut`.
    pub deref_mut: bool,
    /// Some generic type in the crate has its own `Deserialize`, `Serialize`
    /// or `Visitor`.
    pub serde_generic: bool,
    /// A macro call in place of an item that no macro of the crate fits.
    pub unknown_macro: Option<String>,
    depth: RefCell<usize>,
}

pub(super) fn names(g: &Generics) -> Vec<Rc<str>> {
    g.params
        .iter()
        .filter(|p| p.const_ty.is_none())
        .map(|p| Rc::from(p.name.as_str()))
        .collect()
}

/// Key of a self type in `impls_of`.
pub(super) fn head(ty: &Ty) -> String {
    match ty {
        Ty::Int(i) => i.name().to_owned(),
        Ty::F32 => "f32".to_owned(),
        Ty::F64 => "f64".to_owned(),
        Ty::Bool => "bool".to_owned(),
        Ty::Char => "char".to_owned(),
        Ty::Str => "str".to_owned(),
        Ty::Tuple(_) => "(".to_owned(),
        Ty::Array(..) | Ty::Slice(_) => "[".to_owned(),
        Ty::Ref(_, t) => head(t),
        Ty::User(i, _) => format!("#{i}"),
        Ty::Std(n, _) => n.to_string(),
        Ty::Dyn(n, _) => format!("dyn {n}"),
        Ty::Fn(..) => "fn".to_owned(),
        Ty::Iter(_) => "iter".to_owned(),
        _ => String::new(),
    }
}

/// The tuple structs of axum that hold one value and dereference to it.
pub fn is_extractor(name: &str) -> bool {
    matches!(name, "Json" | "Query" | "Path" | "State" | "Extension" | "ConnectInfo" | "Form")
}

impl<'a> TypeTable<'a> {
    pub fn build(items: &'a [Item], syms: &CrateSymbols, is_test: bool) -> Self {
        let mut t = Self::default();
        t.declare("", items, is_test);
        for u in &mut t.users {
            let tag = match u.is_enum {
                true => syms.enums.get(&u.qname).map(|i| &i.name),
                false => syms.structs.get(&u.qname).map(|i| &i.name),
            };
            if let Some(tag) = tag {
                u.name = tag.clone();
            }
        }
        t.define("", items, syms, is_test, true);
        for i in 0..t.fns.len() {
            t.fns[i].fixed = super::serde::fixed_types(&t.fns[i], &t);
        }
        t.serde_generic = super::serde::any_generic(&t);
        t.link(items, &Rc::default());
        t.track_guards = super::drops::reads_borrows(items);
        t.track_drops = t.track_guards || t.users.iter().any(|u| u.drop) || super::drops::reads_counts(items);
        t
    }

    /// Pass 1: give every struct and enum an index, and record aliases.
    fn declare(&mut self, module: &str, items: &'a [Item], is_test: bool) {
        for item in items {
            if !item_cfg_enabled(&item.attrs, is_test) {
                continue;
            }
            let mut add = |name: &str, generics: &Generics, is_enum: bool| {
                let qname = qualify(module, name);
                let id = self.users.len() as u32;
                if let Some(old) = self.by_name.get_mut(&qname) {
                    *old = None;
                    return;
                }
                let derives = extract_derives(&item.attrs);
                self.users.push(UserTy {
                    name: name.to_owned(),
                    qname: qname.clone(),
                    is_enum,
                    generics: names(generics),
                    variants: Vec::new(),
                    bounds: Vec::new(),
                    copy: derives.iter().any(|d| d == "Copy"),
                    drop: false,
                    derives,
                });
                self.by_name.insert(qname, Some(id));
            };
            match &item.kind {
                ItemKind::Struct(s) => add(&s.name, &s.generics, false),
                ItemKind::Enum(e) => add(&e.name, &e.generics, true),
                ItemKind::TypeAlias(a) => {
                    if let Some(target) = &a.target {
                        self.aliases.insert(
                            qualify(module, &a.name),
                            Alias {
                                module: module.to_owned(),
                                generics: names(&a.generics),
                                defaults: a.generics.params.iter().map(|p| p.default.as_ref()).collect(),
                                target,
                            },
                        );
                    }
                }
                ItemKind::Const(c) => {
                    let value = c.value.as_ref();
                    self.sizes.entry(qualify(module, &c.name)).and_modify(|v| *v = None).or_insert(value);
                }
                ItemKind::Mod(m) => {
                    if let Some(sub) = &m.items {
                        self.declare(&qualify(module, &m.name), sub, is_test);
                    }
                }
                _ => {}
            }
            for_each_body(item, &mut |b| {
                for_each_block_item(b, &mut |it| {
                    self.declare(module, std::slice::from_ref(it), is_test)
                })
            });
        }
    }

    /// The trait that declares `method`, looking at `tr` and its supertraits.
    pub fn declares(&self, tr: &str, method: &str) -> Option<(&Rc<str>, usize)> {
        let (name, def) = self.traits.get_key_value(tr)?;
        if let Some(&fid) = def.fns.get(method) {
            return Some((name, fid));
        }
        def.supers.iter().find_map(|s| self.declares(s, method))
    }

    /// Tell functions inside of blocks what else these blocks declare.
    fn link(&mut self, items: &'a [Item], around: &Rc<Vec<&'a Item>>) {
        for item in items {
            match &item.kind {
                ItemKind::Mod(m) => self.link(m.items.as_deref().unwrap_or_default(), &Rc::default()),
                ItemKind::MacroCall(mc) => self.unknown_macro = Some(mc.path.last_ident().to_owned()),
                _ => {}
            }
            let mut bodies = Vec::new();
            for_each_body(item, &mut |b| bodies.push(b));
            for b in bodies {
                self.link_block(b, around);
            }
        }
    }

    fn link_block(&mut self, b: &'a Block, around: &Rc<Vec<&'a Item>>) {
        fn child<'a>(c: Child<'a>, out: &mut Vec<&'a Block>) {
            match c {
                Child::Expr(e) => children(e, &mut |c| child(c, out)),
                Child::Block(b) => out.push(b),
            }
        }
        let (mut own, mut inner) = (Vec::new(), Vec::new());
        block_children(b, &mut |c| child(c, &mut inner), &mut |i| own.push(i));
        let mut all = around.clone();
        if !own.is_empty() {
            all = Rc::new(around.iter().chain(&own).copied().collect());
        }
        for it in own {
            let fns = match &it.kind {
                ItemKind::Impl(i) => &i.items[..],
                ItemKind::Trait(t) => &t.items[..],
                _ => std::slice::from_ref(it),
            };
            for f in fns {
                let ItemKind::Fn(f) = &f.kind else { continue };
                if let Some(&id) = self.fn_by_ptr.get(&(f as *const FnItem)) {
                    self.fns[id].around = all.clone();
                }
            }
            self.link(std::slice::from_ref(it), &all);
        }
        for b in inner {
            self.link_block(b, &all);
        }
    }

    /// Pass 2: lower field types, signatures, impls and constants.
    /// `named` is false for items of a block, which are only visible there.
    fn define(
        &mut self,
        module: &str,
        items: &'a [Item],
        syms: &CrateSymbols,
        is_test: bool,
        named: bool,
    ) {
        for item in items {
            if !item_cfg_enabled(&item.attrs, is_test) {
                continue;
            }
            let base = TyScope {
                module: module.to_owned(),
                ..TyScope::default()
            };
            match &item.kind {
                ItemKind::Struct(s) => {
                    let v = self.lower_fields("", &s.fields, &s.generics, &base, syms);
                    let bounds = self.lower_bounds(&s.generics, &base.with(&s.generics), syms);
                    self.set_variants(module, &s.name, vec![v], bounds);
                }
                ItemKind::Enum(e) => {
                    let vs = e
                        .variants
                        .iter()
                        .filter(|v| item_cfg_enabled(&v.attrs, is_test))
                        .map(|v| self.lower_fields(&v.name, &v.fields, &e.generics, &base, syms))
                        .collect();
                    let bounds = self.lower_bounds(&e.generics, &base.with(&e.generics), syms);
                    self.set_variants(module, &e.name, vs, bounds);
                }
                ItemKind::Fn(f) => {
                    let id = self.add_fn(f, &base, &Generics::default(), syms, None, None);
                    if named {
                        self.fn_by_name.insert(qualify(module, &f.name), id);
                    }
                }
                ItemKind::Impl(imp) => self.add_impl(imp, base, syms, is_test),
                ItemKind::Trait(tr) => {
                    let name: Rc<str> = Rc::from(tr.name.as_str());
                    // `Self` comes first among the parameters of its methods.
                    let mut generics = vec![Rc::from("Self")];
                    generics.extend(names(&tr.generics));
                    let scope = TyScope {
                        generics,
                        self_ty: Some(Ty::Param("Self".into())),
                        ..base
                    };
                    let mut def = TraitDef {
                        generics: scope.generics.clone(),
                        supers: tr.supertraits.iter().map(|p| p.last_ident().into()).collect(),
                        fns: HashMap::new(),
                    };
                    for it in &tr.items {
                        if let ItemKind::Fn(f) = &it.kind {
                            let id = self.add_fn(f, &scope, &tr.generics, syms, None, Some(name.clone()));
                            def.fns.insert(f.name.clone(), id);
                        }
                    }
                    self.traits.entry(name).or_insert(def);
                }
                // Block constants are bound as locals.
                ItemKind::Const(c) if named => {
                    let ty = self.lower(&c.ty, &base, syms);
                    self.consts
                        .insert(qualify(module, &c.name), (ty, c.value.as_ref()));
                }
                ItemKind::Static(s) if named => {
                    let ty = self.lower(&s.ty, &base, syms);
                    // A static can change, so its initializer is not its value.
                    self.consts.insert(qualify(module, &s.name), (ty, None));
                }
                ItemKind::Mod(m) => {
                    if let Some(sub) = &m.items {
                        self.define(&qualify(module, &m.name), sub, syms, is_test, named);
                    }
                }
                _ => {}
            }
            for_each_body(item, &mut |b| {
                for_each_block_item(b, &mut |it| {
                    self.define(module, std::slice::from_ref(it), syms, is_test, false)
                })
            });
        }
    }

    fn set_variants(&mut self, module: &str, name: &str, vs: Vec<Variant>, bounds: Vec<Bound>) {
        if let Some(&Some(id)) = self.by_name.get(&qualify(module, name)) {
            let u = &mut self.users[id as usize];
            if u.variants.is_empty() {
                u.variants = vs;
                u.bounds = bounds;
            }
        }
    }

    fn lower_fields(
        &self,
        name: &str,
        fields: &StructFields,
        generics: &Generics,
        base: &TyScope,
        syms: &CrateSymbols,
    ) -> Variant {
        let scope = base.with(generics);
        let (shape, fields) = match fields {
            StructFields::Unit => (Shape::Unit, Vec::new()),
            StructFields::Tuple(fs) => (
                Shape::Tuple,
                fs.iter()
                    .enumerate()
                    .map(|(i, f)| (i.to_string(), self.lower(&f.ty, &scope, syms)))
                    .collect(),
            ),
            StructFields::Named(fs) => (
                Shape::Named,
                fs.iter()
                    .map(|f| (f.name.clone(), self.lower(&f.ty, &scope, syms)))
                    .collect(),
            ),
        };
        Variant {
            name: name.to_owned(),
            shape,
            fields,
        }
    }

    fn add_impl(&mut self, imp: &'a ImplItem, mut scope: TyScope, syms: &CrateSymbols, is_test: bool) {
        scope.generics = names(&imp.generics);
        let self_ty = self.lower(&imp.self_type, &scope, syms);
        scope.self_ty = Some(self_ty.clone());
        let trait_ref = imp.trait_path.as_ref().map(|p| {
            let args = p.segments.last().map_or(Vec::new(), |s| {
                s.type_args.iter().map(|t| self.lower(t, &scope, syms)).collect()
            });
            (Rc::from(p.last_ident()), args)
        });
        for it in &imp.items {
            if let ItemKind::TypeAlias(a) = &it.kind {
                if let Some(t) = &a.target {
                    let t = self.lower(t, &scope, syms);
                    scope.assoc.insert(a.name.clone(), t);
                }
            }
        }
        let id = self.impls.len();
        if let (Some((tr, _)), Ty::User(u, _)) = (&trait_ref, &self_ty) {
            match &**tr {
                "Copy" => self.users[*u as usize].copy = true,
                "Drop" => self.users[*u as usize].drop = true,
                "DerefMut" => self.deref_mut = true,
                _ => {}
            }
        }
        let of_fns = matches!(self_ty.peel(), Ty::Param(_))
            && self
                .lower_bounds(&imp.generics, &scope, syms)
                .iter()
                .any(|b| b.subject == *self_ty.peel() && matches!(&*b.trait_name, "Fn" | "FnMut" | "FnOnce"));
        self.impls.push(ImplDef {
            generics: scope.generics.clone(),
            self_ty: self_ty.clone(),
            trait_ref: trait_ref.clone(),
            fns: HashMap::new(),
            assoc: scope.assoc.clone(),
            of_fns,
        });
        self.impls_of.entry(head(&self_ty)).or_default().push(id);
        for it in &imp.items {
            if !item_cfg_enabled(&it.attrs, is_test) {
                continue;
            }
            match &it.kind {
                ItemKind::Fn(f) => {
                    let fid = self.add_fn(f, &scope, &imp.generics, syms, Some(id), None);
                    self.impls[id].fns.insert(f.name.clone(), fid);
                }
                ItemKind::Const(c) => {
                    let ty = self.lower(&c.ty, &scope, syms);
                    if let Ty::User(u, _) = &self_ty {
                        let q = format!("{}::{}", self.users[*u as usize].qname, c.name);
                        self.consts.entry(q).or_insert((ty, c.value.as_ref()));
                    }
                }
                _ => {}
            }
        }
    }

    fn add_fn(
        &mut self,
        f: &'a FnItem,
        base: &TyScope,
        outer: &Generics,
        syms: &CrateSymbols,
        impl_id: Option<usize>,
        trait_id: Option<Rc<str>>,
    ) -> usize {
        let mut scope = base.clone();
        let outer_generics = scope.generics.len();
        scope.generics.extend(names(&f.generics));
        let mut bounds = self.lower_bounds(outer, &scope, syms);
        bounds.extend(self.lower_bounds(&f.generics, &scope, syms));
        let mut self_kind = SelfKind::None;
        let mut params = Vec::with_capacity(f.params.len());
        for (i, p) in f.params.iter().enumerate() {
            let ty = if p.is_self {
                let st = scope.self_ty.clone().unwrap_or(Ty::Unknown);
                match (&p.ty, p.is_ref_self, p.is_mut_self) {
                    (Some(t), ..) => {
                        let t = self.lower(t, &scope, syms);
                        self_kind = match t {
                            Ty::Ref(true, _) => SelfKind::Mut,
                            Ty::Ref(false, _) => SelfKind::Ref,
                            _ => SelfKind::Value,
                        };
                        t
                    }
                    (None, true, m) => {
                        self_kind = if m { SelfKind::Mut } else { SelfKind::Ref };
                        Ty::reference(m, st)
                    }
                    (None, false, _) => {
                        self_kind = SelfKind::Value;
                        st
                    }
                }
            } else {
                match &p.ty {
                    // Each `impl Trait` parameter is an anonymous type parameter.
                    Some(Type {
                        kind: TypeKind::ImplTrait(bs),
                        ..
                    }) => self.anon_param(i, bs, &mut scope, &mut bounds, syms),
                    Some(Type {
                        kind: TypeKind::Ref { is_mut, inner },
                        ..
                    }) if matches!(inner.kind, TypeKind::ImplTrait(_)) => {
                        let TypeKind::ImplTrait(bs) = &inner.kind else {
                            unreachable!()
                        };
                        Ty::reference(*is_mut, self.anon_param(i, bs, &mut scope, &mut bounds, syms))
                    }
                    Some(t) => self.lower(t, &scope, syms),
                    None => Ty::Unknown,
                }
            };
            params.push(ty);
        }
        let ret = match &f.ret_type {
            Some(t) => self.lower(t, &scope, syms),
            None => Ty::unit(),
        };
        let ret = if f.is_async {
            Ty::std("Future", vec![ret])
        } else {
            ret
        };
        let id = self.fns.len();
        self.fns.push(FnDef {
            item: f,
            module: scope.module.clone(),
            generics: scope.generics,
            outer_generics,
            bounds,
            fixed: Vec::new(),
            self_ty: scope.self_ty,
            self_kind,
            params,
            ret,
            impl_id,
            trait_id,
            around: Rc::default(),
        });
        self.fn_by_ptr.insert(f, id);
        id
    }

    fn anon_param(
        &self,
        i: usize,
        bs: &[Path],
        scope: &mut TyScope,
        bounds: &mut Vec<Bound>,
        syms: &CrateSymbols,
    ) -> Ty {
        let name: Rc<str> = format!("impl#{i}").into();
        let ty = Ty::Param(name.clone());
        for b in bs {
            bounds.push(self.lower_bound(ty.clone(), b, scope, syms));
        }
        scope.generics.push(name);
        ty
    }

    fn lower_bounds(&self, g: &Generics, scope: &TyScope, syms: &CrateSymbols) -> Vec<Bound> {
        let mut out = Vec::new();
        for p in &g.params {
            for b in &p.bounds {
                let subject = Ty::Param(p.name.as_str().into());
                out.push(self.lower_bound(subject, b, scope, syms));
            }
        }
        for (t, bs) in &g.wheres {
            let subject = self.lower(t, scope, syms);
            for b in bs {
                out.push(self.lower_bound(subject.clone(), b, scope, syms));
            }
        }
        out
    }

    fn lower_bound(&self, subject: Ty, p: &Path, scope: &TyScope, syms: &CrateSymbols) -> Bound {
        let last = p.segments.last();
        let raw = || -> Vec<String> {
            let mut raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
            if let Some(target) = scope.uses.get(&raw[0]) {
                raw.splice(..1, target.iter().cloned());
            }
            syms.resolve_path(&scope.module, &raw)
        };
        let of_serde = |r: &[String]| matches!(r, [.., m, n] if n == "Error" && (m == "de" || m == "ser"));
        let trait_name = match last.map(|s| s.ident.as_str()) {
            // Another trait than `std::error::Error`, often imported by a
            // name of its own.
            Some(n) if n.ends_with("Error") && of_serde(&raw()) => "de::Error",
            _ => p.last_ident(),
        };
        Bound {
            subject,
            trait_name: trait_name.into(),
            args: last.map_or(Vec::new(), |s| {
                s.type_args.iter().map(|t| self.lower(t, scope, syms)).collect()
            }),
            binds: last.map_or(Vec::new(), |s| {
                s.bindings
                    .iter()
                    .map(|(n, t)| (n.as_str().into(), self.lower(t, scope, syms)))
                    .collect()
            }),
        }
    }

    /// Whether a struct or enum has this name, even an ambiguous one.
    pub fn user_named(&self, module: &str, raw: &[String], syms: &CrateSymbols) -> Option<Option<u32>> {
        if let [one] = raw {
            if let Some(&id) = self.by_name.get(&qualify(module, one)) {
                return Some(id);
            }
        }
        let resolved = syms.resolve_path(module, raw);
        self.by_name.get(&resolved.join("::")).copied()
    }

    fn lower_traits(&self, bs: &[Path], scope: &TyScope, syms: &CrateSymbols) -> Ty {
        for p in bs {
            let b = self.lower_bound(Ty::Unknown, p, scope, syms);
            if let Some(t) = bound_ty(&b) {
                return t;
            }
        }
        match bs.iter().find(|p| !matches!(p.last_ident(), "Send" | "Sync" | "Unpin")) {
            Some(p) => {
                let b = self.lower_bound(Ty::Unknown, p, scope, syms);
                Ty::Dyn(b.trait_name, b.args.into())
            }
            None => Ty::Unknown,
        }
    }

    /// Value of an array length.
    pub fn length(&self, e: &Expr, module: &str, syms: &CrateSymbols, depth: usize) -> Option<u64> {
        match &e.kind {
            ExprKind::Literal(Literal::Int(v, _)) => u64::try_from(*v).ok(),
            ExprKind::Cast { expr, .. } => self.length(expr, module, syms, depth),
            ExprKind::Binary { op, left, right } => {
                let a = self.length(left, module, syms, depth)?;
                let b = self.length(right, module, syms, depth)?;
                match op {
                    BinOp::Add => a.checked_add(b),
                    BinOp::Sub => a.checked_sub(b),
                    BinOp::Mul => a.checked_mul(b),
                    BinOp::Div => a.checked_div(b),
                    _ => None,
                }
            }
            ExprKind::Path(p) if depth < 24 => {
                let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                let (q, _) = syms.lookup_static_global(module, &raw)?;
                let value = (*self.sizes.get(&q)?)?;
                let module = q.rsplit_once("::").map_or("", |(m, _)| m);
                self.length(value, module, syms, depth + 1)
            }
            _ => None,
        }
    }

    pub fn lower(&self, ty: &Type, scope: &TyScope, syms: &CrateSymbols) -> Ty {
        match &ty.kind {
            TypeKind::Never => Ty::Never,
            TypeKind::Infer => Ty::Unknown,
            TypeKind::Tuple(v) => Ty::tuple(v.iter().map(|t| self.lower(t, scope, syms)).collect()),
            TypeKind::Array(t, n) => {
                let n = n.as_deref().and_then(|n| self.length(n, &scope.module, syms, 0));
                Ty::array(self.lower(t, scope, syms), n.and_then(|n| u32::try_from(n).ok()))
            }
            TypeKind::Slice(t) => Ty::Slice(Rc::new(self.lower(t, scope, syms))),
            TypeKind::Ref { is_mut, inner } | TypeKind::Ptr { is_mut, inner } => {
                Ty::reference(*is_mut, self.lower(inner, scope, syms))
            }
            TypeKind::FnPtr { params, ret } => Ty::Fn(
                params.iter().map(|t| self.lower(t, scope, syms)).collect(),
                Rc::new(ret.as_ref().map_or(Ty::unit(), |t| self.lower(t, scope, syms))),
            ),
            TypeKind::ImplTrait(bs) | TypeKind::DynTrait(bs) => self.lower_traits(bs, scope, syms),
            TypeKind::Qualified { ty, item, .. } => {
                let t = self.lower(ty, scope, syms);
                self.project(t, item.last_ident(), scope)
            }
            TypeKind::Path(p) => self.lower_path(p, scope, syms),
        }
    }

    /// `T::name`, resolved when the impl that defines it is known.
    pub fn project(&self, t: Ty, name: &str, scope: &TyScope) -> Ty {
        if scope.self_ty.as_ref() == Some(&t) {
            if let Some(a) = scope.assoc.get(name) {
                return a.clone();
            }
        }
        if let Ty::Iter(item) = &t {
            if name == "Item" {
                return (**item).clone();
            }
        }
        if let Some(t) = super::serde::assoc_type(&t, name) {
            return t;
        }
        if !t.is_open() || matches!(t, Ty::User(..)) {
            for &id in self.impls_of.get(&head(&t)).into_iter().flatten() {
                let imp = &self.impls[id];
                if let Some(a) = imp.assoc.get(name) {
                    let mut env = Vec::new();
                    if match_ty(&imp.self_ty, &t, &mut env) {
                        return a.subst(&env);
                    }
                }
            }
        }
        Ty::Proj(Rc::new(t), name.into())
    }

    fn lower_path(&self, p: &Path, scope: &TyScope, syms: &CrateSymbols) -> Ty {
        let Some(last) = p.segments.last() else {
            return Ty::Unknown;
        };
        let args = |this: &Self| -> Vec<Ty> {
            last.type_args.iter().map(|t| this.lower(t, scope, syms)).collect()
        };
        if let [one] = p.segments.as_slice() {
            if one.ident == "Self" {
                return scope.self_ty.clone().unwrap_or(Ty::Unknown);
            }
            if let Some(g) = scope.generics.iter().find(|g| &***g == one.ident) {
                return Ty::Param(g.clone());
            }
            if one.ident == "_" {
                return Ty::Unknown;
            }
        }
        if let [first, second] = p.segments.as_slice() {
            let base = if first.ident == "Self" {
                scope.self_ty.clone()
            } else {
                scope
                    .generics
                    .iter()
                    .find(|g| &***g == first.ident)
                    .map(|g| Ty::Param(g.clone()))
            };
            if let Some(base) = base {
                return self.project(base, &second.ident, scope);
            }
        }
        let mut raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
        if let Some(target) = scope.uses.get(&raw[0]) {
            raw.splice(..1, target.iter().cloned());
        }
        let resolved = syms.resolve_path(&scope.module, &raw);
        let local = qualify(&scope.module, &raw.join("::"));
        let alias = self
            .aliases
            .get(&local)
            .or_else(|| self.aliases.get(&resolved.join("::")));
        if let Some(a) = alias {
            // A cyclic alias is invalid Rust. Give up instead of recursing.
            if *self.depth.borrow() > 32 {
                return Ty::Unknown;
            }
            *self.depth.borrow_mut() += 1;
            let inner = TyScope {
                module: a.module.clone(),
                generics: a.generics.clone(),
                ..TyScope::default()
            };
            let t = self.lower(a.target, &inner, syms);
            let mut env: Vec<_> = a.generics.iter().cloned().zip(args(self)).collect();
            for (g, d) in a.generics.iter().zip(&a.defaults).skip(env.len()) {
                let d = d.map_or(Ty::Unknown, |d| self.lower(d, &inner, syms).subst(&env));
                env.push((g.clone(), d));
            }
            *self.depth.borrow_mut() -= 1;
            return t.subst(&env);
        }
        match self.user_named(&scope.module, &raw, syms) {
            Some(Some(id)) => {
                let mut a = args(self);
                a.resize(self.users[id as usize].generics.len(), Ty::Unknown);
                return Ty::User(id, a.into());
            }
            Some(None) => return Ty::Unknown,
            None => {}
        }
        let name = resolved.last().map_or("", String::as_str);
        let parent = resolved.len().checked_sub(2).map_or("", |i| resolved[i].as_str());
        if let Some(i) = IntTy::parse(name) {
            return Ty::Int(i);
        }
        if let Some(t) = super::serde::known_type(parent, name) {
            return t;
        }
        let mut a = args(self);
        match (parent, name) {
            (_, "f32") => Ty::F32,
            (_, "f64") => Ty::F64,
            (_, "bool") => Ty::Bool,
            (_, "char") => Ty::Char,
            (_, "str") => Ty::Str,
            ("fmt", "Result") => Ty::std("Result", vec![Ty::unit(), Ty::std("fmt::Error", vec![])]),
            ("anyhow", "Error") => Ty::std("anyhow::Error", vec![]),
            ("anyhow", "Result") if a.len() == 1 => {
                a.push(Ty::std("anyhow::Error", vec![]));
                Ty::std("Result", a)
            }
            ("io", "Result") => {
                a.push(Ty::std("io::Error", vec![]));
                Ty::std("Result", a)
            }
            (_, "Result") if a.len() == 1 => {
                a.push(Ty::std("Error", vec![]));
                Ty::std("Result", a)
            }
            (_, n) if self.traits.contains_key(n) => Ty::Dyn(n.into(), a.into()),
            (_, n) => Ty::std(n, a),
        }
    }

    pub fn user(&self, id: u32) -> &UserTy {
        &self.users[id as usize]
    }

    /// Type of a struct field with the type arguments applied.
    pub fn field(&self, ty: &Ty, name: &str) -> Option<Ty> {
        let Ty::User(id, args) = ty else {
            return None;
        };
        let u = self.user(*id);
        let (_, t) = u.variants.first()?.fields.iter().find(|(n, _)| n == name)?;
        Some(self.apply(u, args, t))
    }

    pub fn apply(&self, u: &UserTy, args: &[Ty], t: &Ty) -> Ty {
        let env: Vec<_> = u.generics.iter().cloned().zip(args.iter().cloned()).collect();
        t.subst(&env)
    }

    pub fn is_copy(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Int(_) | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Char | Ty::Never | Ty::Ref(false, _) => true,
            Ty::Tuple(a) => a.iter().all(|t| self.is_copy(t)),
            Ty::Array(t, _) => self.is_copy(t),
            Ty::User(id, a) => self.user(*id).copy && a.iter().all(|t| self.is_copy(t)),
            Ty::Std(n, a) => {
                matches!(&**n, "Option" | "Result" | "Ordering" | "Duration" | "Instant" | "Reverse" | "Wrapping")
                    && a.iter().all(|t| self.is_copy(t))
            }
            _ => false,
        }
    }

    /// Whether dropping a value of this type can run code or change a count.
    pub fn needs_drop(&self, ty: &Ty) -> bool {
        // A closure can own what it captured. Function values inside other
        // types are left alone: whether they can be copied is not known.
        self.track_drops && (matches!(ty, Ty::Fn(..)) || self.needs_drop_in(ty, &mut HashSet::new()))
    }

    fn needs_drop_in(&self, ty: &Ty, seen: &mut HashSet<u32>) -> bool {
        match ty {
            Ty::Tuple(a) => a.iter().any(|t| self.needs_drop_in(t, seen)),
            Ty::Array(t, _) => self.needs_drop_in(t, seen),
            Ty::User(id, args) => {
                let u = self.user(*id);
                if u.drop {
                    return true;
                }
                if !seen.insert(*id) {
                    return false;
                }
                u.variants.iter().any(|v| {
                    v.fields
                        .iter()
                        .any(|(_, t)| self.needs_drop_in(&self.apply(u, args, t), seen))
                })
            }
            Ty::Std(n, _) if matches!(&**n, "Rc" | "Arc" | "Weak" | "TcpStream" | "TcpListener") => true,
            Ty::Std(n, _)
                if matches!(&**n, "Ref" | "RefMut" | "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard") =>
            {
                self.track_guards
            }
            Ty::Std(n, a) => {
                matches!(
                    &**n,
                    "Option" | "Result" | "Vec" | "VecDeque" | "Box" | "HashMap" | "BTreeMap" | "HashSet"
                        | "BTreeSet" | "BinaryHeap" | "RefCell" | "Cell" | "Mutex" | "RwLock" | "Reverse"
                        | "BufReader"
                ) && a.iter().any(|t| self.needs_drop_in(t, seen) || &**n == "Box" && matches!(t, Ty::Fn(..)))
            }
            Ty::Dyn(..) => self.users.iter().any(|u| u.drop),
            _ => false,
        }
    }

    /// Type descriptor the runtime reads, such as `Vec<Option<f64>>`.
    /// Empty for types without one.
    pub fn desc(&self, ty: &Ty) -> String {
        let list = |a: &[Ty]| a.iter().map(|t| self.desc(t)).collect::<Vec<_>>().join(", ");
        match ty {
            Ty::Int(i) => i.name().to_owned(),
            Ty::F32 => "f32".to_owned(),
            Ty::F64 => "f64".to_owned(),
            Ty::Bool => "bool".to_owned(),
            Ty::Char => "char".to_owned(),
            Ty::Str => "str".to_owned(),
            Ty::Never => "()".to_owned(),
            Ty::Tuple(a) => format!("({})", list(a)),
            Ty::Array(t, _) | Ty::Slice(t) => format!("Vec<{}>", self.desc(t)),
            Ty::Ref(_, t) => self.desc(t),
            Ty::User(id, a) if a.is_empty() => self.user(*id).qname.clone(),
            Ty::User(id, a) => format!("{}<{}>", self.user(*id).qname, list(a)),
            Ty::Std(n, a) if a.is_empty() => n.to_string(),
            Ty::Std(n, a) => format!("{n}<{}>", list(a)),
            Ty::Param(n) => n.to_string(),
            _ => String::new(),
        }
    }

    /// Descriptor that tells references from owned values, for dropping them.
    pub fn owned_desc(&self, ty: &Ty) -> String {
        let list = |a: &[Ty]| a.iter().map(|t| self.owned_desc(t)).collect::<Vec<_>>().join(", ");
        match ty {
            Ty::Ref(_, t) => format!("&{}", self.desc(t)),
            Ty::Tuple(a) => format!("({})", list(a)),
            Ty::Array(t, _) => format!("Vec<{}>", self.owned_desc(t)),
            Ty::User(id, a) if !a.is_empty() => format!("{}<{}>", self.user(*id).qname, list(a)),
            Ty::Std(n, a) if !a.is_empty() => format!("{n}<{}>", list(a)),
            Ty::Unknown => "&()".to_owned(),
            _ => self.desc(ty),
        }
    }

    /// Descriptor of a field.
    pub fn field_desc(&self, ty: &Ty) -> String {
        if self.track_drops {
            self.owned_desc(ty)
        } else {
            self.desc(ty)
        }
    }

    /// Whether formatting a value of this type depends on its static type:
    /// it holds floats, integers whose width matters, or unresolved parts.
    pub fn has_float(&self, ty: &Ty) -> bool {
        self.has_float_in(ty, &mut HashSet::new())
    }

    fn has_float_in(&self, ty: &Ty, seen: &mut HashSet<u32>) -> bool {
        match ty {
            Ty::F32 | Ty::F64 => true,
            Ty::Tuple(a) | Ty::Std(_, a) => a.iter().any(|t| self.has_float_in(t, seen)),
            Ty::Array(t, _) | Ty::Slice(t) | Ty::Ref(_, t) => self.has_float_in(t, seen),
            Ty::User(id, args) => {
                if args.iter().any(|t| self.has_float_in(t, seen)) {
                    return true;
                }
                if !seen.insert(*id) {
                    return false;
                }
                self.user(*id)
                    .variants
                    .iter()
                    .any(|v| v.fields.iter().any(|(_, t)| self.has_float_in(t, seen)))
            }
            _ => false,
        }
    }
}

/// `Fn(A) -> B` and `Iterator<Item = T>` bounds as types.
pub(super) fn bound_ty(b: &Bound) -> Option<Ty> {
    match &*b.trait_name {
        "Fn" | "FnMut" | "FnOnce" => {
            let params = match b.args.first() {
                Some(Ty::Tuple(a)) => a.clone(),
                _ => Rc::from([]),
            };
            let ret = b.binds.first().map_or(Ty::unit(), |(_, t)| t.clone());
            Some(Ty::Fn(params, Rc::new(ret)))
        }
        "Iterator" | "DoubleEndedIterator" | "ExactSizeIterator" => {
            let item = b.binds.iter().find(|(n, _)| &**n == "Item");
            Some(Ty::iter(item.map_or(Ty::Unknown, |(_, t)| t.clone())))
        }
        "Future" => {
            let out = b.binds.iter().find(|(n, _)| &**n == "Output");
            Some(Ty::std("Future", vec![out.map_or(Ty::Unknown, |(_, t)| t.clone())]))
        }
        _ => None,
    }
}

/// Match a type with parameters against another, collecting the bindings.
pub(super) fn match_ty(pat: &Ty, t: &Ty, env: &mut Vec<(Rc<str>, Ty)>) -> bool {
    let all = |p: &[Ty], t: &[Ty], env: &mut Vec<(Rc<str>, Ty)>| {
        p.len() == t.len() && p.iter().zip(t).all(|(p, t)| match_ty(p, t, env))
    };
    match (pat, t) {
        (Ty::Param(n), _) => match env.iter().find(|(k, _)| k == n) {
            Some((_, old)) => old == t || old.is_open() || t.is_open(),
            None => {
                env.push((n.clone(), t.clone()));
                true
            }
        },
        (_, Ty::Var(_) | Ty::Unknown | Ty::Param(_) | Ty::Proj(..)) | (Ty::Unknown | Ty::Proj(..), _) => true,
        (Ty::Tuple(a), Ty::Tuple(b)) => all(a, b, env),
        (Ty::User(i, a), Ty::User(j, b)) => i == j && all(a, b, env),
        (Ty::Std(n, a), Ty::Std(m, b)) => n == m && (a.len() != b.len() || all(a, b, env)),
        (Ty::Dyn(n, a), Ty::Dyn(m, b)) => n == m && all(a, b, env),
        (Ty::Array(a, _) | Ty::Slice(a), Ty::Array(b, _) | Ty::Slice(b)) => match_ty(a, b, env),
        (Ty::Ref(_, a), Ty::Ref(_, b)) | (Ty::Iter(a), Ty::Iter(b)) => match_ty(a, b, env),
        (Ty::Fn(a, r), Ty::Fn(b, s)) => all(a, b, env) && match_ty(r, s, env),
        _ => pat == t,
    }
}

/// Bodies of the functions of an item, including impl and trait methods.
pub(super) fn for_each_body<'a>(item: &'a Item, f: &mut dyn FnMut(&'a Block)) {
    let list = match &item.kind {
        ItemKind::Fn(func) => {
            if let Some(b) = &func.body {
                f(b);
            }
            return;
        }
        ItemKind::Impl(i) => &i.items,
        ItemKind::Trait(t) => &t.items,
        _ => return,
    };
    for it in list {
        if let ItemKind::Fn(func) = &it.kind {
            if let Some(b) = &func.body {
                f(b);
            }
        }
    }
}

/// Items declared directly in a block or in the blocks nested in it.
/// `declare` and `define` recurse into the bodies of the items themselves.
pub(super) fn for_each_block_item<'a>(b: &'a Block, f: &mut dyn FnMut(&'a Item)) {
    fn child<'a>(c: Child<'a>, f: &mut dyn FnMut(&'a Item)) {
        match c {
            Child::Expr(e) => children(e, &mut |c| child(c, f)),
            Child::Block(b) => for_each_block_item(b, f),
        }
    }
    let f = RefCell::new(f);
    block_children(b, &mut |c| child(c, &mut **f.borrow_mut()), &mut |i| {
        (f.borrow_mut())(i)
    });
}
