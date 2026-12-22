//! Facts about variables and types that decide how values are stored: which
//! variables need a cell, which types are ever changed in place, and which
//! variables a closure uses.

use super::infer::BodyTypes;
use super::scope::{collect_pat_names, CrateSymbols};
use super::types::{Ty, TypeTable};
use super::visit::{walk_block, walk_expr, Mac, MacroTable};
use std::collections::{HashMap, HashSet};
use zipp_rsparse::ast::*;
use zipp_rsparse::token::{Token, TokenKind};

/// Whether values of this type are references by themselves at run time (see
/// `isPlace` in core.js). `None` when the type does not tell.
pub(super) fn is_place(t: &Ty) -> Option<bool> {
    Some(match t {
        Ty::Tuple(a) => !a.is_empty(),
        Ty::Array(..) | Ty::Slice(_) => true,
        Ty::Std(n, _) => matches!(
            &**n,
            "Vec" | "VecDeque" | "HashMap" | "BTreeMap" | "HashSet" | "BTreeSet" | "BinaryHeap" | "Reverse"
        ),
        Ty::Param(_) | Ty::Proj(..) | Ty::Var(_) | Ty::Unknown => return None,
        _ => false,
    })
}

impl TypeTable<'_> {
    pub fn is_place(&self, t: &Ty) -> Option<bool> {
        match t {
            Ty::User(id, _) => Some(!self.user(*id).is_enum),
            t => is_place(t),
        }
    }
}

/// Types whose values are changed in place somewhere in the crate. Values of
/// the other `Copy` types can be shared, since no one can tell.
#[derive(Default)]
pub(super) struct Mutated {
    pub users: HashSet<u32>,
    pub tuples: bool,
    pub arrays: bool,
    pub enums: bool,
    /// Generic code changes values of types that are not known there.
    pub any: bool,
}

impl Mutated {
    fn mark(&mut self, t: &Ty) {
        match t {
            Ty::User(id, _) => {
                self.users.insert(*id);
            }
            Ty::Tuple(_) => self.tuples = true,
            Ty::Array(..) | Ty::Slice(_) => self.arrays = true,
            Ty::Std(n, _) if matches!(&**n, "Option" | "Result") => self.enums = true,
            Ty::Param(_) | Ty::Proj(..) | Ty::Unknown => self.any = true,
            _ => {}
        }
    }

    /// Record the `&mut T` types that occur in `t`.
    fn borrows(&mut self, t: &Ty) {
        t.map(&mut |t| {
            if let Ty::Ref(true, inner) = &t {
                self.mark(inner);
            }
            t
        });
    }

    pub fn scan(&mut self, table: &TypeTable, types: &BodyTypes, body: &Block, macros: &MacroTable) {
        types.each(&mut |t| self.borrows(t));
        // `ref mut` reaches into a value of any type around it.
        self.any |= types.ref_mut;
        walk_block(body, macros, &mut |e| self.visit(table, types, e));
    }

    fn visit(&mut self, _table: &TypeTable, types: &BodyTypes, e: &Expr) {
        let ty = |e: &Expr| types.expr(e).cloned().unwrap_or(Ty::Unknown);
        match &e.kind {
            ExprKind::Assign { left, .. } => {
                if let ExprKind::Field { receiver: r, .. }
                | ExprKind::TupleIndex { receiver: r, .. }
                | ExprKind::Index { receiver: r, .. } = &left.kind
                {
                    // Reaching a field through a pointer changes its target.
                    let mut t = ty(r).peel().clone();
                    while let (Some("Box"), a) = (t.std_name(), t.arg(0)) {
                        t = a;
                    }
                    self.mark(&t);
                }
            }
            ExprKind::MethodCall { receiver, method, .. } => {
                let t = ty(receiver).peel().clone();
                let changes = matches!(
                    method.as_str(),
                    "as_mut" | "iter_mut" | "get_or_insert" | "get_or_insert_with" | "insert" | "as_deref_mut"
                        | "swap" | "sort" | "sort_by" | "sort_by_key" | "sort_unstable" | "sort_unstable_by"
                        | "sort_unstable_by_key" | "reverse" | "fill" | "rotate_left" | "rotate_right"
                        | "copy_from_slice" | "clone_from_slice" | "copy_within" | "get_mut" | "first_mut"
                        | "last_mut" | "chunks_mut" | "split_at_mut"
                );
                if changes && !matches!(t, Ty::Param(_) | Ty::Unknown) {
                    self.mark(&t);
                }
                if types.call(e).is_some_and(|c| _table.fns[c.fid].self_kind == super::types::SelfKind::Mut) {
                    self.mark(&t);
                }
            }
            _ => {}
        }
    }

    /// Whether reading a value of this type out of a place has to copy it.
    pub fn needs_copy(&self, table: &TypeTable, t: &Ty) -> bool {
        table.is_copy(t) && self.shared(table, t, 0)
    }

