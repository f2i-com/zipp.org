//! Iterator chains compiled to loops.
//!
//! `v.iter().map(|x| ..).filter(|x| ..).sum()` needs no iterator objects and
//! no calls: the closures are compiled in place, and each item goes through
//! all stages before the next one is taken, as it does in Rust.

use super::emitter::{LocalVar, RsEmitter, R};
use super::facts::{var_name, Free};
use super::infer::seq_elem;
use super::methods::is_text;
use super::num::{is_single, ColdArg, Num};
use super::typed::MAX_LEN;
use super::types::{IntTy, Ty, MAX_SAFE};
use super::visit::{walk_block, walk_expr, Mac};
use crate::bytecode::{Instr, Reg};
use std::rc::Rc;
use zipp_rsparse::ast::*;

/// No loop takes this many steps.
const REACH: i128 = 1 << 52;

/// Where the items come from.
enum Source<'e> {
    /// Elements of a `Vec`, array or slice, by value or by reference. Sets and
    /// deques are listed first.
    Seq {
        list: &'e Expr,
        by: Option<bool>,
        elem: Ty,
        rev: bool,
    },
    /// Entries of a map, or one side of them.
    Map {
        map: &'e Expr,
        by: Option<bool>,
        types: (Ty, Ty),
        part: Part,
        rev: bool,
    },
    Range {
        start: &'e Expr,
        end: &'e Expr,
        inclusive: bool,
        rev: bool,
        step: Option<&'e Expr>,
        t: IntTy,
    },
    /// `chars` or `char_indices` of a text.
    Chars { text: &'e Expr, indices: bool, rev: bool },
    /// Any other iterator, by its `next`.
    Any(&'e Expr, Ty),
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Both,
    Keys,
    Values,
}

/// What happens to each item on its way.
enum Stage<'e> {
    Map(&'e Expr),
    Filter(&'e Expr),
    FilterMap(&'e Expr),
    TakeWhile(&'e Expr),
    SkipWhile(&'e Expr),
    Inspect(&'e Expr),
    Copied,
    Enumerate,
    Zip(Source<'e>),
    Take(&'e Expr),
    Skip(&'e Expr),
}

pub(super) struct Chain<'e> {
    source: Source<'e>,
    stages: Vec<Stage<'e>>,
}

/// A source while its loop runs.
enum Open {
    Seq {
        items: Reg,
        at: Reg,
        len: Reg,
        by: Option<bool>,
        elem: Ty,
        rev: bool,
    },
    Range {
        at: Num,
        end: Reg,
        inclusive: bool,
        rev: bool,
        step: Num,
        t: IntTy,
        /// Values of the items.
        range: (i128, i128),
    },
    Map {
        entries: Reg,
        at: Reg,
        len: Reg,
        one: Reg,
        by: Option<bool>,
        types: (Ty, Ty),
        part: Part,
        rev: bool,
    },
    Chars {
        text: Reg,
        at: Reg,
        len: Reg,
        /// Position in bytes.
        bytes: Option<Reg>,
        rev: bool,
    },
    Any {
        it: Reg,
        items: Reg,
        done: Reg,
        ty: Ty,
    },
}

/// State of a stage.
enum Held {
    Nothing,
    Reg(Reg),
    Other(Open),
}

/// An item, held without the tuples and references that nothing looks at.
#[derive(Clone)]
pub(super) enum Item {
    One {
        reg: Reg,
        ty: Ty,
        range: Option<(i128, i128)>,
        /// Known to be the bare number or boolean, whatever `ty` refers to.
        bare: bool,
    },
    /// `&mut items[key]`
    Elem { items: Reg, key: Reg, ty: Ty },
    Pair(Box<Item>, Box<Item>),
    /// A shared reference to a pair.
    Shared(Box<Item>),
}

impl Item {
    pub(super) fn one(reg: Reg, ty: Ty) -> Self {
        Self::One {
            reg,
            ty,
            range: None,
            bare: false,
        }
    }

    pub(super) fn shared(self) -> Self {
        match self {
            Self::One { reg, ty, range, bare } => Self::One {
                reg,
                ty: Ty::reference(false, ty),
                range,
                bare,
            },
            item => Self::Shared(Box::new(item)),
        }
    }

    fn ty(&self) -> Ty {
        match self {
            Self::One { ty, .. } => ty.clone(),
            Self::Elem { ty, .. } => Ty::reference(true, ty.clone()),
            Self::Pair(a, b) => Ty::tuple(vec![a.ty(), b.ty()]),
            Self::Shared(a) => Ty::reference(false, a.ty()),
        }
    }
}

/// The code that can use the variables of a pattern.
#[derive(Clone, Copy)]
pub(super) enum Scope<'e> {
    Block(&'e Block),
    Expr(&'e Expr),
}

/// Element type of a collection whose items can be listed.
pub(super) fn list_elem(t: &Ty) -> Option<Ty> {
    match t {
        Ty::Std(n, a) if matches!(&**n, "HashSet" | "BTreeSet" | "VecDeque") => a.first().cloned(),
        _ => seq_elem(t),
    }
}

pub(super) fn map_types(t: &Ty) -> Option<(Ty, Ty)> {
    match t {
        Ty::Std(n, a) if matches!(&**n, "HashMap" | "BTreeMap") && a.len() >= 2 => Some((a[0].clone(), a[1].clone())),
        _ => None,
    }
}

pub(super) fn is_scalar(t: &Ty) -> bool {
    t.is_number() || matches!(t, Ty::Bool | Ty::Char)
}

impl RsEmitter<'_> {
    // ---- Reading a chain from the syntax ----

    /// What `for` goes through.
    pub(super) fn chain_of<'e>(&self, e: &'e Expr, pat: &Pat) -> Chain<'e> {
        let mut c = self.chain(e);
        if let (Source::Any(_, ty), true) = (&mut c.source, c.stages.is_empty()) {
            *ty = self.item_ty(&self.ty(e), pat);
        }
        c
    }

    fn chain<'e>(&self, e: &'e Expr) -> Chain<'e> {
        let plain = |this: &Self| Chain {
            source: this.source(e),
            stages: Vec::new(),
        };
        let ExprKind::MethodCall { receiver, method, args, .. } = &e.kind else {
            return plain(self);
        };
        let Ty::Iter(item) = self.ty(e) else { return plain(self) };
        if self.tracks() || self.target(e).is_some() || !self.is_iter(receiver) {
            return plain(self);
        }
        let stage = match (method.as_str(), &args[..]) {
            ("map", [f]) if self.inlines(f, 1) => Stage::Map(f),
            ("filter", [f]) if self.inlines(f, 1) => Stage::Filter(f),
            ("filter_map", [f]) if self.inlines(f, 1) => Stage::FilterMap(f),
            ("take_while", [f]) if self.inlines(f, 1) => Stage::TakeWhile(f),
            ("skip_while", [f]) if self.inlines(f, 1) => Stage::SkipWhile(f),
            ("inspect", [f]) if self.inlines(f, 1) => Stage::Inspect(f),
            ("copied" | "cloned", []) if is_scalar(&item) || *item == Ty::Str => Stage::Copied,
            ("copied", []) if self.u.table.is_copy(&item) => Stage::Copied,
            ("enumerate", []) => Stage::Enumerate,
            ("zip", [o]) => Stage::Zip(match (self.source(o), &*item) {
                (Source::Any(o, _), Ty::Tuple(ts)) if ts.len() == 2 => Source::Any(o, ts[1].clone()),
                (o, _) => o,
            }),
            ("take", [n]) => Stage::Take(n),
            ("skip", [n]) => Stage::Skip(n),
            _ => return plain(self),
        };
        let mut c = self.chain(receiver);
        c.stages.push(stage);
        c
    }

    fn is_iter(&self, e: &Expr) -> bool {
        match self.ty(e) {
            Ty::Iter(_) => true,
            Ty::Std(n, _) => matches!(&*n, "Range" | "RangeInclusive" | "RangeFrom"),
            _ => false,
        }
    }

    fn source<'e>(&self, e: &'e Expr) -> Source<'e> {
        let ty = self.ty(e);
        let any = || {
            Source::Any(
                e,
                match &ty {
                    Ty::Iter(t) => (**t).clone(),
                    _ => Ty::Unknown,
                },
            )
        };
        if let ExprKind::Range {
            start: Some(start),
            end: Some(end),
            inclusive,
        } = &e.kind
        {
            if let (Ty::Int(t), Ty::Int(_)) = (self.ty(start), self.ty(end)) {
                return Source::Range {
                    start,
                    end,
                    inclusive: *inclusive,
                    rev: false,
                    step: None,
                    t,
                };
            }
        }
        if let (ExprKind::MethodCall { receiver, method, args, .. }, None) = (&e.kind, self.target(e)) {
            match (method.as_str(), &args[..]) {
                ("rev", []) if self.is_iter(receiver) => {
                    return match self.source(receiver) {
                        Source::Seq { list, by, elem, rev } => Source::Seq { list, by, elem, rev: !rev },
                        Source::Map {
                            map,
                            by,
                            types,
                            part,
                            rev,
                        } => Source::Map {
                            map,
                            by,
                            types,
                            part,
                            rev: !rev,
                        },
                        Source::Chars {
                            text,
                            indices: false,
                            rev,
                        } => Source::Chars {
                            text,
                            indices: false,
                            rev: !rev,
                        },
                        Source::Range {
                            start,
                            end,
                            inclusive,
                            rev,
                            step: None,
                            t,
                        } => Source::Range {
                            start,
                            end,
                            inclusive,
                            rev: !rev,
                            step: None,
                            t,
                        },
                        _ => any(),
                    }
                }
                ("step_by", [k]) if self.is_iter(receiver) => {
                    return match self.source(receiver) {
                        Source::Range {
                            start,
                            end,
                            inclusive,
                            rev: false,
                            step: None,
                            t,
                        } => Source::Range {
                            start,
                            end,
                            inclusive,
                            rev: false,
                            step: Some(k),
                            t,
                        },
                        _ => any(),
                    }
                }
                ("chars" | "char_indices", []) if matches!(ty, Ty::Iter(_)) => {
                    let mut t = self.ty(receiver);
                    while !is_text(&t) {
                        match self.deref_ty(&t) {
                            Some(n) => t = n,
                            None => return any(),
                        }
                    }
                    return Source::Chars {
                        text: receiver,
                        indices: method == "char_indices",
                        rev: false,
                    };
                }
                ("into_iter", []) if self.is_iter(receiver) => return self.source(receiver),
                ("bytes", []) if is_text(self.ty(receiver).peel()) => {
                    return Source::Seq {
                        list: receiver,
                        by: None,
                        elem: Ty::Int(IntTy::U8),
                        rev: false,
                    }
                }
                ("into_iter", []) => {
                    let ty = self.ty(receiver);
                    let (by, t) = match &ty {
                        Ty::Ref(m, t) => (Some(*m), &**t),
                        t => (None, t),
                    };
                    return self.listed(receiver, by, t, Part::Both).unwrap_or_else(any);
                }
                ("iter" | "iter_mut" | "keys" | "values" | "values_mut", []) if matches!(ty, Ty::Iter(_)) => {
                    let mut t = self.ty(receiver);
                    while list_elem(&t).is_none() && map_types(&t).is_none() {
                        match self.deref_ty(&t) {
                            Some(n) => t = n,
                            None => return any(),
                        }
                    }
                    let part = match method.as_str() {
                        "keys" => Part::Keys,
                        "values" | "values_mut" => Part::Values,
                        _ => Part::Both,
                    };
                    if part != Part::Both && map_types(&t).is_none() {
                        return any();
                    }
                    let by = Some(method.ends_with("_mut"));
                    return self.listed(receiver, by, &t, part).unwrap_or_else(any);
                }
                _ => {}
            }
        }
        let (by, t) = match &ty {
            Ty::Ref(m, t) => (Some(*m), &**t),
            t => (None, t),
        };
        self.listed(e, by, t, Part::Both).unwrap_or_else(any)
    }

    /// The items of the collection `e`, which has type `t` after any
    /// dereferences.
    fn listed<'e>(&self, e: &'e Expr, by: Option<bool>, t: &Ty, part: Part) -> Option<Source<'e>> {
        // Unused items of these types have to be dropped.
        let owns = |t: &Ty| by.is_none() && self.moves(t);
        // Whether `&mut` to an element is the element itself.
        let known = |t: &Ty| by != Some(true) || is_scalar(t) || self.u.table.is_place(t).is_some();
        if let Some((k, v)) = map_types(t) {
            return (!owns(&k) && !owns(&v) && known(&v)).then(|| Source::Map {
                map: e,
                by,
                types: (k, v),
                part,
                rev: false,
            });
        }
        let elem = list_elem(t)?;
        let direct = seq_elem(t).is_some();
        (!owns(&elem) && known(&elem) && (direct || by != Some(true))).then(|| Source::Seq {
            list: e,
            by,
            elem,
            rev: false,
        })
    }

    /// Whether `f` is a closure whose body can be compiled in place.
    pub(super) fn inlines(&self, f: &Expr, arity: usize) -> bool {
        let ExprKind::Closure {
            is_async: false,
            is_move,
            params,
            body,
            ..
        } = &f.kind
        else {
            return false;
        };
        if params.len() != arity || !matches!(self.ty(f), Ty::Fn(..)) {
            return false;
        }
        let mut leaves = false;
        walk_expr(body, self.u.macros, &mut |e| {
            leaves |= matches!(e.kind, ExprKind::Return(_) | ExprKind::Try(_) | ExprKind::Await(_));
        });
        if leaves {
            return false;
        }
        if *is_move {
            // It works on copies of what it captures.
            let mut free = Free::new(self.u.macros);
            free.expr(f);
            let copies = |x: &String| {
                let lv = self.lookup_local(x);
                lv.is_some_and(|lv| lv.boxed || self.needs_copy(&lv.ty))
            };
            return !free.names.iter().any(copies);
        }
        true
    }

    // ---- Loops ----

    /// Run `sink` for each item. Inside, `break` ends the innermost loop and
    /// `continue` goes on with the next item.
    pub(super) fn emit_chain(
        &mut self,
        c: &Chain,
        label: Option<String>,
        sink: &mut dyn FnMut(&mut Self, Item) -> R<()>,
    ) -> R<()> {
        self.emit_chain_from(c, label, &mut |_| Ok(()), sink)
    }

    /// The same, with code to run between evaluating the chain and the loop.
    fn emit_chain_from(
        &mut self,
        c: &Chain,
        label: Option<String>,
        start: &mut dyn FnMut(&mut Self) -> R<()>,
        sink: &mut dyn FnMut(&mut Self, Item) -> R<()>,
    ) -> R<()> {
        self.push_frame(false);
        let main = self.open(&c.source)?;
        let mut held = Vec::with_capacity(c.stages.len());
        let mut dropped = false;
        for s in &c.stages {
            held.push(match s {
                // The position in the list is the count.
                Stage::Enumerate if !dropped && matches!(main, Open::Seq { rev: false, .. }) => Held::Nothing,
                Stage::Enumerate => Held::Reg(self.small_int(0)?),
                Stage::Zip(o) => Held::Other(self.open(o)?),
                Stage::Take(n) | Stage::Skip(n) => Held::Reg(self.count(n)?),
                Stage::SkipWhile(_) => Held::Reg(self.boolean(false)?),
                _ => Held::Nothing,
            });
            dropped |= matches!(
                s,
                Stage::Filter(_) | Stage::FilterMap(_) | Stage::Skip(_) | Stage::SkipWhile(_)
            );
        }
        start(self)?;
        let zero = self.small_int(0)?;
        let head = self.here();
        let mut exits = Vec::new();
        for (s, h) in c.stages.iter().zip(&held) {
            if let (Stage::Take(_), Held::Reg(left)) = (s, h) {
                exits.push(self.emit(Instr::JumpIfNotLt { a: zero, b: *left, target: 0 })?);
            }
        }
        let mut item = self.advance(&main, true, zero, &mut exits)?;
        self.enter_loop(label, None);
        for (s, h) in c.stages.iter().zip(&held) {
            item = self.stage(s, h, item, &main, zero)?;
        }
        sink(self, item)?;
        let step = self.here();
        self.step(&main, &mut exits)?;
        self.emit(Instr::Jump { target: head })?;
        let end = self.here();
        for j in exits {
            self.patch(j, end)?;
        }
        self.leave_loop(end, step)?;
        self.pop_frame()
    }

    /// The argument of `take` or `skip` as a Number.
    fn count(&mut self, e: &Expr) -> R<Reg> {
        let n = self.emit_num(e, IntTy::Usize)?;
        let src = self.reg(n)?;
        let dst = self.alloc()?;
        self.emit(Instr::Move { dst, src })?;
        if !n.safe() {
            let mark = self.mark();
            let max = self.int(MAX_SAFE)?;
            let fits = self.emit(Instr::JumpIfNotLt { a: max, b: dst, target: 0 })?;
            self.emit(Instr::Move { dst, src: max })?;
            self.patch(fits, self.here())?;
            self.release(mark);
        }
        Ok(dst)
    }

    fn open(&mut self, s: &Source) -> R<Open> {
        match s {
            Source::Seq { list, by, elem, rev } => {
                let ty = self.ty(list);
                let r = match by {
                    None if is_text(ty.peel()) => {
                        let text = self.emit_text(list, &ty)?;
                        self.helper("strBytes", &[text])?
                    }
                    None => self.emit_expr(list)?,
                    // `v[1..].iter_mut()` goes through the elements of `v`.
                    Some(true) => self.emit_receiver(list, "iter_mut")?,
                    Some(false) => self.emit_read(list)?,
                };
                let ty = match is_text(ty.peel()) {
                    true => Ty::Slice(Rc::new(elem.clone())),
                    false => ty,
                };
                let (v, t) = self.autoderef_by(r, &ty, *by == Some(true), &|_: &Self, t: &Ty| list_elem(t).is_some())?.ok_or("Rust: expected a list")?;
                let items = match seq_elem(&t) {
                    Some(_) => self.prop(v, "items")?,
                    None => self.helper("listItems", &[v])?,
                };
                let len = self.alloc()?;
                if *by == Some(true) {
                    let name = self.string_index("length");
                    self.emit(Instr::GetProp { dst: len, obj: items, name })?;
                } else {
                    // The elements of a slice of another array are copied once.
                    let again = self.here();
                    self.emit(Instr::LenOf { dst: len, obj: items })?;
                    let mark = self.mark();
                    let miss = self.unless_number(len)?;
                    self.cold_to(vec![miss], "plainItems", vec![ColdArg::Reg(items)], items, again);
                    self.release(mark);
                }
                let at = self.alloc()?;
                if *rev {
                    self.emit(Instr::Move { dst: at, src: len })?;
                } else {
                    self.emit(Instr::LoadInt { dst: at, val: 0 })?;
                }
                Ok(Open::Seq {
                    items,
                    at,
                    len,
                    by: *by,
                    elem: elem.clone(),
                    rev: *rev,
                })
            }
            Source::Range {
                start,
                end,
                inclusive,
                rev,
                step,
                t,
            } => {
                // The counter and the bounds must not follow variables that
                // the body changes.
                let own = |this: &mut Self, n: Num| {
                    let src = this.reg(n)?;
                    let reg = this.alloc()?;
                    this.emit(Instr::Move { dst: reg, src })?;
                    Ok::<_, String>(Num { reg, ..n })
                };
                let a = self.emit_num(start, *t)?;
                let a = own(self, a)?;
                let b = self.emit_num(end, *t)?;
                let b = own(self, b)?;
                let step = match step {
                    None => Num::konst(1),
                    Some(k) => {
                        let k = self.emit_num(k, IntTy::Usize)?;
                        let k = if k.value().is_some_and(|v| v != 0) { k } else { own(self, k)? };
                        if k.lo <= 0 {
                            let mark = self.mark();
                            let zero = self.small_int(0)?;
                            let bad = self.emit(Instr::JumpIfNotLt { a: zero, b: k.reg, target: 0 })?;
                            self.cold(vec![bad], "stepZero", Vec::new(), k.reg);
                            self.release(mark);
                        }
                        k
                    }
                };
                // The largest i128 stands for an unknown u128.
                let last = if *inclusive || b.hi == i128::MAX { b.hi } else { b.hi - 1 };
                let last = if *rev { last } else { last.min(a.hi.saturating_add(REACH)) };
                let (at, end) = if *rev { (b, a.reg) } else { (a, b.reg) };
                Ok(Open::Range {
                    at,
                    end,
                    inclusive: *inclusive,
                    rev: *rev,
                    step,
                    t: *t,
                    range: (a.lo, last.max(a.lo)),
                })
            }
            Source::Map {
                map,
                by,
                types,
                part,
                rev,
            } => {
                let ty = self.ty(map);
                let r = match by {
                    None => self.emit_expr(map)?,
                    Some(_) => self.emit_read(map)?,
                };
                let (v, _) = self.autoderef(r, &ty, &|_: &Self, t: &Ty| map_types(t).is_some())?.ok_or("Rust: expected a map")?;
                let entries = self.helper("listEntries", &[v])?;
                let len = self.alloc()?;
                self.emit(Instr::LenOf { dst: len, obj: entries })?;
                let at = self.alloc()?;
                if *rev {
                    self.emit(Instr::Move { dst: at, src: len })?;
                } else {
                    self.emit(Instr::LoadInt { dst: at, val: 0 })?;
                }
                Ok(Open::Map {
                    entries,
                    at,
                    len,
                    one: self.small_int(1)?,
                    by: *by,
                    types: types.clone(),
                    part: *part,
                    rev: *rev,
                })
            }
            Source::Chars { text, indices, rev } => {
                let ty = self.ty(text);
                let r = self.emit_read(text)?;
                let text = self.text_of(r, &ty)?;
                let len = self.prop(text, "length")?;
                let at = self.alloc()?;
                if *rev {
                    self.emit(Instr::Move { dst: at, src: len })?;
                } else {
                    self.emit(Instr::LoadInt { dst: at, val: 0 })?;
                }
                let bytes = if *indices { Some(self.small_int(0)?) } else { None };
                Ok(Open::Chars {
                    text,
                    at,
                    len,
                    bytes,
                    rev: *rev,
                })
            }
            Source::Any(e, ty) => {
                let from = self.ty(e);
                let raw = self.emit_expr(e)?;
                let it = match &from {
                    // `for x in &mut items` hands out references to the elements.
                    Ty::Ref(true, t) if !matches!(**t, Ty::Iter(_) | Ty::User(..) | Ty::Dyn(..)) => {
                        let name = self.string("iter_mut")?;
                        let none = self.js_array(&[])?;
                        self.helper("callMethod", &[raw, name, none])?
                    }
                    _ => self.helper("intoIter", &[raw])?,
                };
                // Items that the loop does not get to.
                self.own_var(it, false, &Ty::std("Vec", vec![ty.clone()]));
                let done = self.prop(self.r_rt, "ITER_DONE")?;
                let items = self.prop(it, "items")?;
                Ok(Open::Any {
                    it,
                    items,
                    done,
                    ty: ty.clone(),
                })
            }
        }
    }

    /// Take the next item, or leave through `exits`. The counter of the main
    /// source moves on in `step`.
    fn advance(&mut self, s: &Open, main: bool, zero: Reg, exits: &mut Vec<usize>) -> R<Item> {
        match s {
            Open::Seq {
                items,
                at,
                len,
                by,
                elem,
                rev,
            } => {
                let (items, at) = (*items, *at);
                let mut key = at;
                if *rev {
                    exits.push(self.emit(Instr::JumpIfNotLt { a: zero, b: at, target: 0 })?);
                    self.emit(Instr::AddInt { dst: at, a: at, imm: -1, upd: false })?;
                } else {
                    exits.push(self.emit(Instr::JumpIfNotLt { a: at, b: *len, target: 0 })?);
                }
                if !main && !*rev && *by == Some(true) {
                    key = self.alloc()?;
                    self.emit(Instr::Move { dst: key, src: at })?;
                }
                let item = self.element(items, key, *by, elem)?;
                if !main && !*rev {
                    self.emit(Instr::AddInt { dst: at, a: at, imm: 1, upd: false })?;
                }
                Ok(item)
            }
            Open::Range {
                at,
                end,
                inclusive,
                rev,
                t,
                range,
                ..
            } => {
                let (a, b) = if *rev { (*end, at.reg) } else { (at.reg, *end) };
                exits.push(self.emit(match inclusive {
                    true => Instr::JumpIfNotLe { a, b, target: 0 },
                    false => Instr::JumpIfNotLt { a, b, target: 0 },
                })?);
                let mut reg = at.reg;
                let item = |reg| Item::One {
                    reg,
                    ty: Ty::Int(*t),
                    range: Some(*range),
                    bare: true,
                };
                if *rev && !*inclusive {
                    let item = item(reg);
                    self.count_on(s, exits)?;
                    return Ok(item);
                }
                if !main {
                    reg = self.alloc()?;
                    self.emit(Instr::Move { dst: reg, src: at.reg })?;
                    let item = item(reg);
                    self.count_on(s, exits)?;
                    return Ok(item);
                }
                Ok(item(reg))
            }
            Open::Map {
                entries,
                at,
                len,
                one,
                by,
                types: (k, v),
                part,
                rev,
            } => {
                let (a, b) = if *rev { (zero, *at) } else { (*at, *len) };
                exits.push(self.emit(Instr::JumpIfNotLt { a, b, target: 0 })?);
                if *rev {
                    self.emit(Instr::AddInt { dst: *at, a: *at, imm: -1, upd: false })?;
                }
                let entry = self.alloc()?;
                self.emit(Instr::GetIndex { dst: entry, obj: *entries, key: *at })?;
                if !*rev {
                    self.emit(Instr::AddInt { dst: *at, a: *at, imm: 1, upd: false })?;
                }
                let key = match part {
                    Part::Values => None,
                    _ => Some(self.element(entry, zero, by.map(|_| false), k)?),
                };
                let value = match part {
                    Part::Keys => None,
                    _ => Some(self.element(entry, *one, *by, v)?),
                };
                Ok(match (key, value) {
                    (Some(k), Some(v)) => Item::Pair(Box::new(k), Box::new(v)),
                    (Some(x), _) | (_, Some(x)) => x,
                    _ => return Err("Rust: a map without entries".into()),
                })
            }
            Open::Chars {
                text,
                at,
                len,
                bytes,
                rev,
            } => {
                let (a, b) = if *rev { (zero, *at) } else { (*at, *len) };
                exits.push(self.emit(Instr::JumpIfNotLt { a, b, target: 0 })?);
                let reg = self.helper(if *rev { "charBefore" } else { "charAt" }, &[*text, *at])?;
                let item = Item::One {
                    reg,
                    ty: Ty::Char,
                    range: None,
                    bare: true,
                };
                let mark = self.mark();
                let index = self.alloc()?;
                let code = self.prop(reg, "cp")?;
                // Two UTF-16 units make up a character above U+FFFF.
                let wide = self.int(0xFFFF)?;
                let k = if *rev { -1 } else { 1 };
                self.emit(Instr::AddInt { dst: *at, a: *at, imm: k, upd: false })?;
                let one = self.emit(Instr::JumpIfNotLt { a: wide, b: code, target: 0 })?;
                self.emit(Instr::AddInt { dst: *at, a: *at, imm: k, upd: false })?;
                self.patch(one, self.here())?;
                let Some(bytes) = *bytes else {
                    self.release(mark);
                    return Ok(item);
                };
                self.emit(Instr::Move { dst: index, src: bytes })?;
                let size = self.helper("charSize", &[code])?;
                self.emit(Instr::Add { dst: bytes, a: bytes, b: size })?;
                self.release(mark + 1);
                let index = Item::One {
                    reg: index,
                    ty: Ty::Int(IntTy::Usize),
                    range: Some((0, MAX_LEN)),
                    bare: true,
                };
                Ok(Item::Pair(Box::new(index), Box::new(item)))
            }
            Open::Any { it, items, done, ty } => {
                // Array-backed iterators expose their storage once. Read and
                // update the shared cursor on each step so that next(),
                // by_ref() and early breaks agree.
                let (it, items) = (*it, *items);
                let reg = self.alloc()?;
                let mark = self.mark();
                let generic = self.jump_if_false(items)?;
                let cursor = self.prop(it, "cursor")?;
                let len = self.alloc()?;
                self.emit(Instr::LenOf { dst: len, obj: items })?;
                exits.push(self.emit(Instr::JumpIfNotLt { a: cursor, b: len, target: 0 })?);
                self.emit(Instr::GetIndex { dst: reg, obj: items, key: cursor })?;
                self.emit(Instr::AddInt { dst: cursor, a: cursor, imm: 1, upd: false })?;
                self.set_prop(it, "cursor", cursor)?;
                let have = self.jump()?;
                self.patch(generic, self.here())?;
                self.release(mark);
                let next = self.helper("iterNext", &[it])?;
                self.emit(Instr::Move { dst: reg, src: next })?;
                let end = self.alloc()?;
                self.emit(Instr::Eq { dst: end, a: reg, b: *done })?;
                exits.push(self.jump_if_true(end)?);
                self.patch(have, self.here())?;
                self.release(mark);
                let reg = self.plain(reg, ty)?;
                Ok(Item::One {
                    reg,
                    ty: ty.clone(),
                    range: None,
                    bare: ty.is_number() || *ty == Ty::Bool,
                })
            }
        }
    }

    /// The element `items[key]`, by value or by reference.
    pub(super) fn element(&mut self, items: Reg, key: Reg, by: Option<bool>, elem: &Ty) -> R<Item> {
        if by == Some(true) && is_scalar(elem) {
            return Ok(Item::Elem {
                items,
                key,
                ty: elem.clone(),
            });
        }
        let ty = match by {
            Some(m) => Ty::reference(m, elem.clone()),
            None => elem.clone(),
        };
        if by == Some(true) && !self.is_place(elem) {
            let reg = self.helper("mkPropRef", &[items, key])?;
            return Ok(Item::one(reg, ty));
        }
        let reg = self.alloc()?;
        self.emit(Instr::GetIndex { dst: reg, obj: items, key })?;
        Ok(Item::One {
            reg,
            ty,
            range: None,
            bare: is_scalar(elem),
        })
    }

    /// Move the counter of a range by one step. It can pass the end, but never
    /// the exact integers.
    fn count_on(&mut self, s: &Open, exits: &mut Vec<usize>) -> R<()> {
        let Open::Range { at, end, inclusive, rev, step, t, range } = s else {
            return Ok(());
        };
        let far = if *rev { range.0 <= -MAX_SAFE } else { at.hi > REACH };
        if at.safe() && !far && step.value().is_some_and(|k| k <= 8) {
            let k = step.lo as i32;
            self.emit(Instr::AddInt {
                dst: at.reg,
                a: at.reg,
                imm: if *rev { -k } else { k },
                upd: false,
            })?;
            return Ok(());
        }
        let mark = self.mark();
        let any = Num {
            reg: at.reg,
            lo: range.0,
            hi: if *rev { at.hi.max(range.0) } else { range.1 },
        };
        // One step past the end has to fit the type that does the counting.
        let below_zero = *rev && *inclusive && range.0 == 0;
        let wide = match t {
            _ if t.bits() == 128 => {
                if *inclusive {
                    let last = self.alloc()?;
                    self.emit(Instr::Eq { dst: last, a: at.reg, b: *end })?;
                    exits.push(self.jump_if_true(last)?);
                }
                *t
            }
            _ if t.signed() || below_zero => IntTy::I128,
            _ => IntTy::U128,
        };
        let op = if *rev { BinOp::Sub } else { BinOp::Add };
        let n = self.emit_int(op, wide, any, *step)?;
        let src = self.reg(n)?;
        self.emit(Instr::Move { dst: at.reg, src })?;
        self.release(mark);
        Ok(())
    }

    fn step(&mut self, s: &Open, exits: &mut Vec<usize>) -> R<()> {
        match s {
            Open::Seq { at, rev: false, .. } => {
                self.emit(Instr::AddInt { dst: *at, a: *at, imm: 1, upd: false })?;
                Ok(())
            }
            Open::Range { rev, inclusive, .. } if !*rev || *inclusive => self.count_on(s, exits),
            _ => Ok(()),
        }
    }

    fn stage(&mut self, s: &Stage, h: &Held, item: Item, main: &Open, zero: Reg) -> R<Item> {
        let mut fails = Vec::new();
        Ok(match (s, h) {
            (Stage::Map(f), _) => self.in_place(f, vec![item])?,
            (Stage::Inspect(f), _) => {
                let item = self.settled(item)?;
                self.in_place(f, vec![item.clone().shared()])?;
                item
            }
            (Stage::Filter(f), _) => {
                let item = self.settled(item)?;
                self.test(f, item.clone().shared(), &mut fails)?;
                self.skip_on(fails);
                item
            }
            (Stage::TakeWhile(f), _) => {
                let item = self.settled(item)?;
                self.test(f, item.clone().shared(), &mut fails)?;
                self.stop_on(fails);
                item
            }
            (Stage::SkipWhile(f), Held::Reg(begun)) => {
                let item = self.settled(item)?;
                let on = self.jump_if_true(*begun)?;
                self.test(f, item.clone().shared(), &mut fails)?;
                let j = self.jump()?;
                self.skip_on(vec![j]);
                for j in fails {
                    self.patch(j, self.here())?;
                }
                let yes = self.boolean(true)?;
                self.emit(Instr::Move { dst: *begun, src: yes })?;
                self.patch(on, self.here())?;
                item
            }
            (Stage::FilterMap(f), _) => {
                let r = self.in_place(f, vec![item])?;
                let (r, ty) = self.whole(r)?;
                let (reg, ty) = self.unwrap_some(r, &ty, &mut fails)?;
                self.skip_on(fails);
                Item::One {
                    reg,
                    range: None,
                    bare: is_scalar(&ty),
                    ty,
                }
            }
            (Stage::Copied, _) => match item {
                Item::One { reg, ty, range, bare } => {
                    let ty = match ty {
                        Ty::Ref(_, t) => (*t).clone(),
                        t => t,
                    };
                    let reg = if self.needs_copy(&ty) { self.copy_value(reg)? } else { reg };
                    Item::One { reg, ty, range, bare }
                }
                item => item,
            },
            (Stage::Enumerate, h) => {
                let hi = if matches!(main, Open::Seq { .. }) { MAX_LEN } else { REACH };
                let reg = match (h, main) {
                    (Held::Reg(n), _) => {
                        let reg = self.alloc()?;
                        self.emit(Instr::Move { dst: reg, src: *n })?;
                        self.emit(Instr::AddInt { dst: *n, a: *n, imm: 1, upd: false })?;
                        reg
                    }
                    (_, Open::Seq { at, .. }) => *at,
                    _ => return Err("Rust: an iterator lost its count".into()),
                };
                let n = Item::One {
                    reg,
                    ty: Ty::Int(IntTy::Usize),
                    range: Some((0, hi)),
                    bare: true,
                };
                Item::Pair(Box::new(n), Box::new(item))
            }
            (Stage::Zip(_), Held::Other(o)) => {
                let other = self.advance(o, false, zero, &mut fails)?;
                self.stop_on(fails);
                Item::Pair(Box::new(item), Box::new(other))
            }
            (Stage::Take(_), Held::Reg(left)) => {
                self.emit(Instr::AddInt { dst: *left, a: *left, imm: -1, upd: false })?;
                item
            }
            (Stage::Skip(_), Held::Reg(left)) => {
                let on = self.emit(Instr::JumpIfNotLt { a: zero, b: *left, target: 0 })?;
                self.emit(Instr::AddInt { dst: *left, a: *left, imm: -1, upd: false })?;
                let j = self.jump()?;
                self.skip_on(vec![j]);
                self.patch(on, self.here())?;
                item
            }
            _ => return Err("Rust: an iterator lost its state".into()),
        })
    }

    fn skip_on(&mut self, jumps: Vec<usize>) {
        if let Some(l) = self.loops.last_mut() {
            l.continues.extend(jumps);
        }
    }

    fn stop_on(&mut self, jumps: Vec<usize>) {
        if let Some(l) = self.loops.last_mut() {
            l.breaks.extend(jumps);
        }
    }

    // ---- Items ----

    /// An item that can be used twice.
    pub(super) fn settled(&mut self, item: Item) -> R<Item> {
        Ok(match item {
            Item::Elem { .. } => {
                let (reg, ty) = self.whole(item)?;
                Item::one(reg, ty)
            }
            Item::Pair(a, b) => Item::Pair(Box::new(self.settled(*a)?), Box::new(self.settled(*b)?)),
            item => item,
        })
    }

    /// The item as an ordinary value.
    pub(super) fn whole(&mut self, item: Item) -> R<(Reg, Ty)> {
        let ty = item.ty();
        let reg = match item {
            Item::One { reg, .. } => reg,
            Item::Elem { items, key, .. } => self.helper("mkPropRef", &[items, key])?,
            Item::Pair(a, b) => {
                let (a, b) = (self.whole(*a)?.0, self.whole(*b)?.0);
                let list = self.js_array(&[a, b])?;
                self.helper("mkTuple", &[list])?
            }
            Item::Shared(item) => self.whole(*item)?.0,
        };
        Ok((reg, ty))
    }

    /// Declare the variables of `pat`, which only `scope` can use.
    pub(super) fn bind_item(&mut self, pat: &Pat, item: Item, scope: Scope) -> R<()> {
        match (&pat.kind, item) {
            (PatKind::Wildcard, _) if !self.tracks() => Ok(()),
            (PatKind::Tuple(ps), Item::Pair(a, b)) if is_pair(ps) => {
                self.bind_item(&ps[0], *a, scope)?;
                self.bind_item(&ps[1], *b, scope)
            }
            (PatKind::Tuple(ps), Item::Shared(p)) if is_pair(ps) && matches!(*p, Item::Pair(..)) => {
                let Item::Pair(a, b) = *p else { return Ok(()) };
                for (p, item) in ps.iter().zip([a, b]) {
                    // `&` in a pattern goes against the part itself.
                    let item = if matches!(p.kind, PatKind::Ref { .. }) { *item } else { item.shared() };
                    self.bind_item(p, item, scope)?;
                }
                Ok(())
            }
            (PatKind::Ref { inner, .. }, Item::Shared(p)) => self.bind_item(inner, *p, scope),
            (
                PatKind::Ref { inner, .. },
                Item::One {
                    reg,
                    ty: Ty::Ref(false, t),
                    range,
                    bare: true,
                },
            ) => {
                let item = Item::One {
                    reg,
                    ty: (*t).clone(),
                    range,
                    bare: true,
                };
                self.bind_item(inner, item, scope)
            }
            (
                PatKind::Ident {
                    name,
                    is_ref: false,
                    subpat: None,
                    is_mut,
                },
                item,
            ) => {
                let fixed = !*is_mut && !self.facts.boxed.contains(name) && !self.facts.steps.contains_key(name);
                let lv = match &item {
                    Item::Elem { items, key, ty } if fixed && self.only_deref(name, scope) => LocalVar {
                        elem: Some((*items, *key)),
                        ..LocalVar::plain(*key, Ty::reference(true, ty.clone()))
                    },
                    Item::One { reg, ty, range, .. } if fixed && !self.moves(ty) => LocalVar {
                        range: range.filter(|_| matches!(ty, Ty::Int(_))),
                        ..LocalVar::plain(*reg, self.known_ty(ty, pat))
                    },
                    Item::One { reg, ty, range, .. } if !self.moves(ty) => {
                        let ty = self.known_ty(ty, pat);
                        self.bind_local(name, *reg, ty, *is_mut, *range)?;
                        return Ok(());
                    }
                    _ => {
                        let (reg, ty) = self.whole(item)?;
                        return self.bind_owned(pat, reg, &ty);
                    }
                };
                self.declare(name, lv);
                Ok(())
            }
            (_, item) => {
                let (reg, ty) = self.whole(item)?;
                self.bind_owned(pat, reg, &ty)
            }
        }
    }

    fn known_ty(&self, ty: &Ty, pat: &Pat) -> Ty {
        match self.pat_ty(pat) {
            Ty::Unknown => ty.clone(),
            known if ty.is_open() => known,
            _ => ty.clone(),
        }
    }

    /// Whether `scope` uses the variable only as `*name`, outside of closures.
    fn only_deref(&self, name: &str, scope: Scope) -> bool {
        let (mut all, mut through) = (0, 0);
        let is_it = |e: &Expr| var_name(e) == Some(name);
        let mut see = |e: &Expr| match &e.kind {
            ExprKind::Path(_) if is_it(e) => all += 1,
            ExprKind::Unary { op: UnOp::Deref, expr } if is_it(expr) => through += 1,
            // `&mut *x` needs a reference after all.
            ExprKind::Ref { is_mut: true, expr } => {
                if matches!(&expr.kind, ExprKind::Unary { op: UnOp::Deref, expr } if is_it(expr)) {
                    all += 1;
                }
            }
            ExprKind::Closure { .. } | ExprKind::AsyncBlock { .. } => {
                let mut free = Free::new(self.u.macros);
                free.expr(e);
                if free.names.iter().any(|n| n == name) {
                    all += 1;
                }
            }
            ExprKind::MacroCall(mc) => {
                if !self.u.macros.known(mc).is_some_and(|m| !matches!(*m, Mac::Tokens)) {
                    all += 1;
                }
            }
            _ => {}
        };
        match scope {
            Scope::Block(b) => walk_block(b, self.u.macros, &mut see),
            Scope::Expr(e) => walk_expr(e, self.u.macros, &mut see),
        }
        all == through
    }

    // ---- Closures in place ----

    fn bind_params(&mut self, f: &Expr, args: Vec<Item>) -> R<()> {
        let ExprKind::Closure { params, body, .. } = &f.kind else {
            return Err("Rust: expected a closure".into());
        };
        let tys = match self.ty(f) {
            Ty::Fn(p, _) => p.to_vec(),
            _ => Vec::new(),
        };
        for (i, ((pat, _), mut item)) in params.iter().zip(args).enumerate() {
            if let (Item::One { ty, .. }, Some(t)) = (&mut item, tys.get(i)) {
                if ty.is_open() && !matches!(t, Ty::Unknown) {
                    *ty = t.clone();
                }
            }
            self.bind_item(pat, item, Scope::Expr(body))?;
        }
        Ok(())
    }

    /// The result of the closure `f`.
    pub(super) fn in_place(&mut self, f: &Expr, args: Vec<Item>) -> R<Item> {
        let ExprKind::Closure { body, .. } = &f.kind else {
            return Err("Rust: expected a closure".into());
        };
        let ret = match self.ty(f) {
            Ty::Fn(_, r) => (*r).clone(),
            _ => Ty::Unknown,
        };
        self.push_scope();
        self.bind_params(f, args)?;
        let out = self.result(body, &ret)?;
        self.pop_scope()?;
        Ok(out)
    }

    fn result(&mut self, e: &Expr, to: &Ty) -> R<Item> {
        let from = self.ty(e);
        if let (ExprKind::Tuple(es), Ty::Tuple(ts)) = (&e.kind, to) {
            if let ([x, y], [tx, ty]) = (&es[..], &ts[..]) {
                let mark = self.mark();
                let mut a = self.result(x, tx)?;
                if let Item::One { reg, .. } = &mut a {
                    *reg = self.stable(*reg, mark, y)?;
                }
                let b = self.result(y, ty)?;
                return Ok(Item::Pair(Box::new(a), Box::new(b)));
            }
        }
        let (reg, range) = match &from {
            Ty::Int(t) => {
                let n = self.emit_num(e, *t)?;
                (self.reg(n)?, Some((n.lo, n.hi)))
            }
            Ty::F32 | Ty::F64 => (self.emit_f64(e)?, None),
            _ => {
                let r = self.emit_expr(e)?;
                (self.coerce(r, &from, to)?, None)
            }
        };
        Ok(Item::One {
            reg,
            range,
            bare: is_scalar(&from),
            ty: if to.is_open() { from } else { to.clone() },
        })
    }

    /// Jump to `fails` when the closure returns false.
    pub(super) fn test(&mut self, f: &Expr, arg: Item, fails: &mut Vec<usize>) -> R<()> {
        let ExprKind::Closure { body, .. } = &f.kind else {
            return Err("Rust: expected a closure".into());
        };
        self.push_scope();
        self.bind_params(f, vec![arg])?;
        self.emit_condition(body, fails)?;
        self.pop_scope()
    }

    // ---- Methods that run the loop ----

    /// `chain.sum()` and other methods that use up an iterator.
    pub(super) fn emit_consumer(&mut self, e: &Expr, receiver: &Expr, method: &str, args: &[Expr]) -> R<Option<Reg>> {
        let arity = match (method, args) {
            ("sum" | "product" | "count" | "max" | "min" | "collect", []) => 0,
            ("for_each" | "any" | "all" | "position" | "find", [_]) => 1,
            ("fold", [_, _]) => 2,
            _ => return Ok(None),
        };
        if self.tracks() || self.target(e).is_some() || !self.is_iter(receiver) {
            return Ok(None);
        }
        if arity > 0 && !args.last().is_some_and(|f| self.inlines(f, arity)) {
            return Ok(None);
        }
        let ty = self.ty(e);
        let c = self.chain(receiver);
        if let (Source::Any(from, _), true) = (&c.source, c.stages.is_empty()) {
            // Without a closure there is nothing to gain. A range variable
            // moves on when it is searched.
            if arity == 0 || !matches!(self.ty(from), Ty::Iter(_)) {
                return Ok(None);
            }
        }
        let item = match self.ty(receiver) {
            Ty::Iter(t) => (*t).clone(),
            t => t.arg(0),
        };
        let same = |a: &Ty, b: &Ty| a == b.peel();
        match (method, &ty) {
            ("sum" | "product", t) if t.is_number() && same(t, &item) => {}
            ("sum" | "product", _) => return Ok(None),
            // The largest of `iter_mut` can be written to.
            ("max" | "min", Ty::Std(_, a))
                if matches!(item.peel(), Ty::Int(_)) && !matches!(item, Ty::Ref(true, _)) && a.first() == Some(&item) => {}
            ("max" | "min", _) => return Ok(None),
            ("collect", Ty::Std(n, a)) if &**n == "Vec" && a.first().is_some_and(|t| *t == item) => {}
            ("collect", t) if *t == Ty::string() && (is_text(item.peel()) || matches!(item.peel(), Ty::Char)) => {}
            ("collect", _) => return Ok(None),
            _ => {}
        }
        if method == "count" && c.stages.is_empty() {
            return Ok(None);
        }
        let mark = self.mark();
        let dst = self.alloc()?;
        match method {
            "sum" | "product" => {
                let op = if method == "sum" { BinOp::Add } else { BinOp::Mul };
                let first = match (&ty, method) {
                    // An empty float sum is -0.0 in Rust.
                    (Ty::F32 | Ty::F64, "sum") => self.float(-0.0)?,
                    (_, "sum") => self.small_int(0)?,
                    _ => self.small_int(1)?,
                };
                self.emit(Instr::Move { dst, src: first })?;
                self.emit_chain(&c, None, &mut |this, item| {
                    let x = this.scalar(item)?;
                    let r = match &ty {
                        Ty::Int(t) => {
                            let acc = Num { reg: dst, lo: t.min(), hi: t.max() };
                            this.emit_int(op, *t, acc, x)?.reg
                        }
                        t => this.emit_float(op, is_single(t), dst, x.reg)?,
                    };
                    this.emit(Instr::Move { dst, src: r })?;
                    Ok(())
                })?;
            }
            "count" | "position" => {
                self.emit(Instr::LoadInt { dst, val: 0 })?;
                let found = self.boolean(method == "count")?;
                self.emit_chain(&c, None, &mut |this, item| {
                    if let [f] = args {
                        let mut fails = Vec::new();
                        this.test(f, item, &mut fails)?;
                        let yes = this.boolean(true)?;
                        this.emit(Instr::Move { dst: found, src: yes })?;
                        let j = this.jump()?;
                        this.stop_on(vec![j]);
                        for j in fails {
                            this.patch(j, this.here())?;
                        }
                    }
                    this.emit(Instr::AddInt { dst, a: dst, imm: 1, upd: false })?;
                    Ok(())
                })?;
                if method == "position" {
                    self.option_if(found, dst)?;
                }
            }
            "for_each" => {
                self.emit_chain(&c, None, &mut |this, item| {
                    this.in_place(&args[0], vec![item])?;
                    Ok(())
                })?;
                self.emit(Instr::LoadUndefined { dst })?;
            }
            "any" | "all" => {
                let any = method == "any";
                let (yes, no) = (self.boolean(true)?, self.boolean(false)?);
                self.emit(Instr::Move { dst, src: if any { no } else { yes } })?;
                self.emit_chain(&c, None, &mut |this, item| {
                    let mut fails = Vec::new();
                    this.test(&args[0], item, &mut fails)?;
                    if any {
                        this.emit(Instr::Move { dst, src: yes })?;
                        let j = this.jump()?;
                        this.stop_on(vec![j]);
                        this.skip_on(fails);
                    } else {
                        let j = this.jump()?;
                        this.skip_on(vec![j]);
                        for j in fails {
                            this.patch(j, this.here())?;
                        }
                        this.emit(Instr::Move { dst, src: no })?;
                        let j = this.jump()?;
                        this.stop_on(vec![j]);
                    }
                    Ok(())
                })?;
            }
            "find" => {
                let found = self.boolean(false)?;
                let yes = self.boolean(true)?;
                self.emit(Instr::LoadUndefined { dst })?;
                self.emit_chain(&c, None, &mut |this, item| {
                    let item = this.settled(item)?;
                    let mut fails = Vec::new();
                    this.test(&args[0], item.clone().shared(), &mut fails)?;
                    this.skip_on(fails);
                    let (r, _) = this.whole(item)?;
                    this.emit(Instr::Move { dst, src: r })?;
                    this.emit(Instr::Move { dst: found, src: yes })?;
                    let j = this.jump()?;
                    this.stop_on(vec![j]);
                    Ok(())
                })?;
                self.option_if(found, dst)?;
            }
            "max" | "min" => {
                let none = self.float(if method == "max" { f64::NEG_INFINITY } else { f64::INFINITY })?;
                self.emit(Instr::Move { dst, src: none })?;
                self.emit_chain(&c, None, &mut |this, item| {
                    let x = this.scalar(item)?;
                    let x = this.reg(x)?;
                    let (a, b) = if method == "max" { (dst, x) } else { (x, dst) };
                    let j = this.emit(Instr::JumpIfNotLt { a, b, target: 0 })?;
                    this.skip_on(vec![j]);
                    this.emit(Instr::Move { dst, src: x })?;
                    Ok(())
                })?;
                let found = self.alloc()?;
                self.emit(Instr::Eq { dst: found, a: dst, b: none })?;
                self.emit(Instr::Not { dst: found, a: found })?;
                self.option_if(found, dst)?;
            }
            "fold" => {
                let mut first = |this: &mut Self| {
                    let init = this.emit_as(&args[0], &ty)?;
                    this.emit(Instr::Move { dst, src: init })?;
                    Ok(())
                };
                self.emit_chain_from(&c, None, &mut first, &mut |this, item| {
                    let acc = Item::One {
                        reg: dst,
                        ty: ty.clone(),
                        range: None,
                        bare: is_scalar(&ty),
                    };
                    let out = this.in_place(&args[1], vec![acc, item])?;
                    let (r, _) = this.whole(out)?;
                    this.emit(Instr::Move { dst, src: r })?;
                    Ok(())
                })?;
            }
            _ if ty == Ty::string() => {
                let acc = self.string("")?;
                self.emit_chain(&c, None, &mut |this, item| {
                    let (r, t) = this.whole(item)?;
                    let text = match t.peel() {
                        Ty::Char => this.prop(r, "ch")?,
                        _ => this.text_of(r, &t)?,
                    };
                    this.emit(Instr::Add { dst: acc, a: acc, b: text })?;
                    Ok(())
                })?;
                let vals = [self.int(4)?, acc];
                let v = self.js_object(&["__rs", "s"], &vals)?;
                self.emit(Instr::Move { dst, src: v })?;
            }
            _ => {
                let list = self.js_array(&[])?;
                self.emit_chain(&c, None, &mut |this, item| {
                    let (val, _) = this.whole(item)?;
                    this.emit(Instr::ArrayAppend { arr: list, val, spread: false })?;
                    Ok(())
                })?;
                let vals = [self.int(7)?, list];
                let v = self.js_object(&["__rs", "items"], &vals)?;
                self.emit(Instr::Move { dst, src: v })?;
            }
        }
        self.release(mark + 1);
        Ok(Some(dst))
    }

    /// The number an item is or refers to.
    fn scalar(&mut self, item: Item) -> R<Num> {
        let (reg, ty, range, bare) = match item {
            Item::One { reg, ty, range, bare } => (reg, ty, range, bare),
            item => {
                let (reg, ty) = self.whole(item)?;
                (reg, ty, None, false)
            }
        };
        let reg = if bare { reg } else { self.number(reg, &ty)? };
        let (lo, hi) = range.unwrap_or_else(|| match ty.peel() {
            Ty::Int(t) => (t.min(), t.max()),
            _ => (i128::MIN, i128::MAX),
        });
        Ok(Num { reg, lo, hi })
    }

    /// Replace the value in `dst` with `Some` of it, or `None`.
    fn option_if(&mut self, found: Reg, dst: Reg) -> R<()> {
        let no = self.jump_if_false(found)?;
        let some = self.enum_tuple("Option", "Some", &[dst])?;
        self.emit(Instr::Move { dst, src: some })?;
        let done = self.jump()?;
        self.patch(no, self.here())?;
        let none = self.prop(self.r_rt, "None")?;
        self.emit(Instr::Move { dst, src: none })?;
        self.patch(done, self.here())
    }
}

fn is_pair(ps: &[Pat]) -> bool {
    matches!(ps, [a, b] if !matches!(a.kind, PatKind::Rest) && !matches!(b.kind, PatKind::Rest))
}