    fn shared(&self, table: &TypeTable, t: &Ty, depth: usize) -> bool {
        if depth > 8 {
            return true;
        }
        let any = |a: &[Ty]| a.iter().any(|t| self.shared(table, t, depth + 1));
        match t {
            Ty::Tuple(a) => !a.is_empty() && (self.tuples || self.any || any(a)),
            Ty::Array(..) => self.arrays || self.any,
            Ty::User(id, args) => {
                let u = table.user(*id);
                let has_data = u.variants.iter().any(|v| !v.fields.is_empty());
                has_data
                    && (self.users.contains(id)
                        || self.any
                        || u.variants.iter().any(|v| {
                            v.fields
                                .iter()
                                .any(|(_, t)| self.shared(table, &table.apply(u, args, t), depth + 1))
                        }))
            }
            Ty::Std(n, a) if matches!(&**n, "Option" | "Result" | "Reverse" | "Wrapping") => {
                (self.enums && &**n != "Reverse") || any(a)
            }
            _ => false,
        }
    }
}

/// How the variables of one function body are used, closures included. Names
/// stand for all variables that share them, which errs towards a cell.
#[derive(Default)]
pub(super) struct Facts {
    /// Kept in a cell, which `&mut x` and closures share.
    pub boxed: HashSet<String>,
    /// Integer variables that only count: every assignment adds a small
    /// constant or takes a value of the given range.
    pub steps: HashMap<String, Vec<Step>>,
}

#[derive(Clone, Copy)]
pub(super) enum Step {
    By(i128),
    Set(i128),
    Any,
}

/// Name of a plain variable.
pub(super) fn var_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Path(p) if p.segments.len() == 1 && !p.leading_colon => Some(&p.segments[0].ident),
        _ => None,
    }
}

impl Facts {
    pub fn of(body: &Expr, types: &BodyTypes, table: &TypeTable, macros: &MacroTable, syms: &CrateSymbols) -> Self {
        let mut f = Self::default();
        let mut captured = HashSet::new();
        let mut assigned = HashSet::new();
        walk_expr(body, macros, &mut |e| {
            f.visit(e, types, table, macros, syms, &mut captured, &mut assigned)
        });
        f.boxed.extend(captured.intersection(&assigned).cloned());
        f
    }

    pub fn of_block(body: &Block, types: &BodyTypes, table: &TypeTable, macros: &MacroTable, syms: &CrateSymbols) -> Self {
        let mut f = Self::default();
        let mut captured = HashSet::new();
        let mut assigned = HashSet::new();
        walk_block(body, macros, &mut |e| {
            f.visit(e, types, table, macros, syms, &mut captured, &mut assigned)
        });
        f.boxed.extend(captured.intersection(&assigned).cloned());
        f
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        e: &Expr,
        types: &BodyTypes,
        table: &TypeTable,
        macros: &MacroTable,
        syms: &CrateSymbols,
        captured: &mut HashSet<String>,
        assigned: &mut HashSet<String>,
    ) {
        let ty = |e: &Expr| types.expr(e).cloned().unwrap_or(Ty::Unknown);
        let is_cell = |e: &Expr| table.is_place(&ty(e)) != Some(true);
        match &e.kind {
            ExprKind::Closure { params, body, .. } => {
                let mut free = Free::new(macros);
                for (p, _) in params {
                    collect_pat_names(p, &mut free.bound);
                }
                free.expr(body);
                captured.extend(free.names);
            }
            ExprKind::AsyncBlock { block, .. } => {
                let mut free = Free::new(macros);
                free.block(block);
                captured.extend(free.names);
            }
            ExprKind::Ref { is_mut: true, expr } => {
                if let (Some(x), true) = (var_name(expr), is_cell(expr)) {
                    self.boxed.insert(x.to_owned());
                }
            }
            ExprKind::Assign { op, left, right } => {
                if let Some(x) = var_name(left) {
                    assigned.insert(x.to_owned());
                    let step = match (op, super::typed::literal_int(right)) {
                        (Some(BinOp::Add), Some(k)) => Step::By(k),
                        (Some(BinOp::Sub), Some(k)) => Step::By(-k),
                        (None, Some(k)) => Step::Set(k),
                        _ => Step::Any,
                    };
                    self.steps.entry(x.to_owned()).or_default().push(step);
                    if types.call(e).is_some() && is_cell(left) {
                        self.boxed.insert(x.to_owned());
                    }
                }
            }
            ExprKind::MethodCall { receiver, method, .. } => {
                if let Some(x) = var_name(receiver) {
                    let t = ty(receiver);
                    let own = match types.call(e) {
                        Some(c) => table.fns[c.fid].self_kind == super::types::SelfKind::Mut,
                        None => syms.mut_self_methods.contains(method) && matches!(t, Ty::User(..) | Ty::Unknown | Ty::Param(_)),
                    };
                    let takes = match &t {
                        Ty::Std(n, _) if &**n == "Option" => changes_option(method),
                        Ty::Unknown | Ty::Param(_) => matches!(method.as_str(), "take" | "replace"),
                        _ => false,
                    };
                    if (own || takes) && is_cell(receiver) {
                        self.boxed.insert(x.to_owned());
                    }
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                if let Some(x) = var_name(scrutinee) {
                    if arms.iter().any(|a| binds_root_mut(&a.pat)) {
                        self.boxed.insert(x.to_owned());
                    }
                }
            }
            ExprKind::MacroCall(mc) => {
                if macros.known(mc).map_or(true, |m| matches!(&*m, Mac::Tokens)) {
                    borrowed_tokens(&mc.tokens, &mut self.boxed);
                }
            }
            _ => {}
        }
    }
}

/// `Option` methods that put another value in the place of the option.
pub(super) fn changes_option(method: &str) -> bool {
    matches!(
        method,
        "take" | "take_if" | "replace" | "insert" | "get_or_insert" | "get_or_insert_with" | "get_or_insert_default"
    )
}

fn binds_root_mut(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Ident { is_ref, is_mut, .. } => *is_ref && *is_mut,
        PatKind::Or(ps) => ps.iter().any(binds_root_mut),
        _ => false,
    }
}

/// Names after `&mut` in macro arguments that are only read as tokens.
fn borrowed_tokens(tokens: &[Token], out: &mut HashSet<String>) {
    for w in tokens.windows(3) {
        if let (TokenKind::Amp, TokenKind::Mut, TokenKind::Ident(x)) = (&w[0].kind, &w[1].kind, &w[2].kind) {
            out.insert(x.clone());
        }
    }
}

/// Collects the variables an expression uses but does not declare.
pub(super) struct Free<'a> {
    macros: &'a MacroTable,
    pub bound: HashSet<String>,
    pub names: Vec<String>,
}

impl<'a> Free<'a> {
    pub fn new(macros: &'a MacroTable) -> Self {
        Self {
            macros,
            bound: HashSet::new(),
            names: Vec::new(),
        }
    }

    fn name(&mut self, x: &str) {
        if !self.bound.contains(x) && !self.names.iter().any(|n| n == x) {
            self.names.push(x.to_owned());
        }
    }

    /// Run `f` and forget the names it declares.
    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        let saved = self.bound.clone();
        f(self);
        self.bound = saved;
    }

    fn pat(&mut self, p: &Pat) {
        collect_pat_names(p, &mut self.bound);
    }

    pub fn block(&mut self, b: &Block) {
        self.scoped(|this| {
            for s in &b.stmts {
                match &s.kind {
                    StmtKind::Let {
                        pat, init, else_block, ..
                    } => {
                        if let Some(e) = init {
                            this.expr(e);
                        }
                        if let Some(b) = else_block {
                            this.block(b);
                        }
                        this.pat(pat);
                    }
                    StmtKind::Expr { expr, .. } => this.expr(expr),
                    StmtKind::Item(it) => match &it.kind {
                        ItemKind::Const(ConstItem { name, .. }) | ItemKind::Static(StaticItem { name, .. }) => {
                            this.bound.insert(name.clone());
                        }
                        _ => {}
                    },
                    StmtKind::Empty => {}
                }
            }
            if let Some(t) = &b.tail {
                this.expr(t);
            }
        });
    }

    fn cond(&mut self, c: &IfCond) {
        match c {
            IfCond::Expr(e) => self.expr(e),
            IfCond::Let { pat, expr } => {
                self.expr(expr);
                self.pat(pat);
            }
            IfCond::Chain(cs) => cs.iter().for_each(|c| self.cond(c)),
        }
    }

    pub fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Path(_) => {
                if let Some(x) = var_name(e) {
                    self.name(x);
                }
            }
            ExprKind::Closure { params, body, .. } => self.scoped(|this| {
                params.iter().for_each(|(p, _)| this.pat(p));
                this.expr(body);
            }),
            ExprKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                self.scoped(|this| {
                    this.cond(cond);
                    this.block(then_block);
                });
                if let Some(e) = else_branch {
                    self.expr(e);
                }
            }
            ExprKind::While { cond, body, .. } => self.scoped(|this| {
                this.cond(cond);
                this.block(body);
            }),
            ExprKind::For { pat, iter, body, .. } => {
                self.expr(iter);
                self.scoped(|this| {
                    this.pat(pat);
                    this.block(body);
                });
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for a in arms {
                    self.scoped(|this| {
                        this.pat(&a.pat);
                        if let Some(g) = &a.guard {
                            this.expr(g);
                        }
                        this.expr(&a.body);
                    });
                }
            }
            ExprKind::MacroCall(mc) => match self.macros.known(mc).as_deref() {
                Some(m) if !matches!(m, Mac::Tokens) => m.exprs().for_each(|e| self.expr(e)),
                _ => {
                    for t in &mc.tokens {
                        match &t.kind {
                            TokenKind::Ident(x) => self.name(x),
                            TokenKind::SelfLower => self.name("self"),
                            TokenKind::Str(s) => super::scope::extract_format_captures(s)
                                .iter()
                                .for_each(|x| self.name(x)),
                            _ => {}
                        }
                    }
                }
            },
            _ => super::visit::children(e, &mut |c| match c {
                super::visit::Child::Expr(e) => self.expr(e),
                super::visit::Child::Block(b) => self.block(b),
            }),
        }
    }
}
